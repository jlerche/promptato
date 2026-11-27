use gpui_kit::{Div, Stateful, Window, div, prelude::*, px, rgb};

pub const BACKGROUND: u32 = 0xf9f9f9;
pub const SURFACE: u32 = 0xffffff;
pub const BORDER: u32 = 0xe3e3e3;
pub const TEXT: u32 = 0x242424;
pub const MUTED: u32 = 0x5d5d5d;
pub const ACCENT: u32 = 0x000000;
pub const HOVER: u32 = 0xededed;
pub const TITLE_HEIGHT: f32 = 36.0;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Menu {
    File,
    Window,
}

impl Menu {
    pub fn label(self) -> &'static str {
        match self {
            Self::File => "File",
            Self::Window => "Window",
        }
    }
}

#[derive(Clone, Copy)]
pub enum WindowCommand {
    Minimize,
    Maximize,
    Close,
}

impl WindowCommand {
    pub fn label(self, maximized: bool) -> &'static str {
        match self {
            Self::Minimize => "Minimize",
            Self::Maximize if maximized => "Restore",
            Self::Maximize => "Maximize",
            Self::Close => "Close window",
        }
    }

    pub fn run(self, window: &mut Window) {
        match self {
            Self::Minimize => window.minimize_window(),
            Self::Maximize => window.zoom_window(),
            Self::Close => window.remove_window(),
        }
    }

    pub fn button(self, maximized: bool) -> Stateful<Div> {
        let id = match self {
            Self::Minimize => "title-minimize",
            Self::Maximize => "title-maximize",
            Self::Close => "title-close",
        };
        let square = || div().size(px(10.)).border_1().border_color(rgb(TEXT));
        let icon = match self {
            Self::Minimize => div().w(px(10.)).h(px(1.)).bg(rgb(TEXT)),
            Self::Maximize if maximized => div()
                .relative()
                .size(px(12.))
                .child(square().absolute().top_0().right_0())
                .child(square().absolute().bottom_0().left_0().bg(rgb(BACKGROUND))),
            Self::Maximize => square(),
            Self::Close => div().text_lg().line_height(px(18.)).child("×"),
        };
        div()
            .id(id)
            .w(px(38.))
            .h_full()
            .flex()
            .items_center()
            .justify_center()
            .hover(move |style| match self {
                Self::Close => style.bg(rgb(0xad2843)).text_color(rgb(0xffffff)),
                _ => style.bg(rgb(HOVER)),
            })
            .child(icon)
    }
}
