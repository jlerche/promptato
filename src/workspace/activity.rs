use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::{
    Context, Div, FontWeight, SharedString,
    component::{
        Sizable, Size, button::ButtonVariants, collapsible::Collapsible, tag::Tag, text::TextView,
    },
    div,
    prelude::*,
    px, rgb,
};

use super::{CompletedMessage, Load, Page};
use crate::{
    Promptato,
    app_server::{
        ChatMessage,
        activity::{Activity, ActivityStatus, Change},
    },
    button,
    chrome::{BORDER, MUTED},
};

impl Promptato {
    pub(super) fn apply_activity(&mut self, change: Change, cx: &mut Context<Self>) {
        match change {
            Change::Item { id, activity } => self.upsert_activity(id, activity, cx),
            Change::Summary { id, index, text } => {
                if !self.workspace.activities.contains_key(&id) {
                    self.upsert_activity(
                        id.clone(),
                        Activity::thinking(ActivityStatus::Running),
                        cx,
                    );
                }
                if let Some(row) = self.workspace.activities.get(&id) {
                    row.update(cx, |row, cx| row.append_summary(index, &text, cx));
                }
            }
        }
    }

    fn upsert_activity(&mut self, id: String, activity: Activity, cx: &mut Context<Self>) {
        if let Some(row) = self.workspace.activities.get(&id) {
            row.update(cx, |row, cx| row.replace_activity(activity, cx));
        } else if let Page::Chat { messages: Load::Ready(messages), .. } = &mut self.workspace.page
        {
            let owner = cx.weak_entity();
            let message = ChatMessage {
                activity: Some(activity),
                item_id: Some(id.clone()),
                from_user: false,
                text: String::new(),
            };
            let row = cx.new(|_| CompletedMessage::new(message, owner));
            Rc::make_mut(messages).push(row.clone());
            self.workspace.activities.insert(id, row);
            cx.notify();
        }
    }

    pub(super) fn finish_activities(&mut self, interrupted: bool, cx: &mut Context<Self>) {
        for (_, row) in self.workspace.activities.drain() {
            if row
                .read(cx)
                .activity
                .as_ref()
                .is_some_and(|activity| activity.status == ActivityStatus::Running)
            {
                row.update(cx, |row, cx| row.finish_activity(interrupted, cx));
            }
        }
    }
}

impl CompletedMessage {
    fn toggle_activity(&mut self, cx: &mut Context<Self>) {
        self.activity_open = !self.activity_open;
        if !self.activity_open {
            self.markdown = None;
        }
        self.measured.set(None);
        cx.notify();
    }

    fn append_summary(&mut self, index: u64, text: &str, cx: &mut Context<Self>) {
        if let Some(activity) = &mut self.activity {
            activity.summary.entry(index).or_default().push_str(text);
            self.refresh_activity_markdown(cx);
            self.measured.set(None);
            cx.notify();
        }
    }

    fn replace_activity(&mut self, mut activity: Activity, cx: &mut Context<Self>) {
        if let Some(previous) = &mut self.activity {
            if activity.summary.is_empty() {
                activity.summary = std::mem::take(&mut previous.summary);
            }
            if activity.detail.is_none() {
                activity.detail = previous.detail.take();
            }
        }
        self.activity = Some(activity);
        self.refresh_activity_markdown(cx);
        self.measured.set(None);
        cx.notify();
    }

    fn refresh_activity_markdown(&self, cx: &mut Context<Self>) {
        if let Some((state, activity)) = self.markdown.as_ref().zip(self.activity.as_ref()) {
            let text = summary_text(activity);
            state.update(cx, |state, cx| state.set_text(&text, cx));
        }
    }

    fn finish_activity(&mut self, interrupted: bool, cx: &mut Context<Self>) {
        if let Some(activity) = &mut self.activity {
            activity.status =
                if interrupted { ActivityStatus::Interrupted } else { ActivityStatus::Completed };
            self.measured.set(None);
            cx.notify();
        }
    }
}

impl CompletedMessage {
    pub(super) fn activity_block(
        &self,
        activity: &Activity,
        markdown: Option<TextView>,
        cx: &Context<Self>,
    ) -> Div {
        let label = match activity.status {
            ActivityStatus::Running => "In progress",
            ActivityStatus::Completed => "Done",
            ActivityStatus::Failed => "Failed",
            ActivityStatus::Declined => "Declined",
            ActivityStatus::Interrupted => "Interrupted",
        };
        let has_details = activity.detail.is_some()
            || !activity.summary.is_empty()
            || (activity.title == "Thinking" && activity.status == ActivityStatus::Running);
        let header = div()
            .flex()
            .items_center()
            .gap_2()
            .map(|header| {
                if has_details {
                    let icon = if self.activity_open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    };
                    header.child(
                        button("activity-details", activity.title, false)
                            .icon(icon)
                            .ghost()
                            .compact()
                            .with_size(Size::Small)
                            .on_click(cx.listener(|row, _, _, cx| row.toggle_activity(cx))),
                    )
                } else {
                    header.child(div().font_weight(FontWeight::SEMIBOLD).child(activity.title))
                }
            })
            .child(Tag::secondary().outline().with_size(Size::Small).child(label));
        let mut disclosure = Collapsible::new().open(self.activity_open).child(header);
        if self.activity_open {
            disclosure = disclosure.content(
                div()
                    .pl_2()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(activity.detail.as_ref().map(|detail| {
                        div().line_height(px(20.)).child(SharedString::from(detail.clone()))
                    }))
                    .children(markdown),
            );
        }
        div()
            .w_full()
            .pl_3()
            .border_l_1()
            .border_color(rgb(BORDER))
            .text_sm()
            .text_color(rgb(MUTED))
            .child(disclosure)
    }
}

pub(super) fn summary_text(activity: &Activity) -> String {
    activity
        .summary
        .values()
        .filter(|text| !text.is_empty())
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join("\n\n")
}
