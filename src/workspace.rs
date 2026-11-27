use std::{cell::Cell, rc::Rc};

use gpui_kit::component::{Disableable, input::Textarea};
use gpui_kit::{
    AnyElement, Context, Div, Entity, FontWeight, Pixels, ScrollHandle, SharedString, Stateful,
    Window, canvas as paint_canvas, div, prelude::*, px, rgb,
};

use crate::{
    Promptato,
    app_server::{Action, ChatMessage, ChatSummary, Status, StreamChange, Update},
    button,
    chrome::{ACCENT, BACKGROUND, BORDER, HOVER, MUTED, SURFACE, TEXT},
};

enum Page {
    Home,
    Chat {
        id: Option<String>,
        title: String,
        messages: Load<Vec<Entity<CompletedMessage>>>,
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
    live: Option<Entity<LiveReply>>,
    stopping: bool,
    notice: Option<String>,
    scroll: ScrollHandle,
}

impl Default for Workspace {
    fn default() -> Self {
        Self {
            sidebar: true,
            page: Page::Home,
            chats: Load::Loading,
            live: None,
            stopping: false,
            notice: None,
            scroll: ScrollHandle::new(),
        }
    }
}

impl Promptato {
    pub fn apply_update(&mut self, update: Update, window: &mut Window, cx: &mut Context<Self>) {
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
                    && selected.as_deref() == Some(&id)
                {
                    *messages = result
                        .map(|messages| {
                            messages
                                .into_iter()
                                .map(|message| cx.new(|_| CompletedMessage::new(message)))
                                .collect()
                        })
                        .into();
                }
            }
            Update::ThreadReady(id) => {
                if let Page::Chat { id: selected, .. } = &mut self.workspace.page {
                    *selected = Some(id);
                }
            }
            Update::FrameNeeded(frame) => {
                let actions = self.actions.clone();
                window.on_next_frame(move |window, cx| {
                    if let Some(actions) = actions {
                        window
                            .spawn(cx, async move |_| {
                                let _ = actions.send(Action::Frame(frame)).await;
                            })
                            .detach();
                    }
                });
                return;
            }
            Update::Stream(changes) => {
                self.apply_stream(changes, cx);
                return;
            }
            Update::TurnEnded { tail, notice } => {
                self.apply_stream(tail, cx);
                self.finish_reply(None, cx);
                self.workspace.live = None;
                self.workspace.notice = notice;
                self.workspace.stopping = false;
                self.load_chats();
            }
            Update::StopFailed => {
                self.workspace.stopping = false;
                self.workspace.notice = Some("Could not stop the turn. Try again.".into());
            }
        }
        cx.notify();
    }

    fn apply_stream(&mut self, changes: Vec<StreamChange>, cx: &mut Context<Self>) {
        if self.workspace.live.is_none() {
            return;
        }
        let scroll = &self.workspace.scroll;
        if scroll.offset().y + scroll.max_offset().y >= -px(24.) {
            scroll.scroll_to_bottom();
        }
        for change in changes {
            match change {
                StreamChange::Append(delta) => {
                    if let Some(live) = &self.workspace.live {
                        live.update(cx, |reply, cx| {
                            reply.text.push_str(&delta);
                            cx.notify();
                        });
                    }
                }
                StreamChange::Complete(text) => {
                    self.finish_reply(text, cx);
                    self.workspace.live = Some(cx.new(|_| LiveReply {
                        text: String::new(),
                    }));
                    cx.notify();
                }
            }
        }
    }

    fn finish_reply(&mut self, text: Option<String>, cx: &mut Context<Self>) {
        if let Some(live) = &self.workspace.live
            && let Page::Chat {
                messages: Load::Ready(messages),
                ..
            } = &mut self.workspace.page
        {
            let text = text.unwrap_or_else(|| live.read(cx).text.clone());
            if !text.is_empty() {
                messages.push(cx.new(|_| {
                    CompletedMessage::new(ChatMessage {
                        from_user: false,
                        text,
                    })
                }));
            }
        }
    }

    pub fn submit_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.status, Status::SignedIn { .. }) || self.workspace.live.is_some() {
            return;
        }
        let thread = match &self.workspace.page {
            Page::Home => None,
            Page::Chat {
                id,
                messages: Load::Ready(_),
                ..
            } => id.clone(),
            _ => return,
        };
        let draft = self.composer.read(cx).value();
        let text = draft.trim();
        if text.is_empty() {
            return;
        }
        if !self.queue(Action::SendPrompt {
            thread,
            text: text.into(),
        }) {
            self.workspace.notice = Some("Could not send the prompt. Try again.".into());
            cx.notify();
            return;
        }
        if matches!(self.workspace.page, Page::Home) {
            self.workspace.page = Page::Chat {
                id: None,
                title: text.chars().take(64).collect(),
                messages: Load::Ready(Vec::new()),
            };
        }
        if let Page::Chat {
            messages: Load::Ready(messages),
            ..
        } = &mut self.workspace.page
        {
            messages.push(cx.new(|_| {
                CompletedMessage::new(ChatMessage {
                    from_user: true,
                    text: text.into(),
                })
            }));
        }
        self.workspace.notice = None;
        self.workspace.live = Some(cx.new(|_| LiveReply {
            text: String::new(),
        }));
        self.workspace.scroll.scroll_to_bottom();
        self.composer
            .update(cx, |input, cx| input.set_value("", window, cx));
        cx.notify();
    }

    fn new_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace.live.is_none() {
            self.workspace.page = Page::Home;
            self.workspace.notice = None;
            self.composer
                .update(cx, |input, cx| input.set_value("", window, cx));
            cx.focus_view(&self.composer, window);
            cx.notify();
        }
    }

    fn composer(&self, ready: bool, cx: &mut Context<Self>) -> Div {
        let running = self.workspace.live.is_some();
        let has_text = !self.composer.read(cx).value().trim().is_empty();
        let action = if running {
            button(
                "stop-turn",
                if self.workspace.stopping {
                    "Stopping…"
                } else {
                    "Stop"
                },
                false,
            )
            .disabled(self.workspace.stopping)
            .on_click(cx.listener(|view, _, _, cx| {
                if !view.workspace.stopping && view.queue(Action::StopTurn) {
                    view.workspace.stopping = true;
                    cx.notify();
                }
            }))
        } else {
            button("send-prompt", "Send", true)
                .disabled(!ready || !has_text)
                .on_click(cx.listener(|view, _, window, cx| view.submit_prompt(window, cx)))
        };

        div()
            .w_full()
            .max_w(px(680.))
            .flex()
            .flex_col()
            .gap_2()
            .when_some(self.workspace.notice.clone(), |composer, notice| {
                composer.child(div().text_sm().text_color(rgb(MUTED)).child(notice))
            })
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_end()
                    .gap_2()
                    .p_2()
                    .rounded_lg()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .child(
                        div().flex_1().min_w_0().child(
                            Textarea::new(&self.composer)
                                .appearance(false)
                                .disabled(running || !ready),
                        ),
                    )
                    .child(action),
            )
    }

    fn load_chats(&mut self) {
        self.workspace.chats = if self.queue(Action::ListChats) {
            Load::Loading
        } else {
            Load::Failed("Could not request recent chats.".into())
        };
    }

    fn open_chat(&mut self, id: String, title: String) {
        if self.workspace.live.is_some() {
            return;
        }
        self.workspace.notice = None;
        self.workspace.scroll = ScrollHandle::new();
        let messages = if self.queue(Action::ReadChat(id.clone())) {
            Load::Loading
        } else {
            Load::Failed("Could not request this chat.".into())
        };
        self.workspace.page = Page::Chat {
            id: Some(id),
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

    pub fn workspace(
        &self,
        email: &str,
        plan: &str,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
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
                } => self.conversation(id.as_deref(), title, messages, window, cx),
                Page::Account => self.account(email, plan),
            })
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> Div {
        let home = nav_row("workspace-home", matches!(self.workspace.page, Page::Home))
            .font_weight(FontWeight::SEMIBOLD)
            .child("New chat")
            .on_click(cx.listener(|view, _, window, cx| view.new_chat(window, cx)));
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
                    let selected = matches!(&self.workspace.page, Page::Chat { id, .. } if id.as_deref() == Some(&chat.id));
                    let id = chat.id.clone();
                    let title = chat.title.clone();
                    chats = chats.child(
                        nav_row(SharedString::from(format!("chat-{}", chat.id)), selected)
                            .truncate()
                            .child(chat.title.clone())
                            .on_click(cx.listener(move |view, _, window, cx| {
                                if view.workspace.live.is_none() {
                                    view.composer
                                        .update(cx, |input, cx| input.set_value("", window, cx));
                                    view.open_chat(id.clone(), title.clone());
                                    cx.notify();
                                }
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
                            if view.workspace.live.is_none() {
                                view.load_chats();
                                cx.notify();
                            }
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
        canvas()
            .items_center()
            .justify_center()
            .p_6()
            .gap_5()
            .child(heading("What are we working on?"))
            .child(self.composer(true, cx))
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
        id: Option<&str>,
        title: &str,
        messages: &Load<Vec<Entity<CompletedMessage>>>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut body = div().w_full().max_w(px(680.)).flex().flex_col().gap_5();
        body = match messages {
            Load::Loading => body.child("Loading chat…"),
            Load::Ready(messages) if messages.is_empty() => {
                body.child("This chat has no text messages.")
            }
            Load::Ready(messages) => {
                let layout = (window.viewport_size().width, self.workspace.sidebar);
                body.children(
                    messages
                        .iter()
                        .map(|message| CompletedMessage::element(message, layout, cx)),
                )
            }
            Load::Failed(error) => {
                let id = id.map(str::to_owned);
                let title = title.to_owned();
                body.items_start().child(error.clone()).child(
                    button("retry-chat", "Retry", false).on_click(cx.listener(
                        move |view, _, _, cx| {
                            if let Some(id) = &id {
                                view.open_chat(id.clone(), title.clone());
                                cx.notify();
                            }
                        },
                    )),
                )
            }
        };

        if let Some(live) = &self.workspace.live {
            body = body.child(live.clone());
        }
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
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(div().min_w_0().truncate().child(title.to_owned()))
                    .when(
                        !self.workspace.sidebar && self.workspace.live.is_none(),
                        |header| {
                            header.child(button("new-chat-header", "New chat", false).on_click(
                                cx.listener(|view, _, window, cx| view.new_chat(window, cx)),
                            ))
                        },
                    ),
            )
            .child(
                div()
                    .id(SharedString::from(format!(
                        "transcript-{}",
                        id.unwrap_or("draft")
                    )))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.workspace.scroll)
                    .px_6()
                    .py_5()
                    .child(div().w_full().flex().justify_center().child(body)),
            )
            .child(
                div()
                    .flex_none()
                    .w_full()
                    .flex()
                    .justify_center()
                    .px_6()
                    .pb_4()
                    .child(self.composer(matches!(messages, Load::Ready(_)), cx)),
            )
    }
}

type MessageLayout = (Pixels, bool);

struct CompletedMessage {
    from_user: bool,
    text: SharedString,
    layout: Cell<MessageLayout>,
    measured: Rc<Cell<Option<(MessageLayout, Pixels)>>>,
}

impl CompletedMessage {
    fn new(message: ChatMessage) -> Self {
        Self {
            from_user: message.from_user,
            text: message.text.into(),
            layout: Cell::new((px(0.), false)),
            measured: Rc::default(),
        }
    }

    fn element(
        message: &Entity<Self>,
        layout: MessageLayout,
        cx: &Context<Promptato>,
    ) -> AnyElement {
        let state = message.read(cx);
        state.layout.set(layout);
        if let Some((measured_layout, height)) = state.measured.get()
            && measured_layout == layout
        {
            let style = div().w_full().h(height).style().clone();
            return message.clone().cached(style).into_any_element();
        }
        message.clone().into_any_element()
    }
}

impl Render for CompletedMessage {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let layout = self.layout.get();
        let measured = self.measured.clone();
        // A completed block keeps its measured height until the transcript width changes.
        message_block(self.from_user, self.text.clone())
            .relative()
            .w_full()
            .child(
                paint_canvas(
                    move |bounds, _, _| measured.set(Some((layout, bounds.size.height))),
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
    }
}

struct LiveReply {
    text: String,
}

impl Render for LiveReply {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        if self.text.is_empty() {
            div()
                .text_sm()
                .text_color(rgb(MUTED))
                .child("Codex is working…")
        } else {
            message_block(false, self.text.clone().into())
        }
    }
}

fn message_block(from_user: bool, text: SharedString) -> Div {
    div().flex().when(from_user, |row| row.justify_end()).child(
        div()
            .min_w_0()
            .text_sm()
            .line_height(px(22.))
            .when(from_user, |bubble| {
                bubble
                    .max_w(gpui_kit::relative(0.82))
                    .rounded_lg()
                    .bg(rgb(HOVER))
                    .px_4()
                    .py_2()
            })
            .child(text),
    )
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

fn nav_row(id: impl Into<gpui_kit::ElementId>, selected: bool) -> Stateful<Div> {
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
