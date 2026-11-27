use gpui::{Context, Div, FontWeight, SharedString, Stateful, div, prelude::*, px, rgb};

use crate::{
    Promptato,
    app_server::{Action, ChatMessage, ChatSummary, Status, Update},
    button,
    chrome::{ACCENT, BACKGROUND, BORDER, HOVER, MUTED, SURFACE, TEXT},
};

enum Page {
    Home,
    Chat {
        id: String,
        title: String,
        messages: Load<Vec<ChatMessage>>,
    },
    Account,
}

enum Load<T> {
    Loading,
    Ready(T),
    Failed(String),
}

pub struct Workspace {
    sidebar: bool,
    page: Page,
    chats: Load<Vec<ChatSummary>>,
}

impl Default for Workspace {
    fn default() -> Self {
        Self {
            sidebar: true,
            page: Page::Home,
            chats: Load::Loading,
        }
    }
}

impl Promptato {
    pub fn apply_update(&mut self, update: Update) {
        match update {
            Update::Account(status) => {
                if matches!(status, Status::SignedIn { .. }) {
                    self.load_chats();
                }
                self.status = status;
                self.code_copied = false;
            }
            Update::Chats(result) => self.workspace.chats = result.into(),
            Update::Conversation { id, result } => {
                if let Page::Chat {
                    id: selected,
                    messages,
                    ..
                } = &mut self.workspace.page
                    && *selected == id
                {
                    *messages = result.into();
                }
            }
        }
    }

    fn load_chats(&mut self) {
        self.workspace.chats = if self.queue(Action::ListChats) {
            Load::Loading
        } else {
            Load::Failed("Could not request recent chats.".into())
        };
    }

    fn open_chat(&mut self, id: String, title: String) {
        let messages = if self.queue(Action::ReadChat(id.clone())) {
            Load::Loading
        } else {
            Load::Failed("Could not request this chat.".into())
        };
        self.workspace.page = Page::Chat {
            id,
            title,
            messages,
        };
    }

    pub fn sidebar_toggle(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        div()
            .id("toggle-sidebar")
            .flex()
            .items_center()
            .justify_center()
            .h(px(28.))
            .w(px(32.))
            .ml_2()
            .rounded_md()
            .cursor_pointer()
            .hover(|style| style.bg(rgb(HOVER)))
            .child(
                div()
                    .flex()
                    .w(px(14.))
                    .h(px(12.))
                    .border_1()
                    .border_color(rgb(MUTED))
                    .rounded_sm()
                    .overflow_hidden()
                    .child(
                        div()
                            .w(px(4.))
                            .h_full()
                            .border_r_1()
                            .border_color(rgb(MUTED))
                            .when(self.workspace.sidebar, |rail| rail.bg(rgb(BORDER))),
                    ),
            )
            .on_click(cx.listener(|view, _, _, cx| {
                view.dismiss_menu(cx);
                view.workspace.sidebar = !view.workspace.sidebar;
                cx.notify();
            }))
    }

    pub fn workspace(&self, email: &str, plan: &str, cx: &mut Context<Self>) -> Div {
        div()
            .size_full()
            .min_w_0()
            .flex()
            .when(self.workspace.sidebar, |layout| {
                layout.child(self.sidebar(cx))
            })
            .child(match &self.workspace.page {
                Page::Home => self.home(cx),
                Page::Chat {
                    id,
                    title,
                    messages,
                } => self.conversation(id, title, messages, cx),
                Page::Account => self.account(email, plan),
            })
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> Div {
        let home = nav_row("workspace-home", matches!(self.workspace.page, Page::Home))
            .font_weight(FontWeight::SEMIBOLD)
            .child("Workspace")
            .on_click(cx.listener(|view, _, _, cx| {
                view.workspace.page = Page::Home;
                cx.notify();
            }));
        let mut chats = div()
            .id("recent-chats")
            .w_full()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_2()
            .pb_2();
        match &self.workspace.chats {
            Load::Ready(items) if !items.is_empty() => {
                for chat in items {
                    let selected =
                        matches!(&self.workspace.page, Page::Chat { id, .. } if *id == chat.id);
                    let id = chat.id.clone();
                    let title = chat.title.clone();
                    chats = chats.child(
                        nav_row(SharedString::from(format!("chat-{}", chat.id)), selected)
                            .truncate()
                            .child(chat.title.clone())
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.open_chat(id.clone(), title.clone());
                                cx.notify();
                            })),
                    );
                }
            }
            Load::Ready(_) => chats = chats.child(sidebar_note("No recent chats")),
            Load::Loading => chats = chats.child(sidebar_note("Loading…")),
            Load::Failed(_) => {
                chats = chats.child(
                    nav_row("retry-recent-chats", false)
                        .child("Retry loading chats")
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.load_chats();
                            cx.notify();
                        })),
                );
            }
        }
        let account = nav_row(
            "workspace-account",
            matches!(self.workspace.page, Page::Account),
        )
        .flex()
        .items_center()
        .gap_2()
        .child(
            div()
                .size(px(18.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(rgb(ACCENT))
                .text_color(rgb(SURFACE))
                .text_xs()
                .child("P"),
        )
        .child("Account")
        .on_click(cx.listener(|view, _, _, cx| {
            view.workspace.page = Page::Account;
            cx.notify();
        }));

        div()
            .w(px(208.))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .border_r_1()
            .border_color(rgb(BORDER))
            .bg(rgb(BACKGROUND))
            .pt_3()
            .child(div().w_full().px_2().child(home))
            .child(
                div()
                    .px_4()
                    .pt_5()
                    .pb_2()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(MUTED))
                    .child("Recent chats"),
            )
            .child(chats)
            .child(
                div()
                    .w_full()
                    .border_t_1()
                    .border_color(rgb(BORDER))
                    .p_2()
                    .child(account),
            )
    }

    fn home(&self, cx: &mut Context<Self>) -> Div {
        let description = match &self.workspace.chats {
            Load::Loading => "Loading recent chats…",
            Load::Ready(items) if items.is_empty() => "No recent chats in this Promptato profile.",
            Load::Ready(_) => "Select a recent chat to continue reading.",
            Load::Failed(_) => "Recent chats could not be loaded.",
        };
        let show_chats = !self.workspace.sidebar
            && matches!(&self.workspace.chats, Load::Ready(items) if !items.is_empty());
        canvas().items_center().justify_center().p_6().child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .text_center()
                .gap_3()
                .child(heading("Workspace"))
                .child(div().text_sm().text_color(rgb(MUTED)).child(description))
                .when(show_chats, |content| {
                    content.child(
                        button("show-recent-chats", "Show recent chats", false).on_click(
                            cx.listener(|view, _, _, cx| {
                                view.workspace.sidebar = true;
                                cx.notify();
                            }),
                        ),
                    )
                })
                .when(matches!(self.workspace.chats, Load::Failed(_)), |content| {
                    content.child(button("reload-chats", "Retry", false).on_click(cx.listener(
                        |view, _, _, cx| {
                            view.load_chats();
                            cx.notify();
                        },
                    )))
                }),
        )
    }

    fn account(&self, email: &str, plan: &str) -> Div {
        canvas().items_center().justify_center().p_6().child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .text_center()
                .gap_2()
                .child(heading("ChatGPT account"))
                .child(div().text_sm().child(email.to_owned()))
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(MUTED))
                        .child(format!("ChatGPT plan · {plan}")),
                ),
        )
    }

    fn conversation(
        &self,
        id: &str,
        title: &str,
        messages: &Load<Vec<ChatMessage>>,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut body = div().w_full().max_w(px(680.)).flex().flex_col().gap_5();
        body = match messages {
            Load::Loading => body.child("Loading chat…"),
            Load::Ready(messages) if messages.is_empty() => {
                body.child("This chat has no text messages.")
            }
            Load::Ready(messages) => body.children(messages.iter().map(|message| {
                div()
                    .flex()
                    .when(message.from_user, |row| row.justify_end())
                    .child(
                        div()
                            .min_w_0()
                            .text_sm()
                            .line_height(px(22.))
                            .when(message.from_user, |bubble| {
                                bubble
                                    .max_w(gpui::relative(0.82))
                                    .rounded_lg()
                                    .bg(rgb(HOVER))
                                    .px_4()
                                    .py_2()
                            })
                            .child(message.text.clone()),
                    )
            })),
            Load::Failed(error) => {
                let id = id.to_owned();
                let title = title.to_owned();
                body.items_start().child(error.clone()).child(
                    button("retry-chat", "Retry", false).on_click(cx.listener(
                        move |view, _, _, cx| {
                            view.open_chat(id.clone(), title.clone());
                            cx.notify();
                        },
                    )),
                )
            }
        };

        canvas()
            .child(
                div()
                    .w_full()
                    .flex_none()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .px_5()
                    .py_3()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .truncate()
                    .child(title.to_owned()),
            )
            .child(
                div()
                    .id(SharedString::from(format!("transcript-{id}")))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_6()
                    .py_5()
                    .child(div().w_full().flex().justify_center().child(body)),
            )
    }
}

impl<T> From<anyhow::Result<T>> for Load<T> {
    fn from(result: anyhow::Result<T>) -> Self {
        match result {
            Ok(value) => Self::Ready(value),
            Err(error) => Self::Failed(error.to_string()),
        }
    }
}

fn canvas() -> Div {
    div()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .h_full()
        .flex()
        .flex_col()
        .bg(rgb(SURFACE))
}

fn heading(label: &'static str) -> Div {
    div()
        .text_2xl()
        .font_weight(FontWeight::SEMIBOLD)
        .child(label)
}

fn nav_row(id: impl Into<gpui::ElementId>, selected: bool) -> Stateful<Div> {
    div()
        .id(id)
        .w_full()
        .rounded_md()
        .px_2()
        .py_2()
        .text_sm()
        .text_color(rgb(TEXT))
        .cursor_pointer()
        .hover(|style| style.bg(rgb(HOVER)))
        .when(selected, |row| row.bg(rgb(HOVER)))
}

fn sidebar_note(message: &'static str) -> Div {
    div()
        .px_2()
        .py_2()
        .text_sm()
        .text_color(rgb(MUTED))
        .child(message)
}
