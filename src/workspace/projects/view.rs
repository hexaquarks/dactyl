use std::cell::RefCell;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    text::Line,
};

use crate::{library::SavedPapers, theme};

use super::ProjectUi;

pub(super) const CONTROL_GAP: u16 = 2;

#[derive(Default)]
pub(super) struct ManagerControls(RefCell<Vec<(Rect, KeyCode)>>);

impl ManagerControls {
    pub(super) fn key(&self, mouse: MouseEvent) -> Option<KeyEvent> {
        if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
            return None;
        }

        let point = Position::new(mouse.column, mouse.row);
        self.0
            .borrow()
            .iter()
            .find(|(area, _)| area.contains(point))
            .map(|&(_, key)| KeyEvent::new(key, KeyModifiers::NONE))
    }

    pub(super) fn draw(&self, frame: &mut Frame, area: Rect, controls: &[(&str, &str, KeyCode)]) {
        let mut hits = self.0.borrow_mut();
        hits.clear();
        if area.is_empty() {
            return;
        }

        let mut x = area.x;
        for &(key, label, command) in controls {
            let mut hint = theme::shortcuts(&[(key, label)]);
            if area.width < 60 || hint.width() > usize::from(area.right() - x) {
                hint = Line::styled(label, theme::pane_title(true));
            }
            let width = hint.width() as u16;
            if width > area.right() - x {
                break;
            }

            let control = Rect::new(x, area.y, width, 1);
            frame.render_widget(hint, control);
            hits.push((control, command));
            x = control
                .right()
                .saturating_add(CONTROL_GAP)
                .min(area.right());
        }
    }
}

impl ProjectUi {
    pub(super) fn draw_manager(&self, frame: &mut Frame, area: Rect, focused: bool) {
        let rows = self.manager_rows();
        let [controls, body, status] = manager_areas(area);
        let filter = if self.show_archived {
            "Show active"
        } else {
            "Show archived"
        };
        let actions = match (self.loaded, rows.is_empty()) {
            (false, _) if self.load_error.is_some() => vec![("r", "Retry", KeyCode::Char('r'))],
            (false, _) => Vec::new(),
            (true, true) => vec![
                ("n", "New", KeyCode::Char('n')),
                ("f", filter, KeyCode::Char('f')),
            ],
            (true, false) => {
                let mut controls = vec![
                    ("n", "New", KeyCode::Char('n')),
                    ("f", filter, KeyCode::Char('f')),
                    ("a", "Actions", KeyCode::Char('a')),
                ];
                if !self.show_archived {
                    controls.insert(1, ("Enter", "Open", KeyCode::Enter));
                }
                controls
            }
        };
        self.controls.draw(frame, controls, &actions);

        if rows.is_empty() {
            let empty = match (self.loaded, self.show_archived) {
                (false, _) if self.load_error.is_some() => "Could not load projects",
                (false, _) => "Loading projects…",
                (true, true) => "No archived projects",
                (true, false) => "No active projects",
            };
            frame.render_widget(Line::styled(empty, theme::muted()), body);
        }

        self.manager_cursor().draw(frame, body, &rows, focused);
        let message = if self.dialog.is_none() {
            self.error.as_deref().or(self.load_error.as_deref())
        } else {
            None
        };
        if let Some(error) = message {
            frame.render_widget(Line::styled(error, theme::text().fg(theme::ERROR)), status);
        } else if let Some(feedback) = self.feedback() {
            frame.render_widget(Line::styled(feedback, theme::muted()), status);
        }
    }

    pub(in crate::workspace) fn draw_dialog(&self, frame: &mut Frame, saved: &SavedPapers) {
        self.screen.set(frame.area());
        if let Some(dialog) = &self.dialog {
            let status = self
                .error
                .as_deref()
                .map(|error| (error, theme::dialog().fg(theme::ERROR)));
            let status = if self.pending {
                Some(("Saving…", theme::muted()))
            } else {
                status
            };
            dialog.draw(frame, saved, self.projects(), status);
        }
    }
}

fn manager_areas(area: Rect) -> [Rect; 3] {
    let controls_rows = u16::from(area.height >= 2);
    let gap_rows = u16::from(area.height >= 5);
    let status_rows = u16::from(area.height >= 3);
    let top = controls_rows + gap_rows;
    [
        Rect {
            height: controls_rows,
            ..area
        },
        Rect::new(
            area.x,
            area.y + top,
            area.width,
            area.height.saturating_sub(top + status_rows),
        ),
        Rect::new(
            area.x,
            area.bottom().saturating_sub(status_rows),
            area.width,
            status_rows,
        ),
    ]
}
