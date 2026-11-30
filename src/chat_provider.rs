use gpui_kit::{
    SharedString,
    component::{Sizable, Size, tag::Tag},
    div,
    prelude::*,
    px,
};

#[derive(Clone, Copy)]
pub struct ChatProvider {
    pub id: &'static str,
    pub label: &'static str,
}

impl ChatProvider {
    pub fn tag(self) -> Tag {
        Tag::secondary()
            .with_size(Size::Small)
            .outline()
            .rounded_full()
            .flex_none()
            .child(div().max_w(px(84.)).truncate().child(SharedString::from(self.label)))
    }
}
