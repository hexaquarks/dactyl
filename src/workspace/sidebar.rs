use std::cell::RefCell;

use crossterm::event::{KeyCode, MouseEvent};
use ratatui::{
    Frame,
    layout::{Margin, Position, Rect},
    style::{Modifier, Style},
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
const CATEGORY_LABEL: &str = "Categories";
const DESTINATION_PREFIX_COLUMNS: usize = 4;
const ENTRY_WITH_SUBTITLE_HEIGHT: u16 = 2;

#[derive(Default)]
pub(super) struct Sidebar {
    selected: usize,
    categories_open: bool,
    visible_entries: RefCell<Vec<(usize, Rect)>>,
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
                    self.visible_entries.get_mut().len(),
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

        self.visible_entries.get_mut().clear();
        let scroll = self.scroll.get_mut();
        scroll.clear_geometry();
        scroll.cancel_drag();
    }

    pub(super) fn select_at(&mut self, point: Position) -> bool {
        let hit = self
            .visible_entries
            .get_mut()
            .iter()
            .find(|(_, area)| area.contains(point));
        let Some(&(index, _)) = hit else {
            return false;
        };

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
        let mut visible_entries = self.visible_entries.borrow_mut();
        visible_entries.clear();

        if area.is_empty() {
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

        let count = self.row_count(subjects);
        let root_entries = count.min(FIRST_SUBJECT);
        // Leave room for the first child before expansion, and for a scrollbar beside the labels.
        let first_child_height = u16::from(!subjects.is_empty());
        let minimum_height = root_entries as u16 * ENTRY_WITH_SUBTITLE_HEIGHT + first_child_height;
        let subtitles =
            content.height >= minimum_height && usize::from(content.width) > CATEGORY_LABEL.len();
        let entry_height = |index| {
            if subtitles && index < FIRST_SUBJECT {
                ENTRY_WITH_SUBTITLE_HEIGHT
            } else {
                1
            }
        };

        let heights = ListRows::new(
            (0..count).map(|index| usize::from(entry_height(index))),
            content.height,
        );
        let body = heights.body(content);
        let window = scroll.visible(&heights, Some(self.selected));

        let mut y = body.y;
        for index in window.clone() {
            let entry = Rect::new(body.x, y, body.width, entry_height(index));
            self.draw_entry(frame, entry, index, focused, subjects);
            visible_entries.push((index, entry));
            y = entry.bottom();
        }

        // Herdr's navigation scrollbar keeps the thin thumb while the sidebar has focus.
        scroll.draw(frame, content, heights, window.start, false);
    }

    fn draw_entry(
        &self,
        frame: &mut Frame,
        entry: Rect,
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
        let (icon, label, subtitle) = match index {
            0 => ("■ ", DASHBOARD_LABEL, "Saved"),
            1 => ("◉ ", "Discover", "Browse"),
            CATEGORY_ROW if self.categories_open => ("▼ ", CATEGORY_LABEL, "Topics"),
            CATEGORY_ROW => ("▶ ", CATEGORY_LABEL, "Topics"),
            _ => ("   ", subjects[index - FIRST_SUBJECT].as_str(), ""),
        };

        let width = usize::from(entry.width);
        let full_row_width = CATEGORY_LABEL.len() + DESTINATION_PREFIX_COLUMNS;
        let (title, indent) = if width >= full_row_width {
            (format!(" {icon} {label}"), DESTINATION_PREFIX_COLUMNS)
        } else if index == CATEGORY_ROW && width >= CATEGORY_LABEL.len() + 2 {
            (format!("{icon}{label}"), 2)
        } else {
            (label.to_owned(), 0)
        };

        let mut lines = vec![Line::raw(title)];
        if entry.height == ENTRY_WITH_SUBTITLE_HEIGHT {
            let subtitle_color = if selected && focused {
                theme::DIVIDER
            } else {
                theme::MUTED
            };
            let subtitle_style = Style::new()
                .fg(subtitle_color)
                .remove_modifier(Modifier::BOLD);
            lines.push(Line::styled(
                format!("{:indent$}{subtitle}", ""),
                subtitle_style,
            ));
        }

        frame.render_widget(Paragraph::new(lines).style(style), entry);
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
