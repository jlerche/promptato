use std::path::Path;

use gpui_kit::component::{Disableable, scroll::ScrollableElement};
use gpui_kit::{
    Context, Div, FontWeight, SharedString, Stateful, Window, div, prelude::*, px, rgb,
};

use super::{Load, Page, nav_row, project_name, sidebar_heading, sidebar_note};
use crate::{
    Promptato,
    app_server::ChatSummary,
    button,
    chrome::{BACKGROUND, BORDER, MUTED},
    codex_projects::{ChatScope, CodexProject},
};

impl Promptato {
    pub(super) fn sidebar(&self, cx: &Context<Self>) -> Div {
        let home = nav_row("workspace-home", matches!(self.workspace.page, Page::Home))
            .font_weight(FontWeight::SEMIBOLD)
            .child("New chat")
            .on_click(cx.listener(|view, _, window, cx| view.shortcut_new_chat(window, cx)));
        let search = nav_row("workspace-search", false)
            .child("Search chats")
            .on_click(cx.listener(|view, _, window, cx| view.show_search(window, cx)));
        let settings =
            nav_row("workspace-settings", matches!(self.workspace.page, Page::Settings(_)))
                .child("Settings")
                .on_click(cx.listener(|view, _, window, cx| view.shortcut_settings(window, cx)));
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
            .child(div().flex_none().w_full().px_2().child(home).child(search))
            .child(
                div()
                    .id("sidebar-history")
                    .flex_1()
                    .min_h_0()
                    .px_2()
                    .pb_2()
                    .child(self.project_list(cx))
                    .child(sidebar_heading("Recent chats"))
                    .child(self.chat_rows(&ChatScope::All, cx))
                    .overflow_y_scrollbar(),
            )
            .child(
                div()
                    .flex_none()
                    .w_full()
                    .border_t_1()
                    .border_color(rgb(BORDER))
                    .p_2()
                    .child(settings),
            )
    }

    fn project_list(&self, cx: &Context<Self>) -> Div {
        let unavailable = self.workspace.live.is_some() || self.workspace.project_editing;
        div()
            .child(
                div()
                    .flex()
                    .justify_between()
                    .items_end()
                    .child(sidebar_heading("Projects"))
                    .child(
                        button("add-project", "Add", false)
                            .disabled(unavailable)
                            .on_click(cx.listener(|view, _, _, cx| view.add_project(cx))),
                    ),
            )
            .child(
                nav_row("all-project-chats", self.chat_scope() == ChatScope::All)
                    .child("All chats")
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.select_project(None, window, cx);
                    })),
            )
            .children(
                self.workspace
                    .codex_projects
                    .iter()
                    .map(|project| self.codex_project_row(project, cx)),
            )
            .children(
                self.workspace
                    .projects
                    .iter()
                    .enumerate()
                    .map(|(index, path)| self.folder_row(index, path, cx)),
            )
            .when_some(self.workspace.project_notice.clone(), |list, notice| {
                list.child(div().px_2().text_sm().text_color(rgb(MUTED)).child(notice))
            })
    }

    fn codex_project_row(&self, project: &CodexProject, cx: &Context<Self>) -> Div {
        let scope = project.scope();
        let id = SharedString::from(format!("codex-project-{}", project.id));
        self.project_group(id, &scope, &project.name, cx)
    }

    fn folder_row(&self, index: usize, path: &Path, cx: &Context<Self>) -> Div {
        let scope = ChatScope::Folder(path.to_owned());
        self.project_group(
            SharedString::from(format!("folder-{index}")),
            &scope,
            project_name(path),
            cx,
        )
    }

    fn project_group(
        &self,
        id: SharedString,
        scope: &ChatScope,
        name: &str,
        cx: &Context<Self>,
    ) -> Div {
        let expanded = !self.workspace.collapsed_projects.contains(scope);
        let selected = self.chat_scope() == *scope;
        let clicked = scope.clone();
        let row = project_row(id.clone(), selected, expanded, name.to_owned()).on_click(
            cx.listener(move |view, _, window, cx| {
                view.toggle_project(&clicked, window, cx);
            }),
        );
        div().child(
            div().id(id).child(row).when(expanded, |group| group.child(self.chat_rows(scope, cx))),
        )
    }

    fn toggle_project(&mut self, scope: &ChatScope, window: &mut Window, cx: &mut Context<Self>) {
        if !self.workspace.collapsed_projects.remove(scope) {
            self.workspace.collapsed_projects.insert(scope.clone());
        }
        if self.can_open_search_hit() && self.chat_scope() != *scope {
            self.activate_scope(scope);
            self.new_chat(window, cx);
        }
        cx.notify();
    }

    fn activate_scope(&mut self, scope: &ChatScope) {
        match scope {
            ChatScope::All => {}
            ChatScope::Folder(path) => {
                self.workspace.project = Some(path.clone());
                self.workspace.selected_codex_project = None;
            }
            ChatScope::Project { id, roots } => {
                self.workspace.project = roots.first().cloned();
                self.workspace.selected_codex_project = Some(id.clone());
            }
        }
    }

    fn chat_rows(&self, scope: &ChatScope, cx: &Context<Self>) -> Stateful<Div> {
        let project = *scope != ChatScope::All;
        let (id, load, empty) = if project {
            ("project-chats", self.workspace.project_chats.get(scope), "No chats in this project")
        } else {
            ("recent-chats", Some(&self.workspace.recent_chats), "No recent chats")
        };
        let list = div().id(id).when(project, gpui_kit::Styled::pl_8);
        match load {
            Some(Load::Ready(items)) if !items.is_empty() => {
                self.visible_chat_rows(list, scope, items, cx)
            }
            Some(Load::Ready(_)) => list.child(sidebar_note(empty)),
            None | Some(Load::Loading) => list.child(sidebar_note("Loading…")),
            Some(Load::Failed(_)) => {
                let scope = scope.clone();
                list.child(nav_row("retry-chats", false).child("Retry loading chats").on_click(
                    cx.listener(move |view, _, _, cx| view.retry_sidebar_chats(&scope, cx)),
                ))
            }
        }
    }

    fn visible_chat_rows(
        &self,
        list: Stateful<Div>,
        scope: &ChatScope,
        items: &[ChatSummary],
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let project = *scope != ChatScope::All;
        let expanded = self.workspace.expanded_history.contains(scope);
        let shown = if project && !expanded { 5 } else { items.len() };
        list.children(items.iter().take(shown).map(|chat| self.chat_row(chat, scope, cx))).when(
            project && items.len() > 5,
            |list| {
                let scope = scope.clone();
                list.child(
                    nav_row("more-project-chats", false)
                        .child(if expanded { "Show less" } else { "Show more" })
                        .on_click(cx.listener(move |view, _, _, cx| {
                            if !view.workspace.expanded_history.remove(&scope) {
                                view.workspace.expanded_history.insert(scope.clone());
                            }
                            cx.notify();
                        })),
                )
            },
        )
    }

    fn retry_sidebar_chats(&mut self, scope: &ChatScope, cx: &mut Context<Self>) {
        if self.workspace.live.is_some() {
            return;
        }
        if *scope == ChatScope::All {
            self.load_recent_chats();
        } else {
            self.load_project_chats(scope.clone());
        }
        cx.notify();
    }

    fn chat_row(&self, chat: &ChatSummary, scope: &ChatScope, cx: &Context<Self>) -> Stateful<Div> {
        let selected = matches!(&self.workspace.page, Page::Chat { id, .. } if id.as_deref() == Some(&chat.id));
        let scope = scope.clone();
        let chat = chat.clone();
        nav_row(SharedString::from(format!("chat-{}", chat.id)), selected)
            .truncate()
            .child(chat.title.clone())
            .on_click(cx.listener(move |view, _, window, cx| {
                view.open_sidebar_chat(&chat, &scope, window, cx);
            }))
    }

    fn open_sidebar_chat(
        &mut self,
        chat: &ChatSummary,
        scope: &ChatScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.can_open_search_hit() {
            self.activate_scope(scope);
            let cwd = chat.cwd.clone().or_else(|| match scope {
                ChatScope::All => None,
                ChatScope::Folder(path) => Some(path.clone()),
                ChatScope::Project { roots, .. } => roots.first().cloned(),
            });
            self.composer.update(cx, |input, cx| input.set_value("", window, cx));
            self.open_chat(chat.id.clone(), chat.title.clone(), cwd);
            cx.notify();
        }
    }
}

fn project_row(
    id: impl Into<gpui_kit::ElementId>,
    selected: bool,
    expanded: bool,
    name: String,
) -> Stateful<Div> {
    nav_row(id, selected)
        .flex()
        .items_center()
        .gap_2()
        .child(div().w(px(12.)).flex_none().text_color(rgb(MUTED)).child(if expanded {
            "▾"
        } else {
            "▸"
        }))
        .child(div().min_w_0().truncate().child(name))
}
