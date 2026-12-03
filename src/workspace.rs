use gpui_kit::assets::IconName;
// promptato: max-lines=1638 -- the existing workspace state and GPUI event handlers are kept together
mod activity;
mod connector_settings;
mod follow_up;
mod message_actions;
mod model_picker;
mod prediction;
mod settings;
mod sidebar;
mod transcript;

use transcript::transcript_scroll;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::{cell::Cell, rc::Rc};

use gpui_kit::component::{
    Disableable, Sizable, Size,
    button::ButtonVariants,
    diff::{Diff, DiffFile, DiffState},
    input::Input,
    menu::{DropdownMenu, PopupMenuItem},
    sidebar::SidebarToggleButton,
    text::{TextView, TextViewState},
};
use gpui_kit::{
    AnyElement, Context, Div, Entity, FollowMode, FontWeight, ListState, PathPromptOptions, Pixels,
    SharedString, Stateful, Window, canvas as paint_canvas, div, prelude::*, px, rgb,
};

use crate::{
    Promptato,
    app_server::{
        Action, CODEX_PROVIDER, ChatMessage, ChatSummary, Draft, GoalEdit, McpServer, Model,
        Permissions, Status, StreamChange, Update,
    },
    button,
    chat_provider::ChatProvider,
    chrome::{BORDER, HOVER, MUTED, SURFACE, TEXT, icon_button},
    codex_projects::{ChatScope, CodexProject},
};

enum Page {
    Home,
    Chat {
        provider: ChatProvider,
        id: Option<String>,
        title: String,
        cwd: Option<PathBuf>,
        messages: Load<CompletedMessages>,
    },
    Settings(SettingsTab),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    Account,
    Connectors,
    McpServers,
    Browser,
    Shortcuts,
}

impl SettingsTab {
    const fn label(self) -> &'static str {
        match self {
            Self::Account => "Account",
            Self::Connectors => "Connectors",
            Self::McpServers => "MCP Servers",
            Self::Browser => "Browser",
            Self::Shortcuts => "Shortcuts",
        }
    }
}

enum Load<T> {
    Loading,
    Ready(T),
    Failed(String),
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "These local UI flags represent independent controls and operations."
)]
pub struct Workspace {
    sidebar: bool,
    projects: Vec<PathBuf>,
    codex_projects: Vec<CodexProject>,
    selected_codex_project: Option<String>,
    project: Option<PathBuf>,
    project_notice: Option<String>,
    project_editing: bool,
    project_editor: Option<sidebar::ProjectEditor>,
    page: Page,
    project_chats: HashMap<ChatScope, Load<Vec<ChatSummary>>>,
    recent_chats: Load<Vec<ChatSummary>>,
    collapsed_projects: HashSet<ChatScope>,
    expanded_history: HashSet<ChatScope>,
    live: Option<Entity<LiveReply>>,
    live_index: Option<usize>,
    activities: HashMap<String, Entity<CompletedMessage>>,
    stopping: bool,
    prediction: Option<prediction::ComposerPrediction>,
    notice: Option<String>,
    scroll: ListState,
    chat_model: Option<crate::app_server::ChatModel>,
    jump: Option<TranscriptJump>,
    permissions: Permissions,
    confirm_full_access: bool,
    models: Load<Vec<Model>>,
    connections: connector_settings::ConnectionPanel,
    mcp_servers: Option<Load<Vec<McpServer>>>,
    browser_control: (bool, Option<String>),
    attachments: Vec<PathBuf>,
    attachment_picker: bool,
    goal: Option<String>,
    goal_edit: GoalEdit,
    goal_editor_open: bool,
    goal_waiting: bool,
    pending_message: Option<String>,
    follow_up: Option<follow_up::FollowUp>,
    approvals: Vec<ApprovalCard>,
    diff: Option<Entity<DiffState>>,
    diff_open: bool,
}

impl Default for Workspace {
    fn default() -> Self {
        Self {
            sidebar: true,
            projects: Vec::new(),
            codex_projects: Vec::new(),
            selected_codex_project: None,
            project: None,
            project_notice: None,
            project_editing: false,
            project_editor: None,
            page: Page::Home,
            project_chats: HashMap::new(),
            recent_chats: Load::Loading,
            collapsed_projects: HashSet::new(),
            expanded_history: HashSet::new(),
            live: None,
            live_index: None,
            activities: HashMap::new(),
            stopping: false,
            prediction: None,
            notice: None,
            scroll: transcript_scroll(),
            chat_model: None,
            jump: None,
            permissions: Permissions::FullAccess,
            confirm_full_access: false,
            models: Load::Loading,
            connections: connector_settings::ConnectionPanel::default(),
            mcp_servers: None,
            browser_control: (true, None),
            attachments: Vec::new(),
            attachment_picker: false,
            goal: None,
            goal_edit: GoalEdit::Keep,
            goal_editor_open: false,
            goal_waiting: false,
            pending_message: None,
            follow_up: None,
            approvals: Vec::new(),
            diff: None,
            diff_open: false,
        }
    }
}

impl Promptato {
    #[expect(
        clippy::excessive_nesting,
        reason = "Existing callback and protocol branches stay together during lint adoption."
    )]
    #[expect(
        clippy::too_many_lines,
        reason = "Keep the existing control flow together while adopting the lint policy."
    )]
    #[expect(
        clippy::cognitive_complexity,
        reason = "Keep the existing state transitions together while adopting the lint policy."
    )]
    pub fn apply_update(&mut self, update: Update, window: &mut Window, cx: &mut Context<Self>) {
        match update {
            Update::BrowserEnabled(enabled, notice) => {
                self.workspace.browser_control = (enabled, notice);
            }
            Update::Search(response) => {
                self.apply_search(response, window, cx);
                return;
            }
            Update::Account(status) => {
                if matches!(status, Status::SignedIn { .. }) {
                    self.load_recent_chats();
                    self.load_models();
                    let _ = self.queue(Action::ListCodexProjects);
                }
                self.status = status;
                self.code_copied = false;
            }
            Update::Models(result) => self.workspace.models = result.into(),
            Update::Connection(event) => self.apply_connection_event(event, cx),
            Update::McpServers(result) => self.workspace.mcp_servers = Some(result.into()),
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
            Update::TurnAccepted => self.turn_accepted(window, cx),
            Update::Steered(result) => self.follow_up_steered(result, cx),
            Update::Chats { scope, result } => {
                if scope == ChatScope::All {
                    self.workspace.recent_chats = result.into();
                } else {
                    self.workspace.project_chats.insert(scope, result.into());
                }
            }
            Update::CodexProjects(result) => match result {
                Ok(projects) => {
                    self.prefetch_project_chats(projects.iter().map(CodexProject::scope).collect());
                    self.workspace.codex_projects = projects;
                }
                Err(error) => self.workspace.project_notice = Some(format!("{error:#}")),
            },
            Update::Projects(result) => match result {
                Ok(projects) => {
                    self.prefetch_project_chats(
                        projects.iter().cloned().map(ChatScope::Folder).collect(),
                    );
                    self.workspace.projects = projects;
                }
                Err(error) => self.workspace.project_notice = Some(format!("{error:#}")),
            },
            Update::ProjectAdded(result) => {
                self.workspace.project_editing = false;
                match result {
                    Ok((projects, path)) => {
                        self.workspace.projects = projects;
                        self.select_project(Some(path), window, cx);
                        self.load_chats();
                    }
                    Err(error) => self.workspace.project_notice = Some(format!("{error:#}")),
                }
            }
            Update::ProjectRemoved(result) => {
                self.workspace.project_editing = false;
                match result {
                    Ok(projects) => {
                        self.workspace.projects = projects;
                        if let ChatScope::Folder(path) = self.chat_scope()
                            && !self.workspace.projects.contains(&path)
                        {
                            self.select_project(None, window, cx);
                        }
                    }
                    Err(error) => self.workspace.project_notice = Some(format!("{error:#}")),
                }
            }
            Update::Conversation { id, result } => {
                if let Page::Chat { id: selected, messages, .. } = &mut self.workspace.page
                    && selected.as_deref() == Some(&id)
                {
                    match result {
                        Ok(conversation) => {
                            let owner = cx.weak_entity();
                            self.workspace.chat_model = Some(conversation.model);
                            *messages = Load::Ready(Rc::new(
                                conversation
                                    .messages
                                    .into_iter()
                                    .map(|message| {
                                        cx.new(|_| CompletedMessage::new(message, owner.clone()))
                                    })
                                    .collect(),
                            ));
                            self.set_diff(conversation.patches, cx);
                            if let Some(turn) = conversation.latest_completed_turn {
                                self.request_prediction(
                                    crate::app_server::prediction::Source { thread: id, turn },
                                    true,
                                    cx,
                                );
                            }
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
                    self.workspace.scroll.set_follow_mode(FollowMode::Tail);
                    self.workspace.scroll.scroll_to_end();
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
                let send_follow_up = notice.is_none() && !self.workspace.stopping;
                self.follow_up_turn_ended();
                self.workspace.pending_message = None;
                self.apply_stream(tail, cx);
                self.finish_reply(None, cx);
                self.finish_activities(notice.is_some(), cx);
                self.workspace.live = None;
                self.workspace.notice = notice;
                self.workspace.stopping = false;
                self.workspace.approvals.clear();
                self.load_recent_chats();
                self.load_chats();
                if send_follow_up {
                    self.send_automatic_follow_up(cx);
                }
            }
            Update::PredictionCandidate(source) => self.request_prediction(source, false, cx),
            Update::Prediction { source, text } => self.receive_prediction(&source, text),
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

    #[expect(
        clippy::excessive_nesting,
        reason = "Existing callback and protocol branches stay together during lint adoption."
    )]
    fn plus_menu(&self, disabled: bool, cx: &Context<Self>) -> impl IntoElement {
        let view = cx.weak_entity();
        let has_goal = self.effective_goal().is_some();
        icon_button("composer-add", IconName::Plus, "Add to message")
            .disabled(disabled)
            .dropdown_menu(move |menu, _, _| {
                let attach = view.clone();
                let edit_goal = view.clone();
                let clear_goal = view.clone();
                menu.item(PopupMenuItem::new("Attach files…").on_click(move |_, _, cx| {
                    let _ = attach.update(cx, Self::pick_attachments);
                }))
                .item(
                    PopupMenuItem::new(if has_goal { "Edit goal…" } else { "Set goal…" }).on_click(
                        move |_, window, cx| {
                            let _ = edit_goal.update(cx, |view, cx| {
                                let goal = view.effective_goal().unwrap_or_default().to_owned();
                                view.workspace.goal_editor_open = true;
                                view.goal_input
                                    .update(cx, |input, cx| input.set_value(goal, window, cx));
                                cx.focus_view(&view.goal_input, window);
                                cx.notify();
                            });
                        },
                    ),
                )
                .when(has_goal, |menu| {
                    menu.item(PopupMenuItem::new("Remove goal").on_click(move |_, _, cx| {
                        let _ = clear_goal.update(cx, |view, cx| {
                            if let Page::Chat { id: Some(thread), .. } = &view.workspace.page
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

    #[expect(
        clippy::excessive_nesting,
        reason = "Existing callback and protocol branches stay together during lint adoption."
    )]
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
                            Some(format!("Could not open the file picker: {error}"));
                    }
                    Err(_) => {
                        view.workspace.notice = Some("The file picker closed unexpectedly.".into());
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

    fn goal_editor(&self, cx: &Context<Self>) -> Div {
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

    fn attachment_chips(&self, cx: &Context<Self>) -> Div {
        div().flex().flex_wrap().gap_2().children(
            self.workspace.attachments.iter().enumerate().map(|(index, path)| {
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
                                view.workspace.attachments.retain(|attachment| *attachment != path);
                                cx.notify();
                            })),
                    )
            }),
        )
    }

    fn reset_draft_extras(&mut self) {
        self.clear_prediction();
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
        if self.workspace.selected_codex_project.is_some()
            && !self.workspace.projects.iter().any(|saved| saved == project)
        {
            return None;
        }
        match &self.workspace.page {
            Page::Home => Some(project),
            Page::Chat { cwd, .. } if cwd.as_deref() == Some(project) => Some(project),
            _ => None,
        }
    }

    #[expect(
        clippy::excessive_nesting,
        reason = "Existing callback and protocol branches stay together during lint adoption."
    )]
    fn permissions(&self, running: bool, cx: &Context<Self>) -> Div {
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
                .ghost()
                .compact()
                .with_size(Size::Small)
                .icon(IconName::Shield)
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
                                    view.set_permissions(Permissions::ReadOnly, cx);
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

    #[expect(
        clippy::unused_self,
        reason = "Keep the existing workspace view method grouped with the other view builders."
    )]
    fn full_access_confirmation(&self, cx: &Context<Self>) -> Div {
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

    fn approval_card(card: &ApprovalCard, owner: &gpui_kit::WeakEntity<Self>) -> Div {
        let approve_owner = owner.clone();
        let deny_owner = owner.clone();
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
            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child("Approve file edits?"))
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
                card.child(div().w_full().h(px(150.)).child(Diff::new(diff).size_full()))
            })
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(button("approve-file-edit", "Approve once", true).on_click(
                        move |_, _, cx| {
                            let _ = approve_owner.update(cx, |view, cx| {
                                view.decide_approval(approve.clone(), true, cx);
                            });
                        },
                    ))
                    .child(button("deny-file-edit", "Decline", false).on_click(move |_, _, cx| {
                        let _ = deny_owner.update(cx, |view, cx| {
                            view.decide_approval(deny.clone(), false, cx);
                        });
                    })),
            )
    }

    #[expect(
        clippy::needless_pass_by_value,
        reason = "Keep the existing ownership signature during lint adoption."
    )]
    fn decide_approval(&mut self, id: serde_json::Value, accept: bool, cx: &mut Context<Self>) {
        if self.queue(Action::DecideApproval { id: id.clone(), accept }) {
            self.workspace.approvals.retain(|approval| approval.id != id);
        } else {
            self.workspace.notice = Some("Could not send the decision. Try again.".into());
        }
        cx.notify();
    }

    #[expect(
        clippy::excessive_nesting,
        reason = "Existing callback and protocol branches stay together during lint adoption."
    )]
    fn apply_stream(&mut self, changes: Vec<StreamChange>, cx: &mut Context<Self>) {
        if self.workspace.live.is_none() {
            return;
        }
        for change in changes {
            match change {
                StreamChange::Activity(change) => self.apply_activity(change, cx),
                StreamChange::Append(delta) => {
                    if self.workspace.live_index.is_none()
                        && let Page::Chat { messages: Load::Ready(messages), .. } =
                            &self.workspace.page
                    {
                        self.workspace.live_index = Some(messages.len());
                    }
                    if let Some(live) = &self.workspace.live {
                        live.update(cx, |reply, cx| {
                            reply.text.push_str(&delta);
                            cx.notify();
                        });
                    }
                }
                StreamChange::Complete(text) => {
                    self.finish_reply(text, cx);
                    self.workspace.live = Some(cx.new(|_| LiveReply { text: String::new() }));
                    cx.notify();
                }
            }
        }
    }

    fn finish_reply(&mut self, text: Option<String>, cx: &mut Context<Self>) {
        let live_index = self.workspace.live_index.take();
        if let Some(live) = &self.workspace.live
            && let Page::Chat { messages: Load::Ready(messages), .. } = &mut self.workspace.page
        {
            let text = text.unwrap_or_else(|| live.read(cx).text.clone());
            if !text.is_empty() {
                let owner = cx.weak_entity();
                let index = live_index.unwrap_or(messages.len());
                Rc::make_mut(messages).insert(
                    index,
                    cx.new(|_| {
                        CompletedMessage::new(
                            ChatMessage { activity: None, item_id: None, from_user: false, text },
                            owner.clone(),
                        )
                    }),
                );
            }
        }
    }

    pub fn submit_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace.live.is_some() {
            self.queue_follow_up(window, cx);
            return;
        }
        if !matches!(self.status, Status::SignedIn { .. })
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
            Page::Chat { id, cwd, messages: Load::Ready(_), .. } => (id.clone(), cwd.clone()),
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
        let mut visible =
            if text.is_empty() { goal.unwrap_or_default().to_owned() } else { text.to_owned() };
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
                model: self.request_model().map(str::to_owned),
                effort: self.current_effort().map(str::to_owned),
                goal: goal.map(str::to_owned),
                goal_edit: self.workspace.goal_edit.clone(),
                project_id: self.workspace.selected_codex_project.clone(),
            },
        }) {
            self.workspace.notice = Some("Could not send the prompt. Try again.".into());
            cx.notify();
            return;
        }
        if matches!(self.workspace.page, Page::Home) {
            self.workspace.page = Page::Chat {
                provider: CODEX_PROVIDER,
                id: None,
                cwd,
                title: title.chars().take(64).collect(),
                messages: Load::Ready(Rc::default()),
            };
        }
        self.start_turn_preview(visible, cx);
    }

    fn start_turn_preview(&mut self, visible: String, cx: &mut Context<Self>) {
        self.clear_prediction();
        self.workspace.pending_message = Some(visible);
        self.workspace.notice = None;
        self.workspace.diff = None;
        self.workspace.live = Some(cx.new(|_| LiveReply { text: String::new() }));
        self.workspace.scroll.set_follow_mode(FollowMode::Tail);
        self.workspace.scroll.scroll_to_end();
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
        self.workspace.selected_codex_project = None;
        self.new_chat(window, cx);
        cx.notify();
    }

    #[expect(
        clippy::excessive_nesting,
        reason = "Existing callback and protocol branches stay together during lint adoption."
    )]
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
                            Some("The folder picker closed unexpectedly.".into());
                    }
                    Ok(Ok(_)) => {}
                }
                view.workspace.project_editing = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn new_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace.live.is_none() && !self.workspace.attachment_picker {
            self.reset_draft_extras();
            self.workspace.follow_up = None;
            self.workspace.page = Page::Home;
            self.remember_chat_model_for_new_chats();
            self.workspace.chat_model = None;
            self.workspace.scroll = transcript_scroll();
            self.workspace.jump = None;
            self.workspace.notice = None;
            self.workspace.permissions = Permissions::FullAccess;
            self.workspace.confirm_full_access = false;
            self.workspace.diff = None;
            self.workspace.diff_open = false;
            self.composer.update(cx, |input, cx| input.set_value("", window, cx));
            cx.focus_view(&self.composer, window);
            cx.notify();
        }
    }

    fn composer(&self, ready: bool, cx: &Context<Self>) -> Div {
        let running = self.workspace.live.is_some();
        let ready = ready
            && !self.workspace.project_editing
            && !self.workspace.confirm_full_access
            && !self.workspace.attachment_picker
            && !self.workspace.goal_editor_open
            && !self.workspace.goal_waiting;
        let input_disabled = !ready || (running && self.workspace.pending_message.is_some());
        let options_disabled = running || !ready;
        let has_input = !self.composer.read(cx).value().trim().is_empty()
            || !self.workspace.attachments.is_empty()
            || self.effective_goal().is_some();
        let action = if running {
            icon_button("stop-turn", IconName::Square, "Stop turn")
                .secondary()
                .disabled(self.workspace.stopping)
                .on_click(cx.listener(|view, _, _, cx| view.stop_turn(cx)))
        } else {
            icon_button("send-prompt", IconName::ArrowUp, "Send message")
                .primary()
                .disabled(!ready || !has_input)
                .on_click(cx.listener(|view, _, window, cx| view.submit_prompt(window, cx)))
        };

        div()
            .w_full()
            .max_w(px(680.))
            .flex()
            .flex_col()
            .gap_2()
            .when(self.workspace.goal_editor_open, |composer| composer.child(self.goal_editor(cx)))
            .when_some(self.effective_goal(), |composer, goal| {
                composer
                    .child(div().text_sm().text_color(rgb(MUTED)).child(format!("Goal: {goal}")))
            })
            .when(self.workspace.confirm_full_access, |composer| {
                composer.child(self.full_access_confirmation(cx))
            })
            .when_some(self.workspace.notice.clone(), |composer, notice| {
                composer.child(div().text_sm().text_color(rgb(MUTED)).child(notice))
            })
            .children(self.queued_follow_up(cx))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .rounded_lg()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .when(!self.workspace.attachments.is_empty(), |frame| {
                        frame.child(self.attachment_chips(cx))
                    })
                    .child(self.prediction_input(input_disabled, cx))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .flex_wrap()
                            .gap_2()
                            .justify_between()
                            .child(self.plus_menu(options_disabled, cx))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .flex_wrap()
                                    .gap_2()
                                    .child(self.model_picker(options_disabled, cx))
                                    .child(self.effort_picker(options_disabled, cx))
                                    .when(running, |controls| {
                                        controls.child(self.queue_action(input_disabled, cx))
                                    })
                                    .child(self.vim_toggle(cx))
                                    .child(action),
                            ),
                    ),
            )
            .child(self.permissions(running, cx))
    }

    fn chat_scope(&self) -> ChatScope {
        if let Some(project) = self
            .workspace
            .codex_projects
            .iter()
            .find(|project| Some(&project.id) == self.workspace.selected_codex_project.as_ref())
        {
            return project.scope();
        }
        self.workspace.project.clone().map_or(ChatScope::All, ChatScope::Folder)
    }

    fn load_recent_chats(&mut self) {
        self.workspace.recent_chats = if self.queue(Action::ListChats(ChatScope::All)) {
            Load::Loading
        } else {
            Load::Failed("Could not request recent chats.".into())
        };
    }

    fn load_chats(&mut self) {
        let scope = self.chat_scope();
        if scope != ChatScope::All {
            self.load_project_chats(scope);
        }
    }

    fn load_project_chats(&mut self, scope: ChatScope) {
        let state = if self.queue(Action::ListChats(scope.clone())) {
            Load::Loading
        } else {
            Load::Failed("Could not request project chats.".into())
        };
        self.workspace.project_chats.insert(scope, state);
    }

    fn prefetch_project_chats(&mut self, scopes: Vec<ChatScope>) {
        if !scopes.is_empty() && !self.queue(Action::PrefetchProjectChats(scopes.clone())) {
            self.workspace.project_chats.extend(
                scopes
                    .into_iter()
                    .map(|scope| (scope, Load::Failed("Could not request project chats.".into()))),
            );
        }
    }

    fn open_chat(
        &mut self,
        provider: ChatProvider,
        id: String,
        title: String,
        cwd: Option<PathBuf>,
    ) {
        if self.workspace.live.is_some() || self.workspace.attachment_picker {
            return;
        }
        self.reset_draft_extras();
        self.workspace.follow_up = None;
        self.workspace.notice = None;
        self.workspace.permissions = Permissions::FullAccess;
        self.workspace.confirm_full_access = false;
        self.workspace.diff = None;
        self.workspace.diff_open = false;
        self.workspace.scroll = transcript_scroll();
        self.workspace.chat_model = Some(crate::app_server::ChatModel::default());
        self.workspace.jump = None;
        let messages = if self.queue(Action::ReadChat(id.clone())) {
            self.workspace.goal_waiting = self.queue(Action::ReadGoal(id.clone()));
            Load::Loading
        } else {
            Load::Failed("Could not request this chat.".into())
        };
        self.workspace.page = Page::Chat { provider, id: Some(id), cwd, title, messages };
    }

    pub const fn can_open_search_hit(&self) -> bool {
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
        self.composer.update(cx, |input, cx| input.set_value("", window, cx));
        self.open_chat(hit.provider, hit.id, hit.title, hit.cwd);
        self.workspace.jump = item_id.map(|id| TranscriptJump { id, scrolled: Rc::default() });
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

    pub fn sidebar_toggle(&self, cx: &Context<Self>) -> SidebarToggleButton {
        SidebarToggleButton::new()
            .collapsed(!self.workspace.sidebar)
            .accessibility_label("Toggle sidebar")
            .on_click(cx.listener(|view, _, _, cx| view.toggle_sidebar(cx)))
    }

    pub fn workspace(
        &self,
        email: &str,
        plan: &str,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let panel_open =
            self.workspace.diff_open && matches!(self.workspace.page, Page::Chat { .. });
        let show_sidebar =
            self.workspace.sidebar && (!panel_open || window.viewport_size().width >= px(820.));
        let width = self.sidebar_width(window);
        div()
            .id("workspace-layout")
            .size_full()
            .min_w_0()
            .flex()
            .when(show_sidebar, |layout| {
                layout.child(self.sidebar(width, cx)).on_drag_move(cx.listener(
                    |view, event: &gpui_kit::DragMoveEvent<sidebar::SidebarDrag>, window, cx| {
                        let width = event.event.position.x - event.bounds.origin.x;
                        view.window_preferences.sidebar_width =
                            width.clamp(px(150.), Self::max_sidebar_width(window));
                        view.save_preferences();
                        cx.notify();
                    },
                ))
            })
            .child(match &self.workspace.page {
                Page::Home => self.home(cx),
                Page::Chat { provider, id, title, cwd, messages } => self.conversation(
                    *provider,
                    id.as_deref(),
                    title,
                    cwd.as_deref(),
                    messages,
                    window,
                    cx,
                ),
                Page::Settings(tab) => self.settings(*tab, email, plan, cx),
            })
            .when(panel_open, |layout| layout.child(self.diff_panel(window, cx)))
    }

    fn max_sidebar_width(window: &Window) -> Pixels {
        (window.viewport_size().width - px(245.)).clamp(px(150.), px(440.))
    }

    fn sidebar_width(&self, window: &Window) -> Pixels {
        self.window_preferences.sidebar_width.min(Self::max_sidebar_width(window))
    }

    fn home(&self, cx: &Context<Self>) -> Div {
        let project = self.workspace.project.as_deref();
        let title = self
            .workspace
            .codex_projects
            .iter()
            .find(|project| Some(&project.id) == self.workspace.selected_codex_project.as_ref())
            .map_or_else(
                || project.map_or("What are we working on?", project_name),
                |project| project.name.as_str(),
            );
        let title = self.project_display_name(&self.chat_scope().sidebar_key(), title);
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
            .when(matches!(self.chat_scope(), ChatScope::Folder(_)), |content| {
                content.child(
                    button("remove-project", "Remove from sidebar", false)
                        .disabled(self.workspace.project_editing)
                        .on_click(cx.listener(|view, _, _, cx| view.remove_project(cx))),
                )
            })
    }

    fn diff_panel(&self, window: &Window, cx: &Context<Self>) -> Div {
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
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child("Turn changes"))
                    .child(icon_button("close-diff", IconName::X, "Close changes panel").on_click(
                        cx.listener(|view, _, _, cx| {
                            view.workspace.diff_open = false;
                            cx.notify();
                        }),
                    )),
            )
            .child(div().flex_1().min_h_0().min_w_0().overflow_hidden().map(|body| {
                if let Some(diff) = &self.workspace.diff {
                    body.child(Diff::new(diff).size_full())
                } else {
                    body.p_3().text_sm().text_color(rgb(MUTED)).child("No file changes reported.")
                }
            }))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "The transcript view receives separate state, layout, and UI context."
    )]
    fn conversation(
        &self,
        provider: ChatProvider,
        id: Option<&str>,
        title: &str,
        cwd: Option<&Path>,
        messages: &Load<CompletedMessages>,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let transcript = self.transcript(provider, id, title, cwd, messages, window, cx);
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
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().min_w_0().truncate().child(title.to_owned()))
                            .child(provider.tag()),
                    )
                    .child(
                        icon_button("toggle-diff", IconName::PanelsTopLeft, "Toggle changes panel")
                            .on_click(cx.listener(|view, _, _, cx| view.toggle_changes(cx))),
                    )
                    .when(!self.workspace.sidebar && self.workspace.live.is_none(), |header| {
                        header.child(
                            button("new-chat-header", "New chat", false).on_click(
                                cx.listener(|view, _, window, cx| view.new_chat(window, cx)),
                            ),
                        )
                    }),
            )
            .child(transcript)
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

#[derive(Clone)]
struct ApprovalCard {
    id: serde_json::Value,
    reason: Option<String>,
    paths: Vec<String>,
    diff: Option<Entity<DiffState>>,
}

type MessageLayout = (Pixels, Pixels, bool);
type MessageMeasurement = (MessageLayout, Pixels);

struct TranscriptJump {
    id: String,
    scrolled: Rc<Cell<bool>>,
}

type CompletedMessages = Rc<Vec<Entity<CompletedMessage>>>;

struct CompletedMessage {
    owner: gpui_kit::WeakEntity<Promptato>,
    item_id: Option<String>,
    from_user: bool,
    text: SharedString,
    activity: Option<crate::app_server::activity::Activity>,
    activity_open: bool,
    markdown: Option<Entity<TextViewState>>,
    layout: Cell<MessageLayout>,
    measured: Rc<Cell<Option<MessageMeasurement>>>,
}

impl CompletedMessage {
    fn new(message: ChatMessage, owner: gpui_kit::WeakEntity<Promptato>) -> Self {
        Self {
            owner,
            item_id: message.item_id,
            from_user: message.from_user,
            text: message.text.into(),
            activity: message.activity,
            activity_open: false,
            markdown: None,
            layout: Cell::new((px(0.), px(0.), false)),
            measured: Rc::default(),
        }
    }

    fn element(message: &Entity<Self>, layout: MessageLayout, cx: &gpui_kit::App) -> AnyElement {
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

    fn markdown_view(&mut self, cx: &mut Context<Self>) -> Option<TextView> {
        if self.from_user || (self.activity.is_some() && !self.activity_open) {
            return None;
        }
        if self.markdown.is_none() {
            let text = self
                .activity
                .as_ref()
                .map_or_else(|| self.text.to_string(), activity::summary_text);
            let state = cx.new(|cx| TextViewState::markdown(&text, cx));
            cx.observe(&state, |row, _, cx| {
                row.measured.set(None);
                cx.notify();
            })
            .detach();
            self.markdown = Some(state);
        }
        self.markdown.as_ref().map(|state| format_transcript_markdown(TextView::new(state)))
    }
}

impl Render for CompletedMessage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let markdown = self.markdown_view(cx);
        let layout = self.layout.get();
        let measured = self.measured.clone();
        // A completed block keeps its measured height until the transcript width changes.
        div()
            .flex()
            .flex_col()
            .items_start()
            .w_full()
            .relative()
            .when(self.from_user, gpui_kit::Styled::items_end)
            .map(|row| {
                if let Some(activity) = &self.activity {
                    row.child(self.activity_block(activity, markdown, cx))
                } else {
                    row.child(message_block(self.from_user, self.text.clone(), markdown).w_full())
                        .child(message_actions::actions(
                            self.owner.clone(),
                            self.text.clone(),
                            self.from_user,
                        ))
                }
            })
            .child(
                paint_canvas(
                    move |bounds, _, _| measured.set(Some((layout, bounds.size.height))),
                    |_, (), _, _| {},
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
            div().text_sm().text_color(rgb(MUTED)).child("Codex is working…")
        } else {
            message_block(
                false,
                SharedString::default(),
                Some(format_transcript_markdown(TextView::markdown(
                    "live-reply",
                    self.text.clone(),
                ))),
            )
        }
    }
}

fn message_block(from_user: bool, text: SharedString, markdown: Option<TextView>) -> Div {
    div().flex().when(from_user, gpui_kit::Styled::justify_end).child(
        div()
            .min_w_0()
            .text_sm()
            .line_height(px(22.))
            .when(from_user, |bubble| {
                bubble.max_w(gpui_kit::relative(0.82)).rounded_lg().bg(rgb(HOVER)).px_4().py_2()
            })
            .map(
                |bubble| {
                    if from_user { bubble.child(text) } else { bubble.w_full().children(markdown) }
                },
            ),
    )
}

fn format_transcript_markdown(view: TextView) -> TextView {
    view.stream_fade(false)
        .link(|link, _| {
            url::Url::parse(link.url.as_str())
                .ok()
                .filter(|url| matches!(url.scheme(), "https" | "http"))
                .map(|_| link.clone())
        })
        .image_source(|_| gpui_kit::ImageSource::Custom(std::sync::Arc::new(|_, _| None)))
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
    div().flex_1().min_w_0().min_h_0().h_full().flex().flex_col().bg(rgb(SURFACE))
}

fn heading(label: impl Into<SharedString>) -> Div {
    div().text_2xl().font_weight(FontWeight::SEMIBOLD).child(label.into())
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
    div().px_2().py_2().text_sm().text_color(rgb(MUTED)).child(message)
}

fn project_name(folder: &Path) -> &str {
    folder.file_name().and_then(|name| name.to_str()).unwrap_or("/")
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
