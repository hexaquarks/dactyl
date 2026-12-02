use std::{borrow::Cow, cell::RefCell, collections::HashSet};

use crossterm::event::{KeyCode, MouseEvent};
use ratatui::{
    Frame,
    layout::{Margin, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{List, ListItem, ListState, Paragraph},
};

use crate::{
    math::render_prose,
    paper::{Paper, PaperId},
    scrollbar::{ListRows, ListScroll, Scroll, clamp_selection},
    theme,
};

use super::{
    library::{Dashboard, selection_after_removal},
    view::below_header,
};

const CONTENT_INSET: u16 = 1;
const HEADER_HEIGHT: u16 = 4;
const SECTION_HEADER_GAP: u16 = 1;
const ITEM_MARKER_WIDTH: u16 = 3;

#[derive(Default)]
pub(super) struct Sidebar {
    selected: usize,
    collapsed: HashSet<String>,
    pub(super) scroll: RefCell<ListScroll>,
}

pub(super) enum Action {
    Dashboard,
    Discover,
    OpenPaper(Paper),
}

#[derive(Clone, Copy)]
enum Row<'a> {
    Dashboard,
    Discover,
    Subject(&'a str),
    Paper(&'a Paper),
}

impl Sidebar {
    pub(super) fn handle_key(&mut self, key: KeyCode, dashboard: &Dashboard) -> Option<Action> {
        match key {
            KeyCode::Up | KeyCode::Char('k') => self.move_selection(false, dashboard),
            KeyCode::Down | KeyCode::Char('j') => self.move_selection(true, dashboard),
            KeyCode::Enter => return self.activate(dashboard),
            KeyCode::Left | KeyCode::Right | KeyCode::Char('h' | 'l') => {
                if let Some(Row::Subject(subject)) =
                    self.rows(dashboard).get(self.selected).copied()
                {
                    if matches!(key, KeyCode::Left | KeyCode::Char('h')) {
                        self.collapsed.insert(subject.to_owned());
                    } else {
                        self.collapsed.remove(subject);
                    }
                }
            }
            _ => {}
        }
        None
    }

    pub(super) fn selected_paper<'a>(&self, dashboard: &'a Dashboard) -> Option<&'a Paper> {
        match self.rows(dashboard).get(self.selected)? {
            Row::Paper(paper) => Some(paper),
            _ => None,
        }
    }

    pub(super) fn clamp_selection(&mut self, dashboard: &Dashboard) {
        self.selected = self.selected.min(self.rows(dashboard).len() - 1);
    }

    pub(super) fn adjust_for_removal(&mut self, dashboard: &Dashboard, id: &PaperId) {
        let subjects = dashboard.saved_by_subject();
        let rows = self.rows(dashboard);
        let surviving_rows = rows.into_iter().map(|row| match row {
            Row::Dashboard | Row::Discover => true,
            Row::Paper(paper) => paper.id != *id,
            Row::Subject(subject) => subjects[subject].iter().any(|entry| entry.paper.id != *id),
        });

        self.selected = selection_after_removal(self.selected, surviving_rows);
    }

    pub(super) fn move_selection(&mut self, down: bool, dashboard: &Dashboard) {
        let last = self.rows(dashboard).len() - 1;
        let current = self.selected.min(last);
        self.selected = if down {
            (current + 1).min(last)
        } else {
            current.saturating_sub(1)
        };
    }

    pub(super) fn select_at(&mut self, area: Rect, row: u16, dashboard: &Dashboard) -> bool {
        let (_, content) = areas(area);
        if row < content.y || row >= content.bottom() {
            return false;
        }

        let rows = self.rows(dashboard);
        let heights = ListRows::single_lines(rows.len(), content.height);
        let visible = self.scroll.get_mut().visible(&heights, Some(self.selected));
        let index = visible.start + usize::from(row - content.y);
        if !visible.contains(&index) {
            return false;
        }

        self.selected = index;
        true
    }

    pub(super) fn scroll_mouse(&mut self, mouse: MouseEvent) -> bool {
        match self.scroll.get_mut().mouse(mouse) {
            Some(Scroll::To(window)) => self.selected = clamp_selection(self.selected, &window),
            Some(Scroll::Consumed) => {}
            None => return false,
        }
        true
    }

    pub(super) fn activate(&mut self, dashboard: &Dashboard) -> Option<Action> {
        match self.rows(dashboard).get(self.selected).copied()? {
            Row::Dashboard => Some(Action::Dashboard),
            Row::Discover => Some(Action::Discover),
            Row::Paper(paper) => Some(Action::OpenPaper(paper.clone())),
            Row::Subject(subject) => {
                if !self.collapsed.remove(subject) {
                    self.collapsed.insert(subject.to_owned());
                }
                None
            }
        }
    }

    pub(super) fn draw(&self, frame: &mut Frame, area: Rect, dashboard: &Dashboard, focused: bool) {
        let mut scroll = self.scroll.borrow_mut();
        if area.is_empty() {
            scroll.clear_geometry();
            return;
        }
        let (header, content) = areas(area);
        frame.render_widget(
            Paragraph::new(vec![
                Line::styled(" dactyl", theme::pane_title(true)),
                Line::default(),
                Line::default(),
                Line::styled("LIBRARY", theme::pane_title(focused)),
            ]),
            header,
        );

        let rows = self.rows(dashboard);
        let selected = self.selected.min(rows.len() - 1);
        let heights = ListRows::single_lines(rows.len(), content.height);
        let body = heights.body(content);
        let visible = scroll.visible(&heights, Some(selected));
        let items = rows[visible.clone()]
            .iter()
            .map(|&row| self.draw_row(row, body.width));
        let selection = visible
            .contains(&selected)
            .then(|| selected - visible.start);
        let mut state = ListState::default().with_selected(selection);
        frame.render_stateful_widget(
            List::new(items)
                .style(theme::text())
                .highlight_symbol("›")
                .highlight_style(
                    Style::new()
                        .bg(theme::SELECTION)
                        .add_modifier(Modifier::BOLD),
                ),
            body,
            &mut state,
        );
        scroll.draw(frame, content, heights, visible.start, false);
    }

    fn draw_row<'a>(&self, row: Row<'a>, width: u16) -> ListItem<'a> {
        // The list supplies the first indentation cell for the selection marker.
        let (marker, title, style) = match row {
            Row::Dashboard => ("  ", Cow::Borrowed("Dashboard"), Style::default()),
            Row::Discover => ("  ", Cow::Borrowed("Discover"), Style::default()),
            Row::Subject(subject) => {
                let marker = if self.collapsed.contains(subject) {
                    "▸ "
                } else {
                    "▾ "
                };
                (marker, Cow::Borrowed(subject), theme::pane_title(true))
            }
            Row::Paper(paper) => ("  ", render_prose(&paper.title), Style::default()),
        };
        let title_width = Span::raw(title.as_ref()).width();
        let fits_with_less_padding = marker == "  "
            && title_width + usize::from(ITEM_MARKER_WIDTH) == usize::from(width) + 1;

        // Reclaim a padding cell when it keeps a label intact beside the track.
        let (marker, marker_width) = if fits_with_less_padding {
            (" ", ITEM_MARKER_WIDTH - 1)
        } else {
            (marker, ITEM_MARKER_WIDTH)
        };
        let label = sidebar_text(&title, width.saturating_sub(marker_width));
        ListItem::new(Line::from(vec![
            Span::styled(marker, style),
            Span::styled(label, style),
        ]))
    }

    fn rows<'a>(&self, dashboard: &'a Dashboard) -> Vec<Row<'a>> {
        let mut rows = vec![Row::Dashboard, Row::Discover];
        for (subject, papers) in dashboard.saved_by_subject() {
            rows.push(Row::Subject(subject));
            if !self.collapsed.contains(subject) {
                rows.extend(papers.into_iter().map(|entry| Row::Paper(&entry.paper)));
            }
        }
        rows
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

fn sidebar_text(text: &str, width: u16) -> String {
    let width = usize::from(width);
    let span = Span::raw(text);
    if span.width() <= width {
        return text.into();
    }
    if width == 0 {
        return String::new();
    }

    let mut result = String::new();
    let mut used_width = 0;
    for grapheme in span.styled_graphemes(Style::default()) {
        let grapheme_width = Span::raw(grapheme.symbol).width();
        if used_width + grapheme_width > width - 1 {
            break;
        }
        result.push_str(grapheme.symbol);
        used_width += grapheme_width;
    }
    result.push('…');
    result
}
