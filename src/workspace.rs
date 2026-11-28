use std::path::{Path, PathBuf};
use std::{cell::Cell, rc::Rc};

use gpui_kit::component::{
    Disableable,
    diff::{Diff, DiffFile, DiffState},
    input::{Input, Textarea},
    menu::{DropdownMenu, PopupMenuItem},
};
use gpui_kit::{
    AnyElement, Context, Div, Entity, FontWeight, PathPromptOptions, Pixels, ScrollHandle,
    SharedString, Stateful, Window, canvas as paint_canvas, div, prelude::*, px, rgb,
};

use crate::{
    Promptato,
    app_server::{
        Action, ChatMessage, ChatSummary, Connector, Draft, GoalEdit, Model, Permissions, Status,
        StreamChange, Update,
    },
    button,
    chrome::{BACKGROUND, BORDER, HOVER, MUTED, SURFACE, TEXT},
};

enum Page {
    Home,
    Chat {
        id: Option<String>,
        title: String,
        cwd: Option<PathBuf>,
        messages: Load<Vec<Entity<CompletedMessage>>>,
    },
    Settings(SettingsTab),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    Account,
    Connectors,
    Shortcuts,
}

impl SettingsTab {
    fn label(self) -> &'static str {
        match self {
            Self::Account => "Account",
            Self::Connectors => "Connectors",
            Self::Shortcuts => "Shortcuts",
        }
    }
}

enum Load<T> {
    Loading,
    Ready(T),
    Failed(String),
}

pub struct Workspace {
    sidebar: bool,
    projects: Vec<PathBuf>,
    project: Option<PathBuf>,
    project_notice: Option<String>,
    project_editing: bool,
    page: Page,
    chats: Load<Vec<ChatSummary>>,
    live: Option<Entity<LiveReply>>,
    stopping: bool,
    notice: Option<String>,
    scroll: ScrollHandle,
    jump: Option<TranscriptJump>,
    permissions: Permissions,
    confirm_full_access: bool,
    models: Load<Vec<Model>>,
    connectors: Option<Load<Vec<Connector>>>,
    selected_model: Option<Model>,
    attachments: Vec<PathBuf>,
    attachment_picker: bool,
    goal: Option<String>,
    goal_edit: GoalEdit,
    goal_editor_open: bool,
    goal_waiting: bool,
    pending_message: Option<String>,
    approvals: Vec<ApprovalCard>,
    diff: Option<Entity<DiffState>>,
    diff_open: bool,
}

impl Default for Workspace {
    fn default() -> Self {
        Self {
            sidebar: true,
            projects: Vec::new(),
            project: None,
            project_notice: None,
            project_editing: false,
            page: Page::Home,
            chats: Load::Loading,
            live: None,
            stopping: false,
            notice: None,
            scroll: ScrollHandle::new(),
            jump: None,
            permissions: Permissions::default(),
            confirm_full_access: false,
            models: Load::Loading,
            connectors: None,
            selected_model: None,
            attachments: Vec::new(),
            attachment_picker: false,
            goal: None,
            goal_edit: GoalEdit::Keep,
            goal_editor_open: false,
            goal_waiting: false,
            pending_message: None,
            approvals: Vec::new(),
            diff: None,
            diff_open: false,
        }
    }
}

impl Promptato {
    pub fn apply_update(&mut self, update: Update, window: &mut Window, cx: &mut Context<Self>) {
        match update {
            Update::Search(response) => {
                self.apply_search(response, window, cx);
                return;
            }
            Update::Account(status) => {
                if matches!(status, Status::SignedIn { .. }) {
                    self.load_chats();
                    self.load_models();
                }
                self.status = status;
                self.code_copied = false;
            }
            Update::Models(result) => self.workspace.models = result.into(),
            Update::Connectors(result) => self.workspace.connectors = Some(result.into()),
            Update::Goal { thread, objective } => {
                if matches!(&self.workspace.page, Page::Chat { id, .. } if id.as_deref() == Some(&thread))
                {
                    self.workspace.goal = objective;
                    self.workspace.goal_waiting = false;
                }
            }
            Update::GoalError { thread, message } => {
                if matches!(&self.workspace.page, Page::Chat { id, .. } if id.as_deref() == Some(&thread))
                {
                    self.workspace.goal_waiting = false;
                    self.workspace.notice = Some(message);
                }
            }
            Update::TurnAccepted => {
                if let Some(text) = self.workspace.pending_message.take()
                    && let Page::Chat {
                        messages: Load::Ready(messages),
                        ..
                    } = &mut self.workspace.page
                {
                    messages.push(cx.new(|_| {
                        CompletedMessage::new(ChatMessage {
                            item_id: None,
                            from_user: true,
                            text,
                        })
                    }));
                    self.workspace.scroll.scroll_to_bottom();
                }
                self.workspace.attachments.clear();
                self.workspace.goal_edit = GoalEdit::Keep;
                self.composer
                    .update(cx, |input, cx| input.set_value("", window, cx));
            }
            Update::Chats { cwd, result } => {
                if cwd == self.workspace.project {
                    self.workspace.chats = result.into();
                }
            }
            Update::Projects(result) => match result {
                Ok(projects) => self.workspace.projects = projects,
                Err(error) => self.workspace.project_notice = Some(format!("{error:#}")),
            },
            Update::ProjectAdded(result) => {
                self.workspace.project_editing = false;
                match result {
                    Ok((projects, path)) => {
                        self.workspace.projects = projects;
                        self.select_project(Some(path), window, cx);
                    }
                    Err(error) => self.workspace.project_notice = Some(format!("{error:#}")),
                }
            }
            Update::ProjectRemoved(result) => {
                self.workspace.project_editing = false;
                match result {
                    Ok(projects) => {
                        self.workspace.projects = projects;
                        self.select_project(None, window, cx);
                    }
                    Err(error) => self.workspace.project_notice = Some(format!("{error:#}")),
                }
            }
            Update::Conversation { id, result } => {
                if let Page::Chat {
                    id: selected,
                    messages,
                    ..
                } = &mut self.workspace.page
                    && selected.as_deref() == Some(&id)
                {
                    match result {
                        Ok(conversation) => {
                            *messages = Load::Ready(
                                conversation
                                    .messages
                                    .into_iter()
                                    .map(|message| cx.new(|_| CompletedMessage::new(message)))
                                    .collect(),
                            );
                            self.set_diff(conversation.patches, cx);
                        }
                        Err(error) => *messages = Load::Failed(error.to_string()),
                    }
                }
            }
            Update::Diff(files) => self.set_diff(files, cx),
            Update::Approvals(approvals) => {
                self.workspace.approvals = approvals
                    .into_iter()
                    .map(|approval| {
                        let diff = (!approval.files.is_empty())
                            .then(|| cx.new(|cx| DiffState::new(approval.files, cx)));
                        ApprovalCard {
                            id: approval.id,
                            reason: approval.reason,
                            paths: approval.paths,
                            diff,
                        }
                    })
                    .collect();
                if !self.workspace.approvals.is_empty() {
                    self.workspace.scroll.scroll_to_bottom();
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
                self.workspace.pending_message = None;
                self.apply_stream(tail, cx);
                self.finish_reply(None, cx);
                self.workspace.live = None;
                self.workspace.notice = notice;
                self.workspace.stopping = false;
                self.workspace.approvals.clear();
                self.load_chats();
            }
            Update::StopFailed => {
                self.workspace.stopping = false;
                self.workspace.notice = Some("Could not stop the turn. Try again.".into());
            }
        }
        cx.notify();
    }

    fn load_models(&mut self) {
        self.workspace.models = if self.queue(Action::ListModels) {
            Load::Loading
        } else {
            Load::Failed("Could not request models.".into())
        };
    }

    fn model_picker(&self, disabled: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let label = self
            .workspace
            .selected_model
            .as_ref()
            .map_or("Model", |model| &model.name);
        let selection = self
            .workspace
            .selected_model
            .as_ref()
            .map(|model| model.id.clone());
        let models = match &self.workspace.models {
            Load::Ready(models) => Some(models.clone()),
            _ => None,
        };
        let loading = matches!(self.workspace.models, Load::Loading);
        let view = cx.weak_entity();
        button("model-picker", "Model", false)
            .label(label.to_owned())
            .disabled(disabled)
            .dropdown_caret(true)
            .dropdown_menu(move |menu, _, _| {
                let default_view = view.clone();
                let mut menu = menu.item(
                    PopupMenuItem::new("Codex default")
                        .checked(selection.is_none())
                        .on_click(move |_, _, cx| {
                            let _ = default_view.update(cx, |view, cx| {
                                view.workspace.selected_model = None;
                                cx.notify();
                            });
                        }),
                );
                if let Some(models) = &models {
                    for model in models {
                        let entry = model.clone();
                        let view = view.clone();
                        menu = menu.item(
                            PopupMenuItem::new(model.name.clone())
                                .checked(selection.as_ref() == Some(&model.id))
                                .on_click(move |_, _, cx| {
                                    let _ = view.update(cx, |view, cx| {
                                        view.workspace.selected_model = Some(entry.clone());
                                        cx.notify();
                                    });
                                }),
                        );
                    }
                } else if loading {
                    menu = menu.item(PopupMenuItem::new("Loading models…").disabled(true));
                } else {
                    let view = view.clone();
                    menu = menu.item(PopupMenuItem::new("Retry loading models").on_click(
                        move |_, _, cx| {
                            let _ = view.update(cx, |view, cx| {
                                view.load_models();
                                cx.notify();
                            });
                        },
                    ));
                }
                menu
            })
    }

    fn plus_menu(&self, disabled: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.weak_entity();
        let has_goal = self.effective_goal().is_some();
        button("composer-add", "+", false)
            .accessibility_label("Add to message")
            .disabled(disabled)
            .dropdown_menu(move |menu, _, _| {
                let attach = view.clone();
                let edit_goal = view.clone();
                let clear_goal = view.clone();
                menu.item(
                    PopupMenuItem::new("Attach files…").on_click(move |_, _, cx| {
                        let _ = attach.update(cx, |view, cx| view.pick_attachments(cx));
                    }),
                )
                .item(
                    PopupMenuItem::new(if has_goal {
                        "Edit goal…"
                    } else {
                        "Set goal…"
                    })
                    .on_click(move |_, window, cx| {
                        let _ = edit_goal.update(cx, |view, cx| {
                            let goal = view.effective_goal().unwrap_or_default().to_owned();
                            view.workspace.goal_editor_open = true;
                            view.goal_input
                                .update(cx, |input, cx| input.set_value(goal, window, cx));
                            cx.focus_view(&view.goal_input, window);
                            cx.notify();
                        });
                    }),
                )
                .when(has_goal, |menu| {
                    menu.item(PopupMenuItem::new("Remove goal").on_click(move |_, _, cx| {
                        let _ = clear_goal.update(cx, |view, cx| {
                            if let Page::Chat {
                                id: Some(thread), ..
                            } = &view.workspace.page
                                && view.workspace.goal.is_some()
                            {
                                if view.queue(Action::ClearGoal(thread.clone())) {
                                    view.workspace.goal_waiting = true;
                                } else {
                                    view.workspace.notice =
                                        Some("Could not remove the goal. Try again.".into());
                                    cx.notify();
                                    return;
                                }
                            }
                            view.workspace.goal_edit = GoalEdit::Keep;
                            view.workspace.goal_editor_open = false;
                            cx.notify();
                        });
                    }))
                })
            })
    }

    fn pick_attachments(&mut self, cx: &mut Context<Self>) {
        if self.workspace.attachment_picker || self.workspace.live.is_some() {
            return;
        }
        self.workspace.attachment_picker = true;
        cx.notify();
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Attach images or text files".into()),
        });
        cx.spawn(async move |view, cx| {
            let result = picker.await;
            let _ = view.update(cx, |view, cx| {
                view.workspace.attachment_picker = false;
                match result {
                    Ok(Ok(Some(paths))) => {
                        view.workspace.notice = None;
                        for path in paths {
                            if view.workspace.attachments.contains(&path) {
                                continue;
                            }
                            if view.workspace.attachments.len()
                                == crate::attachments::MAX_ATTACHMENTS
                            {
                                view.workspace.notice =
                                    Some("Attach at most 8 files per message.".into());
                                break;
                            }
                            view.workspace.attachments.push(path);
                        }
                    }
                    Ok(Ok(None)) => {}
                    Ok(Err(error)) => {
                        view.workspace.notice =
                            Some(format!("Could not open the file picker: {error}"))
                    }
                    Err(_) => {
                        view.workspace.notice = Some("The file picker closed unexpectedly.".into())
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn effective_goal(&self) -> Option<&str> {
        match &self.workspace.goal_edit {
            GoalEdit::Keep => self.workspace.goal.as_deref(),
            GoalEdit::Set(goal) => Some(goal),
        }
    }

    fn goal_editor(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_2()
            .border_1()
            .border_color(rgb(BORDER))
            .rounded_md()
            .p_2()
            .child(div().text_sm().child("Goal"))
            .child(Input::new(&self.goal_input))
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(MUTED))
                    .child("The goal is included when you send a message."),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(button("use-goal", "Use goal", true).on_click(cx.listener(
                        |view, _, window, cx| {
                            let text = view.goal_input.read(cx).value();
                            let goal = text.trim();
                            if goal.is_empty() || goal.chars().count() > 4000 {
                                view.workspace.notice =
                                    Some("Enter a goal between 1 and 4,000 characters.".into());
                            } else {
                                view.workspace.goal_edit = GoalEdit::Set(goal.into());
                                view.workspace.goal_editor_open = false;
                                view.workspace.notice = None;
                                cx.focus_view(&view.composer, window);
                            }
                            cx.notify();
                        },
                    )))
                    .child(button("cancel-goal", "Cancel", false).on_click(cx.listener(
                        |view, _, window, cx| {
                            view.workspace.goal_editor_open = false;
                            cx.focus_view(&view.composer, window);
                            cx.notify();
                        },
                    ))),
            )
    }

    fn attachment_chips(&self, cx: &mut Context<Self>) -> Div {
        div().flex().flex_wrap().gap_2().children(
            self.workspace
                .attachments
                .iter()
                .enumerate()
                .map(|(index, path)| {
                    let path = path.clone();
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .rounded_md()
                        .bg(rgb(HOVER))
                        .px_2()
                        .py_1()
                        .text_sm()
                        .child(crate::attachments::file_name(&path))
                        .child(
                            button(("remove-attachment", index), "×", false)
                                .accessibility_label("Remove attachment")
                                .disabled(self.workspace.live.is_some())
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.workspace
                                        .attachments
                                        .retain(|attachment| *attachment != path);
                                    cx.notify();
                                })),
                        )
                }),
        )
    }

    fn reset_draft_extras(&mut self) {
        self.workspace.attachments.clear();
        self.workspace.goal = None;
        self.workspace.goal_edit = GoalEdit::Keep;
        self.workspace.goal_editor_open = false;
        self.workspace.goal_waiting = false;
        self.workspace.pending_message = None;
    }

    fn set_diff(&mut self, files: Vec<DiffFile>, cx: &mut Context<Self>) {
        if files.is_empty() {
            self.workspace.diff = None;
        } else if let Some(diff) = &self.workspace.diff {
            diff.update(cx, |diff, cx| diff.set_files(files, cx));
        } else {
            self.workspace.diff = Some(cx.new(|cx| DiffState::new(files, cx)));
        }
    }

    fn writable_project(&self) -> Option<&Path> {
        let project = self.workspace.project.as_deref()?;
        match &self.workspace.page {
            Page::Home => Some(project),
            Page::Chat { cwd, .. } if cwd.as_deref() == Some(project) => Some(project),
            _ => None,
        }
    }

    fn permissions(&self, running: bool, cx: &mut Context<Self>) -> Div {
        let label = match self.workspace.permissions {
            Permissions::ReadOnly => "Read-only",
            Permissions::ProjectWrites(_) => "Project writes",
            Permissions::FullAccess => "Full access",
        };
        let current = self.workspace.permissions.clone();
        let project = self.writable_project().map(Path::to_owned);
        let view = cx.weak_entity();
        let disabled =
            running || self.workspace.project_editing || self.workspace.confirm_full_access;

        div().flex().items_center().child(
            button("chat-permissions", label, false)
                .w(px(142.))
                .disabled(disabled)
                .dropdown_caret(true)
                .dropdown_menu(move |menu, _, _| {
                    let read_view = view.clone();
                    let write_view = view.clone();
                    let full_view = view.clone();
                    menu.item(
                        PopupMenuItem::new("Read-only")
                            .checked(matches!(current, Permissions::ReadOnly))
                            .on_click(move |_, _, cx| {
                                let _ = read_view.update(cx, |view, cx| {
                                    view.set_permissions(Permissions::ReadOnly, cx)
                                });
                            }),
                    )
                    .item(
                        PopupMenuItem::new("Project writes")
                            .disabled(project.is_none())
                            .checked(matches!(current, Permissions::ProjectWrites(_)))
                            .on_click(move |_, _, cx| {
                                let _ = write_view.update(cx, |view, cx| {
                                    if let Some(project) = view.writable_project() {
                                        view.set_permissions(
                                            Permissions::ProjectWrites(project.to_owned()),
                                            cx,
                                        );
                                    }
                                });
                            }),
                    )
                    .item(
                        PopupMenuItem::new("Full access")
                            .checked(matches!(current, Permissions::FullAccess))
                            .on_click(move |_, _, cx| {
                                let _ = full_view.update(cx, |view, cx| {
                                    if view.workspace.live.is_none()
                                        && !view.workspace.project_editing
                                        && !matches!(
                                            view.workspace.permissions,
                                            Permissions::FullAccess
                                        )
                                    {
                                        view.workspace.confirm_full_access = true;
                                        cx.notify();
                                    }
                                });
                            }),
                    )
                }),
        )
    }

    fn set_permissions(&mut self, permissions: Permissions, cx: &mut Context<Self>) {
        if self.workspace.live.is_none() && !self.workspace.project_editing {
            self.workspace.permissions = permissions;
            self.workspace.confirm_full_access = false;
            cx.notify();
        }
    }

    fn full_access_confirmation(&self, cx: &mut Context<Self>) -> Div {
        div().flex().flex_col().gap_2().p_3().rounded_md().border_1().border_color(rgb(BORDER))
            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child("Enable full access for this chat?"))
            .child(div().text_sm().child("Codex can read and write files outside the project and use the network without asking for approval."))
            .child(div().flex().flex_wrap().gap_2()
                .child(button("cancel-full-access", "Cancel", false).on_click(cx.listener(|view, _, _, cx| {
                    view.workspace.confirm_full_access = false;
                    cx.notify();
                })))
                .child(button("confirm-full-access", "Enable full access", true).on_click(cx.listener(|view, _, _, cx| {
                    if view.workspace.confirm_full_access {
                        view.set_permissions(Permissions::FullAccess, cx);
                    }
                }))))
    }

    fn approval_card(&self, card: &ApprovalCard, cx: &mut Context<Self>) -> Div {
        let approve = card.id.clone();
        let deny = card.id.clone();
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .rounded_lg()
            .border_1()
            .border_color(rgb(BORDER))
            .p_3()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Approve file edits?"),
            )
            .when_some(card.reason.clone(), |card, reason| {
                card.child(div().text_sm().child(reason))
            })
            .children(
                card.paths
                    .iter()
                    .cloned()
                    .map(|path| div().text_sm().text_color(rgb(MUTED)).child(path)),
            )
            .when_some(card.diff.as_ref(), |card, diff| {
                card.child(
                    div()
                        .w_full()
                        .h(px(150.))
                        .child(Diff::new(diff).size_full()),
                )
            })
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        button("approve-file-edit", "Approve once", true).on_click(cx.listener(
                            move |view, _, _, cx| view.decide_approval(approve.clone(), true, cx),
                        )),
                    )
                    .child(
                        button("deny-file-edit", "Decline", false).on_click(cx.listener(
                            move |view, _, _, cx| view.decide_approval(deny.clone(), false, cx),
                        )),
                    ),
            )
    }

    fn decide_approval(&mut self, id: serde_json::Value, accept: bool, cx: &mut Context<Self>) {
        if self.queue(Action::DecideApproval {
            id: id.clone(),
            accept,
        }) {
            self.workspace
                .approvals
                .retain(|approval| approval.id != id);
        } else {
            self.workspace.notice = Some("Could not send the decision. Try again.".into());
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
                        item_id: None,
                        from_user: false,
                        text,
                    })
                }));
            }
        }
    }

    pub fn submit_prompt(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.status, Status::SignedIn { .. })
            || self.workspace.live.is_some()
            || self.workspace.project_editing
            || self.workspace.confirm_full_access
            || self.workspace.attachment_picker
            || self.workspace.goal_editor_open
            || self.workspace.goal_waiting
        {
            return;
        }
        let (thread, cwd) = match &self.workspace.page {
            Page::Home => (None, self.workspace.project.clone()),
            Page::Chat {
                id,
                cwd,
                messages: Load::Ready(_),
                ..
            } => (id.clone(), cwd.clone()),
            _ => return,
        };
        let draft = self.composer.read(cx).value();
        let text = draft.trim();
        let goal = self.effective_goal();
        if text.is_empty() && self.workspace.attachments.is_empty() && goal.is_none() {
            return;
        }
        let title = if !text.is_empty() {
            text.to_owned()
        } else if let Some(goal) = goal {
            goal.to_owned()
        } else {
            crate::attachments::file_name(&self.workspace.attachments[0])
        };
        let mut visible = if text.is_empty() {
            goal.unwrap_or_default().to_owned()
        } else {
            text.to_owned()
        };
        for path in &self.workspace.attachments {
            if !visible.is_empty() {
                visible.push('\n');
            }
            visible.push_str("Attachment: ");
            visible.push_str(&crate::attachments::file_name(path));
        }
        if !self.queue(Action::SendPrompt {
            thread,
            cwd: cwd.clone(),
            permissions: self.workspace.permissions.clone(),
            draft: Draft {
                text: text.into(),
                attachments: self.workspace.attachments.clone(),
                model: self
                    .workspace
                    .selected_model
                    .as_ref()
                    .map(|model| model.id.clone()),
                goal: goal.map(str::to_owned),
                goal_edit: self.workspace.goal_edit.clone(),
            },
        }) {
            self.workspace.notice = Some("Could not send the prompt. Try again.".into());
            cx.notify();
            return;
        }
        if matches!(self.workspace.page, Page::Home) {
            self.workspace.page = Page::Chat {
                id: None,
                cwd,
                title: title.chars().take(64).collect(),
                messages: Load::Ready(Vec::new()),
            };
        }
        self.workspace.pending_message = Some(visible);
        self.workspace.notice = None;
        self.workspace.diff = None;
        self.workspace.live = Some(cx.new(|_| LiveReply {
            text: String::new(),
        }));
        self.workspace.scroll.scroll_to_bottom();
        cx.notify();
    }

    fn select_project(
        &mut self,
        project: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace.live.is_some()
            || self.workspace.project_editing
            || self.workspace.attachment_picker
        {
            return;
        }
        self.workspace.project_notice = None;
        self.workspace.project = project;
        self.new_chat(window, cx);
        self.load_chats();
        cx.notify();
    }

    fn add_project(&mut self, cx: &mut Context<Self>) {
        if self.workspace.live.is_some()
            || self.workspace.project_editing
            || self.workspace.attachment_picker
        {
            return;
        }
        self.workspace.project_notice = None;
        self.workspace.project_editing = true;
        cx.notify();
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose a project folder".into()),
        });
        cx.spawn(async move |view, cx| {
            let result = picker.await;
            let _ = view.update(cx, |view, cx| {
                match result {
                    Ok(Ok(Some(paths))) if let Some(path) = paths.first().cloned() => {
                        if view.queue(Action::AddProject(path)) {
                            return;
                        }
                        view.workspace.project_notice =
                            Some("Could not add the project. Try again.".into());
                    }
                    Ok(Err(error)) => {
                        view.workspace.project_notice =
                            Some(format!("Could not open the folder picker: {error}"));
                    }
                    Err(_) => {
                        view.workspace.project_notice =
                            Some("The folder picker closed unexpectedly.".into())
                    }
                    Ok(Ok(_)) => {}
                }
                view.workspace.project_editing = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn remove_project(&mut self, cx: &mut Context<Self>) {
        if self.workspace.live.is_some()
            || self.workspace.project_editing
            || self.workspace.attachment_picker
        {
            return;
        }
        if let Some(path) = self.workspace.project.clone() {
            self.workspace.project_notice = None;
            if self.queue(Action::RemoveProject(path)) {
                self.workspace.project_editing = true;
            } else {
                self.workspace.project_notice =
                    Some("Could not remove the project. Try again.".into());
            }
            cx.notify();
        }
    }

    fn new_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace.live.is_none() && !self.workspace.attachment_picker {
            self.reset_draft_extras();
            self.workspace.page = Page::Home;
            self.workspace.jump = None;
            self.workspace.notice = None;
            self.workspace.permissions = Permissions::ReadOnly;
            self.workspace.confirm_full_access = false;
            self.workspace.diff = None;
            self.workspace.diff_open = false;
            self.composer
                .update(cx, |input, cx| input.set_value("", window, cx));
            cx.focus_view(&self.composer, window);
            cx.notify();
        }
    }

    fn composer(&self, ready: bool, cx: &mut Context<Self>) -> Div {
        let running = self.workspace.live.is_some();
        let ready = ready
            && !self.workspace.project_editing
            && !self.workspace.confirm_full_access
            && !self.workspace.attachment_picker
            && !self.workspace.goal_editor_open
            && !self.workspace.goal_waiting;
        let disabled = running || !ready;
        let has_input = !self.composer.read(cx).value().trim().is_empty()
            || !self.workspace.attachments.is_empty()
            || self.effective_goal().is_some();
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
            .on_click(cx.listener(|view, _, _, cx| view.stop_turn(cx)))
        } else {
            button("send-prompt", "Send", true)
                .disabled(!ready || !has_input)
                .on_click(cx.listener(|view, _, window, cx| view.submit_prompt(window, cx)))
        };

        div()
            .w_full()
            .max_w(px(680.))
            .flex()
            .flex_col()
            .gap_2()
            .when(self.workspace.goal_editor_open, |composer| {
                composer.child(self.goal_editor(cx))
            })
            .when_some(self.effective_goal(), |composer, goal| {
                composer.child(
                    div()
                        .text_sm()
                        .text_color(rgb(MUTED))
                        .child(format!("Goal: {goal}")),
                )
            })
            .child(self.permissions(running, cx))
            .when(self.workspace.confirm_full_access, |composer| {
                composer.child(self.full_access_confirmation(cx))
            })
            .when_some(self.workspace.notice.clone(), |composer, notice| {
                composer.child(div().text_sm().text_color(rgb(MUTED)).child(notice))
            })
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_2()
                    .rounded_lg()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .when(!self.workspace.attachments.is_empty(), |frame| {
                        frame.child(self.attachment_chips(cx))
                    })
                    .child(
                        Textarea::new(&self.composer)
                            .appearance(false)
                            .disabled(disabled),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .flex_wrap()
                            .gap_2()
                            .justify_between()
                            .child(self.plus_menu(disabled, cx))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(self.model_picker(disabled, cx))
                                    .child(action),
                            ),
                    ),
            )
    }

    fn load_chats(&mut self) {
        self.workspace.chats = if self.queue(Action::ListChats(self.workspace.project.clone())) {
            Load::Loading
        } else {
            Load::Failed("Could not request recent chats.".into())
        };
    }

    fn open_chat(&mut self, id: String, title: String, cwd: Option<PathBuf>) {
        if self.workspace.live.is_some() || self.workspace.attachment_picker {
            return;
        }
        self.reset_draft_extras();
        self.workspace.notice = None;
        self.workspace.permissions = Permissions::ReadOnly;
        self.workspace.confirm_full_access = false;
        self.workspace.diff = None;
        self.workspace.diff_open = false;
        self.workspace.scroll = ScrollHandle::new();
        self.workspace.jump = None;
        let messages = if self.queue(Action::ReadChat(id.clone())) {
            self.workspace.goal_waiting = self.queue(Action::ReadGoal(id.clone()));
            Load::Loading
        } else {
            Load::Failed("Could not request this chat.".into())
        };
        self.workspace.page = Page::Chat {
            id: Some(id),
            cwd,
            title,
            messages,
        };
    }

    pub fn can_open_search_hit(&self) -> bool {
        matches!(self.status, Status::SignedIn { .. })
            && !self.closing
            && self.workspace.live.is_none()
            && !self.workspace.project_editing
            && !self.workspace.attachment_picker
    }

    pub fn open_search_hit(
        &mut self,
        hit: crate::chat_search::Hit,
        item_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_open_search_hit() {
            return;
        }
        self.composer
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.open_chat(hit.id, hit.title, hit.cwd);
        self.workspace.jump = item_id.map(|id| TranscriptJump {
            id,
            scrolled: Rc::default(),
        });
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub fn shortcut_new_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.can_open_search_hit() {
            self.close_search(window, cx);
            self.dismiss_menu(cx);
            self.new_chat(window, cx);
        }
    }

    pub fn shortcut_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.can_open_search_hit() {
            self.close_search(window, cx);
            self.dismiss_menu(cx);
            if !matches!(self.workspace.page, Page::Settings(_)) {
                self.workspace.page = Page::Settings(SettingsTab::Account);
                self.workspace.confirm_full_access = false;
            }
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    pub fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        if matches!(self.status, Status::SignedIn { .. }) {
            self.dismiss_menu(cx);
            self.workspace.sidebar = !self.workspace.sidebar;
            cx.notify();
        }
    }

    pub fn focus_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.can_open_search_hit() && !matches!(self.workspace.page, Page::Settings(_)) {
            self.close_search(window, cx);
            self.dismiss_menu(cx);
            cx.focus_view(&self.composer, window);
        }
    }

    pub fn stop_turn(&mut self, cx: &mut Context<Self>) {
        if self.workspace.live.is_some() && !self.workspace.stopping && self.queue(Action::StopTurn)
        {
            self.workspace.stopping = true;
            cx.notify();
        }
    }

    pub fn toggle_changes(&mut self, cx: &mut Context<Self>) {
        if matches!(self.workspace.page, Page::Chat { .. }) {
            self.workspace.diff_open = !self.workspace.diff_open;
            cx.notify();
        }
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
            .on_click(cx.listener(|view, _, _, cx| view.toggle_sidebar(cx)))
    }

    pub fn workspace(
        &self,
        email: &str,
        plan: &str,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let panel_open =
            self.workspace.diff_open && matches!(self.workspace.page, Page::Chat { .. });
        let show_sidebar =
            self.workspace.sidebar && (!panel_open || window.viewport_size().width >= px(820.));
        div()
            .size_full()
            .min_w_0()
            .flex()
            .when(show_sidebar, |layout| layout.child(self.sidebar(cx)))
            .child(match &self.workspace.page {
                Page::Home => self.home(cx),
                Page::Chat {
                    id,
                    title,
                    cwd,
                    messages,
                } => self.conversation(id.as_deref(), title, cwd.as_deref(), messages, window, cx),
                Page::Settings(tab) => self.settings(*tab, email, plan, cx),
            })
            .when(panel_open, |layout| {
                layout.child(self.diff_panel(window, cx))
            })
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> Div {
        let home = nav_row("workspace-home", matches!(self.workspace.page, Page::Home))
            .font_weight(FontWeight::SEMIBOLD)
            .child("New chat")
            .on_click(cx.listener(|view, _, window, cx| view.shortcut_new_chat(window, cx)));
        let search = nav_row("workspace-search", false)
            .child("Search chats")
            .on_click(cx.listener(|view, _, window, cx| view.show_search(window, cx)));
        let mut chats = div()
            .id("recent-chats")
            .w_full()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_2()
            .pb_2()
            .child(self.project_list(cx))
            .child(sidebar_heading("Recent chats"));
        match &self.workspace.chats {
            Load::Ready(items) if !items.is_empty() => {
                for chat in items {
                    let selected = matches!(&self.workspace.page, Page::Chat { id, .. } if id.as_deref() == Some(&chat.id));
                    let id = chat.id.clone();
                    let title = chat.title.clone();
                    let cwd = chat.cwd.clone().or_else(|| self.workspace.project.clone());
                    chats = chats.child(
                        nav_row(SharedString::from(format!("chat-{}", chat.id)), selected)
                            .truncate()
                            .child(chat.title.clone())
                            .on_click(cx.listener(move |view, _, window, cx| {
                                if view.workspace.live.is_none() && !view.workspace.project_editing
                                {
                                    view.composer
                                        .update(cx, |input, cx| input.set_value("", window, cx));
                                    view.open_chat(id.clone(), title.clone(), cwd.clone());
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
        let settings = nav_row(
            "workspace-settings",
            matches!(self.workspace.page, Page::Settings(_)),
        )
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
            .child(div().w_full().px_2().child(home).child(search))
            .child(chats)
            .child(
                div()
                    .w_full()
                    .border_t_1()
                    .border_color(rgb(BORDER))
                    .p_2()
                    .child(settings),
            )
    }

    fn project_list(&self, cx: &mut Context<Self>) -> Div {
        let unavailable = self.workspace.live.is_some() || self.workspace.project_editing;
        let mut list = div()
            .w_full()
            .flex()
            .flex_col()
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
                nav_row("all-project-chats", self.workspace.project.is_none())
                    .child("All chats")
                    .on_click(
                        cx.listener(|view, _, window, cx| view.select_project(None, window, cx)),
                    ),
            );

        for (index, folder) in self.workspace.projects.iter().enumerate() {
            let selected = self.workspace.project.as_ref() == Some(folder);
            let name = project_name(folder).to_owned();
            let path = folder.clone();
            list = list.child(
                nav_row(("project", index), selected)
                    .truncate()
                    .child(name)
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.select_project(Some(path.clone()), window, cx)
                    })),
            );
        }
        list.when_some(self.workspace.project_notice.clone(), |list, notice| {
            list.child(div().px_2().text_sm().text_color(rgb(MUTED)).child(notice))
        })
    }

    fn home(&self, cx: &mut Context<Self>) -> Div {
        let project = self.workspace.project.as_deref();
        let title = project.map_or("What are we working on?", project_name);
        canvas()
            .items_center()
            .justify_center()
            .p_6()
            .gap_5()
            .when(!self.workspace.sidebar, |content| {
                content.when_some(self.workspace.project_notice.clone(), |content, notice| {
                    content.child(div().text_sm().text_color(rgb(MUTED)).child(notice))
                })
            })
            .child(heading(title.to_owned()))
            .when_some(project, |content, folder| {
                content.child(
                    div()
                        .max_w(px(680.))
                        .text_sm()
                        .text_color(rgb(MUTED))
                        .child(folder.display().to_string()),
                )
            })
            .child(self.composer(true, cx))
            .when(project.is_some(), |content| {
                content.child(
                    button("remove-project", "Remove from sidebar", false)
                        .disabled(self.workspace.project_editing)
                        .on_click(cx.listener(|view, _, _, cx| view.remove_project(cx))),
                )
            })
    }

    fn settings(
        &self,
        selected: SettingsTab,
        email: &str,
        plan: &str,
        cx: &mut Context<Self>,
    ) -> Div {
        let tabs = [
            SettingsTab::Account,
            SettingsTab::Connectors,
            SettingsTab::Shortcuts,
        ]
        .map(|tab| {
            let label = tab.label();
            nav_row(label, tab == selected)
                .w_auto()
                .child(label)
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.workspace.page = Page::Settings(tab);
                    if tab == SettingsTab::Connectors && view.workspace.connectors.is_none() {
                        view.load_connectors(cx);
                    }
                    cx.notify();
                }))
        });

        canvas()
            .child(
                div()
                    .flex_none()
                    .px_6()
                    .pt_5()
                    .pb_2()
                    .child(heading("Settings")),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .gap_2()
                    .px_6()
                    .pb_3()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .children(tabs),
            )
            .child(match selected {
                SettingsTab::Account => self.account_settings(email, plan),
                SettingsTab::Connectors => self.connectors(cx),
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

    fn connectors(&self, cx: &mut Context<Self>) -> Div {
        let refresh = button("refresh-connectors", "Refresh", false)
            .disabled(matches!(self.workspace.connectors, Some(Load::Loading)))
            .on_click(cx.listener(|view, _, _, cx| view.load_connectors(cx)));

        let mut content = div()
            .id("connector-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_6()
            .py_4();
        match &self.workspace.connectors {
            None | Some(Load::Loading) => {
                content = content.child(sidebar_note("Loading connectors…"))
            }
            Some(Load::Failed(error)) => {
                content = content.child(div().text_sm().child(error.clone()))
            }
            Some(Load::Ready(entries)) if entries.is_empty() => {
                content = content.child(sidebar_note(
                    "No connectors are available to this Codex profile.",
                ));
            }
            Some(Load::Ready(entries)) => {
                content = content.children(entries.iter().map(|entry| {
                    let state = if !entry.accessible {
                        "Unavailable"
                    } else if entry.enabled {
                        "Enabled"
                    } else {
                        "Available"
                    };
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
                                .child(div().text_xs().text_color(rgb(MUTED)).child(state)),
                        )
                        .when_some(entry.description.clone(), |row, description| {
                            row.child(
                                div()
                                    .mt_1()
                                    .text_sm()
                                    .text_color(rgb(MUTED))
                                    .child(description),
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
            .child(
                div()
                    .flex_none()
                    .flex()
                    .justify_end()
                    .px_6()
                    .pt_3()
                    .child(refresh),
            )
            .child(content)
    }

    fn account_settings(&self, email: &str, plan: &str) -> Div {
        div()
            .flex_1()
            .min_h_0()
            .p_6()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("ChatGPT account"),
            )
            .child(div().text_sm().child(email.to_owned()))
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(MUTED))
                    .child(format!("ChatGPT plan · {plan}")),
            )
    }

    fn diff_panel(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        div()
            .w((window.viewport_size().width * 0.43).min(px(440.)))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .border_l_1()
            .border_color(rgb(BORDER))
            .bg(rgb(SURFACE))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Turn changes"),
                    )
                    .child(button("close-diff", "Close", false).on_click(cx.listener(
                        |view, _, _, cx| {
                            view.workspace.diff_open = false;
                            cx.notify();
                        },
                    ))),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .overflow_hidden()
                    .map(|body| {
                        if let Some(diff) = &self.workspace.diff {
                            body.child(Diff::new(diff).size_full())
                        } else {
                            body.p_3()
                                .text_sm()
                                .text_color(rgb(MUTED))
                                .child("No file changes reported.")
                        }
                    }),
            )
    }

    fn conversation(
        &self,
        id: Option<&str>,
        title: &str,
        cwd: Option<&Path>,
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
                let layout = (
                    window.viewport_size().width,
                    self.workspace.sidebar,
                    self.workspace.diff_open,
                );
                let target = self.workspace.jump.as_ref().and_then(|jump| {
                    messages
                        .iter()
                        .position(|message| message.read(cx).item_id.as_ref() == Some(&jump.id))
                });
                let mut body =
                    body.children(messages.iter().enumerate().map(|(index, message)| {
                        let block = CompletedMessage::element(message, layout, cx);
                        if target == Some(index) {
                            div()
                                .rounded_md()
                                .bg(rgb(HOVER))
                                .child(block)
                                .into_any_element()
                        } else {
                            block
                        }
                    }));
                if let Some(jump) = &self.workspace.jump
                    && let Some(target) = target
                    && !jump.scrolled.get()
                {
                    let scroll = self.workspace.scroll.clone();
                    let scrolled = jump.scrolled.clone();
                    body = body.on_children_prepainted(move |bounds, window, _| {
                        if let Some(selected) = bounds.get(target)
                            && !scrolled.replace(true)
                        {
                            let distance = selected.top() - bounds[0].top();
                            scroll.set_offset(gpui_kit::point(px(0.), -distance));
                            window.on_next_frame(|window, _| window.refresh());
                        }
                    });
                }
                body
            }
            Load::Failed(error) => {
                let id = id.map(str::to_owned);
                let title = title.to_owned();
                let cwd = cwd.map(Path::to_owned);
                body.items_start().child(error.clone()).child(
                    button("retry-chat", "Retry", false).on_click(cx.listener(
                        move |view, _, _, cx| {
                            if let Some(id) = &id {
                                view.open_chat(id.clone(), title.clone(), cwd.clone());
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
        body = body.children(self.workspace.approvals.iter().map(|card| {
            div()
                .id(SharedString::from(format!("approval-{}", card.id)))
                .child(self.approval_card(card, cx))
        }));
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
                    .child(
                        button("toggle-diff", "Changes", false)
                            .on_click(cx.listener(|view, _, _, cx| view.toggle_changes(cx))),
                    )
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

struct ApprovalCard {
    id: serde_json::Value,
    reason: Option<String>,
    paths: Vec<String>,
    diff: Option<Entity<DiffState>>,
}

type MessageLayout = (Pixels, bool, bool);

struct TranscriptJump {
    id: String,
    scrolled: Rc<Cell<bool>>,
}

struct CompletedMessage {
    item_id: Option<String>,
    from_user: bool,
    text: SharedString,
    layout: Cell<MessageLayout>,
    measured: Rc<Cell<Option<(MessageLayout, Pixels)>>>,
}

impl CompletedMessage {
    fn new(message: ChatMessage) -> Self {
        Self {
            item_id: message.item_id,
            from_user: message.from_user,
            text: message.text.into(),
            layout: Cell::new((px(0.), false, false)),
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

fn heading(label: impl Into<SharedString>) -> Div {
    div()
        .text_2xl()
        .font_weight(FontWeight::SEMIBOLD)
        .child(label.into())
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

fn project_name(folder: &Path) -> &str {
    folder
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("/")
}

fn sidebar_heading(label: &'static str) -> Div {
    div()
        .px_2()
        .pt_4()
        .pb_2()
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(MUTED))
        .child(label)
}
