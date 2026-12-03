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
    taxonomy::Taxonomy,
    theme,
};

use super::{input::move_list_selection, text::wrapped_excerpt, view::below_header};

const CONTENT_INSET: u16 = 1;
const HEADER_HEIGHT: u16 = 4;
const SECTION_HEADER_GAP: u16 = 1;
const DESTINATION_COUNT: usize = 2;
const CATEGORY_ROW: usize = DESTINATION_COUNT;
const FIRST_SUBJECT: usize = CATEGORY_ROW + 1;
const DASHBOARD_LABEL: &str = "Dashboard";
const CATEGORY_LABEL: &str = "Categories";
const DESTINATION_PREFIX_COLUMNS: usize = 4;
const COMPACT_PREFIX_COLUMNS: usize = 2;
const SUBJECT_INDENT_COLUMNS: usize = DESTINATION_PREFIX_COLUMNS + 1;
const DISCLOSURE_COLUMNS: usize = 3;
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

        if content.is_empty() {
            scroll.clear_geometry();
            scroll.cancel_drag();
            return;
        }

        let roots = self.row_count(subjects).min(FIRST_SUBJECT);
        let subject_rows = usize::from(content.height).saturating_sub(roots).max(1);
        // Size the first child with room for the scrollbar that may appear on expansion.
        let narrow_width = usize::from(content.width.saturating_sub(1).max(1));
        let first_subject_height = subjects.first().map_or(0, |code| {
            subject_lines(code, narrow_width, subject_rows).len()
        });
        let subtitle_height =
            roots * usize::from(ENTRY_WITH_SUBTITLE_HEIGHT) + first_subject_height;
        let subtitles = usize::from(content.height) >= subtitle_height
            && usize::from(content.width) > CATEGORY_LABEL.len();

        let entries_at =
            |area: Rect| self.entries(area.width.into(), subjects, roots, subtitles, subject_rows);
        let mut entries = entries_at(content);
        let mut heights = ListRows::new(entries.iter().map(Vec::len), content.height);
        let body = heights.body(content);
        if body != content {
            entries = entries_at(body);
            heights = ListRows::new(entries.iter().map(Vec::len), body.height);
        }

        let window = scroll.visible(&heights, Some(self.selected));

        let mut y = body.y;
        for (index, lines) in entries
            .into_iter()
            .enumerate()
            .take(window.end)
            .skip(window.start)
        {
            let entry = Rect::new(body.x, y, body.width, lines.len() as u16);
            self.draw_entry(frame, entry, index, focused, lines);
            visible_entries.push((index, entry));
            y = entry.bottom();
        }

        // Herdr's navigation scrollbar keeps the thin thumb while the sidebar has focus.
        scroll.draw(frame, content, heights, window.start, false);
    }

    fn entries(
        &self,
        width: usize,
        subjects: &[String],
        roots: usize,
        subtitles: bool,
        subject_rows: usize,
    ) -> Vec<Vec<String>> {
        let prefix = if width >= CATEGORY_LABEL.len() + DESTINATION_PREFIX_COLUMNS {
            DESTINATION_PREFIX_COLUMNS
        } else if width >= CATEGORY_LABEL.len() + COMPACT_PREFIX_COLUMNS {
            COMPACT_PREFIX_COLUMNS
        } else {
            0
        };

        let mut entries = Vec::with_capacity(self.row_count(subjects));
        for (index, (icon, label, subtitle)) in [
            ("⌂", DASHBOARD_LABEL, "Saved"),
            ("⌕", "Discover", "Browse"),
            ("≡", CATEGORY_LABEL, "Topics"),
        ]
        .into_iter()
        .enumerate()
        .take(roots)
        {
            let mut title = match prefix {
                DESTINATION_PREFIX_COLUMNS => format!(" {icon}  {label}"),
                COMPACT_PREFIX_COLUMNS => format!("{icon} {label}"),
                _ => label.to_owned(),
            };
            if index == CATEGORY_ROW && width >= prefix + label.len() + DISCLOSURE_COLUMNS {
                title.push_str(if self.categories_open { "  −" } else { "  +" });
            }

            let mut lines = vec![title];
            if subtitles {
                lines.push(format!("{:prefix$}{subtitle}", ""));
            }

            entries.push(lines);
        }

        if self.categories_open {
            entries.extend(
                subjects
                    .iter()
                    .map(|code| subject_lines(code, width, subject_rows)),
            );
        }

        entries
    }

    fn draw_entry(
        &self,
        frame: &mut Frame,
        entry: Rect,
        index: usize,
        focused: bool,
        lines: Vec<String>,
    ) {
        let selected = index == self.selected;
        let style = if selected && focused {
            Style::new().fg(theme::SELECTION).bg(theme::ACCENT).bold()
        } else if selected {
            Style::new().fg(theme::TEXT).bg(theme::SELECTION).bold()
        } else {
            Style::new().fg(theme::TEXT)
        };
        let subtitle_color = if selected && focused {
            theme::DIVIDER
        } else {
            theme::MUTED
        };
        let subtitle_style = Style::new()
            .fg(subtitle_color)
            .remove_modifier(Modifier::BOLD);
        let lines = lines
            .into_iter()
            .enumerate()
            .map(|(row, line)| {
                if index < FIRST_SUBJECT && row > 0 {
                    Line::styled(line, subtitle_style)
                } else {
                    Line::raw(line)
                }
            })
            .collect::<Vec<_>>();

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

fn subject_lines(code: &str, width: usize, rows: usize) -> Vec<String> {
    let label = Taxonomy::bundled().subject_label(code);
    let indent = width
        .saturating_sub(CATEGORY_LABEL.len())
        .min(SUBJECT_INDENT_COLUMNS);

    wrapped_excerpt(&label, width - indent, rows)
        .into_iter()
        .map(|line| format!("{:indent$}{line}", ""))
        .collect()
}

fn areas(area: Rect) -> (Rect, Rect) {
    let full_header = HEADER_HEIGHT + SECTION_HEADER_GAP;
    if area.height < full_header + 3 {
        return (Rect::default(), area);
    }

    // In a narrow sidebar keep the longest destination clear of the scrollbar.
    let label_and_track = CATEGORY_LABEL.len() as u16 + 1;
    let extra_columns = area.width.saturating_sub(label_and_track);
    let left = extra_columns.min(CONTENT_INSET);
    let right = (extra_columns - left).min(CONTENT_INSET);
    let mut inner = area.inner(Margin::new(0, 1));
    inner.x += left;
    inner.width -= left + right;
    let header = Rect {
        height: HEADER_HEIGHT,
        ..inner
    };
    (header, below_header(inner, full_header))
}
