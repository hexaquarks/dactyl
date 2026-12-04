use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Frame, layout::Rect, style::Style};
use ratatui_textarea::{CursorMove, TextArea};

use crate::theme;

use super::Origin;

pub(super) struct Search {
    pub(super) previous: Origin,
    field: TextArea<'static>,
}

impl Search {
    pub(super) fn new(query: String, previous: Origin) -> Self {
        let mut field = TextArea::new(vec![query]);
        field.set_style(theme::text().bg(theme::ELEVATED));
        field.set_cursor_line_style(Style::default());
        field.set_cursor_style(Style::default().fg(theme::BACKGROUND).bg(theme::ACCENT));
        field.move_cursor(CursorMove::End);

        Self { previous, field }
    }

    pub(super) fn query(&self) -> &str {
        self.field.lines()[0].trim()
    }

    pub(super) fn edit(&mut self, key: KeyEvent) -> bool {
        match (key.code, key.modifiers) {
            (KeyCode::Char('u'), KeyModifiers::CONTROL) => {
                let removed_before = self.field.delete_line_by_head();
                let removed_after = self.field.delete_line_by_end();
                removed_before || removed_after
            }
            (KeyCode::Char(character), modifiers)
                if !modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER)
                    && !character.is_control() =>
            {
                self.field.insert_char(character);
                true
            }
            (KeyCode::Left | KeyCode::Right | KeyCode::Home | KeyCode::End, _) => {
                self.field.input_without_shortcuts(key)
            }
            (KeyCode::Backspace | KeyCode::Delete, KeyModifiers::NONE) => {
                self.field.input_without_shortcuts(key)
            }
            _ => false,
        }
    }

    pub(super) fn paste(&mut self, text: &str) {
        let printable: String = text
            .chars()
            .filter(|character| !character.is_control() || character.is_whitespace())
            .collect();
        let single_line = printable.split_whitespace().collect::<Vec<_>>().join(" ");
        self.field.insert_str(single_line);
    }

    pub(super) fn draw(&self, frame: &mut Frame, area: Rect) {
        frame.render_widget(&self.field, area);
    }
}
