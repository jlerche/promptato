use std::path::Path;

use gpui_kit::assets::IconName;
use gpui_kit::{
    Context, Div, FollowMode, ListAlignment, ListOffset, ListState, Window, canvas, div, list,
    prelude::*, px, rgb,
};

use super::{CompletedMessage, CompletedMessages, Load};
use crate::chat_provider::ChatProvider;
use crate::{
    Promptato, button,
    chrome::{BORDER, HOVER, SURFACE, icon_button},
};

pub(super) fn transcript_scroll() -> ListState {
    let scroll = ListState::new(0, ListAlignment::Top, px(320.));
    scroll.set_follow_mode(FollowMode::Tail);
    scroll
}

impl Promptato {
    #[expect(clippy::too_many_arguments, reason = "The transcript needs chat identity for retry.")]
    pub(super) fn transcript(
        &self,
        provider: ChatProvider,
        id: Option<&str>,
        title: &str,
        cwd: Option<&Path>,
        messages: &Load<CompletedMessages>,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let frame = div().flex_1().min_h_0().w_full();
        let messages = match messages {
            Load::Ready(messages) => messages,
            Load::Loading => return frame.child(transcript_row().child("Loading chat…")),
            Load::Failed(error) => {
                let id = id.map(str::to_owned);
                let title = title.to_owned();
                let cwd = cwd.map(Path::to_owned);
                return frame.child(transcript_row().child(error.clone()).child(
                    button("retry-chat", "Retry", false).on_click(cx.listener(
                        move |view, _, _, cx| {
                            if let Some(id) = &id {
                                view.open_chat(provider, id.clone(), title.clone(), cwd.clone());
                                cx.notify();
                            }
                        },
                    )),
                ));
            }
        };
        if messages.is_empty() && self.workspace.live.is_none() {
            return frame.child(transcript_row().child("This chat has no text messages."));
        }
        let layout = (
            window.viewport_size().width,
            if self.workspace.sidebar { self.sidebar_width(window) } else { px(0.) },
            self.workspace.diff_open,
        );
        let scroll = &self.workspace.scroll;
        let live = self.workspace.live.clone();
        let live_index = self.workspace.live_index.unwrap_or(messages.len());
        let approvals = self.workspace.approvals.clone();
        let owner = cx.weak_entity();
        let count = messages.len() + usize::from(live.is_some()) + approvals.len();
        let previous = scroll.item_count();
        if previous != count {
            scroll.splice(count.min(previous)..previous, count.saturating_sub(previous));
        }
        let highlight = self.apply_transcript_jump(messages, cx);
        let messages = messages.clone();
        frame
            .relative()
            .child(
                list(scroll.clone(), move |index, _, cx| {
                    let content = div().w_full().max_w(px(680.));
                    let message_index = index - usize::from(live.is_some() && index > live_index);
                    let content = if let Some(live) = &live
                        && index == live_index
                    {
                        content.child(live.clone())
                    } else if let Some(message) = messages.get(message_index) {
                        content
                            .when(
                                highlight.as_ref().is_some_and(|id| {
                                    message.read(cx).item_id.as_ref() == Some(id)
                                }),
                                |item| item.rounded_md().bg(rgb(HOVER)),
                            )
                            .child(CompletedMessage::element(message, layout, cx))
                    } else {
                        let offset = messages.len() + usize::from(live.is_some());
                        content.children(approvals.get(index - offset).map(|card| {
                            div()
                                .id(gpui_kit::SharedString::from(format!("approval-{}", card.id)))
                                .child(Self::approval_card(card, &owner))
                        }))
                    };
                    transcript_row()
                        .pt_5()
                        .when(index + 1 == count, gpui_kit::Styled::pb_9)
                        .child(content)
                        .into_any_element()
                })
                .size_full(),
            )
            .child(self.transcript_tail_button(cx))
    }

    fn apply_transcript_jump(
        &self,
        messages: &CompletedMessages,
        cx: &Context<Self>,
    ) -> Option<String> {
        let jump = self.workspace.jump.as_ref();
        if let Some(jump) = jump
            && !jump.scrolled.replace(true)
            && let Some(item_ix) =
                messages.iter().position(|item| item.read(cx).item_id.as_ref() == Some(&jump.id))
        {
            self.workspace.scroll.scroll_to(ListOffset { item_ix, offset_in_item: px(0.) });
        }
        jump.map(|jump| jump.id.clone())
    }

    fn transcript_tail_button(&self, cx: &Context<Self>) -> Div {
        let scroll = self.workspace.scroll.clone();
        let show = !scroll.is_following_tail();
        div()
            .absolute()
            .bottom_2()
            .w_full()
            .flex()
            .justify_center()
            .child(
                canvas(
                    move |_, window, _| {
                        if show == scroll.is_following_tail() {
                            window.on_next_frame(|window, _| window.refresh());
                        }
                    },
                    |_, (), _, _| {},
                )
                .absolute()
                .size_0(),
            )
            .when(show, |overlay| {
                overlay.child(
                    div()
                        .rounded_full()
                        .border_1()
                        .border_color(rgb(BORDER))
                        .bg(rgb(SURFACE))
                        .child(
                            icon_button(
                                "transcript-bottom",
                                IconName::ArrowDown,
                                "Jump to latest message",
                            )
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.workspace.scroll.set_follow_mode(FollowMode::Tail);
                                cx.notify();
                            })),
                        ),
                )
            })
    }
}

fn transcript_row() -> Div {
    div().w_full().flex().justify_center().px_6()
}
