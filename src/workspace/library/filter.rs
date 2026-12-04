use std::cell::{Cell, RefCell};

use crossterm::event::{KeyCode, MouseEvent};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::Style,
    text::Line,
    widgets::Paragraph,
};

use crate::{
    scrollbar::{ListRows, ListScroll, Scroll, clamp_selection},
    taxonomy::Taxonomy,
    theme,
};

use super::super::{input::move_list_selection, text::wrapped_excerpt};

const ALL: &str = "All saved papers";

#[derive(Default)]
pub(super) struct Picker {
    selected: usize,
    hits: RefCell<Vec<(Rect, usize)>>,
    visible_rows: Cell<usize>,
    scroll: RefCell<ListScroll>,
}

impl Picker {
    pub(super) fn new(subject: Option<&str>, subjects: &[String]) -> Self {
        let selected = subjects
            .iter()
            .position(|code| Some(code.as_str()) == subject)
            .map_or(0, |index| index + 1);

        Self {
            selected,
            ..Self::default()
        }
    }

    pub(super) fn selection(&self, subjects: &[String]) -> Option<String> {
        self.selected
            .checked_sub(1)
            .and_then(|index| subjects.get(index))
            .cloned()
    }

    pub(super) fn handle_key(&mut self, key: KeyCode, subjects: &[String]) {
        self.selected = move_list_selection(
            key,
            self.selected,
            subjects.len() + 1,
            self.visible_rows.get(),
        );
    }

    pub(super) fn select_at(&mut self, point: Position) -> bool {
        let Some(&(_, index)) = self
            .hits
            .get_mut()
            .iter()
            .find(|(area, _)| area.contains(point))
        else {
            return false;
        };

        self.selected = index;
        true
    }

    pub(super) fn cancel_drag(&mut self) {
        self.scroll.get_mut().cancel_drag();
    }

    pub(super) fn clear_hits(&self) {
        self.hits.borrow_mut().clear();
        self.visible_rows.set(0);
        let mut scroll = self.scroll.borrow_mut();
        scroll.clear_geometry();
        scroll.cancel_drag();
    }

    pub(super) fn scroll_mouse(&mut self, mouse: MouseEvent) -> bool {
        match self.scroll.get_mut().mouse(mouse) {
            Some(Scroll::To(window)) => self.selected = clamp_selection(self.selected, &window),
            Some(Scroll::Consumed) => {}
            None => return false,
        }

        true
    }

    pub(super) fn draw(&self, frame: &mut Frame, area: Rect, subjects: &[String], focused: bool) {
        if area.is_empty() {
            self.clear_hits();
            return;
        }

        let taxonomy = Taxonomy::bundled();
        let labels = std::iter::once(ALL.into())
            .chain(subjects.iter().map(|code| taxonomy.subject_label(code)))
            .collect::<Vec<_>>();
        let wrap = |width| {
            labels
                .iter()
                .map(|label| wrapped_excerpt(label, usize::from(width), usize::from(area.height)))
                .collect::<Vec<_>>()
        };
        let mut lines = wrap(area.width);
        let mut rows = ListRows::new(lines.iter().map(Vec::len), area.height);
        let body = rows.body(area);
        if body != area {
            lines = wrap(body.width);
            rows = ListRows::new(lines.iter().map(Vec::len), body.height);
        }

        let mut scroll = self.scroll.borrow_mut();
        let window = scroll.visible(&rows, Some(self.selected));
        self.visible_rows.set(window.len());
        let mut hits = self.hits.borrow_mut();
        hits.clear();
        let mut y = body.y;

        for index in window.clone() {
            let row_lines = std::mem::take(&mut lines[index]);
            let row = Rect::new(body.x, y, body.width, row_lines.len() as u16);
            let style = if index == self.selected {
                theme::pane_title(focused).bg(theme::SELECTION).bold()
            } else {
                Style::new().fg(theme::TEXT)
            };

            let lines = row_lines.into_iter().map(Line::raw).collect::<Vec<_>>();
            frame.render_widget(Paragraph::new(lines).style(style), row);
            hits.push((row, index));
            y = row.bottom();
        }

        scroll.draw(frame, area, rows, window.start, focused);
    }
}
