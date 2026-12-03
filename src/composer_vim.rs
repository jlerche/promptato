use std::ops::Range;

use gpui_kit::{
    App, ClipboardItem, Context, Focusable, Keystroke, Window,
    base::input::RopeExt as _,
    component::{
        Sizable, Size,
        input::{Redo, Undo},
        switch::Switch,
    },
};
use vimcore::{
    Mode, VisualKind,
    buffer::{VimBuffer, VimBufferMut},
    host::VimHost,
    key::{Key, KeyKind, Modifiers},
    state::{Ctx, KeyResult, VimState},
};

use crate::Promptato;

impl Promptato {
    pub fn bind_composer_vim(cx: &mut Context<Self>) {
        let view = cx.weak_entity();
        cx.intercept_keystrokes(move |event, window, cx| {
            if !view.read_with(cx, |view, cx| view.vim_focused(window, cx)).unwrap_or(false) {
                return;
            }
            let _ = view.update(cx, |view, cx| view.handle_vim_key(&event.keystroke, window, cx));
        })
        .detach();
    }

    fn vim_focused(&self, window: &Window, cx: &App) -> bool {
        self.window_preferences.composer_vim
            && !self.search.open
            && self.composer.read(cx).is_editable()
            && self.composer.read(cx).focus_handle(cx).is_focused(window)
    }

    pub fn vim_toggle(&self, cx: &Context<Self>) -> Switch {
        let enabled = self.window_preferences.composer_vim;
        let label = match (enabled, self.vim.mode()) {
            (false, _) => "Vim",
            (true, Mode::Normal) => "Vim · Normal",
            (true, mode) => mode.indicator(),
        };
        let view = cx.weak_entity();
        Switch::new("composer-vim")
            .checked(enabled)
            .label(label)
            .accessibility_label("Vim mode")
            .with_size(Size::Small)
            .on_change(move |enabled, window, cx| {
                let _ = view.update(cx, |view, cx| {
                    view.window_preferences.composer_vim = *enabled;
                    view.vim = VimState::new();
                    view.save_preferences();
                    cx.focus_view(&view.composer, window);
                    cx.notify();
                });
            })
    }

    fn handle_vim_key(&mut self, key: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        let mode = self.vim.mode();
        if key.key == "tab"
            || (mode == Mode::Insert && key.key != "escape")
            || (key.modifiers.platform && !key.modifiers.alt)
        {
            return;
        }
        let input = self.composer.read(cx);
        let mut buffer = DraftBuffer(input.value().to_string());
        if self.vim.visual_selection().is_none() {
            self.vim.set_cursor_offset(&buffer, input.cursor());
        }
        let mut host = DraftHost { last_line: buffer.line_count() - 1, ..DraftHost::default() };
        let vim_key = engine_key(key);
        let normal_text = vim_key.modifiers.is_plain() && matches!(vim_key.kind, KeyKind::Char(_));
        let result = self.vim.handle_key(&mut Ctx { buf: &mut buffer, host: &mut host }, vim_key);
        if result != KeyResult::Consumed {
            if mode != Mode::Insert && (key.key == "enter" || normal_text) {
                cx.stop_propagation();
                window.prevent_default();
            }
            return;
        }

        cx.stop_propagation();
        window.prevent_default();
        if let Some(text) = host.clipboard {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
        if let Some(action) = host.history {
            window.dispatch_action(action, cx);
        } else {
            self.apply_vim_edit(buffer, window, cx);
        }
        cx.notify();
    }

    fn apply_vim_edit(&self, buffer: DraftBuffer, window: &mut Window, cx: &mut Context<Self>) {
        let cursor = self.vim.cursor_offset().min(buffer.len());
        let selection = self.vim.visual_selection().map(|(anchor, cursor, kind)| {
            let (start, end) = (anchor.min(cursor), anchor.max(cursor));
            let range = match kind {
                VisualKind::Line => {
                    buffer.line_start(buffer.offset_to_line(start))
                        ..buffer.line_range(buffer.offset_to_line(end)).end
                }
                VisualKind::Char | VisualKind::Block => {
                    start..buffer.next_char_offset(end).unwrap_or(end)
                }
            };
            (range, cursor < anchor)
        });
        self.composer.update(cx, |input, cx| {
            if input.value().as_str() != buffer.0 {
                input.replace_all(buffer.0, window, cx);
            }
            if let Some((range, reverse)) = selection {
                input.set_selected_range_with_direction(range, reverse, cx);
            } else if input.cursor() != cursor || !input.selected_range().is_empty() {
                input.set_cursor_position(input.text().offset_to_position(cursor), window, cx);
            }
        });
    }
}

fn engine_key(input: &Keystroke) -> Key {
    let modifiers = Modifiers {
        control: input.modifiers.control,
        alt: input.modifiers.alt,
        shift: input.modifiers.shift,
        platform: input.modifiers.platform,
    };
    let actual = input.key_char.as_deref().filter(|_| modifiers.is_plain());
    let name = actual.unwrap_or(&input.key);
    let mut chars = name.chars();
    let kind = match (chars.next(), chars.next()) {
        (Some(ch), None) if !ch.is_control() => {
            KeyKind::Char(if actual.is_none() && modifiers.shift {
                ch.to_ascii_uppercase()
            } else {
                ch
            })
        }
        _ => KeyKind::Named(input.key.clone()),
    };
    Key { modifiers, kind }
}

struct DraftBuffer(String);

impl VimBuffer for DraftBuffer {
    fn len(&self) -> usize {
        self.0.len()
    }

    fn line_count(&self) -> usize {
        self.0.bytes().filter(|byte| *byte == b'\n').count() + 1
    }

    fn char_at(&self, offset: usize) -> Option<char> {
        self.0.get(offset..)?.chars().next()
    }

    fn prev_char_offset(&self, offset: usize) -> Option<usize> {
        self.0.get(..offset)?.char_indices().next_back().map(|(index, _)| index)
    }

    fn line_range(&self, line: usize) -> Range<usize> {
        let mut breaks = self.0.match_indices('\n');
        let start = if line == 0 {
            0
        } else {
            breaks.nth(line - 1).map_or_else(|| self.len(), |(index, _)| index + 1)
        };
        start..breaks.next().map_or_else(|| self.len(), |(index, _)| index + 1)
    }

    fn offset_to_line(&self, offset: usize) -> usize {
        self.0.bytes().take(offset).filter(|byte| *byte == b'\n').count()
    }

    fn slice(&self, range: Range<usize>) -> String {
        self.0.get(range).unwrap_or_default().to_owned()
    }
}

impl VimBufferMut for DraftBuffer {
    fn insert_text(&mut self, offset: usize, text: &str) {
        self.0.insert_str(offset, text);
    }

    fn delete_range(&mut self, range: Range<usize>) {
        self.0.replace_range(range, "");
    }
}

#[derive(Default)]
struct DraftHost {
    history: Option<Box<dyn gpui_kit::Action>>,
    clipboard: Option<String>,
    last_line: usize,
}

impl VimHost for DraftHost {
    fn viewport(&self) -> (usize, usize) {
        (0, self.last_line)
    }
    fn scroll_to_line(&mut self, _: usize) {}
    fn clipboard_write(&mut self, text: &str) {
        self.clipboard = Some(text.to_owned());
    }
    fn clipboard_read(&self) -> Option<String> {
        None
    }
    fn set_search_highlights(&mut self, _: &[Range<usize>], _: Option<Range<usize>>) {}
    fn begin_undo_group(&mut self, _: u64, _: usize) {}
    fn undo(&mut self) -> Option<usize> {
        self.history = Some(Box::new(Undo));
        None
    }
    fn redo(&mut self) -> Option<usize> {
        self.history = Some(Box::new(Redo));
        None
    }
}
