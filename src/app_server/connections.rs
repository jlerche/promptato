use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow};
use async_channel::Sender;
use serde_json::{Value, json};
use url::Url;

use super::{Connector, Rpc, Update, read_connector};

const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(90);
const OAUTH_TIMEOUT: Duration = Duration::from_mins(10);
const LINEAR_URL: &str = "https://mcp.linear.app/mcp";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HostedConnector {
    Slack,
    Notion,
}

impl HostedConnector {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Slack => "Slack",
            Self::Notion => "Notion",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        [Self::Slack, Self::Notion].into_iter().find(|app| name.eq_ignore_ascii_case(app.name()))
    }

    fn read_only_tool(self) -> (&'static str, Value) {
        match self {
            Self::Slack => ("slack.slack_list_user_channels", json!({"limit": 1})),
            Self::Notion => {
                ("notion.search", json!({"query": "promptato-connection-check-81a39d"}))
            }
        }
    }
}

pub struct RuntimeApp {
    pub id: String,
    pub name: Option<String>,
    pub enabled: bool,
    pub callable: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LinearState {
    Unconfigured,
    NeedsLogin,
    Ready,
    Disabled,
    CustomServer,
}

pub enum Request {
    Catalog,
    Runtime { refresh: bool },
    ReadLinear,
    ConnectLinear,
    Test(HostedConnector),
}

pub enum Event {
    Catalog(Result<Vec<Connector>>),
    Runtime(Result<Vec<RuntimeApp>>),
    LinearStatus(Result<LinearState>),
    LinearAuthorization(Url),
    LinearFinished(Result<()>),
    TestFinished(HostedConnector, Result<()>),
}

pub(super) enum Job {
    Catalog { entries: Vec<Connector>, cursors: Vec<String> },
    Runtime,
    InspectLinear { connect: bool },
    DiscoverLinear,
    ConfigureLinear,
    ReloadLinear,
    BeginLinearOauth,
    StartTest(HostedConnector),
    RunTest { connector: HostedConnector, thread: String },
}

#[derive(Default)]
pub(super) struct LinearLogin {
    deadline: Option<Instant>,
    id: Option<String>,
    early: Option<Value>,
}

impl LinearLogin {
    pub(super) const fn deadline(&self) -> Option<Instant> {
        self.deadline
    }
}

impl<W: futures_lite::AsyncWrite + Unpin> Rpc<W> {
    pub(super) async fn connection_action(&mut self, request: Request) -> Result<()> {
        match request {
            Request::Catalog => self.catalog_page(Vec::new(), Vec::new()).await,
            Request::Runtime { refresh } => {
                self.connection_request(
                    "app/installed",
                    json!({"forceRefresh":refresh}),
                    Job::Runtime,
                )
                .await
            }
            Request::ReadLinear | Request::ConnectLinear => {
                let connect = matches!(request, Request::ConnectLinear);
                self.connection_request("config/read", json!({}), Job::InspectLinear { connect })
                    .await
            }
            Request::Test(connector) => {
                self.connection_request(
                    "thread/start",
                    json!({"ephemeral":true,"sandbox":"read-only","approvalPolicy":"never"}),
                    Job::StartTest(connector),
                )
                .await
            }
        }
    }

    async fn connection_request(&mut self, method: &str, params: Value, job: Job) -> Result<()> {
        let id = self.next_id();
        self.send(json!({"method":method,"id":id,"params":params})).await?;
        self.connections.insert(id, (job, Instant::now() + DISCOVERY_TIMEOUT));
        Ok(())
    }

    async fn catalog_page(&mut self, entries: Vec<Connector>, cursors: Vec<String>) -> Result<()> {
        self.connection_request(
            "app/list",
            json!({"limit":100,"cursor":cursors.last(),"forceRefetch":cursors.is_empty()}),
            Job::Catalog { entries, cursors },
        )
        .await
    }

    pub(super) fn connection_deadline(&self) -> Option<Instant> {
        self.connections
            .values()
            .map(|(_, deadline)| *deadline)
            .chain(self.linear_login.deadline())
            .min()
    }

    pub(super) async fn expire_connections(&mut self, statuses: &Sender<Update>) -> Result<()> {
        let now = Instant::now();
        let expired: Vec<_> = self
            .connections
            .iter()
            .filter_map(|(id, (_, deadline))| (*deadline <= now).then_some(*id))
            .collect();
        for id in expired {
            if let Some((job, _)) = self.connections.remove(&id) {
                self.connection_failed(statuses, job, anyhow!("Codex did not respond in time."))
                    .await?;
            }
        }
        if self.linear_login.deadline().is_some_and(|deadline| deadline <= now) {
            self.linear_login = LinearLogin::default();
            publish(
                statuses,
                Event::LinearFinished(Err(anyhow!("Linear authorization timed out. Try again."))),
            )?;
        }
        Ok(())
    }

    pub(super) async fn handle_connection(
        &mut self,
        statuses: &Sender<Update>,
        message: &Value,
    ) -> Result<bool> {
        if message["method"] == "mcpServer/oauthLogin/completed"
            && message.get("id").is_none()
            && message["params"]["name"] == "linear"
        {
            self.linear_completed(statuses, &message["params"])?;
            return Ok(true);
        }
        if message.get("method").is_some() {
            return Ok(false);
        }
        let Some(id) = message["id"].as_u64() else {
            return Ok(false);
        };
        let Some((job, _)) = self.connections.remove(&id) else {
            return Ok(false);
        };
        if let Some(error) = message.get("error") {
            let reason =
                error["message"].as_str().unwrap_or("Codex rejected the connector request.");
            self.connection_failed(statuses, job, anyhow!("{reason}")).await?;
        } else {
            self.connection_reply(statuses, job, &message["result"]).await?;
        }
        Ok(true)
    }

    async fn connection_reply(
        &mut self,
        statuses: &Sender<Update>,
        job: Job,
        result: &Value,
    ) -> Result<()> {
        match job {
            Job::Catalog { entries, cursors } => {
                self.catalog_reply(statuses, result, entries, cursors).await
            }
            Job::Runtime => publish(statuses, Event::Runtime(read_runtime(result))),
            Job::InspectLinear { connect } => self.inspect_linear(statuses, result, connect).await,
            Job::DiscoverLinear => {
                publish(statuses, Event::LinearStatus(Ok(read_linear_status(result))))
            }
            Job::ConfigureLinear => {
                self.connection_request("config/mcpServer/reload", json!({}), Job::ReloadLinear)
                    .await
            }
            Job::ReloadLinear => self.begin_linear_login().await,
            Job::BeginLinearOauth => self.linear_authorization(statuses, result),
            Job::StartTest(connector) => {
                self.run_connection_test(statuses, connector, result).await
            }
            Job::RunTest { connector, thread } => {
                self.unsubscribe_test(&thread).await?;
                publish(statuses, Event::TestFinished(connector, check_tool_result(result)))
            }
        }
    }

    async fn connection_failed(
        &mut self,
        statuses: &Sender<Update>,
        job: Job,
        error: anyhow::Error,
    ) -> Result<()> {
        let event = match job {
            Job::Catalog { .. } => Event::Catalog(Err(error)),
            Job::Runtime => Event::Runtime(Err(error)),
            Job::InspectLinear { connect: false } | Job::DiscoverLinear => {
                Event::LinearStatus(Err(error))
            }
            Job::InspectLinear { connect: true }
            | Job::ConfigureLinear
            | Job::ReloadLinear
            | Job::BeginLinearOauth => {
                self.linear_login = LinearLogin::default();
                Event::LinearFinished(Err(error))
            }
            Job::StartTest(connector) => Event::TestFinished(connector, Err(error)),
            Job::RunTest { connector, thread } => {
                self.unsubscribe_test(&thread).await?;
                Event::TestFinished(connector, Err(error))
            }
        };
        publish(statuses, event)
    }

    async fn catalog_reply(
        &mut self,
        statuses: &Sender<Update>,
        result: &Value,
        mut entries: Vec<Connector>,
        mut cursors: Vec<String>,
    ) -> Result<()> {
        let Some(data) = result["data"].as_array() else {
            return publish(
                statuses,
                Event::Catalog(Err(anyhow!("Codex did not return a connector list."))),
            );
        };
        for connector in data.iter().filter_map(read_connector) {
            if !entries.iter().any(|entry| entry.id == connector.id) {
                entries.push(connector);
            }
        }
        if let Some(cursor) = result["nextCursor"].as_str().filter(|cursor| !cursor.is_empty()) {
            if cursors.iter().any(|previous| previous == cursor) {
                return publish(
                    statuses,
                    Event::Catalog(Err(anyhow!("Codex returned a repeated connector cursor."))),
                );
            }
            cursors.push(cursor.into());
            return self.catalog_page(entries, cursors).await;
        }
        entries.sort_by_cached_key(|entry| {
            let name = entry.name.to_lowercase();
            let priority = ["slack", "notion", "linear"]
                .iter()
                .position(|preferred| *preferred == name)
                .unwrap_or(3);
            (priority, name)
        });
        publish(statuses, Event::Catalog(Ok(entries)))
    }

    async fn inspect_linear(
        &mut self,
        statuses: &Sender<Update>,
        result: &Value,
        connect: bool,
    ) -> Result<()> {
        let Some(config) = result.get("config") else {
            return self
                .connection_failed(
                    statuses,
                    Job::InspectLinear { connect },
                    anyhow!("Codex did not return its configuration."),
                )
                .await;
        };
        let registration = &config["mcp_servers"]["linear"];
        match linear_config_status(registration) {
            LinearState::Unconfigured if connect => self.connection_request(
                "config/value/write", json!({"keyPath":"mcp_servers.linear.url","value":LINEAR_URL,"mergeStrategy":"upsert"}),
                Job::ConfigureLinear,
            ).await,
            LinearState::NeedsLogin if connect => self.begin_linear_login().await,
            LinearState::NeedsLogin => self.connection_request(
                "mcpServerStatus/list", json!({"serverName":"linear","detail":"toolsAndAuthOnly"}),
                Job::DiscoverLinear,
            ).await,
            state if connect => publish(statuses, Event::LinearFinished(Err(anyhow!(
                "{}",
                if state == LinearState::Disabled { "Linear is disabled in your Codex configuration." }
                else { "A custom server is already registered as linear. Its configuration was preserved." }
            )))),
            state => publish(statuses, Event::LinearStatus(Ok(state))),
        }
    }

    async fn begin_linear_login(&mut self) -> Result<()> {
        self.linear_login = LinearLogin {
            deadline: Some(Instant::now() + OAUTH_TIMEOUT),
            ..LinearLogin::default()
        };
        self.connection_request(
            "mcpServer/oauth/login",
            json!({"name":"linear","timeoutSecs":OAUTH_TIMEOUT.as_secs()}),
            Job::BeginLinearOauth,
        )
        .await
    }

    fn linear_authorization(&mut self, statuses: &Sender<Update>, result: &Value) -> Result<()> {
        let Some(url) = result["authorizationUrl"].as_str().and_then(super::safe_https_url) else {
            self.linear_login = LinearLogin::default();
            return publish(
                statuses,
                Event::LinearFinished(Err(anyhow!(
                    "Codex did not provide a valid Linear authorization URL."
                ))),
            );
        };
        self.linear_login.id = result["loginId"].as_str().map(str::to_owned);
        publish(statuses, Event::LinearAuthorization(url))?;
        if let Some(params) = self.linear_login.early.take() {
            self.linear_completed(statuses, &params)?;
        }
        Ok(())
    }

    fn linear_completed(&mut self, statuses: &Sender<Update>, params: &Value) -> Result<()> {
        if self.linear_login.deadline().is_none() {
            return Ok(());
        }
        if self.connections.values().any(|(job, _)| matches!(job, Job::BeginLinearOauth)) {
            self.linear_login.early = Some(params.clone());
            return Ok(());
        }
        if self.linear_login.id.as_deref() != params["loginId"].as_str() {
            return Ok(());
        }
        self.linear_login = LinearLogin::default();
        let result = if params["success"] == true {
            Ok(())
        } else {
            Err(anyhow!(
                "{}",
                params["error"].as_str().unwrap_or("Linear authorization did not complete.")
            ))
        };
        publish(statuses, Event::LinearFinished(result))
    }

    async fn run_connection_test(
        &mut self,
        statuses: &Sender<Update>,
        connector: HostedConnector,
        result: &Value,
    ) -> Result<()> {
        let Some(thread) = result["thread"]["id"].as_str() else {
            return publish(
                statuses,
                Event::TestFinished(
                    connector,
                    Err(anyhow!("Codex could not start a temporary connection test.")),
                ),
            );
        };
        let (tool, arguments) = connector.read_only_tool();
        self.connection_request(
            "mcpServer/tool/call",
            json!({"threadId":thread,"server":"codex_apps","tool":tool,"arguments":arguments}),
            Job::RunTest { connector, thread: thread.into() },
        )
        .await
    }

    async fn unsubscribe_test(&mut self, thread: &str) -> Result<()> {
        let id = self.next_id();
        self.send(json!({"id":id,"method":"thread/unsubscribe","params":{"threadId":thread}})).await
    }
}

fn publish(statuses: &Sender<Update>, event: Event) -> Result<()> {
    statuses.try_send(Update::Connection(event))?;
    Ok(())
}

fn read_runtime(result: &Value) -> Result<Vec<RuntimeApp>> {
    Ok(result["apps"]
        .as_array()
        .context("Codex did not return connector runtime status.")?
        .iter()
        .filter_map(|app| {
            Some(RuntimeApp {
                id: app["id"].as_str()?.into(),
                name: app["runtimeName"].as_str().map(str::to_owned),
                enabled: app["enabled"].as_bool()?,
                callable: app["callable"].as_bool()?,
            })
        })
        .collect())
}

fn linear_config_status(config: &Value) -> LinearState {
    if config.is_null() {
        return LinearState::Unconfigured;
    }
    if !matches!(
        config["url"].as_str(),
        Some(LINEAR_URL | "https://mcp.linear.app/mcp/readonly" | "https://mcp.linear.app/sse")
    ) {
        return LinearState::CustomServer;
    }
    if config["enabled"] == false { LinearState::Disabled } else { LinearState::NeedsLogin }
}

fn read_linear_status(result: &Value) -> LinearState {
    match result["data"][0]["authStatus"].as_str() {
        Some("oAuth" | "bearerToken") => LinearState::Ready,
        _ => LinearState::NeedsLogin,
    }
}

fn check_tool_result(result: &Value) -> Result<()> {
    anyhow::ensure!(result["content"].is_array(), "Codex did not return a tool result.");
    anyhow::ensure!(
        result["isError"] != true,
        "The provider rejected the read-only test. Check the connection and try again."
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{HostedConnector, LinearState, check_tool_result, linear_config_status};
    use serde_json::{Value, json};

    #[test]
    fn linear_setup_preserves_other_registrations() {
        assert!(linear_config_status(&Value::Null) == LinearState::Unconfigured);
        assert!(
            linear_config_status(&json!({"command":"other-server"})) == LinearState::CustomServer
        );
        assert!(
            linear_config_status(&json!({"url":"https://mcp.linear.app/mcp","enabled":false}))
                == LinearState::Disabled
        );
        assert!(
            linear_config_status(&json!({"url":"https://mcp.linear.app/mcp/readonly"}))
                == LinearState::NeedsLogin
        );
    }

    #[test]
    fn connector_test_uses_only_fixed_read_operations_and_checks_the_result() {
        let (slack, args) = HostedConnector::Slack.read_only_tool();
        assert_eq!(slack, "slack.slack_list_user_channels");
        assert_eq!(args["limit"], 1);
        assert_eq!(HostedConnector::Notion.read_only_tool().0, "notion.search");
        assert!(check_tool_result(&json!({"content":[]})).is_ok());
        assert!(check_tool_result(&json!({"content":[],"isError":true})).is_err());
        assert!(check_tool_result(&Value::Null).is_err());
    }
}
