use std::io;
use std::path::{Path, PathBuf};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Frame,
    layout::Rect,
    widgets::{Paragraph, Wrap},
};

use crate::theme;

const SIDECAR_EXTENSION: &str = "notes.md";

#[derive(Clone, Copy)]
pub enum NotesTool {
    Edit,
    Preview,
}

pub struct NotesRequest {
    pub tool: NotesTool,
    pub path: PathBuf,
}

#[derive(Default)]
pub(super) struct Notes {
    pub(super) visible: bool,
    path: Option<PathBuf>,
    request: Option<NotesRequest>,
    error: Option<String>,
    error_scroll: u16,
}

impl Notes {
    pub(super) fn attach(&mut self, pdf_path: &Path) {
        self.path = Some(pdf_path.with_extension(SIDECAR_EXTENSION));
    }

    pub(super) fn detach(&mut self) {
        self.path = None;
        self.request = None;
        self.error = None;
        self.error_scroll = 0;
    }

    pub(super) fn handle_key(&mut self, key: KeyEvent, area: Rect) -> bool {
        if key.modifiers != KeyModifiers::NONE {
            return false;
        }

        match key.code {
            KeyCode::Char('e') => self.request(NotesTool::Edit),
            KeyCode::Char('p') => self.request(NotesTool::Preview),
            KeyCode::Up => return self.scroll(area, false),
            KeyCode::Down => return self.scroll(area, true),
            _ => return false,
        }

        true
    }

    pub(super) fn request(&mut self, tool: NotesTool) {
        if let Some(path) = &self.path {
            self.error = None;
            self.request = Some(NotesRequest {
                tool,
                path: path.clone(),
            });
        }
    }

    pub(super) fn take_request(&mut self) -> Option<NotesRequest> {
        self.request.take()
    }

    pub(super) fn finish(&mut self, result: io::Result<()>) {
        self.error = result.err().map(|error| error.to_string());
        self.error_scroll = 0;
    }

    pub(super) fn scroll(&mut self, area: Rect, down: bool) -> bool {
        let [_, _, feedback] = super::view::notes_rows(area);
        let Some((_, max_scroll)) = self.feedback(feedback) else {
            return false;
        };
        let current = self.error_scroll.min(max_scroll);
        self.error_scroll = if down {
            current.saturating_add(1).min(max_scroll)
        } else {
            current.saturating_sub(1)
        };

        current != self.error_scroll
    }

    pub(super) fn draw(&self, frame: &mut Frame, area: Rect) {
        if self.path.is_none() {
            super::view::draw_empty_state(frame, area, "Open a paper to edit notes");
            return;
        }

        let [edit, preview, feedback] = super::view::notes_rows(area);
        let actions = [
            (edit, "e", "Edit in Neovim", "Edit"),
            (preview, "p", "Preview in Glow", "Preview"),
        ];
        for (row, key, name, short_name) in actions {
            let full = theme::shortcuts(&[(key, name)]);
            let label = if full.width() <= usize::from(row.width) {
                full
            } else {
                theme::shortcuts(&[(key, short_name)])
            };

            frame.render_widget(Paragraph::new(label), row);
        }

        if let Some((message, max_scroll)) = self.feedback(feedback) {
            frame.render_widget(
                message.scroll((self.error_scroll.min(max_scroll), 0)),
                feedback,
            );
        }
    }

    fn feedback(&self, area: Rect) -> Option<(Paragraph<'_>, u16)> {
        let error = self.error.as_deref()?;
        let message = Paragraph::new(error)
            .style(theme::text().fg(theme::ERROR))
            .wrap(Wrap { trim: true });
        let rows = u16::try_from(message.line_count(area.width)).unwrap_or(u16::MAX);
        let max_scroll = rows.saturating_sub(area.height);

        Some((message, max_scroll))
    }
}
