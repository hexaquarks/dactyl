use std::cell::RefCell;

use crossterm::event::{KeyCode, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    text::{Line, Span},
};

use crate::{
    scrollbar::{ListRows, ListScroll, Scroll, clamp_selection},
    theme,
    workspace::input::{is_list_navigation, move_list_selection},
};

pub(super) struct RowLayout {
    pub(super) height: u16,
    pub(super) gap: u16,
}

pub(super) struct Cursor<K> {
    selected: Option<K>,
    index: usize,
    hits: RefCell<Vec<(Rect, K)>>,
    scroll: RefCell<ListScroll>,
}

impl<K> Default for Cursor<K> {
    fn default() -> Self {
        Self {
            selected: None,
            index: 0,
            hits: RefCell::default(),
            scroll: RefCell::default(),
        }
    }
}

impl<K: Clone + Eq> Cursor<K> {
    pub(super) fn selected<'a, T>(&self, rows: &'a [(K, T)]) -> Option<&'a K> {
        if let Some(selected) = &self.selected {
            return rows.iter().find(|(id, _)| id == selected).map(|(id, _)| id);
        }

        rows.first().map(|(id, _)| id)
    }

    pub(super) fn matches_selection(&self, id: &K) -> bool {
        self.selected.as_ref().is_none_or(|selected| selected == id)
    }

    fn index_of<T>(&self, rows: &[(K, T)]) -> usize {
        rows.iter()
            .position(|(id, _)| Some(id) == self.selected.as_ref())
            .unwrap_or_else(|| self.index.min(rows.len().saturating_sub(1)))
    }

    fn select<T>(&mut self, rows: &[(K, T)], index: usize) {
        self.index = index;
        self.selected = rows.get(index).map(|(id, _)| id.clone());
    }

    pub(super) fn remember<T>(&mut self, rows: &[(K, T)]) {
        self.select(rows, self.index_of(rows));
    }

    pub(super) fn select_key<T>(&mut self, key: KeyCode, rows: &[(K, T)]) {
        if !is_list_navigation(key) {
            return;
        }

        let index = self.index_of(rows);
        let page = match key {
            KeyCode::PageUp => self.scroll.get_mut().page(index, false),
            KeyCode::PageDown => self.scroll.get_mut().page(index, true),
            _ => None,
        };
        let next = page.unwrap_or_else(|| {
            move_list_selection(key, index, rows.len(), self.hits.get_mut().len())
        });
        self.scroll.get_mut().reveal_selection();
        self.select(rows, next);
    }

    /// Return the identity only for a click on a visible record.
    pub(super) fn mouse<T>(&mut self, mouse: MouseEvent, rows: &[(K, T)]) -> Option<K> {
        if self.scroll.get_mut().wheel(mouse) {
            return None;
        }
        match self.scroll.get_mut().mouse(mouse) {
            Some(Scroll::To(window)) => {
                let next = clamp_selection(self.index_of(rows), &window);
                self.select(rows, next);
                return None;
            }
            Some(Scroll::Consumed) => return None,
            None => {}
        }

        let point = Position::new(mouse.column, mouse.row);
        if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
            return None;
        }
        let (_, hit) = self
            .hits
            .get_mut()
            .iter()
            .find(|(area, _)| area.contains(point))?;
        let next = rows.iter().position(|(id, _)| id == hit)?;
        self.scroll.get_mut().reveal_selection();
        self.select(rows, next);
        self.selected.clone()
    }

    pub(super) fn hover_rows(&self, frame: &mut Frame, hover: &theme::Hover) {
        let hits = self.hits.borrow();
        hover.paint_rows(frame, hits.iter().map(|(area, _)| *area));
    }

    pub(super) fn draw(&self, frame: &mut Frame, area: Rect, rows: &[(K, String)], focused: bool) {
        self.draw_rows(
            frame,
            area,
            rows,
            RowLayout { height: 1, gap: 0 },
            focused,
            |frame, row, (_, label), selected| {
                let line = row_line(label, selected, focused);
                frame.buffer_mut().set_style(row, line.style);
                frame.render_widget(line, row);
            },
        );
    }

    pub(super) fn draw_rows<T>(
        &self,
        frame: &mut Frame,
        area: Rect,
        rows: &[(K, T)],
        layout: RowLayout,
        focused: bool,
        mut draw_row: impl FnMut(&mut Frame, Rect, &(K, T), bool),
    ) {
        let mut hits = self.hits.borrow_mut();
        let mut scroll = self.scroll.borrow_mut();
        hits.clear();

        if area.is_empty() || rows.is_empty() {
            scroll.clear_geometry();
            return;
        }

        let row_height = layout.height.min(area.height);
        let stride = row_height + layout.gap;
        let heights = ListRows::with_trailing_gap(
            std::iter::repeat_n(usize::from(stride), rows.len()),
            area.height,
            usize::from(layout.gap),
        );
        let selected = self.selected(rows);
        let window = scroll.visible(&heights, Some(self.index_of(rows)));
        let body = heights.body(area);

        for (offset, index) in window.clone().enumerate() {
            let record = &rows[index];
            let y = body.y + offset as u16 * stride;
            let row = Rect::new(body.x, y, body.width, row_height);
            draw_row(frame, row, record, Some(&record.0) == selected);
            hits.push((row, record.0.clone()));
        }

        scroll.draw(frame, area, heights, window.start, focused);
    }
}

fn row_line(label: &str, selected: bool, focused: bool) -> Line<'static> {
    let row_focused = selected && focused;
    let marker = if selected { theme::LIST_POINTER } else { " " };
    let mut style = theme::title(row_focused);
    if selected {
        style = style.bg(theme::SELECTION);
    }

    Line::from(vec![
        Span::styled(marker, theme::focus_rail(row_focused)),
        Span::raw(format!(" {label}")),
    ])
    .style(style)
}
