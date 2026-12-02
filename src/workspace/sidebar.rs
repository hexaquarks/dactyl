use std::cell::{Cell, RefCell};

use crossterm::event::{KeyCode, MouseEvent};
use ratatui::{
    Frame,
    layout::{Margin, Position, Rect},
    style::Style,
    text::Line,
    widgets::Paragraph,
};

use crate::{
    scrollbar::{ListRows, ListScroll, Scroll, clamp_selection},
    theme,
};

use super::{input::move_list_selection, view::below_header};

const CONTENT_INSET: u16 = 1;
const HEADER_HEIGHT: u16 = 4;
const SECTION_HEADER_GAP: u16 = 1;
const DESTINATION_COUNT: usize = 2;
const CATEGORY_ROW: usize = DESTINATION_COUNT;
const FIRST_SUBJECT: usize = CATEGORY_ROW + 1;
const DASHBOARD_LABEL: &str = "Dashboard";
const DESTINATION_PREFIX_COLUMNS: usize = 3;

#[derive(Default)]
pub(super) struct Sidebar {
    selected: usize,
    categories_open: bool,
    offset: Cell<usize>,
    visible_rows: Cell<usize>,
    content: Cell<Rect>,
    scroll: RefCell<ListScroll>,
}

pub(super) enum Action {
    Dashboard(Option<String>),
    Discover,
}

impl Sidebar {
    pub(super) fn handle_key(&mut self, key: KeyCode, subjects: &[String]) -> Option<Action> {
        match key {
            KeyCode::Enter => return self.activate(subjects),
            KeyCode::Left | KeyCode::Char('h') if self.selected >= CATEGORY_ROW => {
                self.categories_open = false;
                self.selected = CATEGORY_ROW;
            }
            KeyCode::Right | KeyCode::Char('l') if self.selected == CATEGORY_ROW => {
                self.categories_open = true;
            }
            _ => {
                self.selected = move_list_selection(
                    key,
                    self.selected,
                    self.row_count(subjects),
                    self.visible_rows.get(),
                );
            }
        }

        None
    }

    pub(super) fn selected_subject<'a>(&self, subjects: &'a [String]) -> Option<&'a str> {
        let index = self.selected.checked_sub(FIRST_SUBJECT)?;
        subjects.get(index).map(String::as_str)
    }

    pub(super) fn restore_selection(&mut self, previous: Option<&str>, subjects: &[String]) {
        if let Some(previous) = previous
            && let Some(index) = subjects.iter().position(|subject| subject == previous)
        {
            self.selected = FIRST_SUBJECT + index;
        }

        self.selected = self.selected.min(self.row_count(subjects) - 1);

        self.content.set(Rect::default());
        let scroll = self.scroll.get_mut();
        scroll.clear_geometry();
        scroll.cancel_drag();
    }

    pub(super) fn select_at(&mut self, point: Position, subjects: &[String]) -> bool {
        let content = self.content.get();
        if !content.contains(point) {
            return false;
        }

        let index = self.offset.get() + usize::from(point.y - content.y);
        if index >= self.row_count(subjects) {
            return false;
        }

        self.selected = index;
        true
    }

    pub(super) fn activate(&mut self, subjects: &[String]) -> Option<Action> {
        match self.selected {
            0 => Some(Action::Dashboard(None)),
            1 => Some(Action::Discover),
            CATEGORY_ROW if !subjects.is_empty() => {
                self.categories_open = !self.categories_open;
                None
            }
            index if self.categories_open => {
                let subject = subjects.get(index.checked_sub(FIRST_SUBJECT)?)?;
                Some(Action::Dashboard(Some(subject.clone())))
            }
            _ => None,
        }
    }

    pub(super) fn cancel_scroll_drag(&mut self) {
        self.scroll.get_mut().cancel_drag();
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
        let mut scroll = self.scroll.borrow_mut();
        if area.is_empty() {
            self.content.set(Rect::default());
            scroll.clear_geometry();
            scroll.cancel_drag();
            return;
        }

        let (header, content) = areas(area);
        frame.render_widget(
            Paragraph::new(vec![
                Line::styled(" dactyl", theme::pane_title(true).bold()),
                Line::default(),
                Line::default(),
                Line::styled(" LIBRARY", theme::pane_title(focused)),
            ]),
            header,
        );

        let heights = ListRows::single_lines(self.row_count(subjects), content.height);
        let body = heights.body(content);
        let window = scroll.visible(&heights, Some(self.selected));

        self.offset.set(window.start);
        self.visible_rows.set(window.len());
        self.content.set(body);

        for (slot, index) in window.clone().enumerate() {
            let row = Rect::new(body.x, body.y + slot as u16, body.width, 1);
            self.draw_row(frame, row, index, focused, subjects);
        }

        // Herdr's navigation scrollbar keeps the thin thumb while the sidebar has focus.
        scroll.draw(frame, content, heights, window.start, false);
    }

    fn draw_row(
        &self,
        frame: &mut Frame,
        row: Rect,
        index: usize,
        focused: bool,
        subjects: &[String],
    ) {
        let selected = index == self.selected;
        let style = if selected && focused {
            Style::new().fg(theme::SELECTION).bg(theme::ACCENT).bold()
        } else if selected {
            Style::new().fg(theme::TEXT).bg(theme::SELECTION).bold()
        } else {
            Style::new().fg(theme::TEXT)
        };
        let full_row_width = Line::raw(DASHBOARD_LABEL).width() + DESTINATION_PREFIX_COLUMNS;
        let has_marker_space = usize::from(row.width) >= full_row_width;
        let destination = |marker, label: &str| {
            if has_marker_space {
                format!(" {marker} {label}")
            } else {
                label.to_owned()
            }
        };
        let label = match index {
            0 => destination('⌂', DASHBOARD_LABEL),
            1 => destination('⌕', "Discover"),
            CATEGORY_ROW if self.categories_open => " ▾ Categories".into(),
            CATEGORY_ROW => " ▸ Categories".into(),
            _ => format!("    {}", subjects[index - FIRST_SUBJECT]),
        };

        let text = if has_marker_space {
            &label
        } else {
            label.trim_start()
        };
        frame.render_widget(Paragraph::new(text).style(style), row);
    }

    fn row_count(&self, subjects: &[String]) -> usize {
        if subjects.is_empty() {
            return DESTINATION_COUNT;
        }

        FIRST_SUBJECT
            + if self.categories_open {
                subjects.len()
            } else {
                0
            }
    }
}

fn areas(area: Rect) -> (Rect, Rect) {
    let full_header = HEADER_HEIGHT + SECTION_HEADER_GAP;
    if area.height < full_header + 3 {
        return (Rect::default(), area);
    }

    let inner = area.inner(Margin::new(CONTENT_INSET, 1));
    let header = Rect {
        height: HEADER_HEIGHT,
        ..inner
    };
    (header, below_header(inner, full_header))
}
