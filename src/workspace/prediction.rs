use gpui_kit::base::input::RopeExt as _;
use gpui_kit::{Context, Div, Window, component::input::Textarea, div, prelude::*, rgb};

use super::Page;
use crate::{
    Promptato,
    app_server::{Action, prediction::Source},
    chrome::{BORDER, MUTED},
    search_view::{AcceptPrediction, DismissPrediction},
};

pub(super) struct ComposerPrediction {
    source: Source,
    suggestion: Option<String>,
}

impl Promptato {
    pub(super) fn request_prediction(&mut self, source: Source, resume: bool, cx: &Context<Self>) {
        if !matches!(&self.workspace.page, Page::Chat { id: Some(id), .. } if *id == source.thread)
            || self.workspace.live.is_some()
            || self.workspace.follow_up.is_some()
            || !self.workspace.attachments.is_empty()
            || !self.composer.read(cx).value().is_empty()
        {
            return;
        }
        if self.queue(Action::Predict { source: source.clone(), resume }) {
            self.workspace.prediction = Some(ComposerPrediction { source, suggestion: None });
        }
    }

    pub(super) fn receive_prediction(&mut self, source: &Source, text: String) {
        if let Some(prediction) = &mut self.workspace.prediction
            && &prediction.source == source
        {
            prediction.suggestion = Some(text);
        }
    }

    pub(crate) fn clear_prediction(&mut self) {
        self.workspace.prediction = None;
    }

    pub(super) fn prediction_input(&self, disabled: bool, cx: &Context<Self>) -> Div {
        let suggestion =
            self.workspace.prediction.as_ref().and_then(|item| item.suggestion.clone());
        let show = !disabled
            && self.workspace.live.is_none()
            && self.workspace.attachments.is_empty()
            && self.composer.read(cx).value().is_empty();
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(Textarea::new(&self.composer).appearance(false).disabled(disabled))
            .when_some(suggestion.filter(|_| show), |input, suggestion| {
                input
                    .key_context("ComposerPrediction")
                    .on_action(cx.listener(|view, _: &AcceptPrediction, window, cx| {
                        view.accept_prediction(window, cx);
                    }))
                    .on_action(cx.listener(|view, _: &DismissPrediction, _, cx| {
                        view.clear_prediction();
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_sm()
                            .text_color(rgb(MUTED))
                            .child(div().flex_1().min_w_0().truncate().child(suggestion))
                            .child(
                                div()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(rgb(BORDER))
                                    .px_1()
                                    .text_xs()
                                    .child("Tab"),
                            ),
                    )
            })
    }

    fn accept_prediction(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.composer.read(cx).value().is_empty()
            || self.workspace.live.is_some()
            || !self.workspace.attachments.is_empty()
        {
            return;
        }
        let Some(text) = self.workspace.prediction.take().and_then(|item| item.suggestion) else {
            return;
        };
        if self.window_preferences.composer_vim {
            self.vim.mode = vimcore::Mode::Insert;
        }
        let end = text.len();
        self.composer.update(cx, |input, cx| {
            input.replace_all(text, window, cx);
            input.set_cursor_position(input.text().offset_to_position(end), window, cx);
        });
        cx.notify();
    }
}
