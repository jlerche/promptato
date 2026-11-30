use std::path::Path;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Disableable, Sizable, Size,
    button::ButtonVariants,
    input::{Input, InputState},
    menu::{DropdownMenu, PopupMenuItem},
    resizable::{HandleEdge, resize_handle},
    scroll::ScrollableElement,
};
use gpui_kit::{
    Axis, Context, Div, Empty, Entity, FontWeight, Pixels, SharedString, Stateful, Window, div,
    prelude::*, px, rgb,
};

use super::{Load, Page, nav_row, project_name, sidebar_heading, sidebar_note};
use crate::{
    Promptato,
    app_server::{Action, ChatSummary},
    button,
    chrome::{BACKGROUND, BORDER, MUTED, icon_button},
    codex_projects::{ChatScope, CodexProject},
};

pub(super) struct ProjectEditor {
    key: String,
    input: Entity<InputState>,
}

pub(super) struct SidebarDrag;

impl ChatScope {
    pub(super) fn sidebar_key(&self) -> String {
        match self {
            Self::All => String::new(),
            Self::Project { id, .. } => format!("project:{id}"),
            Self::Folder(path) => format!("folder:{}", path.display()),
        }
    }
}

impl Render for SidebarDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

impl Promptato {
    pub(super) fn sidebar(&self, width: Pixels, cx: &Context<Self>) -> Div {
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
            .relative()
            .w(width)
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
            .child(
                resize_handle::<SidebarDrag, SidebarDrag>("sidebar-resize", Axis::Horizontal)
                    .inside(HandleEdge::Trailing)
                    .on_drag(SidebarDrag, |_, _, _, cx| cx.new(|_| SidebarDrag)),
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
            .children([true, false].map(|pinned| self.project_rows(pinned, cx)))
            .when_some(self.workspace.project_notice.clone(), |list, notice| {
                list.child(div().px_2().text_sm().text_color(rgb(MUTED)).child(notice))
            })
    }

    fn project_rows(&self, pinned: bool, cx: &Context<Self>) -> Div {
        let projects = self
            .workspace
            .codex_projects
            .iter()
            .filter(|project| self.project_pinned(&project.scope().sidebar_key()) == pinned)
            .map(|project| self.codex_project_row(project, cx));
        let folders = self
            .workspace
            .projects
            .iter()
            .enumerate()
            .filter(|(_, path)| {
                self.project_pinned(&ChatScope::Folder((*path).clone()).sidebar_key()) == pinned
            })
            .map(|(index, path)| self.folder_row(index, path, cx));
        div().children(projects).children(folders)
    }

    fn project_pinned(&self, key: &str) -> bool {
        self.window_preferences.sidebar_projects.get(key).is_some_and(|project| project.pinned)
    }

    pub(super) fn project_display_name<'a>(&'a self, key: &str, original: &'a str) -> &'a str {
        self.window_preferences
            .sidebar_projects
            .get(key)
            .and_then(|project| project.name.as_deref())
            .unwrap_or(original)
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
        let key = scope.sidebar_key();
        let name = self.project_display_name(&key, name);
        let clicked = scope.clone();
        let row = project_row(selected, expanded, name.to_owned()).on_click(
            cx.listener(move |view, _, window, cx| view.toggle_project(&clicked, window, cx)),
        );
        let header = div()
            .id("project-header")
            .group("project-header")
            .flex()
            .items_center()
            .child(row)
            .child(self.project_actions(scope, name, selected, cx));
        let editor = self.workspace.project_editor.as_ref().filter(|editor| editor.key == key);
        div().child(
            div()
                .id(id)
                .child(header)
                .when_some(editor, |group, editor| group.child(Self::project_editor(editor, cx)))
                .when(expanded, |group| group.child(self.chat_rows(scope, cx))),
        )
    }

    fn project_actions(
        &self,
        scope: &ChatScope,
        name: &str,
        selected: bool,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let target = scope.clone();
        let disabled = !self.can_open_search_hit();
        div()
            .id("project-actions")
            .flex()
            .items_center()
            .flex_none()
            .when(!selected, |actions| {
                actions.invisible().group_hover("project-header", gpui_kit::Styled::visible)
            })
            .child(self.project_menu(scope, name, cx))
            .child(
                icon_button("new-project-chat", IconName::Plus, "New chat in project")
                    .disabled(disabled)
                    .on_click(cx.listener(move |view, _, window, cx| {
                        if view.can_open_search_hit() {
                            view.activate_scope(&target);
                            view.new_chat(window, cx);
                        }
                    })),
            )
    }

    fn project_menu(&self, scope: &ChatScope, name: &str, cx: &Context<Self>) -> impl IntoElement {
        let key = scope.sidebar_key();
        let pinned = self.project_pinned(&key);
        let name = name.to_owned();
        let scope = scope.clone();
        let view = cx.weak_entity();
        button("project-menu", "…", false)
            .accessibility_label("Project actions")
            .tooltip("Project actions")
            .ghost()
            .compact()
            .with_size(Size::Small)
            .dropdown_menu(move |menu, _, _| {
                let pin_view = view.clone();
                let pin_key = key.clone();
                let edit_view = view.clone();
                let edit_key = key.clone();
                let edit_name = name.clone();
                let menu = menu
                    .item(
                        PopupMenuItem::new(if pinned { "Unpin project" } else { "Pin project" })
                            .on_click(move |_, _, cx| {
                                let _ = pin_view
                                    .update(cx, |view, cx| view.toggle_project_pin(&pin_key, cx));
                            }),
                    )
                    .item(PopupMenuItem::new("Edit project name").on_click(
                        move |_, window, cx| {
                            let _ = edit_view.update(cx, |view, cx| {
                                view.edit_project_name(edit_key.clone(), &edit_name, window, cx);
                            });
                        },
                    ));
                if let ChatScope::Folder(path) = &scope {
                    menu.item(remove_folder_item(view.clone(), path.to_owned()))
                } else {
                    menu
                }
            })
    }

    pub(super) fn remove_project(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = self.workspace.project.clone() {
            self.remove_project_folder(path, cx);
        }
    }

    fn remove_project_folder(&mut self, path: std::path::PathBuf, cx: &mut Context<Self>) {
        if self.workspace.live.is_some()
            || self.workspace.project_editing
            || self.workspace.attachment_picker
        {
            return;
        }
        self.workspace.project_notice = None;
        if self.queue(Action::RemoveProject(path)) {
            self.workspace.project_editing = true;
        } else {
            self.workspace.project_notice = Some("Could not remove the project. Try again.".into());
        }
        cx.notify();
    }

    fn toggle_project_pin(&mut self, key: &str, cx: &mut Context<Self>) {
        let project = self.window_preferences.sidebar_projects.entry(key.to_owned()).or_default();
        project.pinned = !project.pinned;
        self.save_preferences();
        cx.notify();
    }

    fn edit_project_name(
        &mut self,
        key: String,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Project name"));
        input.update(cx, |input, cx| input.set_value(name, window, cx));
        cx.focus_view(&input, window);
        self.workspace.project_editor = Some(ProjectEditor { key, input });
        cx.notify();
    }

    fn project_editor(editor: &ProjectEditor, cx: &Context<Self>) -> Div {
        div().px_2().py_1().child(Input::new(&editor.input)).child(
            div()
                .flex()
                .gap_2()
                .child(
                    button("save-project-name", "Save", true)
                        .on_click(cx.listener(|view, _, _, cx| view.save_project_name(cx))),
                )
                .child(button("cancel-project-name", "Cancel", false).on_click(cx.listener(
                    |view, _, _, cx| {
                        view.workspace.project_editor = None;
                        cx.notify();
                    },
                ))),
        )
    }

    fn save_project_name(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.workspace.project_editor.take() {
            let name = editor.input.read(cx).value();
            let name = name.trim();
            self.window_preferences.sidebar_projects.entry(editor.key).or_default().name =
                (!name.is_empty()).then(|| name.to_owned());
            self.save_preferences();
            cx.notify();
        }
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
        let selected = matches!(&self.workspace.page, Page::Chat { provider, id, .. } if provider.id == chat.provider.id && id.as_deref() == Some(&chat.id));
        let scope = scope.clone();
        let chat = chat.clone();
        nav_row(SharedString::from(format!("chat-{}-{}", chat.provider.id, chat.id)), selected)
            .flex()
            .items_center()
            .gap_2()
            .child(div().flex_1().min_w_0().truncate().child(chat.title.clone()))
            .child(chat.provider.tag())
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
            self.open_chat(chat.provider, chat.id.clone(), chat.title.clone(), cwd);
            cx.notify();
        }
    }
}

fn project_row(selected: bool, expanded: bool, name: String) -> Stateful<Div> {
    nav_row("project-label", selected)
        .flex_1()
        .min_w_0()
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

fn remove_folder_item(
    view: gpui_kit::WeakEntity<Promptato>,
    path: std::path::PathBuf,
) -> PopupMenuItem {
    PopupMenuItem::new("Remove from sidebar").on_click(move |_, _, cx| {
        let _ = view.update(cx, |view, cx| {
            view.remove_project_folder(path.clone(), cx);
        });
    })
}
