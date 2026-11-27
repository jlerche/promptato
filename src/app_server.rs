use std::fs::{DirBuilder, File, OpenOptions};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use async_channel::{Receiver, Sender};
use async_io::Timer;
use async_process::Command;
use futures_lite::{AsyncBufReadExt, AsyncWriteExt, StreamExt, future, io::BufReader};
use serde_json::{Value, json};

const RPC_TIMEOUT: Duration = Duration::from_secs(30);
const LOGIN_TIMEOUT: Duration = Duration::from_secs(20 * 60);
pub const VERIFICATION_URL: &str = "https://auth.openai.com/codex/device";

pub enum Action {
    SignIn,
    Cancel,
    ListChats,
    ReadChat(String),
    SendPrompt {
        thread: Option<String>,
        text: String,
    },
    StopTurn,
    Frame(u64),
}

pub enum Status {
    Connecting,
    SignedOut(Option<String>),
    Starting,
    Verify { code: String },
    Canceling,
    SignedIn { email: String, plan: String },
    Disconnected(String),
}

pub struct ChatSummary {
    pub id: String,
    pub title: String,
}

pub struct ChatMessage {
    pub from_user: bool,
    pub text: String,
}

pub enum StreamChange {
    Append(String),
    Complete(Option<String>),
}

pub enum Update {
    Account(Status),
    Chats(Result<Vec<ChatSummary>>),
    ThreadReady(String),
    FrameNeeded(u64),
    Stream(Vec<StreamChange>),
    TurnEnded {
        tail: Vec<StreamChange>,
        notice: Option<String>,
    },
    StopFailed,

    Conversation {
        id: String,
        result: Result<Vec<ChatMessage>>,
    },
}

impl From<Status> for Update {
    fn from(status: Status) -> Self {
        Self::Account(status)
    }
}

pub async fn run(actions: Receiver<Action>, statuses: Sender<Update>) {
    if let Err(error) = connect(actions, &statuses).await {
        let _ = statuses.try_send(Status::Disconnected(format!("{error:#}")).into());
    }
}

fn profile_path() -> Result<PathBuf> {
    let directory = dirs::data_local_dir()
        .context("Could not locate the local application data directory")?
        .join("promptato")
        .join("codex");
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&directory)
        .context("Could not create the Promptato Codex profile")?;
    let metadata = directory.symlink_metadata()?;
    ensure!(
        metadata.is_dir() && metadata.permissions().mode() & 0o077 == 0,
        "The Promptato Codex profile must be a private directory with permissions 0700"
    );

    let canonical = directory.canonicalize()?;
    let desktop_homes = [
        std::env::var_os("CODEX_HOME").map(PathBuf::from),
        dirs::home_dir().map(|home| home.join(".codex")),
    ];
    for home in desktop_homes.into_iter().flatten() {
        if let Ok(home) = home.canonicalize() {
            ensure!(
                !canonical.starts_with(&home) && !home.starts_with(&canonical),
                "The Promptato profile overlaps an existing Codex home"
            );
        }
    }
    Ok(canonical)
}

fn lock_profile(profile: &Path) -> Result<File> {
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(profile.join("promptato.lock"))?;
    lock.try_lock()
        .context("Could not lock the Promptato profile. Is another Promptato window running?")?;
    Ok(lock)
}

async fn connect(actions: Receiver<Action>, statuses: &Sender<Update>) -> Result<()> {
    let profile = profile_path()?;
    let _lock = lock_profile(&profile)?;
    let executable = std::env::var_os("PROMPTATO_CODEX_BIN").unwrap_or_else(|| "codex".into());
    let mut child = Command::new(executable)
        .args(["app-server", "-c", "cli_auth_credentials_store=\"file\""])
        .current_dir(&profile)
        .env("CODEX_HOME", &profile)
        .env("CODEX_SQLITE_HOME", &profile)
        .env_remove("OPENAI_API_KEY")
        .env_remove("CODEX_API_KEY")
        .env_remove("CODEX_ACCESS_TOKEN")
        .env_remove("OPENAI_IDENTITY_TOKEN_FILE")
        .env_remove("CODEX_APP_SERVER_LOGIN_ISSUER")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .context("Could not start Codex. Install a recent Codex CLI or set PROMPTATO_CODEX_BIN")?;

    let mut input = child.stdin.take().context("Missing Codex stdin")?;
    let mut output = BufReader::new(child.stdout.take().context("Missing Codex stdout")?).lines();
    let mut rpc = Rpc::new(&mut input);
    let mut phase = rpc
        .request(
            "initialize",
            json!({"clientInfo": {
                "name": "promptato", "title": "Promptato", "version": env!("CARGO_PKG_VERSION")
            }}),
            Reply::Initialize,
        )
        .await?;

    loop {
        let incoming = future::race(
            async {
                if matches!(phase, Phase::Waiting { .. }) {
                    future::pending().await
                } else {
                    Incoming::Action(actions.recv().await.ok())
                }
            },
            async { Incoming::Message(output.next().await) },
        );
        let event = match phase.deadline() {
            Some(deadline) => {
                future::race(incoming, async {
                    Timer::at(deadline).await;
                    Incoming::Timeout
                })
                .await
            }
            None => incoming.await,
        };
        match event {
            Incoming::Action(None) => return Ok(()),
            Incoming::Message(None) => bail!("Codex app-server disconnected"),
            Incoming::Timeout => bail!("Codex app-server timed out"),
            Incoming::Action(Some(Action::SignIn)) if matches!(phase, Phase::SignedOut) => {
                statuses.try_send(Status::Starting.into())?;
                phase = rpc
                    .request(
                        "account/login/start",
                        json!({"type": "chatgptDeviceCode"}),
                        Reply::StartLogin,
                    )
                    .await?;
            }
            Incoming::Action(Some(Action::Cancel)) => {
                if let Phase::Verifying { login_id, .. } = &phase {
                    statuses.try_send(Status::Canceling.into())?;
                    phase = rpc
                        .request(
                            "account/login/cancel",
                            json!({"loginId": login_id}),
                            Reply::CancelLogin,
                        )
                        .await?;
                }
            }
            Incoming::Action(Some(Action::ListChats)) if matches!(phase, Phase::SignedIn) => {
                phase = rpc
                    .request("thread/list", json!({"limit": 30}), Reply::ListChats)
                    .await?;
            }
            Incoming::Action(Some(Action::ReadChat(id))) if matches!(phase, Phase::SignedIn) => {
                phase = rpc
                    .request(
                        "thread/read",
                        json!({"threadId": id, "includeTurns": true}),
                        Reply::ReadChat(id),
                    )
                    .await?;
            }
            Incoming::Action(Some(Action::SendPrompt { thread, text }))
                if matches!(phase, Phase::SignedIn) =>
            {
                let cwd =
                    std::env::current_dir().context("Could not resolve the working directory")?;
                let (method, mut params) = match thread {
                    Some(id) => (
                        "thread/resume",
                        json!({"threadId": id, "excludeTurns": true}),
                    ),
                    None => ("thread/start", json!({})),
                };
                params["cwd"] = json!(cwd);
                params["approvalPolicy"] = json!("never");
                params["sandbox"] = json!("read-only");
                phase = rpc
                    .request(method, params, Reply::PrepareTurn(text))
                    .await?;
            }
            Incoming::Action(Some(Action::Frame(frame))) => {
                if let Phase::Turning(turn) = &mut phase
                    && turn.frame == frame
                {
                    turn.flush(statuses)?;
                }
            }
            Incoming::Action(Some(Action::StopTurn)) => {
                if let Phase::Turning(turn) = &mut phase
                    && turn.interrupt.is_none()
                {
                    let id = rpc.next_id();
                    rpc.send(json!({"id": id, "method": "turn/interrupt",
                        "params": {"threadId": turn.thread, "turnId": turn.id}}))
                        .await?;
                    turn.interrupt = Some(id);
                    turn.deadline = Instant::now() + RPC_TIMEOUT;
                }
            }
            Incoming::Action(Some(_)) => {}
            Incoming::Message(Some(line)) => {
                let message = serde_json::from_str::<Value>(&line?)
                    .context("Codex sent an invalid JSON-RPC message")?;
                if let Phase::Turning(turn) = &mut phase
                    && (message.get("id").is_none() || message.get("method").is_none())
                {
                    if turn.message(statuses, &message)? {
                        phase = Phase::SignedIn;
                    }
                } else {
                    phase = handle_message(&mut rpc, statuses, phase, message).await?;
                }
            }
        }
    }
}

enum Incoming {
    Action(Option<Action>),
    Message(Option<std::io::Result<String>>),
    Timeout,
}

enum Phase {
    Waiting {
        id: u64,
        reply: Reply,
        deadline: Instant,
    },
    SignedOut,
    Verifying {
        login_id: String,
        deadline: Instant,
    },
    SignedIn,
    Turning(Turn),
}

impl Phase {
    fn deadline(&self) -> Option<Instant> {
        match self {
            Self::Waiting { deadline, .. } | Self::Verifying { deadline, .. } => Some(*deadline),
            Self::Turning(turn) => Some(turn.deadline),
            Self::SignedOut | Self::SignedIn => None,
        }
    }
}

const TURN_TIMEOUT: Duration = Duration::from_secs(300);

struct Turn {
    thread: String,
    id: String,
    frame: u64,
    pending: Vec<StreamChange>,
    item: Option<String>,
    interrupt: Option<u64>,
    deadline: Instant,
}

impl Turn {
    fn flush(&mut self, updates: &Sender<Update>) -> Result<()> {
        if !self.pending.is_empty() {
            updates.try_send(Update::Stream(std::mem::take(&mut self.pending)))?;
        }
        Ok(())
    }

    fn message(&mut self, updates: &Sender<Update>, message: &Value) -> Result<bool> {
        if self.interrupt.is_some() && message["id"].as_u64() == self.interrupt {
            if message.get("error").is_some() {
                self.interrupt = None;
                self.deadline = Instant::now() + TURN_TIMEOUT;
                updates.try_send(Update::StopFailed)?;
            }
            return Ok(false);
        }
        let params = &message["params"];
        if params["threadId"] != self.thread {
            return Ok(false);
        }
        if self.interrupt.is_none() {
            self.deadline = Instant::now() + TURN_TIMEOUT;
        }
        match message["method"].as_str() {
            Some("item/agentMessage/delta") if params["turnId"] == self.id => {
                if let Some(delta) = params["delta"].as_str().filter(|text| !text.is_empty()) {
                    self.append(updates, params["itemId"].as_str(), delta)?;
                }
            }
            Some("item/completed")
                if params["turnId"] == self.id && params["item"]["type"] == "agentMessage" =>
            {
                let item = &params["item"];
                if self.item.is_some() && item["id"].as_str() != self.item.as_deref() {
                    self.push(updates, StreamChange::Complete(None))?;
                }
                self.item = None;
                self.push(
                    updates,
                    StreamChange::Complete(item["text"].as_str().map(str::to_owned)),
                )?;
            }
            Some("turn/completed") if params["turn"]["id"] == self.id => {
                let notice = match params["turn"]["status"].as_str() {
                    Some("completed") => None,
                    Some("interrupted") => Some("Turn stopped.".into()),
                    _ => Some(
                        params["turn"]["error"]["message"]
                            .as_str()
                            .unwrap_or("Codex could not complete this turn.")
                            .into(),
                    ),
                };
                updates.try_send(Update::TurnEnded {
                    tail: std::mem::take(&mut self.pending),
                    notice,
                })?;
                return Ok(true);
            }
            _ => {}
        }
        Ok(false)
    }

    fn append(&mut self, updates: &Sender<Update>, item: Option<&str>, text: &str) -> Result<()> {
        if self.item.as_deref() != item {
            if self.item.is_some() {
                self.push(updates, StreamChange::Complete(None))?;
            }
            self.item = item.map(str::to_owned);
        }
        if let Some(StreamChange::Append(pending)) = self.pending.last_mut() {
            pending.push_str(text);
            Ok(())
        } else {
            self.push(updates, StreamChange::Append(text.into()))
        }
    }

    fn push(&mut self, updates: &Sender<Update>, change: StreamChange) -> Result<()> {
        if self.pending.is_empty() {
            updates.try_send(Update::FrameNeeded(self.frame))?;
        }
        self.pending.push(change);
        Ok(())
    }
}

enum Reply {
    Initialize,
    Account(Option<String>),
    StartLogin,
    CancelLogin,
    ListChats,
    ReadChat(String),
    PrepareTurn(String),
    StartTurn { thread: String, early: Vec<Value> },
}

struct Rpc<W> {
    input: W,
    next_id: u64,
}

impl<W: futures_lite::AsyncWrite + Unpin> Rpc<W> {
    fn new(input: W) -> Self {
        Self { input, next_id: 0 }
    }

    async fn send(&mut self, message: Value) -> Result<()> {
        let mut bytes = serde_json::to_vec(&message)?;
        bytes.push(b'\n');
        future::race(
            async {
                self.input.write_all(&bytes).await?;
                self.input.flush().await?;
                Ok(())
            },
            async {
                Timer::after(RPC_TIMEOUT).await;
                Err(anyhow!("Timed out writing to Codex app-server"))
            },
        )
        .await
    }

    async fn request(&mut self, method: &str, params: Value, reply: Reply) -> Result<Phase> {
        let id = self.next_id();
        self.send(json!({"id": id, "method": method, "params": params}))
            .await?;
        Ok(Phase::Waiting {
            id,
            reply,
            deadline: Instant::now() + RPC_TIMEOUT,
        })
    }

    fn next_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    async fn read_account(&mut self, notice: Option<String>) -> Result<Phase> {
        self.request(
            "account/read",
            json!({"refreshToken": false}),
            Reply::Account(notice),
        )
        .await
    }
}

async fn handle_message(
    rpc: &mut Rpc<impl futures_lite::AsyncWrite + Unpin>,
    statuses: &Sender<Update>,
    mut phase: Phase,
    message: Value,
) -> Result<Phase> {
    if let Some(method) = message["method"].as_str() {
        if let Some(id) = message.get("id") {
            // Resolve unsupported server requests immediately, even during another RPC.
            rpc.send(json!({
                "id": id,
                "error": {"code": -32601, "message": "Promptato does not support this request"}
            }))
            .await?;
        } else if let Phase::Waiting {
            reply: Reply::StartTurn { thread, early },
            ..
        } = &mut phase
            && message["params"]["threadId"] == *thread
        {
            early.push(message);
        } else if method == "account/login/completed" {
            let params = &message["params"];
            if let Phase::Verifying { login_id, .. } = &phase
                && params["loginId"].as_str() == Some(login_id)
            {
                let notice = (params["success"].as_bool() != Some(true))
                    .then(|| "Sign-in was not completed. Check the browser and try again.".into());
                return rpc.read_account(notice).await;
            }
        }
        return Ok(phase);
    }

    let Phase::Waiting { id, reply, .. } = &phase else {
        return Ok(phase);
    };
    if message["id"].as_u64() != Some(*id) {
        return Ok(phase);
    }
    if let Some(error) = message.get("error") {
        let code = error["code"].as_i64().unwrap_or_default();
        match reply {
            Reply::StartLogin => {
                statuses.try_send((Status::SignedOut(Some(format!(
                    "Device sign-in failed (Codex error {code}). Use a recent Codex CLI and check that device code authorization is enabled in ChatGPT security settings."
                )))).into())?;
                return Ok(Phase::SignedOut);
            }
            Reply::Initialize | Reply::Account(_) => {
                bail!("Could not read account status (Codex error {code}). Use a recent Codex CLI");
            }
            Reply::CancelLogin => bail!("Could not cancel sign-in (Codex error {code})"),
            Reply::PrepareTurn(_) | Reply::StartTurn { .. } => {
                statuses.try_send(Update::TurnEnded {
                    tail: Vec::new(),
                    notice: Some(format!("Could not start the turn ({code}).")),
                })?;
                return Ok(Phase::SignedIn);
            }
            Reply::ListChats => {
                statuses.try_send(Update::Chats(Err(anyhow!(
                    "Could not load recent chats ({code})"
                ))))?;
                return Ok(Phase::SignedIn);
            }
            Reply::ReadChat(id) => {
                statuses.try_send(Update::Conversation {
                    id: id.clone(),
                    result: Err(anyhow!("Could not open this chat ({code})")),
                })?;
                return Ok(Phase::SignedIn);
            }
        }
    }

    let result = message
        .get("result")
        .context("Codex response is missing a result")?;
    match reply {
        Reply::Initialize => {
            rpc.send(json!({"method": "initialized"})).await?;
            rpc.read_account(None).await
        }
        Reply::Account(notice) => {
            let account = result
                .get("account")
                .context("Missing Codex account status")?;
            if account.is_null() {
                statuses.try_send(Status::SignedOut(notice.clone()).into())?;
                Ok(Phase::SignedOut)
            } else {
                ensure!(
                    account["type"] == "chatgpt",
                    "Expected a ChatGPT account in the Promptato profile"
                );
                let email = account["email"]
                    .as_str()
                    .context("Missing ChatGPT account email")?;
                let plan = account["planType"]
                    .as_str()
                    .context("Missing ChatGPT plan")?;
                statuses.try_send(
                    Status::SignedIn {
                        email: email.into(),
                        plan: plan.into(),
                    }
                    .into(),
                )?;
                Ok(Phase::SignedIn)
            }
        }
        Reply::StartLogin => {
            ensure!(
                result["type"] == "chatgptDeviceCode"
                    && result["verificationUrl"] == VERIFICATION_URL,
                "Codex returned an unexpected device verification URL"
            );
            let login_id = result["loginId"]
                .as_str()
                .context("Missing Codex login ID")?;
            let code = result["userCode"]
                .as_str()
                .context("Missing Codex device code")?;
            statuses.try_send(Status::Verify { code: code.into() }.into())?;
            Ok(Phase::Verifying {
                login_id: login_id.into(),
                deadline: Instant::now() + LOGIN_TIMEOUT,
            })
        }
        Reply::CancelLogin => rpc.read_account(None).await,
        Reply::PrepareTurn(text) => {
            let thread = result["thread"]["id"]
                .as_str()
                .context("Codex did not return a thread ID")?
                .to_owned();
            statuses.try_send(Update::ThreadReady(thread.clone()))?;
            rpc.request(
                "turn/start",
                json!({
                    "threadId": thread, "input": [{"type": "text", "text": text}],
                }),
                Reply::StartTurn {
                    thread,
                    early: Vec::new(),
                },
            )
            .await
        }
        Reply::StartTurn { thread, early } => {
            let turn_id = result["turn"]["id"]
                .as_str()
                .context("Codex did not return a turn ID")?;
            let mut turn = Turn {
                thread: thread.clone(),
                id: turn_id.into(),
                frame: *id,
                pending: Vec::new(),
                item: None,
                interrupt: None,
                deadline: Instant::now() + TURN_TIMEOUT,
            };
            for notification in early {
                if turn.message(statuses, notification)? {
                    return Ok(Phase::SignedIn);
                }
            }
            Ok(Phase::Turning(turn))
        }

        Reply::ListChats => {
            statuses.try_send(Update::Chats(read_chat_list(result)))?;
            Ok(Phase::SignedIn)
        }
        Reply::ReadChat(id) => {
            statuses.try_send(Update::Conversation {
                id: id.clone(),
                result: read_conversation(result),
            })?;
            Ok(Phase::SignedIn)
        }
    }
}

fn read_chat_list(result: &Value) -> Result<Vec<ChatSummary>> {
    result["data"]
        .as_array()
        .context("Codex did not return recent chats")?
        .iter()
        .map(|thread| {
            let id = thread["id"].as_str().context("Missing Codex thread ID")?;
            let title = [&thread["name"], &thread["preview"]]
                .into_iter()
                .filter_map(Value::as_str)
                .find(|title| !title.trim().is_empty())
                .unwrap_or("Untitled chat");
            Ok(ChatSummary {
                id: id.into(),
                title: title.split_whitespace().collect::<Vec<_>>().join(" "),
            })
        })
        .collect()
}

fn read_conversation(result: &Value) -> Result<Vec<ChatMessage>> {
    let turns = result["thread"]["turns"]
        .as_array()
        .context("Codex did not return chat history")?;
    Ok(turns
        .iter()
        .filter_map(|turn| turn["items"].as_array())
        .flatten()
        .filter_map(|item| {
            let (from_user, text) = match item["type"].as_str()? {
                "userMessage" => (
                    true,
                    item["content"]
                        .as_array()?
                        .iter()
                        .filter(|part| part["type"] == "text")
                        .filter_map(|part| part["text"].as_str())
                        .collect::<Vec<_>>()
                        .join("\n"),
                ),
                "agentMessage" => (false, item["text"].as_str()?.into()),
                _ => return None,
            };
            (!text.trim().is_empty()).then_some(ChatMessage { from_user, text })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coalesces_deltas_and_carries_pending_changes_into_completion() {
        let (updates, events) = async_channel::unbounded();
        let mut turn = Turn {
            thread: "chat".into(),
            id: "turn".into(),
            frame: 42,
            pending: Vec::new(),
            item: None,
            interrupt: None,
            deadline: Instant::now() + TURN_TIMEOUT,
        };
        for delta in ["one", " two"] {
            assert!(!turn.message(&updates, &json!({
                "method": "item/agentMessage/delta",
                "params": {"threadId": "chat", "turnId": "turn", "itemId": "reply", "delta": delta}
            })).unwrap());
        }
        assert!(matches!(
            events.try_recv().unwrap(),
            Update::FrameNeeded(42)
        ));
        assert!(events.is_empty());
        turn.flush(&updates).unwrap();
        assert!(matches!(
            events.try_recv().unwrap(),
            Update::Stream(changes) if matches!(changes.as_slice(),
                [StreamChange::Append(text)] if text == "one two")
        ));
        turn.message(
            &updates,
            &json!({
                "method": "item/completed",
                "params": {"threadId": "chat", "turnId": "turn",
                    "item": {"id": "reply", "type": "agentMessage", "text": "one two"}}
            }),
        )
        .unwrap();
        assert!(matches!(
            events.try_recv().unwrap(),
            Update::FrameNeeded(42)
        ));
        assert!(
            turn.message(
                &updates,
                &json!({
                    "method": "turn/completed",
                    "params": {"threadId": "chat", "turn": {"id": "turn", "status": "completed"}}
                })
            )
            .unwrap()
        );
        assert!(matches!(
            events.try_recv().unwrap(),
            Update::TurnEnded { tail, notice: None } if matches!(tail.as_slice(),
                [StreamChange::Complete(Some(text))] if text == "one two")
        ));
        assert!(events.is_empty());
    }

    #[test]
    fn replies_to_server_request_while_login_is_pending() {
        future::block_on(async {
            let mut output = Vec::new();
            let mut rpc = Rpc::new(&mut output);
            let (statuses, updates) = async_channel::unbounded();
            let phase = rpc
                .request(
                    "account/login/start",
                    json!({"type": "chatgptDeviceCode"}),
                    Reply::StartLogin,
                )
                .await
                .unwrap();
            let phase = handle_message(
                &mut rpc,
                &statuses,
                phase,
                json!({"id": "server-1", "method": "item/tool/call", "params": {}}),
            )
            .await
            .unwrap();
            let phase = handle_message(
                &mut rpc,
                &statuses,
                phase,
                json!({"id": 1, "result": {
                    "type": "chatgptDeviceCode", "verificationUrl": VERIFICATION_URL,
                    "loginId": "login-1", "userCode": "TEST-CODE"
                }}),
            )
            .await
            .unwrap();
            assert!(
                matches!(updates.try_recv().unwrap(), Update::Account(Status::Verify { code }) if code == "TEST-CODE")
            );
            let phase = handle_message(
                &mut rpc,
                &statuses,
                phase,
                json!({"method": "account/login/completed", "params": {
                    "loginId": "login-1", "success": true
                }}),
            )
            .await
            .unwrap();
            let phase = handle_message(
                &mut rpc,
                &statuses,
                phase,
                json!({"id": 2, "result": {"account": {
                    "type": "chatgpt", "email": "example@example.com", "planType": "plus"
                }}}),
            )
            .await
            .unwrap();
            assert!(matches!(phase, Phase::SignedIn));
            assert!(
                matches!(updates.try_recv().unwrap(), Update::Account(Status::SignedIn { plan, .. }) if plan == "plus")
            );

            let messages: Vec<Value> = std::str::from_utf8(&output)
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            assert_eq!(messages.len(), 3);
            assert_eq!(messages[1]["id"], "server-1");
            assert_eq!(messages[1]["error"]["code"], -32601);
            assert_eq!(messages[2]["method"], "account/read");
        });
    }
}
