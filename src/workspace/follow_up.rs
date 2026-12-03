use gpui_kit::{
    Context, Div, Window, assets::IconName, component::Disableable, div, prelude::*, rgb,
};

use super::{CompletedMessage, Load, Page};
use crate::{
    Promptato,
    app_server::{Action, ChatMessage, Draft, GoalEdit},
    chrome::{BORDER, MUTED, icon_button},
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Queued,
    Steering,
    Starting,
}

pub(super) struct FollowUp {
    text: String,
    state: State,
    automatic: bool,
}

impl Promptato {
    pub(super) fn queue_follow_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace.pending_message.is_some() || self.workspace.stopping {
            return;
        }
        let text = self.composer.read(cx).value().trim().to_owned();
        if text.is_empty() {
            return;
        }
        if self.workspace.follow_up.is_some() {
            self.workspace.notice = Some("A follow-up is already queued.".into());
        } else {
            self.workspace.follow_up =
                Some(FollowUp { text, state: State::Queued, automatic: true });
            self.workspace.notice = None;
            self.composer.update(cx, |input, cx| input.set_value("", window, cx));
        }
        cx.notify();
    }

    pub(super) fn queue_action(
        &self,
        disabled: bool,
        cx: &Context<Self>,
    ) -> gpui_kit::component::button::Button {
        icon_button("queue-follow-up", IconName::ListEnd, "Queue follow-up")
            .disabled(
                disabled
                    || self.workspace.stopping
                    || self.workspace.follow_up.is_some()
                    || self.composer.read(cx).value().trim().is_empty(),
            )
            .on_click(cx.listener(|view, _, window, cx| view.queue_follow_up(window, cx)))
    }

    pub(super) fn queued_follow_up(&self, cx: &Context<Self>) -> Option<Div> {
        let entry = self.workspace.follow_up.as_ref()?;
        let running = self.workspace.live.is_some();
        let available = entry.state == State::Queued;
        let label = if running { "Inject into current turn" } else { "Send follow-up" };
        let status = match entry.state {
            State::Queued if !entry.automatic || !running => "Ready to send",
            State::Queued => "Queued",
            State::Steering => "Injecting…",
            State::Starting => "Sending…",
        };
        Some(
            div()
                .flex()
                .items_center()
                .gap_2()
                .rounded_md()
                .border_1()
                .border_color(rgb(BORDER))
                .px_3()
                .py_1()
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .child(div().text_xs().text_color(rgb(MUTED)).child(status))
                        .child(div().truncate().text_sm().child(entry.text.clone())),
                )
                .child(
                    icon_button("send-follow-up", IconName::Send, label)
                        .disabled(!available || self.workspace.stopping)
                        .on_click(cx.listener(|view, _, _, cx| view.send_or_steer(cx))),
                )
                .child(
                    icon_button("edit-follow-up", IconName::Pencil, "Edit follow-up")
                        .disabled(!available)
                        .on_click(
                            cx.listener(|view, _, window, cx| view.edit_follow_up(window, cx)),
                        ),
                )
                .child(
                    icon_button("remove-follow-up", IconName::X, "Remove follow-up")
                        .disabled(!available)
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.workspace.follow_up = None;
                            cx.notify();
                        })),
                ),
        )
    }

    fn edit_follow_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.composer.read(cx).value().trim().is_empty() {
            self.workspace.notice =
                Some("Send or clear the current draft before editing the queued follow-up.".into());
            cx.notify();
            return;
        }
        if let Some(entry) = self.workspace.follow_up.take() {
            self.composer.update(cx, |input, cx| input.set_value(&entry.text, window, cx));
            cx.focus_view(&self.composer, window);
            self.workspace.notice = None;
            cx.notify();
        }
    }

    fn send_or_steer(&mut self, cx: &mut Context<Self>) {
        if self.workspace.live.is_none() {
            self.send_queued_follow_up(cx);
        } else if let Some(entry) = self.workspace.follow_up.as_ref()
            && entry.state == State::Queued
            && !self.workspace.stopping
        {
            if self.queue(Action::Steer(entry.text.clone())) {
                self.set_follow_up_state(State::Steering);
            } else {
                self.workspace.notice = Some("Could not inject the follow-up. Try again.".into());
            }
            cx.notify();
        }
    }

    pub(super) fn send_automatic_follow_up(&mut self, cx: &mut Context<Self>) {
        if self.workspace.follow_up.as_ref().is_some_and(|entry| entry.automatic) {
            self.send_queued_follow_up(cx);
        }
    }

    fn send_queued_follow_up(&mut self, cx: &mut Context<Self>) {
        let Some(entry) =
            self.workspace.follow_up.as_ref().filter(|entry| entry.state == State::Queued)
        else {
            return;
        };
        let Page::Chat { id: Some(id), cwd, .. } = &self.workspace.page else {
            return;
        };
        let text = entry.text.clone();
        if self.queue(Action::SendPrompt {
            thread: Some(id.clone()),
            cwd: cwd.clone(),
            permissions: self.workspace.permissions.clone(),
            draft: Draft {
                text: text.clone(),
                attachments: Vec::new(),
                model: self.request_model().map(str::to_owned),
                effort: self.current_effort().map(str::to_owned),
                goal: None,
                goal_edit: GoalEdit::Keep,
                project_id: None,
            },
        }) {
            self.set_follow_up_state(State::Starting);
            self.start_turn_preview(text, cx);
        } else {
            self.workspace.notice = Some("Could not send the queued follow-up. Try again.".into());
            cx.notify();
        }
    }

    const fn set_follow_up_state(&mut self, state: State) {
        if let Some(entry) = &mut self.workspace.follow_up {
            entry.state = state;
        }
    }

    pub(super) fn turn_accepted(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.workspace.pending_message.take() {
            self.append_user_message(text, cx);
        }
        if self.workspace.follow_up.as_ref().is_some_and(|entry| entry.state == State::Starting) {
            self.workspace.follow_up = None;
        } else {
            self.workspace.attachments.clear();
            self.workspace.goal_edit = GoalEdit::Keep;
            self.composer.update(cx, |input, cx| input.set_value("", window, cx));
        }
    }

    pub(super) fn follow_up_turn_ended(&mut self) {
        if let Some(entry) = &mut self.workspace.follow_up
            && entry.state == State::Starting
        {
            entry.state = State::Queued;
            entry.automatic = false;
        }
    }

    pub(super) fn follow_up_steered(&mut self, result: Result<(), String>, cx: &mut Context<Self>) {
        let Some(entry) =
            self.workspace.follow_up.as_mut().filter(|entry| entry.state == State::Steering)
        else {
            return;
        };
        match result {
            Ok(()) => {
                let text = std::mem::take(&mut entry.text);
                self.workspace.follow_up = None;
                self.append_user_message(text, cx);
            }
            Err(error) => {
                entry.state = State::Queued;
                entry.automatic = false;
                self.workspace.notice = Some(error);
            }
        }
    }

    fn append_user_message(&mut self, text: String, cx: &mut Context<Self>) {
        if let Page::Chat { messages: Load::Ready(messages), .. } = &mut self.workspace.page {
            let owner = cx.weak_entity();
            std::rc::Rc::make_mut(messages).push(cx.new(|_| {
                CompletedMessage::new(
                    ChatMessage { activity: None, item_id: None, from_user: true, text },
                    owner,
                )
            }));
            self.workspace.scroll.scroll_to_end();
        }
    }
}
