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

pub enum Update {
    Account(Status),
    Chats(Result<Vec<ChatSummary>>),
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
            Incoming::Action(Some(_)) => {}
            Incoming::Message(Some(line)) => {
                let message = serde_json::from_str::<Value>(&line?)
                    .context("Codex sent an invalid JSON-RPC message")?;
                phase = handle_message(&mut rpc, statuses, phase, message).await?;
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
}

impl Phase {
    fn deadline(&self) -> Option<Instant> {
        match self {
            Self::Waiting { deadline, .. } | Self::Verifying { deadline, .. } => Some(*deadline),
            Self::SignedOut | Self::SignedIn => None,
        }
    }
}

enum Reply {
    Initialize,
    Account(Option<String>),
    StartLogin,
    CancelLogin,
    ListChats,
    ReadChat(String),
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
        self.next_id += 1;
        let id = self.next_id;
        self.send(json!({"id": id, "method": method, "params": params}))
            .await?;
        Ok(Phase::Waiting {
            id,
            reply,
            deadline: Instant::now() + RPC_TIMEOUT,
        })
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
    phase: Phase,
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
