use std::time::{Duration, Instant};

use anyhow::Result;
use async_channel::Sender;
use serde_json::{Value, json};

use super::{Rpc, Update};

const TIMEOUT: Duration = Duration::from_secs(30);
const INSTRUCTION: &str = "Predict one short, plausible next message the user would write in this conversation. Write from the user's point of view. Return null if there is no clear next message. Do not use tools or take any actions.";

#[derive(Clone, PartialEq, Eq)]
pub struct Source {
    pub thread: String,
    pub turn: String,
}

pub(super) struct Job {
    source: Source,
    stage: Stage,
    deadline: Option<Instant>,
}

enum Stage {
    Resume(u64),
    Fork(u64),
    Start { request: u64, thread: String, early: Vec<Value> },
    Running { thread: String, turn: String, text: Option<String> },
}

impl Stage {
    fn thread(&self) -> Option<&str> {
        match self {
            Self::Resume(_) | Self::Fork(_) => None,
            Self::Start { thread, .. } | Self::Running { thread, .. } => Some(thread),
        }
    }
}

impl<W: futures_lite::AsyncWrite + Unpin> Rpc<W> {
    pub(super) async fn predict(&mut self, source: Source, resume: bool) -> Result<()> {
        if let Some(job) = &self.prediction {
            self.next_prediction = (job.source != source).then_some((source, resume));
            return Ok(());
        }
        let stage = if resume {
            let request = self.next_id();
            self.send(json!({"id":request,"method":"thread/resume","params":{
                "threadId":source.thread,"excludeTurns":true
            }}))
            .await?;
            Stage::Resume(request)
        } else {
            self.fork_prediction(&source.thread).await?
        };
        self.prediction = Some(Job { source, stage, deadline: Some(Instant::now() + TIMEOUT) });
        Ok(())
    }

    async fn fork_prediction(&mut self, thread: &str) -> Result<Stage> {
        let request = self.next_id();
        self.send(json!({"id": request, "method": "thread/fork", "params": {
            "threadId": thread,
            "ephemeral": true,
            "excludeTurns": true,
            "experimentalPredictionMode": true,
            "experimentalDisablePredictionMcp": true,
            "config": {"thread_unload_delay_secs": 5},
        }}))
        .await?;
        Ok(Stage::Fork(request))
    }

    async fn start_next_prediction(&mut self) -> Result<()> {
        if self.prediction.is_none()
            && let Some((source, resume)) = self.next_prediction.take()
        {
            self.predict(source, resume).await?;
        }
        Ok(())
    }

    pub(super) fn prediction_deadline(&self) -> Option<Instant> {
        self.prediction.as_ref().and_then(|job| job.deadline)
    }

    pub(super) async fn expire_prediction(&mut self) -> Result<()> {
        if self.prediction_deadline().is_none_or(|deadline| deadline > Instant::now()) {
            return Ok(());
        }
        let Some(mut job) = self.prediction.take() else { return Ok(()) };
        // Keep the RPC ID after expiry so a late fork or turn reply can still release its resources.
        job.deadline = None;
        if let Stage::Running { thread, turn, .. } = job.stage {
            self.stop_prediction(&thread, &turn).await?;
        } else if !matches!(job.stage, Stage::Resume(_)) {
            self.prediction = Some(job);
        }
        self.start_next_prediction().await
    }

    pub(super) async fn handle_prediction(
        &mut self,
        updates: &Sender<Update>,
        message: &Value,
    ) -> Result<bool> {
        let Some(job) = self.prediction.as_ref() else { return Ok(false) };
        if message.get("method").is_none() {
            let request = match job.stage {
                Stage::Resume(request) | Stage::Fork(request) | Stage::Start { request, .. } => {
                    request
                }
                Stage::Running { .. } => return Ok(false),
            };
            if message["id"].as_u64() != Some(request) {
                return Ok(false);
            }
            if let Some(job) = self.prediction.take() {
                self.prediction_reply(updates, job, &message["result"]).await?;
                self.start_next_prediction().await?;
            }
            return Ok(true);
        }
        let params = &message["params"];
        let Some(thread) = job.stage.thread() else { return Ok(false) };
        if params["threadId"] != thread {
            return Ok(false);
        }
        if let Some(id) = message.get("id") {
            if message["method"] == "item/tool/call" {
                self.send(json!({"id":id,"result":crate::browser::error("Tools are unavailable for composer predictions.")})).await?;
            } else if let Some(method) = message["method"].as_str() {
                self.answer_request(updates, id.clone(), method, params).await?;
            }
            return Ok(true);
        }
        self.prediction_event(updates, message).await?;
        self.start_next_prediction().await?;
        Ok(true)
    }

    async fn prediction_reply(
        &mut self,
        updates: &Sender<Update>,
        mut job: Job,
        result: &Value,
    ) -> Result<()> {
        let mut early_messages = Vec::new();
        match job.stage {
            Stage::Resume(_) => {
                if result["thread"]["id"] != job.source.thread {
                    return Ok(());
                }
                job.stage = self.fork_prediction(&job.source.thread).await?;
            }
            Stage::Fork(_) => {
                let Some(thread) = result["thread"]["id"].as_str() else { return Ok(()) };
                if job.deadline.is_none() || result["thread"]["ephemeral"] != true {
                    return self.release_prediction(thread).await;
                }
                let request = self.next_id();
                self.send(json!({"id": request, "method": "turn/start", "params": {
                    "threadId": thread,
                    "input": [{"type": "text", "text": INSTRUCTION}],
                    "approvalPolicy": "never",
                    "sandboxPolicy": {"type":"readOnly","networkAccess":false},
                    "outputSchema": {"type":"object",
                        "properties":{"suggestion":{"type":["string","null"]}},
                        "required":["suggestion"],"additionalProperties":false},
                }}))
                .await?;
                job.stage = Stage::Start { request, thread: thread.into(), early: Vec::new() };
            }
            Stage::Start { thread, early, .. } => {
                let Some(turn) = result["turn"]["id"].as_str() else {
                    return self.release_prediction(&thread).await;
                };
                if job.deadline.is_none() {
                    return self.stop_prediction(&thread, turn).await;
                }
                early_messages = early;
                job.stage = Stage::Running { thread, turn: turn.into(), text: None };
            }
            Stage::Running { .. } => return Ok(()),
        }
        self.prediction = Some(job);
        for message in &early_messages {
            self.prediction_event(updates, message).await?;
        }
        Ok(())
    }

    async fn prediction_event(&mut self, updates: &Sender<Update>, message: &Value) -> Result<()> {
        let Some(job) = self.prediction.as_mut() else { return Ok(()) };
        if let Stage::Start { early, .. } = &mut job.stage {
            if matches!(message["method"].as_str(), Some("item/completed" | "turn/completed")) {
                early.push(message.clone());
            }
            return Ok(());
        }
        let Stage::Running { thread, turn, text } = &mut job.stage else { return Ok(()) };
        let params = &message["params"];
        match message["method"].as_str() {
            Some("item/completed")
                if params["turnId"] == *turn && params["item"]["type"] == "agentMessage" =>
            {
                *text = params["item"]["text"].as_str().map(str::to_owned);
            }
            Some("turn/completed") if params["turn"]["id"] == *turn => {
                let suggestion = (params["turn"]["status"] == "completed")
                    .then(|| text.as_deref().and_then(parse_suggestion))
                    .flatten();
                let thread = thread.clone();
                let source = job.source.clone();
                self.prediction = None;
                self.release_prediction(&thread).await?;
                if let Some(text) = suggestion {
                    updates.try_send(Update::Prediction { source, text })?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    async fn release_prediction(&mut self, thread: &str) -> Result<()> {
        let id = self.next_id();
        self.send(json!({"id":id,"method":"thread/unsubscribe","params":{"threadId":thread}})).await
    }

    async fn stop_prediction(&mut self, thread: &str, turn: &str) -> Result<()> {
        let id = self.next_id();
        self.send(
            json!({"id":id,"method":"turn/interrupt","params":{"threadId":thread,"turnId":turn}}),
        )
        .await?;
        self.release_prediction(thread).await
    }
}

fn parse_suggestion(text: &str) -> Option<String> {
    let value = serde_json::from_str::<Value>(text).ok()?;
    let text = value["suggestion"].as_str()?.trim();
    (!text.is_empty() && text.len() <= 512).then(|| text.to_owned())
}
