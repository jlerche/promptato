use std::collections::{HashMap, VecDeque};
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

use crate::chat_search;
use crate::review::{self, Approval};
use gpui_kit::component::diff::DiffFile;

const RPC_TIMEOUT: Duration = Duration::from_secs(30);
const LOGIN_TIMEOUT: Duration = Duration::from_secs(20 * 60);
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

#[derive(Clone)]
pub struct Model {
    pub id: String,
    pub name: String,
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
    pub goal: Option<String>,
    pub goal_edit: GoalEdit,
}

#[derive(Clone)]
struct PreparedPrompt {
    input: Vec<Value>,
    model: Option<String>,
    goal_edit: GoalEdit,
    permissions: Permissions,
}

#[derive(Clone)]
pub struct Connector {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub accessible: bool,
    pub enabled: bool,
}

pub enum Action {
    Search(chat_search::Request),
    SignIn,
    Cancel,
    ListChats(Option<PathBuf>),
    ListModels,
    ListConnectors,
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

pub struct ChatSummary {
    pub id: String,
    pub title: String,
    pub cwd: Option<PathBuf>,
}

pub struct ChatMessage {
    pub item_id: Option<String>,
    pub from_user: bool,
    pub text: String,
}

pub struct Conversation {
    pub messages: Vec<ChatMessage>,
    pub patches: Vec<DiffFile>,
}

pub enum StreamChange {
    Append(String),
    Complete(Option<String>),
}

pub enum Update {
    Search(chat_search::Response),
    Account(Status),
    Models(Result<Vec<Model>>),
    Connectors(Result<Vec<Connector>>),
    Goal {
        thread: String,
        objective: Option<String>,
    },
    TurnAccepted,
    GoalError {
        thread: String,
        message: String,
    },
    Chats {
        cwd: Option<PathBuf>,
        result: Result<Vec<ChatSummary>>,
    },
    Projects(Result<Vec<PathBuf>>),
    ProjectAdded(Result<(Vec<PathBuf>, PathBuf)>),
    ProjectRemoved(Result<Vec<PathBuf>>),
    ThreadReady(String),
    FrameNeeded(u64),
    Stream(Vec<StreamChange>),
    TurnEnded {
        tail: Vec<StreamChange>,
        notice: Option<String>,
    },
    StopFailed,
    Approvals(Vec<Approval>),
    Diff(Vec<DiffFile>),

    Conversation {
        id: String,
        result: Result<Conversation>,
    },
}

impl From<Status> for Update {
    fn from(status: Status) -> Self {
        Self::Account(status)
    }
}

pub async fn run(actions: Receiver<Action>, shutdown: Receiver<()>, statuses: Sender<Update>) {
    if let Err(error) = connect(actions, shutdown, &statuses).await {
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

async fn connect(
    actions: Receiver<Action>,
    shutdown: Receiver<()>,
    statuses: &Sender<Update>,
) -> Result<()> {
    let profile = profile_path()?;
    let _lock = lock_profile(&profile)?;
    statuses.try_send(Update::Projects(crate::projects::load(&profile)))?;
    let executable = std::env::var_os("PROMPTATO_CODEX_BIN").unwrap_or_else(|| "codex".into());
    let mut child = Command::new(executable)
        .args([
            "app-server",
            "-c",
            "cli_auth_credentials_store=\"file\"",
            "-c",
            "features.goals=true",
        ])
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
    loop {
        let messages = future::race(
            async {
                if !matches!(phase, Phase::Waiting { .. }) && !deferred.is_empty() {
                    Incoming::Deferred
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
        let deadline = phase
            .deadline()
            .into_iter()
            .chain(rpc.search_deadline())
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
            event => event,
        };
        match event {
            Incoming::Deferred => unreachable!(),
            Incoming::Shutdown | Incoming::Action(None) => {
                future::race(rpc.cancel_approvals(statuses), async {
                    Timer::after(Duration::from_secs(2)).await;
                    Ok(())
                })
                .await?;
                // Give Codex time to consume the decisions and close its stdio transport.
                drop(rpc);
                drop(input);
                return future::race(
                    async {
                        child
                            .status()
                            .await
                            .map(|_| ())
                            .context("Could not stop Codex")
                    },
                    async {
                        Timer::after(Duration::from_secs(2)).await;
                        Ok(())
                    },
                )
                .await;
            }
            Incoming::Message(None) => bail!("Codex app-server disconnected"),
            Incoming::Timeout
                if phase
                    .deadline()
                    .is_none_or(|deadline| deadline > Instant::now()) =>
            {
                rpc.expire_search(statuses).await?;
            }
            Incoming::Timeout => {
                rpc.cancel_approvals(statuses).await?;
                bail!("Codex app-server timed out");
            }
            Incoming::Action(Some(Action::Search(request))) => {
                rpc.search(request).await?;
            }
            Incoming::Action(Some(action))
                if matches!(phase, Phase::Waiting { .. })
                    && !matches!(action, Action::DecideApproval { .. }) =>
            {
                if matches!(action, Action::StopTurn) {
                    rpc.cancel_approvals(statuses).await?;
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
            Incoming::Action(Some(Action::ListChats(cwd))) if matches!(phase, Phase::SignedIn) => {
                phase = rpc
                    .request(
                        "thread/list",
                        json!({"limit": 30, "cwd": cwd}),
                        Reply::ListChats(cwd),
                    )
                    .await?;
            }
            Incoming::Action(Some(Action::AddProject(path)))
                if matches!(phase, Phase::SignedIn) =>
            {
                statuses.try_send(Update::ProjectAdded(crate::projects::add(&profile, &path)))?;
            }
            Incoming::Action(Some(Action::RemoveProject(path)))
                if matches!(phase, Phase::SignedIn) =>
            {
                statuses.try_send(Update::ProjectRemoved(crate::projects::remove(
                    &profile, &path,
                )))?;
            }
            Incoming::Action(Some(Action::ListConnectors)) if matches!(phase, Phase::SignedIn) => {
                phase = rpc
                    .request(
                        "app/list",
                        json!({"limit": 100, "forceRefetch": true}),
                        Reply::ListConnectors {
                            entries: Vec::new(),
                            cursor: None,
                        },
                    )
                    .await?;
            }
            Incoming::Action(Some(Action::ListModels)) if matches!(phase, Phase::SignedIn) => {
                phase = rpc
                    .request(
                        "model/list",
                        json!({"limit": 100}),
                        Reply::ListModels(Vec::new()),
                    )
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
            Incoming::Action(Some(Action::SendPrompt {
                thread,
                cwd,
                permissions,
                draft,
            })) if matches!(phase, Phase::SignedIn) => {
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
                    Some(id) => (
                        "thread/resume",
                        json!({"threadId": id, "excludeTurns": true}),
                    ),
                    None => ("thread/start", json!({})),
                };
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
                if let Some(approval) = rpc
                    .review
                    .approvals
                    .iter()
                    .find(|approval| approval.id == id)
                {
                    let accept =
                        accept
                            && rpc.review.root.as_ref().is_some_and(|root| {
                                review::contains_changes(root, &approval.proposal)
                            });
                    rpc.decide(statuses, id, if accept { "accept" } else { "decline" })
                        .await?;
                }
            }
            Incoming::Action(Some(Action::StopTurn)) => {
                if let Phase::Turning(turn) = &mut phase
                    && turn.interrupt.is_none()
                {
                    rpc.cancel_approvals(statuses).await?;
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
                        rpc.cancel_approvals(statuses).await?;
                        return Err(error).context("Codex sent an invalid JSON-RPC message");
                    }
                };
                if rpc.handle_search(statuses, &message)? {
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
                        rpc.cancel_approvals(statuses).await?;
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
        match message["method"].as_str() {
            Some("turn/diff/updated") if params["turnId"] == self.id => {
                if let Some(diff) = params["diff"].as_str() {
                    if let Ok(files) = DiffFile::parse(diff) {
                        self.has_unified_diff = !files.is_empty();
                        updates.try_send(Update::Diff(files))?;
                    }
                }
            }
            Some("item/completed")
                if params["turnId"] == self.id
                    && params["item"]["type"] == "fileChange"
                    && params["item"]["status"] == "completed" =>
            {
                self.patches.extend(review::file_patches(
                    &params["item"],
                    self.write_root.as_deref(),
                ));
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
    ListChats(Option<PathBuf>),
    ReadChat(String),
    ListModels(Vec<Model>),
    ListConnectors {
        entries: Vec<Connector>,
        cursor: Option<String>,
    },
    ReadGoal(String),
    ClearGoal(String),
    PrepareTurn {
        prompt: PreparedPrompt,
        cancelled: bool,
    },
    SaveGoal {
        thread: String,
        prompt: PreparedPrompt,
        cancelled: bool,
    },
    StartTurn {
        thread: String,
        early: Vec<Value>,
    },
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
}

impl<W: futures_lite::AsyncWrite + Unpin> Rpc<W> {
    fn new(input: W) -> Self {
        Self {
            input,
            next_id: 0,
            review: Review::default(),
            searches: HashMap::new(),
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

    async fn search(&mut self, request: chat_search::Request) -> Result<()> {
        let previous = std::mem::take(&mut self.searches);
        for (id, (job, _)) in previous {
            if matches!(job, SearchJob::Content { .. }) {
                self.cancel_search(id).await?;
            }
        }
        match request {
            chat_search::Request::Cancel => Ok(()),
            chat_search::Request::Results {
                token,
                query,
                cursor,
                archived,
            } => {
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
            chat_search::Request::Occurrence {
                token,
                thread,
                query,
            } => {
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

    async fn search_request(&mut self, method: &str, params: Value, job: SearchJob) -> Result<()> {
        let id = self.next_id();
        self.send(json!({"id": id, "method": method, "params": params}))
            .await?;
        self.searches
            .insert(id, (job, Instant::now() + RPC_TIMEOUT));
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
                hits: chat_search::hits(result, true),
                next_cursor: result["nextCursor"].as_str().map(str::to_owned),
            },
            SearchJob::Titles { token } => chat_search::Response::Titles {
                token,
                hits: chat_search::hits(result, false),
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
                    self.review
                        .proposed
                        .insert(id.into(), params["item"].clone());
                }
            }
            Some("serverRequest/resolved")
                if params["threadId"].as_str() == self.review.thread.as_deref() =>
            {
                let count = self.review.approvals.len();
                self.review
                    .approvals
                    .retain(|approval| approval.id != params["requestId"]);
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
                    && self
                        .review
                        .turn
                        .as_deref()
                        .is_none_or(|turn| params["turnId"] == turn)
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
                json!({"success":false,"contentItems":[{"type":"inputText","text":"This tool is unavailable in Promptato."}]})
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

    async fn decide(&mut self, updates: &Sender<Update>, id: Value, decision: &str) -> Result<()> {
        self.send(json!({"id":id,"result":{"decision":decision}}))
            .await?;
        self.review.approvals.retain(|approval| approval.id != id);
        updates.try_send(Update::Approvals(self.review.approvals.clone()))?;
        Ok(())
    }

    async fn cancel_approvals(&mut self, updates: &Sender<Update>) -> Result<()> {
        if self.review.approvals.is_empty() {
            return Ok(());
        }
        for approval in std::mem::take(&mut self.review.approvals) {
            self.send(json!({"id":approval.id,"result":{"decision":"cancel"}}))
                .await?;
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
        self.request(
            "turn/start",
            params,
            Reply::StartTurn {
                thread,
                early: Vec::new(),
            },
        )
        .await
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
            rpc.answer_request(statuses, id.clone(), method, &message["params"])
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
            Reply::PrepareTurn { .. } | Reply::SaveGoal { .. } | Reply::StartTurn { .. } => {
                rpc.cancel_approvals(statuses).await?;
                rpc.review = Review::default();
                statuses.try_send(Update::TurnEnded {
                    tail: Vec::new(),
                    notice: Some(format!("Could not start the turn ({code}).")),
                })?;
                return Ok(Phase::SignedIn);
            }
            Reply::ListChats(cwd) => {
                statuses.try_send(Update::Chats {
                    cwd: cwd.clone(),
                    result: Err(anyhow!("Could not load recent chats ({code})")),
                })?;
                return Ok(Phase::SignedIn);
            }
            Reply::ListConnectors { .. } => {
                statuses.try_send(Update::Connectors(Err(anyhow!(
                    "Could not load connectors ({code})."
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
                statuses.try_send(Update::Goal {
                    thread: thread.clone(),
                    objective: None,
                })?;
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
                Reply::SaveGoal {
                    thread,
                    prompt: prompt.clone(),
                    cancelled: false,
                },
            )
            .await
        }
        Reply::SaveGoal {
            thread,
            prompt,
            cancelled,
        } => {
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
        Reply::ListConnectors { entries, cursor } => {
            let Some(data) = result["data"].as_array() else {
                statuses.try_send(Update::Connectors(Err(anyhow!(
                    "Codex did not return a connector list."
                ))))?;
                return Ok(Phase::SignedIn);
            };
            let mut entries = entries.clone();
            for item in data {
                let Some(connector) = read_connector(item) else {
                    continue;
                };
                if !entries.iter().any(|entry| entry.id == connector.id) {
                    entries.push(connector);
                }
            }
            if let Some(next) = result["nextCursor"]
                .as_str()
                .filter(|next| !next.is_empty())
            {
                if cursor.as_deref() == Some(next) {
                    statuses.try_send(Update::Connectors(Err(anyhow!(
                        "Codex returned a repeated connector cursor."
                    ))))?;
                    return Ok(Phase::SignedIn);
                }
                return rpc
                    .request(
                        "app/list",
                        json!({"limit":100,"cursor":next,"forceRefetch":false}),
                        Reply::ListConnectors {
                            entries,
                            cursor: Some(next.into()),
                        },
                    )
                    .await;
            }
            entries.sort_by_cached_key(|entry| {
                let name = entry.name.to_lowercase();
                let priority = ["slack", "notion", "linear"]
                    .iter()
                    .position(|preferred| name == *preferred)
                    .unwrap_or(3);
                (priority, name)
            });
            statuses.try_send(Update::Connectors(Ok(entries)))?;
            Ok(Phase::SignedIn)
        }
        Reply::ListModels(previous) => {
            let Some(models) = result["data"].as_array() else {
                statuses.try_send(Update::Models(Err(anyhow!(
                    "Codex did not return a model list."
                ))))?;
                return Ok(Phase::SignedIn);
            };
            let mut all = previous.clone();
            all.extend(models.iter().filter_map(|model| {
                let id = model["model"].as_str().or_else(|| model["id"].as_str())?;
                let name = model["displayName"]
                    .as_str()
                    .filter(|name| !name.is_empty())
                    .unwrap_or(id);
                (model["hidden"] != true).then(|| Model {
                    id: id.into(),
                    name: name.into(),
                })
            }));
            if let Some(cursor) = result["nextCursor"]
                .as_str()
                .filter(|cursor| !cursor.is_empty())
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
            let turn_id = result["turn"]["id"]
                .as_str()
                .context("Codex did not return a turn ID")?;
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
                    rpc.cancel_approvals(statuses).await?;
                    rpc.review = Review::default();
                    return Ok(Phase::SignedIn);
                }
            }
            Ok(Phase::Turning(turn))
        }

        Reply::ListChats(cwd) => {
            statuses.try_send(Update::Chats {
                cwd: cwd.clone(),
                result: read_chat_list(result),
            })?;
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

fn read_connector(item: &Value) -> Option<Connector> {
    Some(Connector {
        id: item["id"].as_str()?.into(),
        name: item["name"].as_str()?.into(),
        description: item["description"]
            .as_str()
            .filter(|text| !text.trim().is_empty())
            .map(str::to_owned),
        accessible: item["isAccessible"].as_bool()?,
        enabled: item["isEnabled"].as_bool()?,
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
                id: id.into(),
                cwd: thread["cwd"]
                    .as_str()
                    .map(PathBuf::from)
                    .filter(|path| path.is_absolute()),
                title: title.split_whitespace().collect::<Vec<_>>().join(" "),
            })
        })
        .collect()
}

fn read_conversation(result: &Value) -> Result<Conversation> {
    let turns = result["thread"]["turns"]
        .as_array()
        .context("Codex did not return chat history")?;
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
                _ => return None,
            };
            (!text.trim().is_empty()).then_some(ChatMessage {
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
        .filter_map(|turn| {
            let items = turn["items"].as_array()?;
            let patches: Vec<_> = items
                .iter()
                .filter(|item| item["type"] == "fileChange" && item["status"] == "completed")
                .flat_map(|item| review::file_patches(item, cwd))
                .collect();
            (!patches.is_empty()).then_some(patches)
        })
        .next()
        .unwrap_or_default();
    Ok(Conversation { messages, patches })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_turn_uses_its_explicit_permissions() {
        assert_eq!(
            Permissions::default().turn_policy(),
            ("never", json!({"type":"readOnly","networkAccess":false}))
        );
        assert_eq!(
            Permissions::ProjectWrites(PathBuf::from("/project")).turn_policy(),
            (
                "on-request",
                json!({"type":"workspaceWrite","writableRoots":["/project"],
                "excludeSlashTmp":true,"excludeTmpdirEnvVar":true,"networkAccess":false})
            )
        );
        assert_eq!(
            Permissions::FullAccess.turn_policy(),
            ("never", json!({"type":"dangerFullAccess"}))
        );
    }

    #[test]
    fn project_approvals_preserve_ids_and_can_only_be_answered_once() {
        future::block_on(async {
            let root = std::env::current_dir().unwrap();
            let mut output = Vec::new();
            let (updates, events) = async_channel::unbounded();
            let mut rpc = Rpc::new(&mut output);
            rpc.review = Review {
                thread: Some("thread".into()),
                turn: Some("turn".into()),
                root: Some(root.clone()),
                ..Review::default()
            };
            for item in ["edit", "other", "outside"] {
                rpc.observe_review(&updates, &json!({
                    "method": "item/started", "params": {"threadId": "thread", "turnId": "turn", "item": {
                        "type": "fileChange", "id": item, "changes": [{
                            "path": "README.md", "diff": "@@ -1 +1 @@\n-before\n+after\n",
                            "kind": {"type": "update", "move_path": if item == "outside" { json!("../README.md") } else { Value::Null }}
                        }]
                    }}
                })).unwrap();
                rpc.answer_request(
                    &updates,
                    json!(item),
                    "item/fileChange/requestApproval",
                    &json!({
                        "threadId": "thread", "turnId": "turn", "itemId": item
                    }),
                )
                .await
                .unwrap();
            }
            assert!(
                matches!(events.try_recv().unwrap(), Update::Approvals(approvals) if approvals.len() == 1 && approvals[0].files.len() == 1)
            );
            assert!(
                matches!(events.try_recv().unwrap(), Update::Approvals(approvals) if approvals.len() == 2)
            );
            rpc.decide(&updates, json!("edit"), "accept").await.unwrap();
            rpc.cancel_approvals(&updates).await.unwrap();
            rpc.cancel_approvals(&updates).await.unwrap();
            let messages: Vec<Value> = std::str::from_utf8(&output)
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            assert_eq!(
                messages,
                vec![
                    json!({"id":"outside","result":{"decision":"decline"}}),
                    json!({"id":"edit","result":{"decision":"accept"}}),
                    json!({"id":"other","result":{"decision":"cancel"}}),
                ]
            );
        });
    }

    #[test]
    fn coalesces_deltas_and_carries_pending_changes_into_completion() {
        let (updates, events) = async_channel::unbounded();
        let mut turn = Turn {
            thread: "chat".into(),
            id: "turn".into(),
            frame: 42,
            pending: Vec::new(),
            patches: Vec::new(),
            write_root: None,
            has_unified_diff: false,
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
            assert_eq!(messages[1]["result"]["success"], false);
            assert_eq!(messages[2]["method"], "account/read");
        });
    }
}
