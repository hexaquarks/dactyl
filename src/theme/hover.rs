use std::cell::RefCell;

use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::Color,
};

use super::{
    ACCENT, ATTENTION, BUTTON, CANVAS, DIALOG_BACKGROUND, ERROR, KEYCAP, METADATA, MUTED,
    PRIMARY_ACTION, TEXT,
};

const HOVER_ROW: Color = Color::Rgb(26, 28, 36);
const HOVER_DIALOG_ROW: Color = Color::Rgb(37, 39, 52);
const HOVER_KEYCAP: Color = Color::Rgb(53, 57, 66);
const HOVER_BUTTON: Color = Color::Rgb(44, 46, 52);
const HOVER_TEXT: Color = Color::Rgb(248, 249, 255);
const HOVER_ACCENT: Color = Color::Rgb(172, 222, 255);
const HOVER_PRIMARY: Color = Color::Rgb(183, 235, 139);
const HOVER_ERROR: Color = Color::Rgb(255, 165, 190);
const HOVER_ON_PRIMARY: Color = Color::Rgb(23, 33, 17);
const HOVER_ON_ERROR: Color = Color::Rgb(40, 21, 27);
const HOVER_ON_ACCENT: Color = Color::Rgb(19, 29, 37);
const HOVER_ATTENTION: Color = Color::Rgb(255, 208, 137);

#[derive(Default)]
pub(crate) struct Hover {
    pointer: Option<Position>,
    controls: RefCell<Vec<Rect>>,
}

impl Hover {
    pub(crate) fn begin_frame(&mut self, resized: bool) {
        self.controls.get_mut().clear();

        if resized {
            self.clear();
        }
    }

    pub(crate) fn has_pointer(&self) -> bool {
        self.pointer.is_some()
    }

    pub(crate) fn clear(&mut self) {
        self.pointer = None;
    }

    pub(crate) fn move_to(&mut self, point: Option<Position>) -> bool {
        let previous = self.control_at(self.pointer);
        self.pointer = point;

        previous != self.control_at(point)
    }

    fn control_at(&self, point: Option<Position>) -> Option<Rect> {
        let point = point?;

        self.controls
            .borrow()
            .iter()
            .copied()
            .find(|area| area.contains(point))
    }

    pub(crate) fn paint_all(&self, frame: &mut Frame, areas: impl IntoIterator<Item = Rect>) {
        for area in areas {
            self.paint(frame, area);
        }
    }

    pub(crate) fn paint_rows(&self, frame: &mut Frame, areas: impl IntoIterator<Item = Rect>) {
        for area in areas {
            self.paint_row(frame, area);
        }
    }

    pub(crate) fn paint_row(&self, frame: &mut Frame, area: Rect) {
        let Some(area) = self.register(area, frame.area()) else {
            return;
        };

        let buffer = frame.buffer_mut();
        for position in area.positions() {
            let cell = &mut buffer[position];
            // Keep keyboard selection fills and rails visible inside the hovered row.
            cell.bg = match cell.bg {
                CANVAS => HOVER_ROW,
                DIALOG_BACKGROUND => HOVER_DIALOG_ROW,
                color => color,
            };
            cell.fg = match cell.fg {
                MUTED if cell.bg != super::SELECTION => METADATA,
                METADATA => TEXT,
                TEXT => HOVER_TEXT,
                color => color,
            };
        }
    }

    fn register(&self, area: Rect, screen: Rect) -> Option<Rect> {
        let area = area.intersection(screen);
        if area.is_empty() {
            return None;
        }

        // Register embedded controls before their rows so the smaller target owns hover.
        let hovered = self.pointer.is_some_and(|point| area.contains(point))
            && self.control_at(self.pointer).is_none();
        self.controls.borrow_mut().push(area);

        hovered.then_some(area)
    }

    pub(crate) fn paint(&self, frame: &mut Frame, area: Rect) {
        let Some(area) = self.register(area, frame.area()) else {
            return;
        };

        let buffer = frame.buffer_mut();
        let has_keycap = area
            .positions()
            .any(|position| buffer[position].bg == KEYCAP);
        for position in area.positions() {
            let cell = &mut buffer[position];
            if cell.bg == KEYCAP {
                cell.bg = HOVER_KEYCAP;
                continue;
            }

            cell.fg = match cell.fg {
                ACCENT => HOVER_ACCENT,
                PRIMARY_ACTION => HOVER_PRIMARY,
                ERROR => HOVER_ERROR,
                ATTENTION => HOVER_ATTENTION,
                MUTED => METADATA,
                TEXT | METADATA => HOVER_TEXT,
                CANVAS if cell.bg == PRIMARY_ACTION => HOVER_ON_PRIMARY,
                CANVAS if cell.bg == ERROR => HOVER_ON_ERROR,
                CANVAS if cell.bg == ACCENT => HOVER_ON_ACCENT,
                color => color,
            };

            // A shortcut pair keeps its label on the existing surface, even for filled labels.
            cell.bg = match cell.bg {
                BUTTON if !has_keycap => HOVER_BUTTON,
                ACCENT if !has_keycap => HOVER_ACCENT,
                PRIMARY_ACTION if !has_keycap => HOVER_PRIMARY,
                ERROR if !has_keycap => HOVER_ERROR,
                color => color,
            };
        }
    }
}
