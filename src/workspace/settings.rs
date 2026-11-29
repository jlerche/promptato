use gpui_kit::component::Disableable;
use gpui_kit::{Context, Div, FontWeight, SharedString, div, prelude::*, rgb};

use super::{Load, Page, SettingsTab, canvas, heading, nav_row, sidebar_note};
use crate::{
    Promptato,
    app_server::Action,
    button,
    chrome::{BORDER, MUTED},
    codex_profile::CodexProfile,
};

impl Promptato {
    pub(super) fn settings(
        &self,
        selected: SettingsTab,
        email: &str,
        plan: &str,
        cx: &Context<Self>,
    ) -> Div {
        let tabs = [
            SettingsTab::Account,
            SettingsTab::Connectors,
            SettingsTab::McpServers,
            SettingsTab::Browser,
            SettingsTab::Shortcuts,
        ]
        .map(|tab| {
            let label = tab.label();
            nav_row(label, tab == selected).w_auto().child(label).on_click(cx.listener(
                move |view, _, _, cx| {
                    view.workspace.page = Page::Settings(tab);
                    if tab == SettingsTab::Connectors && view.workspace.connectors.is_none() {
                        view.load_connectors(cx);
                    }
                    if tab == SettingsTab::McpServers && view.workspace.mcp_servers.is_none() {
                        view.load_mcp_servers(cx);
                    }
                    cx.notify();
                },
            ))
        });

        canvas()
            .child(div().flex_none().px_6().pt_5().pb_2().child(heading("Settings")))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .gap_2()
                    .flex_wrap()
                    .px_6()
                    .pb_3()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .children(tabs),
            )
            .child(match selected {
                SettingsTab::Account => self.account_settings(email, plan, cx),
                SettingsTab::Connectors => self.connectors(cx),
                SettingsTab::McpServers => self.mcp_servers(cx),
                SettingsTab::Browser => self.browser_settings(cx),
                SettingsTab::Shortcuts => crate::search_view::shortcut_settings(),
            })
    }

    fn load_connectors(&mut self, cx: &mut Context<Self>) {
        self.workspace.connectors = Some(if self.queue(Action::ListConnectors) {
            Load::Loading
        } else {
            Load::Failed("Could not request connectors. Try again.".into())
        });
        cx.notify();
    }

    #[expect(
        clippy::excessive_nesting,
        reason = "Existing callback and protocol branches stay together during lint adoption."
    )]
    #[expect(
        clippy::too_many_lines,
        reason = "Keep the existing control flow together while adopting the lint policy."
    )]
    fn connectors(&self, cx: &Context<Self>) -> Div {
        let refresh = button("refresh-connectors", "Refresh", false)
            .disabled(matches!(self.workspace.connectors, Some(Load::Loading)))
            .on_click(cx.listener(|view, _, _, cx| view.load_connectors(cx)));

        let mut content =
            div().id("connector-list").flex_1().min_h_0().overflow_y_scroll().px_6().py_4();
        match &self.workspace.connectors {
            None | Some(Load::Loading) => {
                content = content.child(sidebar_note("Loading connectors…"));
            }
            Some(Load::Failed(error)) => {
                content = content.child(div().text_sm().child(error.clone()));
            }
            Some(Load::Ready(entries)) if entries.is_empty() => {
                content = content
                    .child(sidebar_note("No connectors are available to this Codex profile."));
            }
            Some(Load::Ready(entries)) => {
                content = content.children(entries.iter().map(|entry| {
                    let state = if !entry.accessible && entry.install_url.is_some() {
                        "Available to connect"
                    } else if !entry.accessible {
                        "Unavailable"
                    } else if entry.enabled {
                        "Enabled"
                    } else {
                        "Disabled"
                    };
                    let install_url = entry.install_url.clone().filter(|_| !entry.accessible);
                    div()
                        .w_full()
                        .border_b_1()
                        .border_color(rgb(BORDER))
                        .py_3()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_3()
                                .child(
                                    div()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(entry.name.clone()),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_3()
                                        .child(div().text_xs().text_color(rgb(MUTED)).child(state))
                                        .when_some(install_url, |actions, link| {
                                            actions.child(
                                                button(
                                                    SharedString::from(format!(
                                                        "connect-{}",
                                                        entry.id
                                                    )),
                                                    "Connect",
                                                    false,
                                                )
                                                .on_click(move |_, _, cx| {
                                                    cx.open_url(link.as_str());
                                                }),
                                            )
                                        }),
                                ),
                        )
                        .when_some(entry.description.clone(), |row, description| {
                            row.child(
                                div().mt_1().text_sm().text_color(rgb(MUTED)).child(description),
                            )
                        })
                }));
            }
        }
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(div().flex_none().flex().justify_end().px_6().pt_3().child(refresh))
            .child(content)
    }

    fn browser_settings(&self, cx: &Context<Self>) -> Div {
        let (enabled, notice) = &self.workspace.browser_control;
        let next = !enabled;
        div().flex_1().flex().flex_col().gap_3().p_6()
            .child(heading("Browser control"))
            .child(sidebar_note("Codex uses your running Chrome if remote debugging is available. Otherwise it opens a separate Chrome profile."))
            .child(
                button("toggle-browser", if *enabled { "Turn off" } else { "Turn on" }, next)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if !view.queue(Action::BrowserEnabled(next)) {
                            view.workspace.browser_control.1 = Some("Could not change browser control.".into());
                            cx.notify();
                        }
                    })),
            )
            .when_some(notice.clone(), |view, notice| view.child(div().text_sm().child(notice)))
    }

    fn load_mcp_servers(&mut self, cx: &mut Context<Self>) {
        self.workspace.mcp_servers = Some(if self.queue(Action::ListMcpServers) {
            Load::Loading
        } else {
            Load::Failed("Could not request MCP servers. Try again.".into())
        });
        cx.notify();
    }

    #[expect(
        clippy::option_if_let_else,
        reason = "Explicit branches keep the existing state and UI choices readable."
    )]
    fn mcp_servers(&self, cx: &Context<Self>) -> Div {
        let refresh = button("refresh-mcp-servers", "Refresh", false)
            .disabled(matches!(self.workspace.mcp_servers, Some(Load::Loading)))
            .on_click(cx.listener(|view, _, _, cx| view.load_mcp_servers(cx)));
        let mut servers =
            div().id("mcp-server-list").flex_1().min_h_0().overflow_y_scroll().px_6().py_4();
        servers = match &self.workspace.mcp_servers {
            None | Some(Load::Loading) => servers.child(sidebar_note("Discovering MCP servers…")),
            Some(Load::Failed(error)) => servers.child(div().text_sm().child(error.clone())),
            Some(Load::Ready(items)) if items.is_empty() => {
                servers.child(sidebar_note("No MCP servers found in Promptato’s Codex profile."))
            }
            Some(Load::Ready(items)) => servers.children(items.iter().map(|server| {
                let tools = if let Some(error) = &server.tools_error {
                    format!("Tool discovery failed. {error}")
                } else if server.tools.is_empty() {
                    "No tools discovered".into()
                } else {
                    server.tools.join(", ")
                };
                div()
                    .py_3()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .gap_3()
                            .child(
                                div().font_weight(FontWeight::SEMIBOLD).child(server.name.clone()),
                            )
                            .child(div().text_xs().text_color(rgb(MUTED)).child(server.auth)),
                    )
                    .child(div().mt_1().text_sm().text_color(rgb(MUTED)).child(tools))
            })),
        };
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(div().flex_none().flex().justify_end().px_6().pt_3().child(refresh))
            .child(servers)
    }

    fn account_settings(&self, email: &str, plan: &str, cx: &Context<Self>) -> Div {
        div()
            .flex_1()
            .min_h_0()
            .p_6()
            .flex()
            .flex_col()
            .gap_2()
            .child(div().font_weight(FontWeight::SEMIBOLD).child("ChatGPT account"))
            .child(div().text_sm().child(email.to_owned()))
            .child(div().text_sm().text_color(rgb(MUTED)).child(format!("ChatGPT plan · {plan}")))
            .child(self.profile_picker(cx))
    }
    pub(crate) fn profile_picker(&self, cx: &Context<Self>) -> Div {
        let selected = self.window_preferences.codex_profile;
        let profiles = [CodexProfile::Normal, CodexProfile::Isolated].map(|profile| {
            button(profile.label(), profile.label(), profile == selected).on_click(cx.listener(
                move |view, _, _, cx| {
                    view.window_preferences.codex_profile = profile;
                    cx.notify();
                },
            ))
        });
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(div().text_sm().child("Codex profile"))
            .child(div().flex().flex_wrap().gap_2().children(profiles))
            .when(selected != self.active_profile, |section| {
                section.child(sidebar_note("Close and reopen Promptato to switch profiles."))
            })
    }
}
