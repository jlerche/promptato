use gpui_kit::{
    Context, Div, SharedString, WeakEntity, Window, assets::IconName,
    component::clipboard::Clipboard, div, prelude::*,
};

use crate::{Promptato, chrome::icon_button};

pub(super) fn actions(owner: WeakEntity<Promptato>, text: SharedString, from_user: bool) -> Div {
    div()
        .flex()
        .items_center()
        .gap_1()
        .mt_1()
        .child(Clipboard::new("copy-message").value(text.clone()).tooltip("Copy message"))
        .when(from_user, |row| {
            row.child(
                icon_button("edit-message", IconName::Pencil, "Edit as new message").on_click(
                    move |_, window, cx| {
                        let _ =
                            owner.update(cx, |view, cx| view.edit_prior_message(&text, window, cx));
                    },
                ),
            )
        })
}

impl Promptato {
    fn edit_prior_message(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.composer.read(cx).value().trim().is_empty() {
            self.workspace.notice =
                Some("Send or clear your current draft before editing an earlier message.".into());
            cx.notify();
            return;
        }
        self.composer.update(cx, |input, cx| input.set_value(text, window, cx));
        cx.focus_view(&self.composer, window);
        cx.notify();
    }
}
