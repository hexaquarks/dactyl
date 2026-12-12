use std::cell::RefCell;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Frame, layout::Rect, style::Style};
use ratatui_textarea::{CursorMove, TextArea};

use crate::theme;

use super::Origin;

pub(in crate::workspace) struct Search<T = Origin> {
    pub(in crate::workspace) previous: T,
    field: RefCell<TextArea<'static>>,
}

impl<T> Search<T> {
    pub(in crate::workspace) fn new(query: String, previous: T) -> Self {
        let mut field = TextArea::new(vec![query]);
        field.set_style(theme::text().bg(theme::ELEVATED));
        field.set_cursor_line_style(Style::default());
        field.move_cursor(CursorMove::End);

        Self {
            previous,
            field: RefCell::new(field),
        }
    }

    pub(in crate::workspace) fn query(&self) -> String {
        self.field.borrow().lines()[0].trim().to_owned()
    }

    pub(in crate::workspace) fn edit(&mut self, key: KeyEvent) -> bool {
        let field = self.field.get_mut();
        match (key.code, key.modifiers) {
            (KeyCode::Char('u'), KeyModifiers::CONTROL) => {
                let removed_before = field.delete_line_by_head();
                let removed_after = field.delete_line_by_end();
                removed_before || removed_after
            }
            (KeyCode::Char(character), modifiers)
                if !modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER)
                    && !character.is_control() =>
            {
                field.insert_char(character);
                true
            }
            (KeyCode::Left | KeyCode::Right | KeyCode::Home | KeyCode::End, KeyModifiers::NONE) => {
                field.input(key)
            }
            (KeyCode::Backspace | KeyCode::Delete, KeyModifiers::NONE) => {
                field.input_without_shortcuts(key)
            }
            _ => false,
        }
    }

    pub(in crate::workspace) fn paste(&mut self, text: &str) {
        let printable: String = text
            .chars()
            .filter(|character| !character.is_control() || character.is_whitespace())
            .collect();
        let single_line = printable.split_whitespace().collect::<Vec<_>>().join(" ");
        self.field.get_mut().insert_str(single_line);
    }

    pub(in crate::workspace) fn draw(&self, frame: &mut Frame, area: Rect, focused: bool) {
        let mut field = self.field.borrow_mut();
        let caret = if focused {
            Style::new().fg(theme::CANVAS).bg(theme::FOCUS)
        } else {
            Style::default()
        };

        field.set_cursor_style(caret);
        frame.render_widget(&*field, area);
    }
}
