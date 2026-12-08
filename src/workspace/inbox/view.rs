use std::{cell::RefCell, collections::BTreeMap};

use crossterm::event::{KeyCode, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    text::{Line, Span},
    widgets::{Block, Paragraph},
};
use time::OffsetDateTime;

use crate::{
    scrollbar::{ListRows, ListScroll, Scroll, clamp_selection},
    theme,
    workspace::{
        input::{is_list_navigation, move_list_selection},
        pdf_loading::{PdfLoading, Surface},
        text::truncate,
        view::below_header,
    },
};

use super::{EventId, InboxState, feed};

pub(in crate::workspace) const TITLE: &str = "What's new";
pub(super) const BROWSE_CURRENT: &str = "Browse current papers";
const MIN_ROWS_FOR_FILTERS: u16 = 5;
const MIN_ROWS_FOR_TITLE_GAP: u16 = 14;
const MIN_ROWS_FOR_FILTER_GAP: u16 = 16;
const CONTROL_GAP: u16 = 2;
const MIN_COLUMNS_FOR_FILTER: u16 = 15;
const MIN_COLUMNS_FOR_STATUS_TEXT: u16 = 14;
const MIN_ROWS_FOR_FOOTER_RULE: u16 = 12;
const MIN_ERROR_COLUMNS_DURING_RETRY: usize = 18;
const SPINNER_COLUMNS: usize = 2; // One glyph and one separating space.

pub(in crate::workspace) struct Controls<'a> {
    pub icon: &'static str,
    pub focused: bool,
    pub actions_available: bool,
    pub loading: &'a PdfLoading,
}

#[derive(Default)]
pub(in crate::workspace) struct Status {
    pub(super) lines: Vec<String>,
    pub(super) errors: Vec<String>,
    pub(super) problems: Vec<String>,
    pub(super) failed: bool,
    pub(super) limited: bool,
    pub(super) offline: Option<&'static str>,
    pub(super) checking: Option<String>,
    pub(super) checking_subjects: bool,
    pub(super) last_success: Option<String>,
    pub(super) retry: bool,
}

impl Status {
    pub(super) fn detail_count(&self) -> usize {
        self.errors.len() + self.problems.len() + self.lines.len()
    }

    fn message(&self, inspected: Option<usize>) -> (Option<&str>, bool) {
        let errors = self.problems.iter().chain(&self.errors);
        if let Some(index) = inspected
            && let Some(message) = errors.clone().chain(&self.lines).nth(index)
        {
            return (
                Some(message),
                index < self.errors.len() + self.problems.len(),
            );
        }

        match self.problems.as_slice() {
            [] if !self.errors.is_empty() => (self.errors.first().map(String::as_str), true),
            [] => (
                self.checking
                    .as_deref()
                    .or(self.last_success.as_deref())
                    .or_else(|| self.lines.first().map(String::as_str)),
                false,
            ),
            [problem] => (Some(problem), true),
            _ => {
                let summary = match (self.limited, self.offline) {
                    (true, Some(_)) => "Limited coverage / Offline",
                    (true, None) if self.failed => "Limited coverage / Check failed",
                    (true, None) => "Limited coverage",
                    (false, Some(label)) => label,
                    (false, None) => "Checks failed",
                };
                (Some(summary), true)
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(in crate::workspace) enum Command {
    Open,
    Filter,
    ToggleRead,
    Refresh,
    Browse,
    Actions,
    NextProblem,
    ShowMore(usize),
}

#[derive(Default)]
pub(in crate::workspace) struct InboxView {
    rows: Vec<feed::Entry>,
    expanded: BTreeMap<feed::Group, usize>,
    selected: usize,
    more_selected: bool,
    unread_only: bool,
    pinned: Option<EventId>,
    marked_last: bool,
    inspected_problem: Option<usize>,
    hits: RefCell<HitTargets>,
    scroll: RefCell<ListScroll>,
}

#[derive(Default)]
struct HitTargets {
    area: Rect,
    rows: Vec<(usize, Rect)>,
    commands: Vec<(Command, Rect)>,
    feed_height: u16,
}

impl InboxView {
    pub(in crate::workspace) fn hover_actions(&self, frame: &mut Frame, hover: &theme::Hover) {
        let hits = self.hits.borrow();
        hover.paint_all(frame, hits.commands.iter().map(|&(_, area)| area));
        hover.paint_rows(frame, hits.rows.iter().map(|&(_, area)| area));
    }

    pub(in crate::workspace) fn selected(&self) -> Option<&EventId> {
        if self.more_selected {
            return None;
        }

        self.rows.get(self.selected).map(|row| &row.id)
    }

    pub(in crate::workspace) fn update(&mut self, state: &InboxState) {
        let entries = feed::entries(state, self.unread_only, self.pinned.as_ref());
        let selected = if self.more_selected {
            None
        } else {
            self.rows.get(self.selected).map(|row| &row.id)
        };
        let mut viewport = self.scroll.get_mut().position();
        let anchor = self
            .rows
            .get(viewport.record)
            .filter(|_| viewport.detached)
            .map(|row| &row.id);
        let rows = feed::visible_entries(&entries, &mut self.expanded, selected, anchor);
        if rows == self.rows {
            return;
        }

        let position_of = |index: usize| {
            let id = &self.rows.get(index)?.id;
            rows.iter().position(|candidate| candidate.id == *id)
        };
        let more_index = if self.more_selected {
            self.rows.get(self.selected).and_then(|current| {
                rows.iter()
                    .position(|row| row.group == current.group && row.remaining > 0)
            })
        } else {
            None
        };
        self.more_selected = more_index.is_some();
        let previous_selection = more_index.or_else(|| position_of(self.selected));
        self.selected =
            previous_selection.unwrap_or_else(|| self.selected.min(rows.len().saturating_sub(1)));

        let scroll = self.scroll.get_mut();
        if let Some(anchor) = position_of(viewport.record) {
            if viewport.detached {
                let height = self.hits.get_mut().feed_height;
                let old_headings =
                    feed::GroupHeadings::at(&self.rows, viewport.record, height).len();
                let new_headings = feed::GroupHeadings::at(&rows, anchor, height).len();

                // A new first paper can take over the group's headings. Keep the same title
                // line at the top of a wheel-scrolled viewport when that happens.
                if viewport.skipped_lines >= old_headings {
                    viewport.skipped_lines = new_headings + (viewport.skipped_lines - old_headings);
                } else {
                    viewport.skipped_lines = viewport.skipped_lines.min(new_headings);
                }
            }
            viewport.record = anchor;
        } else {
            viewport.record = self.selected;
            viewport.skipped_lines = 0;
        }

        *scroll = ListScroll::at(viewport);
        if previous_selection.is_none() {
            scroll.reveal_selection();
        }

        self.rows = rows;
        let hits = self.hits.get_mut();
        hits.rows.clear();
        hits.commands
            .retain(|(command, _)| !matches!(command, Command::ShowMore(_)));
    }

    pub(super) fn show_more(&mut self, index: usize, state: &InboxState) {
        let Some(row) = self.rows.get(index).filter(|row| row.remaining > 0) else {
            return;
        };

        let shown = self
            .expanded
            .entry(row.group.clone())
            .or_insert(feed::INITIAL_PAPERS_PER_GROUP);
        *shown += feed::PAPERS_PER_EXPANSION;

        self.more_selected = false;
        self.update(state);
        self.selected = index + 1;
        self.scroll.get_mut().reveal_selection();
    }

    fn more_for_selection(&self) -> Option<usize> {
        let group = &self.rows.get(self.selected)?.group;
        self.rows
            .iter()
            .enumerate()
            .skip(self.selected)
            .take_while(|(_, row)| row.group == *group)
            .find_map(|(index, row)| (row.remaining > 0).then_some(index))
    }

    pub(in crate::workspace) fn toggle_filter(&mut self, state: &InboxState) {
        self.unread_only = !self.unread_only;
        self.marked_last = false;
        self.update(state);
        self.scroll.get_mut().reveal_selection();
    }

    pub(in crate::workspace) fn pin(&mut self, id: EventId, state: &InboxState) {
        self.pinned = Some(id);
        self.update(state);
    }

    pub(in crate::workspace) fn unpin(&mut self, state: &InboxState) {
        self.pinned = None;
        self.after_read(state);
    }

    pub(super) fn after_read(&mut self, state: &InboxState) {
        let had_rows = !self.rows.is_empty();
        self.update(state);
        self.marked_last |= self.unread_only && had_rows && self.rows.is_empty();
    }

    pub(in crate::workspace) fn key(&mut self, key: KeyCode) -> Option<Command> {
        self.scroll.get_mut().cancel_drag();
        let command = match key {
            KeyCode::Enter if self.more_selected => Command::ShowMore(self.selected),
            KeyCode::Enter => Command::Open,
            KeyCode::Char('f') => Command::Filter,
            KeyCode::Char('m') => Command::ToggleRead,
            KeyCode::Char('r') => Command::Refresh,
            KeyCode::Char('b') => Command::Browse,
            KeyCode::Char('c') => Command::NextProblem,
            KeyCode::Char('+') => Command::ShowMore(self.more_for_selection()?),
            KeyCode::Esc => {
                self.inspected_problem = None;
                return None;
            }
            KeyCode::PageUp | KeyCode::PageDown => {
                let next = self
                    .scroll
                    .get_mut()
                    .page(self.selected, key == KeyCode::PageDown);
                if let Some(next) = next {
                    self.more_selected &= next == self.selected;
                    self.selected = next;
                }
                return None;
            }
            _ if is_list_navigation(key) => {
                self.navigate(key);
                return None;
            }
            _ => return None,
        };
        Some(command)
    }

    fn navigate(&mut self, key: KeyCode) {
        self.scroll.get_mut().reveal_selection();
        let up = matches!(key, KeyCode::Up | KeyCode::Char('k'));
        let down = matches!(key, KeyCode::Down | KeyCode::Char('j'));

        if up && self.more_selected {
            self.more_selected = false;
            return;
        }
        if down && !self.more_selected && self.has_more_at(self.selected) {
            self.more_selected = true;
            return;
        }

        let visible = self.hits.get_mut().rows.len();
        let next = move_list_selection(key, self.selected, self.rows.len(), visible);
        let moving_back_into_group = up && next != self.selected;
        let at_last_action = down && next == self.selected && self.more_selected;
        self.more_selected = at_last_action
            || (moving_back_into_group || key == KeyCode::End) && self.has_more_at(next);
        self.selected = next;
    }

    fn has_more_at(&self, index: usize) -> bool {
        self.rows.get(index).is_some_and(|row| row.remaining > 0)
    }

    pub(in crate::workspace) fn cancel_drag(&mut self) {
        self.scroll.get_mut().cancel_drag();
    }

    pub(super) fn next_problem(&mut self, count: usize) {
        self.inspected_problem = match self.inspected_problem {
            Some(index) if index + 1 < count => Some(index + 1),
            None if count > 0 => Some(0),
            _ => None,
        };
    }

    pub(in crate::workspace) fn mouse(
        &mut self,
        mouse: MouseEvent,
        area: Rect,
    ) -> (bool, Option<Command>) {
        let hits = self.hits.get_mut();
        if hits.area != area {
            self.scroll.get_mut().cancel_drag();
            return (false, None);
        }

        let scroll = self.scroll.get_mut();
        if scroll.wheel(mouse) {
            return (true, None);
        }
        if let Some(scroll) = scroll.mouse(mouse) {
            if let Scroll::To(window) = scroll {
                let next = clamp_selection(self.selected, &window);
                self.more_selected &= next == self.selected;
                self.selected = next;
            }
            return (true, None);
        }

        if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
            return (false, None);
        }

        let point = Position::new(mouse.column, mouse.row);
        if let Some((command, _)) = hits
            .commands
            .iter()
            .find(|(_, bounds)| bounds.contains(point))
        {
            return (true, Some(*command));
        }
        if let Some((index, _)) = hits.rows.iter().find(|(_, bounds)| bounds.contains(point)) {
            self.selected = *index;
            self.more_selected = false;
            return (true, None);
        }

        (false, None)
    }

    pub(in crate::workspace) fn draw(
        &self,
        frame: &mut Frame,
        area: Rect,
        state: &InboxState,
        status: &Status,
        controls: Controls<'_>,
    ) {
        let mut hits = self.hits.borrow_mut();
        *hits = HitTargets {
            area,
            ..HitTargets::default()
        };
        if area.is_empty() {
            self.scroll.borrow_mut().clear_geometry();
            return;
        }

        let mut body = self.draw_header(frame, area, status, &controls, &mut hits);
        let footer_height = u16::from(body.height >= 2);
        let footer = line_at(body, body.height.saturating_sub(footer_height));
        body.height -= footer_height;

        if area.height >= MIN_ROWS_FOR_FOOTER_RULE && footer_height > 0 {
            body.height -= 1;
            frame.render_widget(divider(body.width), line_at(body, body.height));
        }

        if let Some(message) = self.empty_label(state).filter(|_| !body.is_empty()) {
            frame.render_widget(Line::styled(message, theme::muted()), line_at(body, 0));
        }

        self.draw_rows(frame, body, state, controls.focused, &mut hits);
        if footer_height > 0 {
            self.draw_footer(
                frame,
                footer,
                state,
                status.retry,
                area.height < MIN_ROWS_FOR_FILTERS,
                &mut hits,
            );
        }
    }

    fn empty_label(&self, state: &InboxState) -> Option<&'static str> {
        if !self.rows.is_empty() {
            return None;
        }
        if self.marked_last {
            return Some("Marked read");
        }

        if self.unread_only && !state.events.is_empty() {
            return Some("No unread papers");
        }

        state
            .follows
            .values()
            .any(|follow| follow.checkpoint.is_some())
            .then_some("No papers yet")
    }

    fn draw_header(
        &self,
        frame: &mut Frame,
        area: Rect,
        status: &Status,
        controls: &Controls<'_>,
        hits: &mut HitTargets,
    ) -> Rect {
        let title = Line::styled(
            format!("{} {TITLE}", controls.icon),
            theme::page_title(controls.focused),
        );
        let title_width = title.width() as u16;
        frame.render_widget(title, line_at(area, 0));

        let filters = area.height >= MIN_ROWS_FOR_FILTERS;
        let controls_offset = if filters {
            1 + u16::from(area.height >= MIN_ROWS_FOR_TITLE_GAP)
        } else {
            0
        };
        let mut actions = line_at(area, controls_offset);
        let reserved = if filters {
            MIN_COLUMNS_FOR_FILTER
        } else {
            title_width + 1
        };
        if controls.actions_available && self.selected().is_some() {
            draw_header_button(
                frame,
                &mut actions,
                " Actions ",
                Command::Actions,
                reserved,
                hits,
            );
        }

        let (message, error) = status.message(self.inspected_problem);
        let has_details = error
            || self.inspected_problem.is_some()
            || status.detail_count() > 1
            || status.detail_count() == 1
                && status
                    .lines
                    .first()
                    .is_some_and(|line| Some(line.as_str()) != message);
        let details_label = if self.inspected_problem.is_some() {
            "   Next  "
        } else {
            " Details "
        };
        let details_in_status = has_details
            && !draw_header_button(
                frame,
                &mut actions,
                details_label,
                Command::NextProblem,
                reserved,
                hits,
            );

        let status_start = if filters {
            self.draw_filters(frame, actions, hits)
        } else {
            area.x + title_width + CONTROL_GAP
        };
        let mut used = controls_offset + 1;
        if let Some(message) = message {
            let x = status_start.min(actions.right());
            let inline = Rect::new(x, actions.y, actions.right() - x, 1);
            let message_width = Span::raw(message).width();
            let required_width = retry_progress(status, error).map_or(message_width, |progress| {
                (message_width + 2).max(MIN_ERROR_COLUMNS_DURING_RETRY)
                    + Span::raw(progress).width()
            });
            let fits_inline = required_width <= usize::from(inline.width);
            let status_area = if fits_inline && !details_in_status {
                inline
            } else if area.height.saturating_sub(used) >= 2 {
                let mut status_row = line_at(area, used);
                if details_in_status {
                    draw_header_button(
                        frame,
                        &mut status_row,
                        details_label,
                        Command::NextProblem,
                        MIN_COLUMNS_FOR_STATUS_TEXT,
                        hits,
                    );
                }
                used += 1;
                status_row
            } else {
                inline
            };

            if !status_area.is_empty() {
                draw_status(
                    frame,
                    status_area,
                    status,
                    message,
                    error,
                    hits,
                    controls.loading,
                );
            }
        }

        if area.height >= MIN_ROWS_FOR_FILTER_GAP {
            used += 1;
        }

        below_header(area, used)
    }

    fn draw_filters(&self, frame: &mut Frame, area: Rect, hits: &mut HitTargets) -> u16 {
        let updates = if self.unread_only && self.rows.is_empty() {
            "Show all"
        } else if self.unread_only {
            "Unread"
        } else {
            "All updates"
        };
        let available = usize::from(area.width);
        let mut line = theme::shortcuts(&[("f", &format!("{updates} ▾"))]);
        if line.width() > available {
            line = theme::shortcuts(&[("f", updates)]);
        }
        if line.width() > available {
            line = Line::styled(truncate(updates, available), theme::active_tab(true));
        } else if let Some(label) = line.spans.last_mut() {
            label.style = theme::active_tab(true);
        }

        let bounds = Rect {
            width: line.width() as u16,
            ..area
        };
        frame.render_widget(line, bounds);
        hits.commands.push((Command::Filter, bounds));
        bounds.right().saturating_add(CONTROL_GAP)
    }

    fn draw_rows(
        &self,
        frame: &mut Frame,
        area: Rect,
        state: &InboxState,
        focused: bool,
        hits: &mut HitTargets,
    ) {
        let mut scroll = self.scroll.borrow_mut();
        if area.is_empty() || self.rows.is_empty() {
            scroll.clear_geometry();
            return;
        }

        hits.feed_height = area.height;
        let year = OffsetDateTime::now_utc().year();
        let render_rows = |width| {
            self.rows
                .iter()
                .enumerate()
                .map(|(index, entry)| {
                    let event = state
                        .event(&entry.id)
                        .expect("inbox view and state updated together");
                    let headings = feed::GroupHeadings::at(&self.rows, index, area.height);
                    feed::row(
                        entry,
                        headings,
                        event,
                        usize::from(width),
                        usize::from(area.height),
                        year,
                    )
                })
                .collect::<Vec<_>>()
        };
        let layout_for = |rows: &[feed::Row]| {
            ListRows::new(rows.iter().map(feed::Row::height), area.height).with_clipped_records()
        };

        let mut rows = render_rows(area.width);
        let mut layout = layout_for(&rows);
        let body = layout.body(area);
        if body != area {
            rows = render_rows(body.width);
            layout = layout_for(&rows);
        }

        let window = scroll.visible(&layout, Some(self.selected));
        for index in window.clone() {
            let (bounds, visible) = scroll.clip_record(&layout, body, window.start, index);
            let row = &mut rows[index];
            let more_line = row.more_line();
            let more_selected = self.more_selected && index == self.selected;
            if more_selected && more_line.is_none() {
                // A one-row body can still show the focused action.
                draw_more(
                    frame,
                    bounds,
                    index,
                    self.rows[index].remaining,
                    true,
                    focused,
                    hits,
                );
                continue;
            }

            let heading_height = row.headings.len();
            let visible_headings = visible
                .end
                .min(heading_height)
                .saturating_sub(visible.start);
            if visible_headings > 0 {
                let heading_bounds = Rect {
                    height: visible_headings as u16,
                    ..bounds
                };
                let headings = std::mem::take(&mut row.headings)
                    .into_iter()
                    .skip(visible.start)
                    .take(visible_headings)
                    .collect::<Vec<_>>();
                frame.render_widget(Paragraph::new(headings), heading_bounds);
            }

            let paper_end = heading_height + row.paper.len();
            let visible_papers = visible
                .end
                .min(paper_end)
                .saturating_sub(visible.start.max(heading_height));
            if visible_papers > 0 {
                let paper_bounds = Rect {
                    y: bounds.y + visible_headings as u16,
                    height: visible_papers as u16,
                    ..bounds
                };
                let lines = std::mem::take(&mut row.paper)
                    .into_iter()
                    .skip(visible.start.saturating_sub(heading_height))
                    .take(visible_papers)
                    .collect();

                let paper_selected = !self.more_selected && index == self.selected;
                draw_paper(frame, paper_bounds, lines, paper_selected, focused);
                hits.rows.push((index, paper_bounds));
            }

            if let Some(line) = more_line.filter(|line| visible.contains(line)) {
                let area = line_at(bounds, (line - visible.start) as u16);
                draw_more(
                    frame,
                    area,
                    index,
                    self.rows[index].remaining,
                    more_selected,
                    focused,
                    hits,
                );
            }
        }

        scroll.draw(frame, area, layout, window.start, focused);
    }

    fn draw_footer(
        &self,
        frame: &mut Frame,
        area: Rect,
        state: &InboxState,
        retry: bool,
        filter_in_footer: bool,
        hits: &mut HitTargets,
    ) {
        if area.is_empty() {
            return;
        }

        let compact = area.width < 40;
        let filter = if self.marked_last || (self.unread_only && self.rows.is_empty()) {
            "Show all"
        } else if compact {
            "View"
        } else {
            "Filter"
        };
        let mut controls = Vec::new();
        let event = self.selected().and_then(|id| state.event(id));
        if self.more_selected {
            controls.push(("↵", "Show more", Command::ShowMore(self.selected)));
        } else if event.is_some() {
            controls.push(("↵", "Open", Command::Open));
        }

        if filter_in_footer {
            controls.push(("f", filter, Command::Filter));
        }

        let refresh = if retry {
            "Retry"
        } else if compact {
            "Check"
        } else {
            "Refresh"
        };
        controls.push(("r", refresh, Command::Refresh));
        if let Some(event) = event {
            let mark = if event.is_read() {
                "Mark unread"
            } else {
                "Mark read"
            };
            controls.push(("m", mark, Command::ToggleRead));
        } else if self.rows.is_empty() && state.follows.is_empty() {
            let browse = if compact { "Browse" } else { "Browse subjects" };
            controls.push(("b", browse, Command::Browse));
        }

        let mut x = area.x;
        for (key, label, command) in controls {
            let mut text = theme::shortcuts(&[(key, label)]);
            let remaining = usize::from(area.right().saturating_sub(x));
            if text.width() > remaining && matches!(command, Command::ToggleRead) {
                text = theme::shortcuts(&[(key, label.trim_start_matches("Mark "))]);
            }
            if text.width() > remaining {
                continue;
            }

            if matches!(command, Command::Open)
                && let Some(action) = text.spans.last_mut()
            {
                action.style = theme::primary_action();
            }

            let width = text.width() as u16;
            let bounds = Rect::new(x, area.y, width, 1);
            frame.render_widget(text, bounds);
            hits.commands.push((command, bounds));
            x += width + u16::from(!compact);
        }
    }
}

fn draw_more(
    frame: &mut Frame,
    area: Rect,
    index: usize,
    remaining: usize,
    selected: bool,
    focused: bool,
    hits: &mut HitTargets,
) {
    if selected {
        draw_selection(frame, area, focused);
    }

    let key = if selected { "↵" } else { "+" };
    let count = remaining.min(feed::PAPERS_PER_EXPANSION);
    let action = |label: &str| {
        let mut line = theme::shortcuts(&[(key, label)]);
        if selected
            && focused
            && let Some(action) = line.spans.last_mut()
        {
            action.style = theme::primary_action();
        }
        line
    };
    let gutter = u16::from(selected && area.width > 1);
    let mut line = action(&format!("Show {count} more"));
    if line.width() > usize::from(area.width - gutter) {
        line = action("More");
    }

    let indent = usize::from(area.width)
        .saturating_sub(line.width())
        .min(feed::PAPER_TEXT_INDENT) as u16;
    let indent = indent.max(gutter);
    let bounds = Rect::new(
        area.x + indent,
        area.y,
        (line.width() as u16).min(area.width - indent),
        1,
    );
    frame.render_widget(line, bounds);
    hits.commands.push((Command::ShowMore(index), bounds));
}

fn draw_paper(frame: &mut Frame, area: Rect, lines: Vec<Line<'_>>, selected: bool, focused: bool) {
    let mut title_area = area;
    if area.width > 1 {
        title_area.x += 1;
        title_area.width -= 1;
    }

    if selected {
        draw_selection(frame, area, focused);
    }

    let title = theme::title(selected && focused);
    frame.render_widget(Paragraph::new(lines).style(title), title_area);
}

fn draw_selection(frame: &mut Frame, area: Rect, focused: bool) {
    let style = theme::text().bg(theme::SELECTION);
    frame.render_widget(Block::default().style(style), area);
    if area.width > 1 {
        let bar = Line::styled("▌", theme::focus_rail(focused));
        for row in 0..area.height {
            frame.render_widget(bar.clone(), line_at(Rect { width: 1, ..area }, row));
        }
    }
}

fn divider(width: u16) -> Line<'static> {
    Line::styled(
        "─".repeat(usize::from(width)),
        theme::muted().fg(theme::DIVIDER),
    )
}

fn draw_header_button(
    frame: &mut Frame,
    slot: &mut Rect,
    label: &str,
    command: Command,
    reserved: u16,
    hits: &mut HitTargets,
) -> bool {
    let width = label.len() as u16;
    if slot.width < reserved + width + 1 {
        return false;
    }

    let button = Rect::new(slot.right() - width, slot.y, width, 1);
    frame.render_widget(
        Line::styled(label, theme::title(false).bg(theme::ELEVATED)),
        button,
    );
    hits.commands.push((command, button));
    slot.width -= width + 1;
    true
}

fn draw_status(
    frame: &mut Frame,
    area: Rect,
    status: &Status,
    message: &str,
    error: bool,
    hits: &mut HitTargets,
    loading: &PdfLoading,
) {
    if message.ends_with(BROWSE_CURRENT) {
        draw_browse_status(frame, area, message, hits);
        return;
    }

    let width = usize::from(area.width);
    // Keep the complete retry counter when there is space beside the error.
    let progress = retry_progress(status, error)
        .filter(|progress| width >= Span::raw(*progress).width() + MIN_ERROR_COLUMNS_DURING_RETRY);
    let progress_width = progress.map_or(0, |progress| Span::raw(progress).width() + 2);
    let message_width = width - progress_width;

    // Add the animation only when it fits the existing status slot.
    let show_spinner = status.checking_subjects
        && (status.checking.as_deref() == Some(message) || progress.is_some())
        && Span::raw(message).width() + SPINNER_COLUMNS <= message_width;
    let spinner = show_spinner.then(|| {
        let glyph = loading.text_glyph(Surface::Inbox, area);
        Span::styled(format!("{glyph} "), theme::muted())
    });

    let style = if error {
        theme::muted().fg(theme::ERROR)
    } else {
        theme::muted()
    };
    let message_width = message_width - usize::from(show_spinner) * SPINNER_COLUMNS;
    let message = Span::styled(truncate(message, message_width), style);
    let mut spans = Vec::new();
    if let Some(progress) = progress {
        spans.push(message);
        spans.push(Span::raw("  "));
        spans.extend(spinner);
        spans.push(Span::styled(progress, theme::muted()));
    } else {
        spans.extend(spinner);
        spans.push(message);
    }

    let line = Line::from(spans);
    if area.x > hits.area.x {
        frame.render_widget(line.right_aligned(), area);
    } else {
        frame.render_widget(line, area);
    }
}

fn retry_progress(status: &Status, error: bool) -> Option<&str> {
    status
        .checking
        .as_deref()
        .filter(|_| error)
        .map(|checking| checking.strip_suffix(" subjects").unwrap_or(checking))
}

fn draw_browse_status(frame: &mut Frame, area: Rect, message: &str, hits: &mut HitTargets) {
    let prefix = message.strip_suffix(BROWSE_CURRENT).unwrap_or_default();
    let full_width = Line::raw(message).width();
    let label = if full_width > usize::from(area.width) {
        "Browse"
    } else {
        BROWSE_CURRENT
    };
    let label_width = (label.len() as u16).min(area.width);
    let prefix = truncate(prefix, usize::from(area.width - label_width));
    let action = Rect::new(
        area.x + Line::raw(&prefix).width() as u16,
        area.y,
        label_width,
        1,
    );
    hits.commands.push((Command::Browse, action));

    frame.render_widget(
        Line::from(vec![
            Span::styled(prefix, theme::muted()),
            Span::styled(label, theme::primary_action()),
        ]),
        area,
    );
}

fn line_at(area: Rect, offset: u16) -> Rect {
    Rect::new(area.x, area.y + offset, area.width, 1)
}
