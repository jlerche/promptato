use std::collections::HashMap;

use gpui_kit::{
    Context, Div, FontWeight, SharedString,
    component::{Disableable, scroll::ScrollableElement},
    div,
    prelude::*,
    rgb,
};
use url::Url;

use super::{Load, sidebar_note};
use crate::{
    Promptato,
    app_server::{
        Action, Connector,
        connections::{Event, HostedConnector, LinearState, Request, RuntimeApp},
    },
    button,
    chrome::{BORDER, MUTED},
};

#[derive(Default, PartialEq, Eq)]
enum RuntimeRefresh {
    #[default]
    Idle,
    Checking,
    CheckAgain,
}

#[derive(Default)]
pub(super) struct ConnectionPanel {
    catalog: Option<Load<Vec<Connector>>>,
    runtime: Option<Load<Vec<RuntimeApp>>>,
    linear: Option<Load<LinearState>>,
    tests: HashMap<HostedConnector, Load<()>>,
    catalog_loading: bool,
    runtime_refresh: RuntimeRefresh,
    linear_pending: bool,
    linear_notice: Option<String>,
    hosted_browser_open: bool,
}

impl Promptato {
    pub(super) fn open_connector_settings(&mut self, cx: &mut Context<Self>) {
        if self.workspace.connections.catalog.is_none() {
            self.refresh_catalog();
        }
        if self.workspace.connections.runtime.is_none() {
            self.refresh_runtime(false);
        }
        if self.workspace.connections.linear.is_none() {
            self.refresh_linear();
        }
        cx.notify();
    }

    pub(crate) fn refresh_connections_on_return(&mut self, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.workspace.connections.hosted_browser_open) {
            return;
        }
        self.refresh_runtime(true);
        self.refresh_catalog();
        cx.notify();
    }

    fn refresh_catalog(&mut self) {
        if !self.workspace.connections.catalog_loading {
            if self.queue(Action::Connection(Request::Catalog)) {
                self.workspace.connections.catalog_loading = true;
            } else {
                self.workspace.connections.catalog =
                    Some(Load::Failed("Could not request the connector catalog.".into()));
            }
        }
    }

    fn refresh_runtime(&mut self, refresh: bool) {
        if self.workspace.connections.runtime_refresh != RuntimeRefresh::Idle {
            if refresh {
                self.workspace.connections.runtime_refresh = RuntimeRefresh::CheckAgain;
            }
        } else if self.queue(Action::Connection(Request::Runtime { refresh })) {
            self.workspace.connections.runtime_refresh = RuntimeRefresh::Checking;
        } else {
            self.workspace.connections.runtime =
                Some(Load::Failed("Could not request connection status.".into()));
        }
    }

    fn refresh_linear(&mut self) {
        if !matches!(self.workspace.connections.linear, Some(Load::Loading)) {
            let value = self.queue(Action::Connection(Request::ReadLinear));
            self.workspace.connections.linear = Some(if value {
                Load::Loading
            } else {
                Load::Failed("Could not request Linear connection status.".into())
            });
        }
    }

    pub(super) fn apply_connection_event(&mut self, event: Event, cx: &Context<Self>) {
        match event {
            Event::Catalog(result) => {
                self.workspace.connections.catalog_loading = false;
                self.workspace.connections.catalog = Some(result.into());
            }
            Event::Runtime(result) => {
                let refresh = std::mem::take(&mut self.workspace.connections.runtime_refresh);
                self.workspace.connections.runtime = Some(result.into());
                if refresh == RuntimeRefresh::CheckAgain {
                    self.refresh_runtime(true);
                }
            }
            Event::LinearStatus(result) => self.workspace.connections.linear = Some(result.into()),
            Event::LinearAuthorization(url) => {
                self.workspace.connections.linear_notice =
                    Some("Finish authorizing Linear in your browser.".into());
                cx.open_url(url.as_str());
            }
            Event::LinearFinished(result) => {
                self.workspace.connections.linear_pending = false;
                self.workspace.connections.linear_notice = Some(match result {
                    Ok(()) => "Linear authorized.".into(),
                    Err(error) => format!("{error:#}"),
                });
                self.refresh_linear();
            }
            Event::TestFinished(connector, result) => {
                self.workspace.connections.tests.insert(connector, result.into());
            }
        }
    }

    fn connect_linear(&mut self, cx: &mut Context<Self>) {
        if self.workspace.connections.linear_pending {
            return;
        }
        self.workspace.connections.linear_pending =
            self.queue(Action::Connection(Request::ConnectLinear));
        self.workspace.connections.linear_notice =
            Some(if self.workspace.connections.linear_pending {
                "Starting Linear authorization…".into()
            } else {
                "Could not start Linear authorization.".into()
            });
        cx.notify();
    }

    fn test_connector(&mut self, connector: HostedConnector, cx: &mut Context<Self>) {
        let status = if self.queue(Action::Connection(Request::Test(connector))) {
            Load::Loading
        } else {
            Load::Failed("Could not start the read-only test.".into())
        };
        self.workspace.connections.tests.insert(connector, status);
        cx.notify();
    }

    fn open_hosted_connection(&mut self, url: &Url, cx: &mut Context<Self>) {
        self.workspace.connections.hosted_browser_open = true;
        cx.open_url(url.as_str());
        cx.notify();
    }

    pub(super) fn connectors(&self, cx: &Context<Self>) -> Div {
        let state = &self.workspace.connections;
        let refresh = button("refresh-connectors", "Refresh", false).on_click(cx.listener(
            |view, _, _, cx| {
                view.refresh_catalog();
                view.refresh_runtime(true);
                view.refresh_linear();
                cx.notify();
            },
        ));
        let catalog = match &state.catalog {
            Some(Load::Ready(entries)) => entries.as_slice(),
            _ => &[],
        };
        let rows = div()
            .id("connector-list")
            .flex_1()
            .min_h_0()
            .px_6()
            .py_4()
            .children([HostedConnector::Slack, HostedConnector::Notion].map(|connector| {
                let entry = catalog
                    .iter()
                    .find(|entry| HostedConnector::from_name(&entry.name) == Some(connector));
                self.hosted_connector_row(connector, entry, cx)
            }))
            .child(self.linear_row(cx))
            .children(
                catalog
                    .iter()
                    .filter(|entry| {
                        HostedConnector::from_name(&entry.name).is_none()
                            && !entry.name.eq_ignore_ascii_case("linear")
                    })
                    .map(|entry| Self::catalog_connector_row(entry, cx)),
            )
            .children(
                [
                    &state.catalog.as_ref().and_then(load_error),
                    &state.runtime.as_ref().and_then(load_error),
                ]
                .into_iter()
                .filter_map(|error| {
                    error.map(|error| div().mt_2().text_sm().child(error.to_owned()))
                }),
            )
            .overflow_y_scrollbar();
        let loading = state.catalog_loading || state.runtime_refresh != RuntimeRefresh::Idle;
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_2()
                    .px_6()
                    .pt_3()
                    .when(loading, |header| header.child(sidebar_note("Checking connections…")))
                    .when(state.hosted_browser_open, |header| {
                        header.child(sidebar_note("Finish connecting in your browser."))
                    })
                    .child(refresh),
            )
            .child(rows)
    }

    fn hosted_connector_row(
        &self,
        connector: HostedConnector,
        entry: Option<&Connector>,
        cx: &Context<Self>,
    ) -> Div {
        let state = &self.workspace.connections;
        let runtime = match &state.runtime {
            Some(Load::Ready(apps)) => apps.iter().find(|app| {
                entry.is_some_and(|entry| entry.id == app.id)
                    || app.name.as_deref().and_then(HostedConnector::from_name) == Some(connector)
            }),
            _ => None,
        };
        let callable = runtime.is_some_and(|app| app.callable);
        let test = state.tests.get(&connector);
        let failed = matches!(test, Some(Load::Failed(_)));
        let label = hosted_status(entry, runtime, state.runtime_refresh != RuntimeRefresh::Idle);
        let action = if failed || (runtime.is_some_and(|app| app.enabled) && !callable) {
            "Reconnect"
        } else if callable {
            "Manage connection"
        } else {
            "Connect"
        };
        let name = connector.name();
        connection_row(name, label)
            .when_some(entry.and_then(|entry| entry.install_url.clone()), |row, url| {
                row.child(button(format_id("connect", name), action, false).on_click(
                    cx.listener(move |view, _, _, cx| view.open_hosted_connection(&url, cx)),
                ))
            })
            .when(callable, |row| {
                row.child(
                    button(format_id("test", name), "Test connection", false)
                        .disabled(matches!(test, Some(Load::Loading)))
                        .on_click(
                            cx.listener(move |view, _, _, cx| view.test_connector(connector, cx)),
                        ),
                )
            })
            .children(test.map(test_status))
    }

    fn linear_row(&self, cx: &Context<Self>) -> Div {
        let state = &self.workspace.connections;
        let linear = match &state.linear {
            Some(Load::Ready(linear)) => Some(*linear),
            _ => None,
        };
        let status = match linear {
            Some(LinearState::Ready) => "Authorized · MCP",
            Some(LinearState::NeedsLogin) => "Sign-in required · MCP",
            Some(LinearState::Unconfigured) => "Available to connect · MCP",
            Some(LinearState::Disabled) => "Disabled in Codex configuration",
            Some(LinearState::CustomServer) => "Custom server configured",
            None => "Checking MCP configuration…",
        };
        let action = match linear {
            Some(LinearState::Ready | LinearState::NeedsLogin) => Some("Reconnect"),
            Some(LinearState::Unconfigured) => Some("Connect"),
            _ => None,
        };
        connection_row("Linear", status)
            .when_some(action, |row, action| {
                row.child(
                    button("connect-linear", action, false)
                        .disabled(state.linear_pending)
                        .on_click(cx.listener(|view, _, _, cx| view.connect_linear(cx))),
                )
            })
            .children(
                state
                    .linear_notice
                    .as_deref()
                    .or_else(|| state.linear.as_ref().and_then(load_error))
                    .map(|notice| div().text_sm().child(notice.to_owned())),
            )
    }

    fn catalog_connector_row(entry: &Connector, cx: &Context<Self>) -> Div {
        let status = match (entry.accessible, entry.enabled) {
            (true, true) => "Enabled",
            (true, false) => "Disabled",
            (false, _) if entry.install_url.is_some() => "Available to connect",
            _ => "Unavailable",
        };
        connection_row(&entry.name, status)
            .when_some(entry.install_url.clone(), |row, url| {
                let action = if entry.accessible { "Manage connection" } else { "Connect" };
                row.child(button(format_id("connect", &entry.id), action, false).on_click(
                    cx.listener(move |view, _, _, cx| view.open_hosted_connection(&url, cx)),
                ))
            })
            .children(
                entry
                    .description
                    .as_ref()
                    .map(|description| div().text_sm().child(description.clone())),
            )
    }
}

fn load_error<T>(load: &Load<T>) -> Option<&str> {
    if let Load::Failed(error) = load { Some(error) } else { None }
}

fn test_status(test: &Load<()>) -> Div {
    let status = match test {
        Load::Loading => "Running a read-only test…",
        Load::Ready(()) => "Read-only test passed.",
        Load::Failed(error) => error.as_str(),
    };
    div().text_sm().child(status.to_owned())
}

fn hosted_status(
    entry: Option<&Connector>,
    runtime: Option<&RuntimeApp>,
    loading: bool,
) -> &'static str {
    if runtime.is_some_and(|app| app.callable) {
        "Ready"
    } else if runtime.is_some_and(|app| !app.enabled)
        || entry.is_some_and(|item| item.accessible && !item.enabled)
    {
        "Disabled or restricted"
    } else if loading {
        "Checking…"
    } else if entry.is_some_and(|item| !item.accessible && item.install_url.is_some()) {
        "Available to connect"
    } else if entry.is_some_and(|item| item.install_url.is_some()) {
        "Authorization required or tools unavailable"
    } else {
        "Unavailable"
    }
}

fn format_id(action: &str, name: &str) -> SharedString {
    format!("{action}-{name}").into()
}

fn connection_row(name: &str, status: &'static str) -> Div {
    div()
        .w_full()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_2()
        .py_3()
        .border_b_1()
        .border_color(rgb(BORDER))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(div().font_weight(FontWeight::SEMIBOLD).child(name.to_owned()))
                .child(div().text_xs().text_color(rgb(MUTED)).child(status)),
        )
}
