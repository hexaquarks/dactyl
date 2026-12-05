use std::cell::{Cell, RefCell};

use crossterm::event::{KeyCode, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::Style,
    text::Line,
};

use crate::{
    scrollbar::{ListRows, ListScroll, Scroll, clamp_selection},
    theme,
    workspace::input::move_list_selection,
};

pub(super) struct Cursor<K> {
    selected: Option<K>,
    index: usize,
    hits: RefCell<Vec<(Rect, K)>>,
    body: Cell<Rect>,
    scroll: RefCell<ListScroll>,
}

impl<K> Default for Cursor<K> {
    fn default() -> Self {
        Self {
            selected: None,
            index: 0,
            hits: RefCell::default(),
            body: Cell::default(),
            scroll: RefCell::default(),
        }
    }
}

impl<K: Clone + Eq> Cursor<K> {
    pub(super) fn selected<'a>(&self, rows: &'a [(K, String)]) -> Option<&'a K> {
        if let Some(selected) = &self.selected {
            return rows.iter().find(|(id, _)| id == selected).map(|(id, _)| id);
        }

        rows.first().map(|(id, _)| id)
    }

    fn index_of(&self, rows: &[(K, String)]) -> usize {
        rows.iter()
            .position(|(id, _)| Some(id) == self.selected.as_ref())
            .unwrap_or_else(|| self.index.min(rows.len().saturating_sub(1)))
    }

    fn select(&mut self, rows: &[(K, String)], index: usize) {
        self.index = index;
        self.selected = rows.get(index).map(|(id, _)| id.clone());
    }

    pub(super) fn remember(&mut self, rows: &[(K, String)]) {
        self.select(rows, self.index_of(rows));
    }

    pub(super) fn select_key(&mut self, key: KeyCode, rows: &[(K, String)]) {
        if !matches!(
            key,
            KeyCode::Up
                | KeyCode::Down
                | KeyCode::Char('k' | 'j')
                | KeyCode::PageUp
                | KeyCode::PageDown
                | KeyCode::Home
                | KeyCode::End
        ) {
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
        self.select(rows, next);
    }

    /// Return the identity only for a click on a visible record.
    pub(super) fn mouse(&mut self, mouse: MouseEvent, rows: &[(K, String)]) -> Option<K> {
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
        if self.body.get().contains(point) {
            let key = match mouse.kind {
                MouseEventKind::ScrollUp => Some(KeyCode::Up),
                MouseEventKind::ScrollDown => Some(KeyCode::Down),
                _ => None,
            };
            if let Some(key) = key {
                self.select_key(key, rows);
                return None;
            }
        }
        if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
            return None;
        }
        let (_, hit) = self
            .hits
            .get_mut()
            .iter()
            .find(|(area, _)| area.contains(point))?;
        let next = rows.iter().position(|(id, _)| id == hit)?;
        self.select(rows, next);
        self.selected.clone()
    }

    pub(super) fn draw(&self, frame: &mut Frame, area: Rect, rows: &[(K, String)], focused: bool) {
        let mut hits = self.hits.borrow_mut();
        let mut scroll = self.scroll.borrow_mut();
        hits.clear();
        self.body.set(Rect::default());

        if area.is_empty() || rows.is_empty() {
            scroll.clear_geometry();
            return;
        }

        let heights = ListRows::single_lines(rows.len(), area.height);
        let selected = self.selected(rows);
        let window = scroll.visible(&heights, Some(self.index_of(rows)));
        let body = heights.body(area);
        self.body.set(body);
        for (offset, index) in window.clone().enumerate() {
            let (id, label) = &rows[index];
            let row = Rect::new(body.x, body.y + offset as u16, body.width, 1);
            let line = row_line(label, Some(id) == selected, focused);
            frame.buffer_mut().set_style(row, line.style);
            frame.render_widget(line, row);
            hits.push((row, id.clone()));
        }

        scroll.draw(frame, area, heights, window.start, focused);
    }
}

fn row_line(label: &str, selected: bool, focused: bool) -> Line<'static> {
    let marker = if selected { theme::LIST_POINTER } else { " " };
    let mut style = Style::new().fg(theme::TEXT);
    if selected {
        style = style.bg(theme::SELECTION);
        if focused {
            style = style.fg(theme::ACCENT).bold();
        }
    }

    Line::styled(format!("{marker} {label}"), style)
}
