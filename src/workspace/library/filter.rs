use std::cell::{Cell, RefCell};

use crossterm::event::{KeyCode, MouseEvent};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    text::Line,
    widgets::Paragraph,
};

use crate::{
    scrollbar::{ListRows, ListScroll, Scroll, clamp_selection},
    taxonomy::Taxonomy,
    theme,
};

use super::super::{
    input::{is_list_navigation, move_list_selection},
    text::wrapped_excerpt,
};

use super::view::subject_label_is_code;

const ALL: &str = "All subjects";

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
        if is_list_navigation(key) {
            self.scroll.get_mut().reveal_selection();
        }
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
        self.scroll.get_mut().reveal_selection();
        true
    }

    pub(super) fn cancel_drag(&mut self) {
        self.scroll.get_mut().cancel_drag();
    }

    pub(super) fn hover_rows(&self, frame: &mut Frame, hover: &theme::Hover) {
        let hits = self.hits.borrow();
        hover.paint_rows(frame, hits.iter().map(|&(area, _)| area));
    }

    pub(super) fn clear_hits(&self) {
        self.hits.borrow_mut().clear();
        self.visible_rows.set(0);
        let mut scroll = self.scroll.borrow_mut();
        scroll.clear_geometry();
        scroll.cancel_drag();
    }

    pub(super) fn scroll_mouse(&mut self, mouse: MouseEvent) -> bool {
        if self.scroll.get_mut().wheel(mouse) {
            return true;
        }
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
        let geometry = |lines: &[Vec<String>]| {
            ListRows::new(lines.iter().map(Vec::len), area.height).with_clipped_records()
        };
        let mut rows = geometry(&lines);
        let body = rows.body(area);
        if body != area {
            lines = wrap(body.width);
            rows = geometry(&lines);
        }

        let mut scroll = self.scroll.borrow_mut();
        let window = scroll.visible(&rows, Some(self.selected));
        self.visible_rows.set(window.len());
        let mut hits = self.hits.borrow_mut();
        hits.clear();
        for index in window.clone() {
            let (row, visible) = scroll.clip_record(&rows, body, window.start, index);
            let row_lines = std::mem::take(&mut lines[index]);
            let selected = index == self.selected;
            let title = theme::title(selected && focused);
            let style = if selected {
                title.bg(theme::SELECTION)
            } else {
                title
            };

            let style = index
                .checked_sub(1)
                .and_then(|subject_index| subjects.get(subject_index))
                .filter(|code| subject_label_is_code(&labels[index], code))
                .map_or(style, |_| style.fg(theme::ACCENT));

            let lines = row_lines
                .into_iter()
                .skip(visible.start)
                .take(visible.len())
                .map(Line::raw)
                .collect::<Vec<_>>();
            frame.render_widget(Paragraph::new(lines).style(style), row);
            hits.push((row, index));
        }

        scroll.draw(frame, area, rows, window.start, focused);
    }
}
