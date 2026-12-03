use std::time::Duration;

use gpui_kit::component::{
    Disableable,
    input::{Input, InputEvent, InputState},
};
use gpui_kit::{
    App, Context, Div, Entity, FontWeight, KeyBinding, ScrollHandle, Task, Window, deferred, div,
    prelude::*, px, rgb, rgba,
};

use crate::{
    Promptato,
    app_server::{Action, Status},
    button,
    chat_search::{Hit, Request, Response},
    chrome::{BORDER, HOVER, MUTED, SURFACE},
};

gpui_kit::actions!(
    promptato,
    [
        #[derive(Eq)]
        OpenSearch,
        #[derive(Eq)]
        NewChat,
        #[derive(Eq)]
        ToggleSidebar,
        #[derive(Eq)]
        OpenSettings,
        #[derive(Eq)]
        CloseWindow,
        #[derive(Eq)]
        FocusComposer,
        #[derive(Eq)]
        StopTurn,
        #[derive(Eq)]
        ToggleChanges,
        #[derive(Eq)]
        CloseSearch,
        #[derive(Eq)]
        NextResult,
        #[derive(Eq)]
        PreviousResult,
        #[derive(Eq)]
        OpenResult,
        #[derive(Eq)]
        AcceptPrediction,
        #[derive(Eq)]
        DismissPrediction,
    ]
);

pub fn bind_keys(cx: &mut App) {
    let [search, new_chat, sidebar, settings, close, changes, composer] =
        if cfg!(target_os = "macos") {
            ["cmd-k", "cmd-n", "cmd-b", "cmd-,", "cmd-w", "cmd-shift-d", "cmd-l"]
        } else {
            ["ctrl-k", "ctrl-n", "ctrl-b", "ctrl-,", "ctrl-w", "ctrl-shift-d", "ctrl-l"]
        };
    cx.bind_keys([
        KeyBinding::new(search, OpenSearch, None),
        KeyBinding::new(new_chat, NewChat, None),
        KeyBinding::new(sidebar, ToggleSidebar, None),
        KeyBinding::new(settings, OpenSettings, None),
        KeyBinding::new(close, CloseWindow, None),
        KeyBinding::new(changes, ToggleChanges, None),
        KeyBinding::new(composer, FocusComposer, None),
        KeyBinding::new("shift-escape", StopTurn, None),
        KeyBinding::new("escape", CloseSearch, Some("ChatSearch")),
        KeyBinding::new("down", NextResult, Some("ChatSearch")),
        KeyBinding::new("up", PreviousResult, Some("ChatSearch")),
        KeyBinding::new("enter", OpenResult, Some("ChatSearch")),
        KeyBinding::new("tab", AcceptPrediction, Some("ComposerPrediction")),
        KeyBinding::new("escape", DismissPrediction, Some("ComposerPrediction")),
    ]);
}

pub struct SearchView {
    pub open: bool,
    input: Entity<InputState>,
    token: u64,
    query: String,
    archived: bool,
    content: Vec<Hit>,
    titles: Vec<Hit>,
    selected: usize,
    cursor: Option<String>,
    loading: bool,
    error: Option<String>,
    pending: Option<Hit>,
    debounce: Option<Task<()>>,
    scroll: ScrollHandle,
    previous_focus: Option<gpui_kit::FocusHandle>,
}

impl SearchView {
    pub fn new(window: &mut Window, cx: &mut Context<Promptato>) -> Self {
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search chat text and titles"));
        cx.subscribe_in(&input, window, |view, _, event, window, cx| match event {
            InputEvent::Change => view.search_changed(cx),
            InputEvent::PressEnter { .. } => view.open_selected_hit(window, cx),
            _ => {}
        })
        .detach();
        Self {
            open: false,
            input,
            token: 0,
            query: String::new(),
            archived: false,
            content: Vec::new(),
            titles: Vec::new(),
            selected: 0,
            cursor: None,
            loading: false,
            error: None,
            pending: None,
            debounce: None,
            scroll: ScrollHandle::new(),
            previous_focus: None,
        }
    }

    fn results(&self) -> impl Iterator<Item = &Hit> {
        self.content.iter().chain(self.titles.iter().filter(|title| {
            !self
                .content
                .iter()
                .any(|hit| hit.provider.id == title.provider.id && hit.id == title.id)
        }))
    }
}

impl Promptato {
    pub fn show_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.status, Status::SignedIn { .. }) || self.closing {
            return;
        }
        self.dismiss_menu(cx);
        if !self.search.open {
            self.search.previous_focus = window.focused(cx);
            self.search.open = true;
            self.search_changed(cx);
        }
        cx.focus_view(&self.search.input, window);
        cx.notify();
    }

    pub fn close_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.search.open {
            self.search.open = false;
            self.search.debounce = None;
            self.search.pending = None;
            self.search.token += 1;
            let _ = self.queue(Action::Search(Request::Cancel));
            let previous = self.search.previous_focus.take();
            window.focus(previous.as_ref().unwrap_or(&self.focus), cx);
            cx.notify();
        }
    }

    #[expect(
        clippy::excessive_nesting,
        reason = "Existing callback and protocol branches stay together during lint adoption."
    )]
    fn search_changed(&mut self, cx: &mut Context<Self>) {
        if !self.search.open {
            return;
        }
        let search = &mut self.search;
        search.debounce = None;
        search.token += 1;
        search.input.read(cx).value().trim().clone_into(&mut search.query);
        search.content.clear();
        search.titles.clear();
        search.selected = 0;
        search.cursor = None;
        search.loading = !search.query.is_empty();
        search.error = None;
        search.pending = None;
        search.scroll = ScrollHandle::new();
        if search.loading {
            let token = search.token;
            search.debounce = Some(cx.spawn(async move |view, cx| {
                async_io::Timer::after(Duration::from_millis(140)).await;
                let _ = view.update(cx, |view, cx| {
                    if view.search.open && view.search.token == token {
                        view.request_search_page(None, cx);
                    }
                });
            }));
        } else {
            let _ = self.queue(Action::Search(Request::Cancel));
        }
        cx.notify();
    }

    fn request_search_page(&mut self, cursor: Option<String>, cx: &mut Context<Self>) {
        let request = Request::Results {
            token: self.search.token,
            query: self.search.query.clone(),
            cursor,
            archived: self.search.archived,
        };
        self.search.error = None;
        self.search.loading = self.queue(Action::Search(request));
        if !self.search.loading {
            self.search.error = Some("Could not start search. Try again.".into());
        }
        cx.notify();
    }

    pub fn apply_search(
        &mut self,
        response: Response,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.search.open {
            return;
        }
        match response {
            Response::Content { token, hits, next_cursor, append, error }
                if self.search.token == token =>
            {
                if !append {
                    self.search.content.clear();
                }
                for hit in hits {
                    if !self.search.content.iter().any(|existing| {
                        existing.provider.id == hit.provider.id && existing.id == hit.id
                    }) {
                        self.search.content.push(hit);
                    }
                }
                self.search.cursor = next_cursor;
                self.search.error = error;
                self.search.loading = false;
                let count = self.search.results().count();
                self.search.selected = self.search.selected.min(count.saturating_sub(1));
            }
            Response::Titles { token, hits } if self.search.token == token => {
                self.search.titles = hits;
            }
            Response::Occurrence { token, item_id } if self.search.token == token => {
                if let Some(hit) = self.search.pending.take() {
                    self.close_search(window, cx);
                    self.open_search_hit(hit, item_id, window, cx);
                }
            }
            _ => return,
        }
        cx.notify();
    }

    pub fn move_search_selection(&mut self, step: isize, cx: &mut Context<Self>) {
        let count = self.search.results().count();
        if count == 0 {
            return;
        }
        self.search.selected = self.search.selected.saturating_add_signed(step).min(count - 1);
        self.search.scroll.scroll_to_item(self.search.selected);
        cx.notify();
    }

    pub fn open_selected_hit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.search.open {
            let hit = self.search.results().nth(self.search.selected).cloned();
            if let Some(hit) = hit {
                self.choose_hit(hit, window, cx);
            }
        }
    }

    fn choose_hit(&mut self, hit: Hit, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_open_search_hit() {
            self.search.error =
                Some("Finish or stop the current turn before opening another chat.".into());
            cx.notify();
            return;
        }
        if self.search.pending.is_some() {
            return;
        }
        if hit.snippet.is_none() {
            self.close_search(window, cx);
            self.open_search_hit(hit, None, window, cx);
        } else if self.queue(Action::Search(Request::Occurrence {
            token: self.search.token,
            thread: hit.id.clone(),
            query: self.search.query.clone(),
        })) {
            self.search.pending = Some(hit);
            cx.notify();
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
    pub fn search_overlay(&self, cx: &Context<Self>) -> impl IntoElement {
        let mut hits = div()
            .id("chat-search-results")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.search.scroll);
        for (index, hit) in self.search.results().enumerate() {
            let selected = self.search.selected == index;
            let target = hit.clone();
            let project = hit.cwd.as_deref().map(|path| {
                path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned()
            });
            hits = hits.child(
                div()
                    .id(("chat-search-hit", index))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_2()
                    .rounded_md()
                    .cursor_pointer()
                    .when(selected, |row| row.bg(rgb(HOVER)))
                    .hover(|row| row.bg(rgb(HOVER)))
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(hit.title.clone()),
                            )
                            .child(hit.provider.tag())
                            .when_some(project, |row, project| {
                                row.child(div().text_xs().text_color(rgb(MUTED)).child(project))
                            }),
                    )
                    .when_some(hit.snippet.clone(), |row, snippet| {
                        row.child(div().text_sm().text_color(rgb(MUTED)).child(snippet))
                    })
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.choose_hit(target.clone(), window, cx);
                    })),
            );
        }
        let status = if let Some(error) = &self.search.error {
            Some(error.as_str())
        } else if self.search.loading {
            Some("Searching…")
        } else if self.search.query.is_empty() {
            Some("Search your saved chats.")
        } else if self.search.results().next().is_none() {
            Some("No matching chats.")
        } else {
            None
        };
        deferred(
            div()
                .absolute()
                .inset_0()
                .bg(rgba(0x00_00_00_55))
                .occlude()
                .flex()
                .justify_center()
                .items_start()
                .pt_10()
                .px_4()
                .pb_4()
                .child(
                    div()
                        .id("chat-search")
                        .occlude()
                        .key_context("ChatSearch")
                        .w_full()
                        .max_w(px(640.))
                        .max_h_full()
                        .h(px(480.))
                        .flex()
                        .flex_col()
                        .gap_3()
                        .p_4()
                        .rounded_lg()
                        .border_1()
                        .border_color(rgb(BORDER))
                        .bg(rgb(SURFACE))
                        .shadow_lg()
                        .on_action(cx.listener(|view, _: &CloseSearch, window, cx| {
                            view.close_search(window, cx);
                        }))
                        .on_action(cx.listener(|view, _: &NextResult, _, cx| {
                            view.move_search_selection(1, cx);
                        }))
                        .on_action(cx.listener(|view, _: &PreviousResult, _, cx| {
                            view.move_search_selection(-1, cx);
                        }))
                        .on_action(cx.listener(|view, _: &OpenResult, window, cx| {
                            view.open_selected_hit(window, cx);
                        }))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div().font_weight(FontWeight::SEMIBOLD).child("Search chats"),
                                )
                                .child(button("close-chat-search", "Close", false).on_click(
                                    cx.listener(|view, _, window, cx| {
                                        view.close_search(window, cx);
                                    }),
                                )),
                        )
                        .child(Input::new(&self.search.input))
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .child(
                                    button("search-active", "Active", !self.search.archived)
                                        .on_click(cx.listener(|view, _, window, cx| {
                                            if view.search.archived {
                                                view.search.archived = false;
                                                view.search_changed(cx);
                                            }
                                            cx.focus_view(&view.search.input, window);
                                        })),
                                )
                                .child(
                                    button("search-archived", "Archived", self.search.archived)
                                        .on_click(cx.listener(|view, _, window, cx| {
                                            if !view.search.archived {
                                                view.search.archived = true;
                                                view.search_changed(cx);
                                            }
                                            cx.focus_view(&view.search.input, window);
                                        })),
                                ),
                        )
                        .when_some(status, |panel, status| {
                            panel.child(
                                div().text_sm().text_color(rgb(MUTED)).child(status.to_owned()),
                            )
                        })
                        .child(hits)
                        .when_some(self.search.cursor.clone(), |panel, cursor| {
                            panel.child(
                                button("more-search-results", "More results", false)
                                    .disabled(self.search.loading)
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.request_search_page(Some(cursor.clone()), cx);
                                    })),
                            )
                        }),
                ),
        )
    }
}

pub fn shortcut_settings() -> Div {
    let primary = if cfg!(target_os = "macos") { "⌘" } else { "Ctrl+" };
    let shortcuts = [
        ("Search chats", format!("{primary}K")),
        ("New chat", format!("{primary}N")),
        ("Toggle sidebar", format!("{primary}B")),
        ("Open Settings", format!("{primary},")),
        ("Close window", format!("{primary}W")),
        ("Toggle changes panel", format!("{primary}Shift+D")),
        ("Focus composer", format!("{primary}L")),
        ("Stop running turn", "Shift+Esc".into()),
        ("Move through search results", "↑ / ↓".into()),
        ("Open selected search result", "Enter".into()),
        ("Close search", "Esc".into()),
        ("Send message", "Enter".into()),
        ("Insert a line break", "Shift+Enter".into()),
    ];
    div().flex_1().min_h_0().child(
        div().id("keyboard-shortcuts").size_full().overflow_y_scroll().px_6().py_4().children(
            shortcuts.into_iter().map(|(action, keys)| {
                div()
                    .flex()
                    .justify_between()
                    .gap_3()
                    .py_2()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .text_sm()
                    .child(action)
                    .child(div().text_color(rgb(MUTED)).child(keys))
            }),
        ),
    )
}
