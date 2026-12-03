// promptato: max-lines=1852 -- the existing Codex request lifecycle and streaming state are kept together
pub mod activity;
pub mod connections;
mod models;
pub mod prediction;
pub use models::Model;

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use async_channel::{Receiver, Sender};
use async_io::Timer;
use async_process::Command;
use futures_lite::{AsyncBufReadExt, AsyncWriteExt, StreamExt, future, io::BufReader};
use serde_json::{Value, json};

use crate::review::{self, Approval};
use crate::{chat_provider::ChatProvider, chat_search};
use gpui_kit::component::diff::DiffFile;

const RPC_TIMEOUT: Duration = Duration::from_secs(30);
const LOGIN_TIMEOUT: Duration = Duration::from_mins(20);
pub const CODEX_PROVIDER: ChatProvider = ChatProvider { id: "codex", label: "Codex" };
pub const VERIFICATION_URL: &str = "https://auth.openai.com/codex/device";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Permissions {
    #[default]
    ReadOnly,
    ProjectWrites(PathBuf),
    FullAccess,
}

impl Permissions {
    fn turn_policy(&self) -> (&'static str, Value) {
        match self {
            Self::ReadOnly => ("never", json!({"type":"readOnly","networkAccess":false})),
            Self::ProjectWrites(root) => (
                "on-request",
                json!({
                    "type":"workspaceWrite", "writableRoots":[root],
                    "excludeSlashTmp":true, "excludeTmpdirEnvVar":true, "networkAccess":false,
                }),
            ),
            Self::FullAccess => ("never", json!({"type":"dangerFullAccess"})),
        }
    }

    fn write_root(&self) -> Option<&Path> {
        match self {
            Self::ProjectWrites(root) => Some(root),
            _ => None,
        }
    }
}

#[derive(Clone, Default)]
pub enum GoalEdit {
    #[default]
    Keep,
    Set(String),
}

pub struct Draft {
    pub text: String,
    pub attachments: Vec<PathBuf>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub goal: Option<String>,
    pub goal_edit: GoalEdit,
    pub project_id: Option<String>,
}

#[derive(Clone)]
struct PreparedPrompt {
    input: Vec<Value>,
    model: Option<String>,
    effort: Option<String>,
    goal_edit: GoalEdit,
    permissions: Permissions,
}

#[derive(Clone)]
pub struct Connector {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub install_url: Option<url::Url>,
    pub accessible: bool,
    pub enabled: bool,
}

#[derive(Clone)]
pub struct McpServer {
    pub name: String,
    pub auth: &'static str,
    pub tools: Vec<String>,
    pub tools_error: Option<String>,
}

use crate::codex_projects::{ChatScope, CodexProject};

pub enum Action {
    Search(chat_search::Request),
    Predict {
        source: prediction::Source,
        resume: bool,
    },
    SignIn,
    Cancel,
    ListChats(ChatScope),
    PrefetchProjectChats(Vec<ChatScope>),
    ListCodexProjects,
    ListModels,
    Connection(connections::Request),
    ListMcpServers,
    BrowserEnabled(bool),
    ReadGoal(String),
    ClearGoal(String),
    AddProject(PathBuf),
    RemoveProject(PathBuf),
    ReadChat(String),
    SendPrompt {
        thread: Option<String>,
        cwd: Option<PathBuf>,
        permissions: Permissions,
        draft: Draft,
    },
    StopTurn,
    Steer(String),
    DecideApproval {
        id: Value,
        accept: bool,
    },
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

#[derive(Clone)]
pub struct ChatSummary {
    pub provider: ChatProvider,
    updated_at: i64,
    pub id: String,
    pub title: String,
    pub cwd: Option<PathBuf>,
}

pub struct ChatMessage {
    pub activity: Option<activity::Activity>,
    pub item_id: Option<String>,
    pub from_user: bool,
    pub text: String,
}

#[derive(Default)]
pub struct ChatModel {
    pub model: Option<String>,
    pub effort: Option<String>,
}

pub struct Conversation {
    pub latest_completed_turn: Option<String>,
    pub model: ChatModel,
    pub messages: Vec<ChatMessage>,
    pub patches: Vec<DiffFile>,
}

pub enum StreamChange {
    Activity(activity::Change),
    Append(String),
    Complete(Option<String>),
}

pub enum Update {
    Search(chat_search::Response),
    Account(Status),
    BrowserEnabled(bool, Option<String>),
    Models(Result<Vec<Model>>),
    Connection(connections::Event),
    McpServers(Result<Vec<McpServer>>),
    Goal { thread: String, objective: Option<String> },
    TurnAccepted,
    GoalError { thread: String, message: String },
    Chats { scope: ChatScope, result: Result<Vec<ChatSummary>> },
    CodexProjects(Result<Vec<CodexProject>>),
    Projects(Result<Vec<PathBuf>>),
    ProjectAdded(Result<(Vec<PathBuf>, PathBuf)>),
    ProjectRemoved(Result<Vec<PathBuf>>),
    ThreadReady(String),
    FrameNeeded(u64),
    Stream(Vec<StreamChange>),
    TurnEnded { tail: Vec<StreamChange>, notice: Option<String> },
    StopFailed,
    PredictionCandidate(prediction::Source),
    Prediction { source: prediction::Source, text: String },
    Steered(Result<(), String>),
    Approvals(Vec<Approval>),
    Diff(Vec<DiffFile>),

    Conversation { id: String, result: Result<Conversation> },
}

impl From<Status> for Update {
    fn from(status: Status) -> Self {
        Self::Account(status)
    }
}

pub async fn run(
    selected_profile: crate::codex_profile::CodexProfile,
    actions: Receiver<Action>,
    shutdown: Receiver<()>,
    statuses: Sender<Update>,
) {
    if let Err(error) = connect(selected_profile, actions, shutdown, &statuses).await {
        let _ = statuses.try_send(Status::Disconnected(format!("{error:#}")).into());
    }
}

#[expect(
    clippy::option_if_let_else,
    reason = "Explicit branches keep the existing state and UI choices readable."
)]
#[expect(
    clippy::too_many_lines,
    reason = "Keep the existing control flow together while adopting the lint policy."
)]
#[expect(
    clippy::cognitive_complexity,
    reason = "Keep the existing state transitions together while adopting the lint policy."
)]
async fn connect(
    selected_profile: crate::codex_profile::CodexProfile,
    actions: Receiver<Action>,
    shutdown: Receiver<()>,
    statuses: &Sender<Update>,
) -> Result<()> {
    let profile = crate::codex_profile::app_data()?;
    let _lock = crate::codex_profile::lock(&profile)?;
    statuses.try_send(Update::Projects(crate::projects::load(&profile)))?;
    let executable = std::env::var_os("PROMPTATO_CODEX_BIN").unwrap_or_else(|| "codex".into());
    let mut command = Command::new(executable);
    command.args(["app-server", "-c", "features.goals=true"]);
    selected_profile.apply(&mut command, &profile);
    let mut child = command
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
    let (browser_tx, browser_rx) = async_channel::unbounded();
    let browser = crate::browser::Browser::new(profile.clone(), browser_tx);
    statuses.try_send(Update::BrowserEnabled(browser.enabled(), None))?;
    rpc.browser = Some(browser);
    let mut phase = rpc
        .request(
            "initialize",
            json!({
                "clientInfo": {
                    "name": "promptato", "title": "Promptato", "version": env!("CARGO_PKG_VERSION")
                },
                "capabilities": {"experimentalApi": true},
            }),
            Reply::Initialize,
        )
        .await?;

    let mut deferred = VecDeque::new();
    let mut project_prefetch = VecDeque::new();
    loop {
        let messages = future::race(
            async {
                if !matches!(phase, Phase::Waiting { .. }) && !deferred.is_empty() {
                    Incoming::Deferred
                } else if let Ok(action) = actions.try_recv() {
                    Incoming::Action(Some(action))
                } else if matches!(phase, Phase::SignedIn) && !project_prefetch.is_empty() {
                    Incoming::ProjectPrefetch
                } else {
                    Incoming::Action(actions.recv().await.ok())
                }
            },
            async { Incoming::Message(output.next().await) },
        );
        let incoming = future::race(messages, async {
            let _ = shutdown.recv().await;
            Incoming::Shutdown
        });
        let incoming = future::race(incoming, async {
            match browser_rx.recv().await {
                Ok((id, result)) => Incoming::BrowserResult(id, result),
                Err(_) => std::future::pending().await,
            }
        });
        let deadline = phase
            .deadline()
            .into_iter()
            .chain(rpc.search_deadline())
            .chain(rpc.steer_deadline())
            .chain(rpc.connection_deadline())
            .chain(rpc.prediction_deadline())
            .min();
        let event = match deadline {
            Some(deadline) => {
                future::race(incoming, async {
                    Timer::at(deadline).await;
                    Incoming::Timeout
                })
                .await
            }
            None => incoming.await,
        };
        let event = match event {
            Incoming::Deferred => Incoming::Action(deferred.pop_front()),
            Incoming::ProjectPrefetch => {
                Incoming::Action(project_prefetch.pop_front().map(Action::ListChats))
            }
            event => event,
        };
        match event {
            Incoming::Deferred | Incoming::ProjectPrefetch => unreachable!(),
            Incoming::Shutdown | Incoming::Action(None) => {
                future::race(rpc.cancel_pending(statuses), async {
                    Timer::after(Duration::from_secs(2)).await;
                    Ok(())
                })
                .await?;
                // Give Codex time to consume the decisions and close its stdio transport.
                drop(rpc);
                drop(input);
                return future::race(
                    async { child.status().await.map(|_| ()).context("Could not stop Codex") },
                    async {
                        Timer::after(Duration::from_secs(2)).await;
                        Ok(())
                    },
                )
                .await;
            }
            Incoming::Message(None) => bail!("Codex app-server disconnected"),
            Incoming::Timeout
                if phase.deadline().is_none_or(|deadline| deadline > Instant::now()) =>
            {
                rpc.expire_search(statuses).await?;
                rpc.expire_steer(statuses)?;
                rpc.expire_connections(statuses).await?;
                rpc.expire_prediction().await?;
            }
            Incoming::Timeout
                if matches!(phase, Phase::Waiting { reply: Reply::ListMcpServers { .. }, .. }) =>
            {
                statuses.try_send(Update::McpServers(Err(anyhow!(
                    "MCP server discovery timed out."
                ))))?;
                phase = Phase::SignedIn;
            }
            Incoming::Timeout
                if let Phase::Waiting { reply: Reply::ProjectHistory(history), .. } = &phase =>
            {
                history.publish(statuses, Err(anyhow!("Project chat history timed out.")))?;
                phase = Phase::SignedIn;
            }
            Incoming::Timeout => {
                rpc.cancel_pending(statuses).await?;
                bail!("Codex app-server timed out");
            }
            Incoming::BrowserResult(id, result) => {
                if rpc.browser.as_mut().is_some_and(|browser| browser.complete(&id)) {
                    rpc.send(json!({"id":id,"result":result})).await?;
                }
            }
            Incoming::Action(Some(Action::BrowserEnabled(enabled))) => {
                if let Some(browser) = &mut rpc.browser {
                    let error = browser.set_enabled(enabled).err().map(|error| error.to_string());
                    statuses.try_send(Update::BrowserEnabled(browser.enabled(), error))?;
                    if !browser.enabled() {
                        rpc.cancel_browser().await?;
                    }
                }
            }
            Incoming::Action(Some(Action::Steer(text))) => {
                if let Phase::Turning(turn) = &phase
                    && turn.interrupt.is_none()
                    && rpc.steer.is_none()
                {
                    rpc.steer_turn(turn, &text).await?;
                } else {
                    statuses.try_send(Update::Steered(Err(
                        "There is no active turn ready to accept this follow-up.".into(),
                    )))?;
                }
            }
            Incoming::Action(Some(Action::Connection(request))) => {
                rpc.connection_action(request).await?;
            }
            Incoming::Action(Some(Action::Predict { source, resume })) => {
                rpc.predict(source, resume).await?;
            }
            Incoming::Action(Some(Action::Search(request))) => {
                rpc.search(request).await?;
            }
            Incoming::Action(Some(action))
                if matches!(phase, Phase::Waiting { .. })
                    && !matches!(action, Action::DecideApproval { .. }) =>
            {
                if matches!(action, Action::StopTurn) {
                    rpc.cancel_pending(statuses).await?;
                    rpc.review.root = None;
                    if let Phase::Waiting {
                        reply:
                            Reply::PrepareTurn { cancelled, .. } | Reply::SaveGoal { cancelled, .. },
                        ..
                    } = &mut phase
                    {
                        *cancelled = true;
                        continue;
                    }
                }
                deferred.push_back(action);
            }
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
            Incoming::Action(Some(Action::PrefetchProjectChats(scopes))) => {
                project_prefetch.extend(scopes);
            }
            Incoming::Action(Some(Action::ListChats(scope)))
                if matches!(phase, Phase::SignedIn) =>
            {
                phase = if scope == ChatScope::All {
                    rpc.request("thread/list", scope.list_params(), Reply::ListChats(scope)).await?
                } else {
                    rpc.project_history(ProjectHistory::new(scope)).await?
                };
            }
            Incoming::Action(Some(Action::ListCodexProjects))
                if matches!(phase, Phase::SignedIn) =>
            {
                phase = rpc.list_projects(Vec::new(), Vec::new()).await?;
            }
            Incoming::Action(Some(Action::AddProject(path)))
                if matches!(phase, Phase::SignedIn) =>
            {
                statuses.try_send(Update::ProjectAdded(crate::projects::add(&profile, &path)))?;
            }
            Incoming::Action(Some(Action::RemoveProject(path)))
                if matches!(phase, Phase::SignedIn) =>
            {
                statuses
                    .try_send(Update::ProjectRemoved(crate::projects::remove(&profile, &path)))?;
            }
            Incoming::Action(Some(Action::ListMcpServers)) if matches!(phase, Phase::SignedIn) => {
                phase = rpc.list_mcp_servers(Vec::new(), Vec::new()).await?;
            }
            Incoming::Action(Some(Action::ListModels)) if matches!(phase, Phase::SignedIn) => {
                phase = rpc
                    .request("model/list", json!({"limit": 100}), Reply::ListModels(Vec::new()))
                    .await?;
            }
            Incoming::Action(Some(Action::ReadGoal(thread)))
                if matches!(phase, Phase::SignedIn) =>
            {
                phase = rpc
                    .request(
                        "thread/goal/get",
                        json!({"threadId": thread}),
                        Reply::ReadGoal(thread),
                    )
                    .await?;
            }
            Incoming::Action(Some(Action::ClearGoal(thread)))
                if matches!(phase, Phase::SignedIn) =>
            {
                phase = rpc
                    .request(
                        "thread/goal/clear",
                        json!({"threadId": thread}),
                        Reply::ClearGoal(thread),
                    )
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
            Incoming::Action(Some(Action::SendPrompt { thread, cwd, permissions, draft }))
                if matches!(phase, Phase::SignedIn) =>
            {
                let input = match crate::attachments::inputs(
                    &draft.text,
                    draft.goal.as_deref(),
                    &draft.attachments,
                ) {
                    Ok(input) => input,
                    Err(error) => {
                        statuses.try_send(Update::TurnEnded {
                            tail: Vec::new(),
                            notice: Some(format!("{error:#}")),
                        })?;
                        continue;
                    }
                };
                let cwd = match cwd {
                    Some(path) => match crate::projects::folder(&path) {
                        Ok(folder) => Some(folder),
                        Err(error) => {
                            statuses.try_send(Update::TurnEnded {
                                tail: Vec::new(),
                                notice: Some(format!("{error:#}")),
                            })?;
                            continue;
                        }
                    },
                    None if thread.is_none() => Some(
                        std::env::current_dir()
                            .context("Could not resolve the working directory")?,
                    ),
                    None => None,
                };
                if let Some(project) = permissions.write_root()
                    && (cwd.as_deref() != Some(project)
                        || !crate::projects::load(&profile)
                            .is_ok_and(|folders| folders.iter().any(|folder| folder == project)))
                {
                    statuses.try_send(Update::TurnEnded {
                        tail: Vec::new(),
                        notice: Some("Writes require the selected saved project folder.".into()),
                    })?;
                    continue;
                }
                let (method, mut params) = match thread {
                    Some(id) => ("thread/resume", json!({"threadId": id, "excludeTurns": true})),
                    None => ("thread/start", json!({})),
                };
                if method == "thread/start"
                    && let Some(id) = draft.project_id
                {
                    params["projectId"] = json!(id);
                }
                if method == "thread/start"
                    && rpc.browser.as_ref().is_some_and(crate::browser::Browser::enabled)
                {
                    params["dynamicTools"] = crate::browser::spec();
                }
                if let Some(cwd) = cwd {
                    params["cwd"] = json!(cwd);
                }
                params["approvalPolicy"] = json!("never");
                params["sandbox"] = json!("read-only");
                phase = rpc
                    .request(
                        method,
                        params,
                        Reply::PrepareTurn {
                            prompt: PreparedPrompt {
                                input,
                                model: draft.model,
                                effort: draft.effort,
                                goal_edit: draft.goal_edit,
                                permissions,
                            },
                            cancelled: false,
                        },
                    )
                    .await?;
            }
            Incoming::Action(Some(Action::Frame(frame))) => {
                if let Phase::Turning(turn) = &mut phase
                    && turn.frame == frame
                {
                    turn.flush(statuses)?;
                }
            }
            Incoming::Action(Some(Action::DecideApproval { id, accept })) => {
                if let Some(approval) =
                    rpc.review.approvals.iter().find(|approval| approval.id == id)
                {
                    let accept =
                        accept
                            && rpc.review.root.as_ref().is_some_and(|root| {
                                review::contains_changes(root, &approval.proposal)
                            });
                    rpc.decide(statuses, id, if accept { "accept" } else { "decline" }).await?;
                }
            }
            Incoming::Action(Some(Action::StopTurn)) => {
                if let Phase::Turning(turn) = &mut phase
                    && turn.interrupt.is_none()
                {
                    rpc.cancel_pending(statuses).await?;
                    rpc.review.root = None;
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
                let message = match serde_json::from_str::<Value>(&line?) {
                    Ok(message) => message,
                    Err(error) => {
                        rpc.cancel_pending(statuses).await?;
                        return Err(error).context("Codex sent an invalid JSON-RPC message");
                    }
                };
                if rpc.handle_steer(statuses, &message)?
                    || rpc.handle_search(statuses, &message)?
                    || rpc.handle_connection(statuses, &message).await?
                    || rpc.handle_prediction(statuses, &message).await?
                {
                    continue;
                }
                rpc.observe_review(statuses, &message)?;
                if matches!(
                    message["method"].as_str(),
                    Some("thread/goal/updated" | "thread/goal/cleared")
                ) && let Some(thread) = message["params"]["threadId"].as_str()
                {
                    statuses.try_send(Update::Goal {
                        thread: thread.into(),
                        objective: goal_objective(&message["params"]),
                    })?;
                }
                if let Phase::Turning(turn) = &mut phase
                    && (message.get("id").is_none() || message.get("method").is_none())
                {
                    if turn.message(statuses, &message)? {
                        rpc.cancel_pending(statuses).await?;
                        rpc.review = Review::default();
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
    Shutdown,
    Deferred,
    ProjectPrefetch,
    Action(Option<Action>),
    Message(Option<std::io::Result<String>>),
    BrowserResult(Value, Value),
    Timeout,
}

enum Phase {
    Waiting { id: u64, reply: Reply, deadline: Instant },
    SignedOut,
    Verifying { login_id: String, deadline: Instant },
    SignedIn,
    Turning(Turn),
}

impl Phase {
    const fn deadline(&self) -> Option<Instant> {
        match self {
            Self::Waiting { deadline, .. } | Self::Verifying { deadline, .. } => Some(*deadline),
            Self::Turning(turn) => Some(turn.deadline),
            Self::SignedOut | Self::SignedIn => None,
        }
    }
}

const TURN_TIMEOUT: Duration = Duration::from_mins(5);

struct Turn {
    thread: String,
    id: String,
    frame: u64,
    pending: Vec<StreamChange>,
    patches: Vec<DiffFile>,
    write_root: Option<PathBuf>,
    has_unified_diff: bool,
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
        if params["turnId"] == self.id
            && let Some(change) = message["method"]
                .as_str()
                .and_then(|method| activity::Change::from_event(method, params))
        {
            self.push_activity(updates, change)?;
        }
        match message["method"].as_str() {
            Some("turn/diff/updated") if params["turnId"] == self.id => {
                if let Some(diff) = params["diff"].as_str()
                    && let Ok(files) = DiffFile::parse(diff)
                {
                    self.has_unified_diff = !files.is_empty();
                    updates.try_send(Update::Diff(files))?;
                }
            }
            Some("item/completed")
                if params["turnId"] == self.id
                    && params["item"]["type"] == "fileChange"
                    && params["item"]["status"] == "completed" =>
            {
                self.patches
                    .extend(review::file_patches(&params["item"], self.write_root.as_deref()));
                if !self.has_unified_diff {
                    updates.try_send(Update::Diff(self.patches.clone()))?;
                }
            }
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
                self.complete(updates, &params["turn"])?;
                return Ok(true);
            }
            _ => {}
        }
        Ok(false)
    }

    fn complete(&mut self, updates: &Sender<Update>, turn: &Value) -> Result<()> {
        let notice = match turn["status"].as_str() {
            Some("completed") => None,
            Some("interrupted") => Some("Turn stopped.".into()),
            _ => Some(
                turn["error"]["message"]
                    .as_str()
                    .unwrap_or("Codex could not complete this turn.")
                    .into(),
            ),
        };
        let predict = notice.is_none() && self.interrupt.is_none();
        updates.try_send(Update::TurnEnded { tail: std::mem::take(&mut self.pending), notice })?;
        if predict {
            updates.try_send(Update::PredictionCandidate(prediction::Source {
                thread: self.thread.clone(),
                turn: self.id.clone(),
            }))?;
        }
        Ok(())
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

    fn push_activity(&mut self, updates: &Sender<Update>, change: activity::Change) -> Result<()> {
        if let (
            Some(StreamChange::Activity(activity::Change::Summary { id, index, text })),
            activity::Change::Summary { id: next_id, index: next_index, text: delta },
        ) = (self.pending.last_mut(), &change)
            && id == next_id
            && index == next_index
        {
            text.push_str(delta);
            return Ok(());
        }
        self.push(updates, StreamChange::Activity(change))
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
    ListChats(ChatScope),
    ProjectHistory(ProjectHistory),
    ListCodexProjects { entries: Vec<CodexProject>, cursors: Vec<String> },
    ReadChat(String),
    ListModels(Vec<Model>),
    ListMcpServers { entries: Vec<McpServer>, cursors: Vec<String> },
    ReadGoal(String),
    ClearGoal(String),
    PrepareTurn { prompt: PreparedPrompt, cancelled: bool },
    SaveGoal { thread: String, prompt: PreparedPrompt, cancelled: bool },
    StartTurn { thread: String, early: Vec<Value> },
}

#[derive(Default)]
struct Review {
    thread: Option<String>,
    turn: Option<String>,
    root: Option<PathBuf>,
    proposed: HashMap<String, Value>,
    approvals: Vec<Approval>,
}

enum SearchJob {
    Content { token: u64, append: bool },
    Titles { token: u64 },
    Occurrence { token: u64 },
}

struct Rpc<W> {
    input: W,
    next_id: u64,
    review: Review,
    searches: HashMap<u64, (SearchJob, Instant)>,
    browser: Option<crate::browser::Browser>,
    steer: Option<(u64, Instant)>,
    connections: HashMap<u64, (connections::Job, Instant)>,
    linear_login: connections::LinearLogin,
    prediction: Option<prediction::Job>,
    next_prediction: Option<(prediction::Source, bool)>,
}

impl<W: futures_lite::AsyncWrite + Unpin> Rpc<W> {
    fn new(input: W) -> Self {
        Self {
            input,
            next_id: 0,
            review: Review::default(),
            searches: HashMap::new(),
            browser: None,
            steer: None,
            connections: HashMap::new(),
            linear_login: connections::LinearLogin::default(),
            prediction: None,
            next_prediction: None,
        }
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
        self.send(json!({"id": id, "method": method, "params": params})).await?;
        Ok(Phase::Waiting { id, reply, deadline: Instant::now() + RPC_TIMEOUT })
    }

    async fn project_history(&mut self, history: ProjectHistory) -> Result<Phase> {
        let mut params = history.params.clone();
        params["cursor"] = json!(history.cursors.last());
        self.request("thread/list", params, Reply::ProjectHistory(history)).await
    }

    async fn list_projects(
        &mut self,
        entries: Vec<CodexProject>,
        cursors: Vec<String>,
    ) -> Result<Phase> {
        self.request(
            "project/list",
            json!({"limit": 100, "cursor": cursors.last()}),
            Reply::ListCodexProjects { entries, cursors },
        )
        .await
    }

    async fn list_mcp_servers(
        &mut self,
        entries: Vec<McpServer>,
        cursors: Vec<String>,
    ) -> Result<Phase> {
        self.request(
            "mcpServerStatus/list",
            json!({"limit": 30, "detail": "toolsAndAuthOnly", "cursor": cursors.last()}),
            Reply::ListMcpServers { entries, cursors },
        )
        .await
    }

    const fn next_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    async fn search(&mut self, request: chat_search::Request) -> Result<()> {
        let previous = std::mem::take(&mut self.searches);
        for (id, (job, _)) in previous {
            if matches!(job, SearchJob::Content { .. }) {
                self.cancel_search(id).await?;
            }
        }
        match request {
            chat_search::Request::Cancel => Ok(()),
            chat_search::Request::Results { token, query, cursor, archived } => {
                let append = cursor.is_some();
                self.search_request(
                    "thread/search",
                    json!({
                        "searchTerm": query, "cursor": cursor, "limit": 25, "archived": archived,
                        "currentAccountOnly": true,
                    }),
                    SearchJob::Content { token, append },
                )
                .await?;
                if !append {
                    self.search_request("thread/list", json!({
                        "searchTerm": query, "limit": 20, "archived": archived, "currentAccountOnly": true,
                    }), SearchJob::Titles { token }).await?;
                }
                Ok(())
            }
            chat_search::Request::Occurrence { token, thread, query } => {
                self.search_request(
                    "thread/searchOccurrences",
                    json!({
                        "threadId": thread, "searchTerm": query, "limit": 1,
                    }),
                    SearchJob::Occurrence { token },
                )
                .await
            }
        }
    }

    async fn steer_turn(&mut self, turn: &Turn, text: &str) -> Result<()> {
        let id = self.next_id();
        self.send(json!({"id": id, "method": "turn/steer", "params": {
            "threadId": turn.thread, "expectedTurnId": turn.id,
            "input": [{"type": "text", "text": text}],
        }}))
        .await?;
        self.steer = Some((id, Instant::now() + RPC_TIMEOUT));
        Ok(())
    }

    fn handle_steer(&mut self, statuses: &Sender<Update>, message: &Value) -> Result<bool> {
        if message.get("method").is_some()
            || self.steer.is_none_or(|(id, _)| message["id"].as_u64() != Some(id))
        {
            return Ok(false);
        }
        self.steer = None;
        let result = if message.get("result").is_some() {
            Ok(())
        } else {
            Err(message["error"]["message"]
                .as_str()
                .unwrap_or("Codex rejected the follow-up.")
                .into())
        };
        statuses.try_send(Update::Steered(result))?;
        Ok(true)
    }

    fn steer_deadline(&self) -> Option<Instant> {
        self.steer.map(|(_, deadline)| deadline)
    }

    fn expire_steer(&mut self, statuses: &Sender<Update>) -> Result<()> {
        if self.steer_deadline().is_some_and(|deadline| deadline <= Instant::now()) {
            self.steer = None;
            statuses.try_send(Update::Steered(Err(
                "Codex did not confirm the follow-up. Check the chat before retrying.".into(),
            )))?;
        }
        Ok(())
    }

    async fn search_request(&mut self, method: &str, params: Value, job: SearchJob) -> Result<()> {
        let id = self.next_id();
        self.send(json!({"id": id, "method": method, "params": params})).await?;
        self.searches.insert(id, (job, Instant::now() + RPC_TIMEOUT));
        Ok(())
    }

    async fn cancel_search(&mut self, request_id: u64) -> Result<()> {
        let id = self.next_id();
        self.send(
            json!({"id": id, "method":"thread/search/cancel", "params":{"requestId":request_id}}),
        )
        .await
    }

    fn search_deadline(&self) -> Option<Instant> {
        self.searches.values().map(|(_, deadline)| *deadline).min()
    }

    async fn expire_search(&mut self, statuses: &Sender<Update>) -> Result<()> {
        let now = Instant::now();
        let expired: Vec<_> = self
            .searches
            .iter()
            .filter_map(|(id, (_, deadline))| (*deadline <= now).then_some(*id))
            .collect();
        for id in expired {
            if let Some((job, _)) = self.searches.remove(&id) {
                if matches!(job, SearchJob::Content { .. }) {
                    self.cancel_search(id).await?;
                }
                Self::publish_search(
                    statuses,
                    job,
                    &Value::Null,
                    Some("Search timed out.".into()),
                )?;
            }
        }
        Ok(())
    }

    fn handle_search(&mut self, statuses: &Sender<Update>, message: &Value) -> Result<bool> {
        if message.get("method").is_some() {
            return Ok(false);
        }
        let Some(id) = message["id"].as_u64() else {
            return Ok(false);
        };
        let Some((job, _)) = self.searches.remove(&id) else {
            return Ok(false);
        };
        let error = message["error"]["message"].as_str().map(str::to_owned);
        Self::publish_search(statuses, job, &message["result"], error)?;
        Ok(true)
    }

    #[expect(
        clippy::needless_pass_by_value,
        reason = "Keep the existing ownership signature during lint adoption."
    )]
    fn publish_search(
        statuses: &Sender<Update>,
        job: SearchJob,
        result: &Value,
        error: Option<String>,
    ) -> Result<()> {
        let response = match job {
            SearchJob::Content { token, append } => chat_search::Response::Content {
                token,
                append,
                error,
                hits: chat_search::hits(result, true, CODEX_PROVIDER),
                next_cursor: result["nextCursor"].as_str().map(str::to_owned),
            },
            SearchJob::Titles { token } => chat_search::Response::Titles {
                token,
                hits: chat_search::hits(result, false, CODEX_PROVIDER),
            },
            SearchJob::Occurrence { token } => chat_search::Response::Occurrence {
                token,
                item_id: result["data"][0]["itemId"].as_str().map(str::to_owned),
            },
        };
        statuses.try_send(Update::Search(response))?;
        Ok(())
    }

    fn observe_review(&mut self, updates: &Sender<Update>, message: &Value) -> Result<()> {
        let params = &message["params"];
        match message["method"].as_str() {
            Some("item/started")
                if self.review.root.is_some()
                    && params["threadId"].as_str() == self.review.thread.as_deref()
                    && params["item"]["type"] == "fileChange" =>
            {
                if let Some(id) = params["item"]["id"].as_str() {
                    self.review.proposed.insert(id.into(), params["item"].clone());
                }
            }
            Some("serverRequest/resolved")
                if params["threadId"].as_str() == self.review.thread.as_deref() =>
            {
                let count = self.review.approvals.len();
                self.review.approvals.retain(|approval| approval.id != params["requestId"]);
                if self.review.approvals.len() != count {
                    updates.try_send(Update::Approvals(self.review.approvals.clone()))?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    async fn answer_request(
        &mut self,
        updates: &Sender<Update>,
        id: Value,
        method: &str,
        params: &Value,
    ) -> Result<()> {
        let result = match method {
            "item/fileChange/requestApproval" => {
                if let Some(root) = &self.review.root
                    && params["threadId"].as_str() == self.review.thread.as_deref()
                    && self.review.turn.as_deref().is_none_or(|turn| params["turnId"] == turn)
                    && params["grantRoot"].is_null()
                    && let Some(item_id) = params["itemId"].as_str()
                    && let Some(item) = self.review.proposed.remove(item_id)
                    && review::contains_changes(root, &item)
                {
                    self.review.approvals.push(Approval {
                        id,
                        reason: params["reason"].as_str().map(str::to_owned),
                        paths: item["changes"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|change| change["path"].as_str().map(str::to_owned))
                            .collect(),
                        files: review::file_patches(&item, Some(root)),
                        proposal: item,
                    });
                    updates.try_send(Update::Approvals(self.review.approvals.clone()))?;
                    return Ok(());
                }
                json!({"decision":"decline"})
            }
            "item/commandExecution/requestApproval" => json!({"decision":"decline"}),
            "item/permissions/requestApproval" => json!({"permissions":{},"scope":"turn"}),
            "item/tool/requestUserInput" => json!({"answers":{}}),
            "mcpServer/elicitation/request" => json!({"action":"decline","content":null}),
            "item/tool/call" => {
                if params["tool"] != crate::browser::TOOL || !params["namespace"].is_null() {
                    crate::browser::error("This tool is unavailable in Promptato.")
                } else if let Some(browser) =
                    self.browser.as_mut().filter(|browser| browser.enabled())
                {
                    match browser.submit(id.clone(), params["arguments"].clone()) {
                        Ok(()) => return Ok(()),
                        Err(error) => crate::browser::error(error),
                    }
                } else {
                    crate::browser::error("Browser control is turned off in Promptato Settings.")
                }
            }
            _ => {
                return self
                    .send(json!({"id":id,
                        "error":{"code":-32601,"message":"Promptato does not support this request"}
                    }))
                    .await;
            }
        };
        self.send(json!({"id":id,"result":result})).await
    }

    async fn cancel_pending(&mut self, statuses: &Sender<Update>) -> Result<()> {
        self.cancel_browser().await?;
        self.cancel_approvals(statuses).await
    }

    async fn cancel_browser(&mut self) -> Result<()> {
        if let Some(browser) = &mut self.browser {
            for id in browser.cancel() {
                let result = crate::browser::error("Browser action cancelled.");
                self.send(json!({"id":id,"result":result})).await?;
            }
        }
        Ok(())
    }

    async fn decide(&mut self, updates: &Sender<Update>, id: Value, decision: &str) -> Result<()> {
        self.send(json!({"id":id,"result":{"decision":decision}})).await?;
        self.review.approvals.retain(|approval| approval.id != id);
        updates.try_send(Update::Approvals(self.review.approvals.clone()))?;
        Ok(())
    }

    async fn cancel_approvals(&mut self, updates: &Sender<Update>) -> Result<()> {
        if self.review.approvals.is_empty() {
            return Ok(());
        }
        for approval in std::mem::take(&mut self.review.approvals) {
            self.send(json!({"id":approval.id,"result":{"decision":"cancel"}})).await?;
        }
        updates.try_send(Update::Approvals(Vec::new()))?;
        Ok(())
    }

    async fn begin_turn(&mut self, thread: String, prompt: &PreparedPrompt) -> Result<Phase> {
        self.review = Review {
            thread: Some(thread.clone()),
            root: prompt.permissions.write_root().map(Path::to_owned),
            ..Review::default()
        };
        let (approval, sandbox) = prompt.permissions.turn_policy();
        let mut params = json!({
            "threadId": thread, "input": prompt.input,
            "approvalPolicy": approval, "sandboxPolicy": sandbox,
        });
        if let Some(model) = &prompt.model {
            params["model"] = json!(model);
        }
        if let Some(effort) = &prompt.effort {
            params["effort"] = json!(effort);
        }
        self.request("turn/start", params, Reply::StartTurn { thread, early: Vec::new() }).await
    }

    async fn read_account(&mut self, notice: Option<String>) -> Result<Phase> {
        self.request("account/read", json!({"refreshToken": false}), Reply::Account(notice)).await
    }
}

fn turn_start_error(error: &Value, code: i64) -> String {
    let message = error["message"].as_str().filter(|message| !message.is_empty());
    if message.is_some_and(|message| message.contains("already has an active writer")) {
        return "This chat is in use by another Codex session. Close the other Codex session or start a new chat. Your draft is still here.".into();
    }
    message.map_or_else(
        || format!("Could not start the turn (Codex error {code})."),
        |message| format!("Could not start the turn: {message}"),
    )
}

#[expect(
    clippy::too_many_lines,
    reason = "Keep the existing control flow together while adopting the lint policy."
)]
async fn handle_message(
    rpc: &mut Rpc<impl futures_lite::AsyncWrite + Unpin>,
    statuses: &Sender<Update>,
    mut phase: Phase,
    message: Value,
) -> Result<Phase> {
    if let Some(method) = message["method"].as_str() {
        if let Some(id) = message.get("id") {
            let params = &message["params"];
            if method == "item/tool/call"
                && params["tool"] == crate::browser::TOOL
                && let Phase::Turning(turn) = &mut phase
                && params["turnId"] == turn.id
                && params["threadId"] == turn.thread
            {
                turn.deadline = Instant::now() + RPC_TIMEOUT;
            }
            rpc.answer_request(statuses, id.clone(), method, params).await?;
        } else if let Phase::Waiting { reply: Reply::StartTurn { thread, early }, .. } = &mut phase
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
            Reply::PrepareTurn { .. } | Reply::SaveGoal { .. } | Reply::StartTurn { .. } => {
                rpc.cancel_pending(statuses).await?;
                rpc.review = Review::default();
                statuses.try_send(Update::TurnEnded {
                    tail: Vec::new(),
                    notice: Some(turn_start_error(error, code)),
                })?;
                return Ok(Phase::SignedIn);
            }
            Reply::ListChats(scope) => {
                statuses.try_send(Update::Chats {
                    scope: scope.clone(),
                    result: Err(anyhow!("Could not load recent chats ({code})")),
                })?;
                return Ok(Phase::SignedIn);
            }
            Reply::ProjectHistory(history) => {
                history
                    .publish(statuses, Err(anyhow!("Could not load project chats ({code}).")))?;
                return Ok(Phase::SignedIn);
            }
            Reply::ListCodexProjects { .. } => {
                statuses.try_send(Update::CodexProjects(Err(anyhow!(
                    "Could not load Codex projects ({code})."
                ))))?;
                return Ok(Phase::SignedIn);
            }
            Reply::ListMcpServers { .. } => {
                statuses.try_send(Update::McpServers(Err(anyhow!(
                    "Could not load MCP servers ({code})."
                ))))?;
                return Ok(Phase::SignedIn);
            }
            Reply::ListModels(_) => {
                statuses.try_send(Update::Models(Err(anyhow!(
                    "Could not load the Codex model list ({code})."
                ))))?;
                return Ok(Phase::SignedIn);
            }
            Reply::ReadGoal(thread) => {
                statuses.try_send(Update::Goal { thread: thread.clone(), objective: None })?;
                return Ok(Phase::SignedIn);
            }
            Reply::ClearGoal(thread) => {
                statuses.try_send(Update::GoalError {
                    thread: thread.clone(),
                    message: format!("Could not remove the goal ({code})."),
                })?;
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

    let result = message.get("result").context("Codex response is missing a result")?;
    match reply {
        Reply::Initialize => {
            rpc.send(json!({"method": "initialized"})).await?;
            rpc.read_account(None).await
        }
        Reply::Account(notice) => {
            let account = result.get("account").context("Missing Codex account status")?;
            if account.is_null() {
                statuses.try_send(Status::SignedOut(notice.clone()).into())?;
                Ok(Phase::SignedOut)
            } else {
                ensure!(
                    account["type"] == "chatgpt",
                    "Expected a ChatGPT account in the Promptato profile"
                );
                let email = account["email"].as_str().context("Missing ChatGPT account email")?;
                let plan = account["planType"].as_str().context("Missing ChatGPT plan")?;
                statuses
                    .try_send(Status::SignedIn { email: email.into(), plan: plan.into() }.into())?;
                Ok(Phase::SignedIn)
            }
        }
        Reply::StartLogin => {
            ensure!(
                result["type"] == "chatgptDeviceCode"
                    && result["verificationUrl"] == VERIFICATION_URL,
                "Codex returned an unexpected device verification URL"
            );
            let login_id = result["loginId"].as_str().context("Missing Codex login ID")?;
            let code = result["userCode"].as_str().context("Missing Codex device code")?;
            statuses.try_send(Status::Verify { code: code.into() }.into())?;
            Ok(Phase::Verifying {
                login_id: login_id.into(),
                deadline: Instant::now() + LOGIN_TIMEOUT,
            })
        }
        Reply::CancelLogin => rpc.read_account(None).await,
        Reply::PrepareTurn { prompt, cancelled } => {
            let thread = result["thread"]["id"]
                .as_str()
                .context("Codex did not return a thread ID")?
                .to_owned();
            statuses.try_send(Update::ThreadReady(thread.clone()))?;
            if *cancelled {
                statuses.try_send(Update::TurnEnded {
                    tail: Vec::new(),
                    notice: Some("Turn stopped.".into()),
                })?;
                return Ok(Phase::SignedIn);
            }
            let (method, params) = match &prompt.goal_edit {
                GoalEdit::Keep => return rpc.begin_turn(thread, prompt).await,
                GoalEdit::Set(objective) => (
                    "thread/goal/set",
                    json!({"threadId": thread, "objective": objective, "status": "paused", "origin": "user"}),
                ),
            };
            rpc.request(
                method,
                params,
                Reply::SaveGoal { thread, prompt: prompt.clone(), cancelled: false },
            )
            .await
        }
        Reply::SaveGoal { thread, prompt, cancelled } => {
            statuses.try_send(Update::Goal {
                thread: thread.clone(),
                objective: goal_objective(result),
            })?;
            if *cancelled {
                statuses.try_send(Update::TurnEnded {
                    tail: Vec::new(),
                    notice: Some("Turn stopped.".into()),
                })?;
                return Ok(Phase::SignedIn);
            }
            rpc.begin_turn(thread.clone(), prompt).await
        }
        Reply::ReadGoal(thread) | Reply::ClearGoal(thread) => {
            statuses.try_send(Update::Goal {
                thread: thread.clone(),
                objective: goal_objective(result),
            })?;
            Ok(Phase::SignedIn)
        }
        Reply::ListCodexProjects { entries, cursors } => {
            let Some(data) = result["data"].as_array() else {
                statuses.try_send(Update::CodexProjects(Err(anyhow!(
                    "Codex did not return a project list."
                ))))?;
                return Ok(Phase::SignedIn);
            };
            let mut entries = entries.clone();
            entries.extend(data.iter().filter_map(CodexProject::from_rpc));
            if let Some(next) = result["nextCursor"].as_str().filter(|value| !value.is_empty()) {
                if cursors.iter().any(|cursor| cursor == next) {
                    statuses.try_send(Update::CodexProjects(Err(anyhow!(
                        "Codex returned a repeated project cursor."
                    ))))?;
                    return Ok(Phase::SignedIn);
                }
                let mut cursors = cursors.clone();
                cursors.push(next.into());
                return rpc.list_projects(entries, cursors).await;
            }
            statuses.try_send(Update::CodexProjects(Ok(entries)))?;
            Ok(Phase::SignedIn)
        }
        Reply::ListMcpServers { entries, cursors } => {
            let Some(data) = result["data"].as_array() else {
                statuses.try_send(Update::McpServers(Err(anyhow!(
                    "Codex did not return an MCP server list."
                ))))?;
                return Ok(Phase::SignedIn);
            };
            let mut entries = entries.clone();
            entries.extend(data.iter().filter_map(read_mcp_server));
            if let Some(next) = result["nextCursor"].as_str().filter(|value| !value.is_empty()) {
                if cursors.iter().any(|cursor| cursor == next) {
                    statuses.try_send(Update::McpServers(Err(anyhow!(
                        "Codex returned a repeated MCP server cursor."
                    ))))?;
                    return Ok(Phase::SignedIn);
                }
                let mut cursors = cursors.clone();
                cursors.push(next.into());
                return rpc.list_mcp_servers(entries, cursors).await;
            }
            entries.sort_by_cached_key(|entry| entry.name.to_lowercase());
            statuses.try_send(Update::McpServers(Ok(entries)))?;
            Ok(Phase::SignedIn)
        }
        Reply::ListModels(previous) => {
            let Some(models) = result["data"].as_array() else {
                statuses
                    .try_send(Update::Models(Err(anyhow!("Codex did not return a model list."))))?;
                return Ok(Phase::SignedIn);
            };
            let mut all = previous.clone();
            all.extend(models.iter().filter_map(Model::from_rpc));
            if let Some(cursor) = result["nextCursor"].as_str().filter(|cursor| !cursor.is_empty())
            {
                return rpc
                    .request(
                        "model/list",
                        json!({"limit":100,"cursor":cursor}),
                        Reply::ListModels(all),
                    )
                    .await;
            }
            statuses.try_send(Update::Models(Ok(all)))?;
            Ok(Phase::SignedIn)
        }
        Reply::StartTurn { thread, early } => {
            let turn_id =
                result["turn"]["id"].as_str().context("Codex did not return a turn ID")?;
            statuses.try_send(Update::TurnAccepted)?;
            rpc.review.turn = Some(turn_id.into());
            let mut turn = Turn {
                thread: thread.clone(),
                id: turn_id.into(),
                frame: *id,
                pending: Vec::new(),
                patches: Vec::new(),
                write_root: rpc.review.root.clone(),
                has_unified_diff: false,
                item: None,
                interrupt: None,
                deadline: Instant::now() + TURN_TIMEOUT,
            };
            for notification in early {
                if turn.message(statuses, notification)? {
                    rpc.cancel_pending(statuses).await?;
                    rpc.review = Review::default();
                    return Ok(Phase::SignedIn);
                }
            }
            Ok(Phase::Turning(turn))
        }

        Reply::ListChats(scope) => {
            statuses
                .try_send(Update::Chats { scope: scope.clone(), result: read_chat_list(result) })?;
            Ok(Phase::SignedIn)
        }
        Reply::ProjectHistory(history) => history.page(rpc, statuses, result).await,
        Reply::ReadChat(id) => {
            statuses.try_send(Update::Conversation {
                id: id.clone(),
                result: read_conversation(result),
            })?;
            Ok(Phase::SignedIn)
        }
    }
}

#[derive(Clone)]
struct ProjectHistory {
    scope: ChatScope,
    params: Value,
    unassigned: Option<Value>,
    entries: Vec<ChatSummary>,
    cursors: Vec<String>,
}

impl ProjectHistory {
    fn new(scope: ChatScope) -> Self {
        let params = scope.list_params();
        let unassigned = scope.unassigned_params();
        Self { scope, params, unassigned, entries: Vec::new(), cursors: Vec::new() }
    }

    async fn page(
        &self,
        rpc: &mut Rpc<impl futures_lite::AsyncWrite + Unpin>,
        statuses: &Sender<Update>,
        result: &Value,
    ) -> Result<Phase> {
        let mut next = self.clone();
        let page = match read_chat_list(result) {
            Ok(page) => page,
            Err(error) => {
                self.publish(statuses, Err(error))?;
                return Ok(Phase::SignedIn);
            }
        };
        next.entries.extend(page);
        if let Some(cursor) = result["nextCursor"].as_str().filter(|cursor| !cursor.is_empty()) {
            if next.cursors.iter().any(|seen| seen == cursor) {
                self.publish(
                    statuses,
                    Err(anyhow!("Codex returned a repeated project chat cursor.")),
                )?;
                return Ok(Phase::SignedIn);
            }
            next.cursors.push(cursor.into());
        } else if let Some(params) = next.unassigned.take() {
            next.params = params;
            next.cursors.clear();
        } else {
            next.entries.sort_by_key(|chat| std::cmp::Reverse(chat.updated_at));
            let mut seen = std::collections::HashSet::new();
            next.entries.retain(|chat| seen.insert((chat.provider.id, chat.id.clone())));
            self.publish(statuses, Ok(next.entries))?;
            return Ok(Phase::SignedIn);
        }
        rpc.project_history(next).await
    }

    fn publish(&self, statuses: &Sender<Update>, result: Result<Vec<ChatSummary>>) -> Result<()> {
        let result = match result {
            Err(_) if !self.entries.is_empty() => Ok(self.entries.clone()),
            result => result,
        };
        statuses.try_send(Update::Chats { scope: self.scope.clone(), result })?;
        Ok(())
    }
}

fn read_mcp_server(item: &Value) -> Option<McpServer> {
    let mut tools: Vec<_> =
        item["tools"].as_object().into_iter().flat_map(|tools| tools.keys().cloned()).collect();
    tools.sort_unstable();
    Some(McpServer {
        name: item["name"].as_str()?.into(),
        auth: match item["authStatus"].as_str() {
            Some("notLoggedIn") => "Sign-in required",
            Some("bearerToken") => "Bearer token",
            Some("oAuth") => "OAuth authorized",
            Some("unsupported") => "No authentication",
            _ => "Authentication unknown",
        },
        tools,
        tools_error: item["toolsError"].as_str().map(str::to_owned),
    })
}

fn safe_https_url(link: &str) -> Option<url::Url> {
    url::Url::parse(link).ok().filter(|url| {
        url.scheme() == "https"
            && url.has_host()
            && url.username().is_empty()
            && url.password().is_none()
    })
}

fn read_connector(item: &Value) -> Option<Connector> {
    Some(Connector {
        id: item["id"].as_str()?.into(),
        name: item["name"].as_str()?.into(),
        description: item["description"]
            .as_str()
            .filter(|text| !text.trim().is_empty())
            .map(str::to_owned),
        install_url: item["installUrl"].as_str().and_then(safe_https_url),
        accessible: item["isAccessible"].as_bool().unwrap_or(false),
        enabled: item["isEnabled"].as_bool().unwrap_or(true),
    })
}

fn goal_objective(result: &Value) -> Option<String> {
    result["goal"]["objective"].as_str().map(str::to_owned)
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
                provider: CODEX_PROVIDER,
                id: id.into(),
                updated_at: thread["updatedAt"].as_i64().unwrap_or_default(),
                cwd: thread["cwd"].as_str().map(PathBuf::from).filter(|path| path.is_absolute()),
                title: title.split_whitespace().collect::<Vec<_>>().join(" "),
            })
        })
        .collect()
}

fn read_conversation(result: &Value) -> Result<Conversation> {
    let turns =
        result["thread"]["turns"].as_array().context("Codex did not return chat history")?;
    let messages = turns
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
                        .filter_map(|part| match part["type"].as_str()? {
                            "text" => {
                                let text = part["text"].as_str()?;
                                if let Some((label, _)) = text.split_once(":\n")
                                    && let Some(name) = label.strip_prefix("Attached file ")
                                {
                                    Some(format!("Attachment: {name}"))
                                } else {
                                    Some(text.to_owned())
                                }
                            }
                            "localImage" => Some(format!(
                                "Attachment: {}",
                                crate::attachments::file_name(Path::new(part["path"].as_str()?))
                            )),
                            "image" => Some("Attached image".into()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n"),
                ),
                "agentMessage" => (false, item["text"].as_str()?.into()),
                _ => {
                    return Some(ChatMessage {
                        activity: Some(activity::Activity::from_item(item, false)?),
                        item_id: item["id"].as_str().map(str::to_owned),
                        from_user: false,
                        text: String::new(),
                    });
                }
            };
            (!text.trim().is_empty()).then_some(ChatMessage {
                activity: None,
                item_id: item["id"].as_str().map(str::to_owned),
                from_user,
                text,
            })
        })
        .collect();
    let cwd = result["thread"]["cwd"].as_str().map(Path::new);
    let patches = turns
        .iter()
        .rev()
        .find_map(|turn| {
            let items = turn["items"].as_array()?;
            let patches: Vec<_> = items
                .iter()
                .filter(|item| item["type"] == "fileChange" && item["status"] == "completed")
                .flat_map(|item| review::file_patches(item, cwd))
                .collect();
            (!patches.is_empty()).then_some(patches)
        })
        .unwrap_or_default();
    Ok(Conversation {
        latest_completed_turn: turns
            .iter()
            .rev()
            .find(|turn| turn["status"] == "completed")
            .and_then(|turn| turn["id"].as_str())
            .map(str::to_owned),
        messages,
        patches,
        model: ChatModel {
            model: result["thread"]["model"].as_str().map(str::to_owned),
            effort: result["thread"]["reasoningEffort"].as_str().map(str::to_owned),
        },
    })
}

#[cfg(test)]
mod tests;
