use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
};

use crossterm::event::{KeyCode, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    text::{Line, Span},
    widgets::{Block, Paragraph},
};
use time::{Date, OffsetDateTime};

use crate::workspace::view::{draw_footer_rule, shortcut_rows};
use crate::{
    scrollbar::{ListPosition, ListRows, ListScroll, Scroll, clamp_selection},
    theme,
    workspace::{
        actions::Command as PaperCommand,
        discovery::preview::{Preview, ResultList},
        input::{is_list_navigation, move_list_selection},
        keybindings::{ACTIONS_HINT, OPEN_QUEUE_HINT},
        pdf_loading::{PdfLoading, Surface},
        text::truncate,
        view::below_header,
    },
};

use super::{EventId, InboxState, feed, picker::Picker, preview};

pub(in crate::workspace) const TITLE: &str = "What's new";
pub(super) const BROWSE_CURRENT: &str = "Browse current papers";
const DEFAULT_EXPANDED_DAYS: usize = 2;
const MIN_ROWS_FOR_FILTERS: u16 = 5;
const MIN_ROWS_FOR_TITLE_GAP: u16 = 14;
const MIN_ROWS_FOR_HEADER_RULE: u16 = 16;
const MIN_ROWS_FOR_NAVIGATION: u16 = 9;
const MIN_ROWS_FOR_DAY_SPACING: u16 = 18;
const MIN_COLUMNS_FOR_WIDE_TOOLS: u16 = 54;
const CONTROL_GAP: u16 = 2;
const NEXT_STATUS_KEY: char = 'c';
const MIN_COLUMNS_FOR_FILTER: u16 = 16;
const MIN_COLUMNS_FOR_STATUS_TEXT: u16 = 14;
const MIN_ERROR_COLUMNS_DURING_RETRY: usize = 18;
const SPINNER_COLUMNS: usize = 2; // One glyph and one separating space.

pub(in crate::workspace) struct Controls<'a> {
    pub icon: &'static str,
    pub focused: bool,
    pub actions_available: bool,
    pub queued: bool,
    pub loading: &'a PdfLoading,
    pub preview: &'a RefCell<Preview>,
    pub visible: bool,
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
    pub(super) quota_paused: bool,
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
            [problem, ..] if self.quota_paused => (Some(problem), true),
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

#[derive(Clone, Copy, Eq, PartialEq)]
pub(in crate::workspace) enum Command {
    Open,
    Filter,
    Subject,
    Jump,
    Preview,
    ToggleDay(Date),
    ToggleRead,
    Refresh,
    Browse,
    Actions,
    OpenQueue,
    NextProblem,
    ShowMore(usize),
    Fetch,
}

pub(in crate::workspace) struct InboxView {
    rows: Vec<feed::Row>,
    pub(super) deferred: BTreeSet<String>,
    rows_revision: u64,
    expanded: BTreeMap<Date, usize>,
    collapsed: BTreeMap<Date, usize>,
    remembered: BTreeMap<Date, EventId>,
    has_opened: bool,
    select_first_paper: bool,
    selected: usize,
    unread_only: bool,
    subject: Option<String>,
    marked_last: bool,
    inspected_problem: Option<usize>,
    pub(super) picker: Option<Picker>,
    pub(super) preview_dialog: Option<preview::Dialog>,
    details: RefCell<preview::Details>,
    hits: RefCell<HitTargets>,
    scroll: RefCell<ListScroll>,
}

#[derive(Default)]
struct HitTargets {
    area: Rect,
    inline_preview: bool,
    rows: Vec<(usize, Rect)>,
    commands: Vec<(Command, Rect)>,
}

impl Default for InboxView {
    fn default() -> Self {
        Self {
            rows: Vec::new(),
            deferred: BTreeSet::new(),
            rows_revision: 0,
            expanded: BTreeMap::new(),
            collapsed: BTreeMap::new(),
            remembered: BTreeMap::new(),
            has_opened: false,
            select_first_paper: true,
            selected: 0,
            unread_only: false,
            subject: None,
            marked_last: false,
            inspected_problem: None,
            picker: None,
            preview_dialog: None,
            details: RefCell::default(),
            hits: RefCell::default(),
            scroll: RefCell::default(),
        }
    }
}

impl InboxView {
    pub(in crate::workspace) fn hover_actions(&self, frame: &mut Frame, hover: &theme::Hover) {
        let hits = self.hits.borrow();
        hover.paint_all(frame, hits.commands.iter().map(|&(_, area)| area));
        hover.paint_rows(frame, hits.rows.iter().map(|&(_, area)| area));
    }

    pub(in crate::workspace) fn selected(&self) -> Option<&EventId> {
        match &self.rows.get(self.selected)?.key {
            feed::Key::Paper(id) => Some(id),
            _ => None,
        }
    }

    pub(super) fn dates(&self) -> impl Iterator<Item = Date> + '_ {
        self.rows.iter().filter_map(|row| match row.key {
            feed::Key::Day(date) => Some(date),
            _ => None,
        })
    }

    pub(super) fn subject(&self) -> Option<&str> {
        self.subject.as_deref()
    }

    pub(super) fn next_subject(&self, state: &InboxState) -> Option<String> {
        let matches = |key: &str| self.subject().is_none_or(|filter| filter == key);
        self.deferred
            .iter()
            .find(|key| matches(key))
            .or_else(|| {
                state
                    .follows
                    .iter()
                    .filter(|(key, follow)| matches(key) && follow.cursor.is_some())
                    .min_by_key(|(_, follow)| {
                        (follow.failed_at, follow.cursor.map(|cursor| cursor.start))
                    })
                    .map(|(key, _)| key)
            })
            .cloned()
    }

    pub(super) fn open(&mut self, state: &InboxState) {
        self.has_opened = true;
        self.update(state);
    }

    pub(in crate::workspace) fn update(&mut self, state: &InboxState) {
        // Background checks can populate the store before the user opens the feed.
        if !self.has_opened {
            return;
        }

        self.deferred.retain(|key| state.follows.contains_key(key));
        if self
            .subject()
            .is_some_and(|key| !state.follows.contains_key(key))
        {
            self.subject = None;
        }

        let days = feed::days(state, self.unread_only, self.subject());
        self.expand_default_days(&days);

        let current = self.rows.get(self.selected);
        let mut viewport = self.scroll.get_mut().position();
        let anchor = self.rows.get(viewport.record);

        for retained in [current, anchor.filter(|_| viewport.detached)]
            .into_iter()
            .flatten()
        {
            let Some(shown) = self.expanded.get_mut(&retained.date) else {
                continue;
            };

            if let Some(rank) = days
                .iter()
                .find(|day| day.date == retained.date)
                .and_then(|day| day.rank(&retained.key))
            {
                // Keep a selected or wheel-anchored paper visible when newer arrivals push it down.
                *shown = (*shown).max(rank + 1);
            }
        }

        // An empty Unread list keeps its feedback and no default Enter action.
        // Offer any remaining network work explicitly in the footer instead.
        let empty_unread = self.unread_only && days.is_empty();
        self.marked_last &= empty_unread;

        let mut rows = feed::rows(&days, &self.expanded);
        if !empty_unread && self.next_subject(state).is_some() {
            rows.push(feed::Row {
                key: feed::Key::Fetch,
                date: OffsetDateTime::now_utc().date(),
                kind: feed::Kind::Fetch,
            });
        }
        if rows == self.rows {
            return;
        }

        let index_of = |key: &feed::Key| rows.iter().position(|row| row.key == *key);
        let previous = current.and_then(|row| index_of(&row.key));
        let first_paper = if self.select_first_paper {
            rows.iter().position(|row| row.kind == feed::Kind::Paper)
        } else {
            None
        };
        if first_paper.is_some() {
            self.select_first_paper = false;
        }

        // The only initial row can be Load more while checks are in flight.
        let preserve_selection = !self.fetch_selected() || first_paper.is_none();
        let selected = previous
            .filter(|_| preserve_selection)
            .or(first_paper)
            .unwrap_or_else(|| self.selected.min(rows.len().saturating_sub(1)));

        if first_paper == Some(selected) {
            // Start at the day heading with its first paper selected.
            let date = rows[selected].date;
            let heading = rows
                .iter()
                .position(|row| row.key == feed::Key::Day(date))
                .unwrap_or(selected);
            viewport = ListPosition {
                record: heading,
                ..ListPosition::default()
            };
        } else if let Some(index) = anchor.and_then(|row| index_of(&row.key)) {
            viewport.record = index;
        } else {
            viewport.record = anchor
                .and_then(|row| index_of(&feed::Key::Day(row.date)))
                .unwrap_or(selected);
            viewport.skipped_lines = 0;
        }

        *self.scroll.get_mut() = ListScroll::at(viewport);
        if previous.is_none() {
            self.scroll.get_mut().reveal_selection();
        }

        if !self
            .rows
            .iter()
            .map(|row| &row.key)
            .eq(rows.iter().map(|row| &row.key))
        {
            self.rows_revision += 1;
        }
        self.selected = selected;
        self.rows = rows;
        self.remember_selection();
        let hits = self.hits.get_mut();
        hits.rows.clear();
        hits.commands.retain(|(command, _)| {
            !matches!(
                command,
                Command::ShowMore(_) | Command::Fetch | Command::ToggleDay(_)
            )
        });
    }

    fn expand_default_days(&mut self, days: &[feed::Day]) {
        // Take the newest groups before checking manual collapses so a collapse
        // doesn't automatically open an older group in its place.
        for day in days.iter().take(DEFAULT_EXPANDED_DAYS) {
            if self.collapsed.contains_key(&day.date) {
                continue;
            }

            self.expanded
                .entry(day.date)
                .or_insert(feed::INITIAL_PAPERS_PER_DAY);
        }
    }

    pub(super) fn toggle_day(&mut self, date: Date, state: &InboxState) {
        if let Some(shown) = self.expanded.remove(&date) {
            self.collapsed.insert(date, shown);
            self.select_key(&feed::Key::Day(date));
            self.update(state);
            return;
        }

        self.expand_day(date, state);
        let remembered = self.remembered.get(&date).cloned();
        if let Some(id) = remembered {
            self.select_key(&feed::Key::Paper(id));
        }
    }

    pub(super) fn jump_to(&mut self, date: Date, state: &InboxState) {
        self.expand_day(date, state);
        self.select_key(&feed::Key::Day(date));

        // Start the viewport at the requested heading, even when it was already visible.
        *self.scroll.get_mut() = ListScroll::at(ListPosition {
            record: self.selected,
            ..ListPosition::default()
        });
    }

    fn expand_day(&mut self, date: Date, state: &InboxState) {
        let shown = self
            .collapsed
            .remove(&date)
            .unwrap_or(feed::INITIAL_PAPERS_PER_DAY);
        self.expanded.entry(date).or_insert(shown);
        if let Some(id) = self.remembered.get(&date)
            && let Some(rank) = feed::days(state, self.unread_only, self.subject())
                .iter()
                .find(|day| day.date == date)
                .and_then(|day| day.rank(&feed::Key::Paper(id.clone())))
        {
            self.expanded
                .entry(date)
                .and_modify(|shown| *shown = (*shown).max(rank + 1));
        }
        self.update(state);
    }

    pub(super) fn show_more(&mut self, index: usize, state: &InboxState) {
        let Some(row) = self
            .rows
            .get(index)
            .filter(|row| matches!(row.kind, feed::Kind::More { .. }))
        else {
            return;
        };

        if let Some(shown) = self.expanded.get_mut(&row.date) {
            *shown += feed::PAPERS_PER_EXPANSION;
            self.update(state);
            self.select(index);
        }
    }

    fn select_key(&mut self, key: &feed::Key) {
        if let Some(index) = self.rows.iter().position(|row| row.key == *key) {
            self.select(index);
        }
    }

    fn select(&mut self, index: usize) {
        self.selected = index;
        self.remember_selection();
        self.scroll.get_mut().reveal_selection();
    }

    fn remember_selection(&mut self) {
        if let Some(row) = self.rows.get(self.selected)
            && let feed::Key::Paper(id) = &row.key
        {
            self.remembered.insert(row.date, id.clone());
        }
    }

    pub(super) fn fetch_selected(&self) -> bool {
        self.rows
            .get(self.selected)
            .is_some_and(|row| row.key == feed::Key::Fetch)
    }

    pub(super) fn reveal_arrivals(&mut self, state: &InboxState, previous: &InboxState) {
        // A requested batch appears at the top of its arrival day. Only
        // follow it if the reader has stayed on the initiating control.
        let empty_unread = self.unread_only && self.rows.is_empty();
        if !self.fetch_selected() && !empty_unread {
            return;
        }

        let days = feed::days(state, self.unread_only, self.subject());
        for day in days {
            if let Some(id) = day.first_new_paper(previous) {
                self.expand_day(day.date, state);
                self.select_key(&feed::Key::Paper(id));
                return;
            }
        }
    }

    fn more_for_selection(&self) -> Option<usize> {
        let date = self.rows.get(self.selected)?.date;
        self.rows
            .iter()
            .position(|row| row.key == feed::Key::More(date))
    }

    pub(in crate::workspace) fn toggle_filter(&mut self, state: &InboxState) {
        self.unread_only = !self.unread_only;
        self.marked_last = false;
        self.select_first_paper = self.selected().is_none_or(|id| {
            self.unread_only && state.event(id).is_some_and(|event| event.is_read())
        });
        self.update(state);
        self.scroll.get_mut().reveal_selection();
    }

    pub(super) fn filter_subject(&mut self, subject: Option<String>, state: &InboxState) {
        if self.subject == subject {
            return;
        }

        self.subject = subject;
        self.marked_last = false;
        self.select_first_paper = true;
        self.expanded.clear();
        self.collapsed.clear();
        self.rows.clear();
        *self.scroll.get_mut() = ListScroll::default();
        self.update(state);
    }

    pub(super) fn after_read(&mut self, state: &InboxState) {
        let had_rows = !self.rows.is_empty();
        self.update(state);
        self.marked_last |= self.unread_only && had_rows && self.rows.is_empty();
    }

    pub(in crate::workspace) fn key(&mut self, key: KeyCode) -> Option<Command> {
        self.scroll.get_mut().cancel_drag();
        let command = match key {
            KeyCode::Enter => match self.rows.get(self.selected)?.key {
                feed::Key::Day(date) => Command::ToggleDay(date),
                feed::Key::Paper(_) => Command::Open,
                feed::Key::More(_) => Command::ShowMore(self.selected),
                feed::Key::Fetch => Command::Fetch,
            },
            KeyCode::Left if self.fetch_selected() => return None,
            KeyCode::Left
                if self
                    .expanded
                    .contains_key(&self.rows.get(self.selected)?.date) =>
            {
                Command::ToggleDay(self.rows[self.selected].date)
            }
            KeyCode::Right
                if matches!(
                    self.rows.get(self.selected)?.kind,
                    feed::Kind::Day { open: false, .. }
                ) =>
            {
                Command::ToggleDay(self.rows[self.selected].date)
            }
            KeyCode::Char('f') => Command::Filter,
            KeyCode::Char('s') => Command::Subject,
            KeyCode::Char('g') => Command::Jump,
            KeyCode::Char('p') if !self.hits.get_mut().inline_preview => Command::Preview,
            KeyCode::Char('m') => Command::ToggleRead,
            KeyCode::Char('r') => Command::Refresh,
            KeyCode::Char('b') => Command::Browse,
            KeyCode::Char(NEXT_STATUS_KEY) => Command::NextProblem,
            KeyCode::Char('+') => {
                if self.fetch_selected() || (self.unread_only && self.rows.is_empty()) {
                    Command::Fetch
                } else {
                    Command::ShowMore(self.more_for_selection()?)
                }
            }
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
                    self.select(next);
                }
                return None;
            }
            _ if is_list_navigation(key) => {
                let visible = self.hits.get_mut().rows.len();
                let next = move_list_selection(key, self.selected, self.rows.len(), visible);
                self.select(next);
                return None;
            }
            _ => return None,
        };

        Some(command)
    }

    pub(in crate::workspace) fn cancel_drag(&mut self) {
        self.scroll.get_mut().cancel_drag();
        self.details.get_mut().cancel_drag();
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

        if self.details.get_mut().mouse(mouse) {
            return (true, None);
        }
        let scroll = self.scroll.get_mut();
        if scroll.wheel(mouse) {
            return (true, None);
        }
        if let Some(scroll) = scroll.mouse(mouse) {
            if let Scroll::To(window) = scroll {
                self.selected = clamp_selection(self.selected, &window);
                self.remember_selection();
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
            let command = match self.rows[*index].key {
                feed::Key::Day(date) => Some(Command::ToggleDay(date)),
                feed::Key::More(_) => Some(Command::ShowMore(*index)),
                feed::Key::Fetch => Some(Command::Fetch),
                feed::Key::Paper(_) => None,
            };
            self.selected = *index;
            self.remember_selection();
            return (true, command);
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
        self.details.borrow_mut().begin_frame();
        if area.is_empty() {
            self.scroll.borrow_mut().clear_geometry();
            return;
        }

        let content = self.draw_header(frame, area, status, &controls, &mut hits);

        // Keep a paper and its neighboring row visible while scrolling tiny feeds.
        const MIN_FEED_ROWS: u16 = 2;
        let keys = u16::from(content.height > 1);
        let [body, rule, footer] = shortcut_rows(content, keys, MIN_FEED_ROWS);
        draw_footer_rule(frame, rule);

        if let Some(message) = self.empty_label(state).filter(|_| !body.is_empty()) {
            frame.render_widget(Line::styled(message, theme::muted()), line_at(body, 0));
        }

        // The current frame determines both the footer and keyboard availability.
        let split = preview::split(body);
        hits.inline_preview = split.is_some();

        if let Some((feed_area, details)) = split {
            self.draw_rows(frame, feed_area, state, controls.focused, &mut hits);
            self.draw_details(frame, details, state, &controls);
        } else {
            self.draw_rows(frame, body, state, controls.focused, &mut hits);
        }
        if !footer.is_empty() {
            self.draw_footer(frame, footer, state, status.retry, &controls, &mut hits);
        }
    }

    fn draw_details(
        &self,
        frame: &mut Frame,
        area: Rect,
        state: &InboxState,
        controls: &Controls<'_>,
    ) {
        if let Some(event) = self.selected().and_then(|id| state.event(id)) {
            let panel = preview::Panel {
                preview: controls.preview,
                loading: controls.loading,
            };
            self.details
                .borrow_mut()
                .draw(frame, area, &event.paper, panel, controls.visible);

            if controls.visible {
                self.preload_previews(state, &mut controls.preview.borrow_mut());
            }
        } else {
            frame.render_widget(
                Line::styled("Preview", theme::title(true)),
                line_at(area, 0),
            );
            frame.render_widget(
                Line::styled("No paper selected", theme::muted()),
                line_at(area, 2),
            );
        }
    }

    pub(super) fn preload_previews(&self, state: &InboxState, preview: &mut Preview) {
        let paper_in_row = |row: &feed::Row| match &row.key {
            feed::Key::Paper(id) => state.event(id).map(|event| &event.paper),
            _ => None,
        };

        preview.preload(
            ResultList::Inbox(self.rows_revision),
            self.selected,
            self.rows[..self.selected]
                .iter()
                .rev()
                .filter_map(paper_in_row),
            self.rows[self.selected + 1..]
                .iter()
                .filter_map(paper_in_row),
        );
    }

    fn empty_label(&self, state: &InboxState) -> Option<&'static str> {
        if !self.rows.is_empty() {
            return None;
        }
        if self.marked_last {
            return Some("Marked read");
        }

        if self.subject.is_some() {
            return Some(if self.unread_only {
                "No unread papers for this subject"
            } else {
                "No papers for this subject"
            });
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
        let mut tools_row = line_at(area, controls_offset);
        let reserved = if filters {
            MIN_COLUMNS_FOR_FILTER
        } else {
            title_width + 1
        };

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
            "Next"
        } else {
            "Details"
        };
        let details_in_status = has_details
            && !draw_status_shortcut(frame, &mut tools_row, details_label, reserved, hits);

        let mut status_start = if filters {
            self.draw_filters(frame, tools_row, hits)
        } else {
            area.x + title_width + CONTROL_GAP
        };
        let inline_tools =
            filters && tools_row.right().saturating_sub(status_start) >= MIN_COLUMNS_FOR_WIDE_TOOLS;
        if inline_tools {
            let tools = Rect::new(
                status_start,
                tools_row.y,
                tools_row.right() - status_start,
                1,
            );
            status_start = self.draw_navigation(frame, tools, status.retry, true, hits);
        }

        let mut used = controls_offset + 1;
        let stacked_navigation = !inline_tools && area.height >= MIN_ROWS_FOR_NAVIGATION;
        let navigation_before_warning = stacked_navigation && status.offline.is_some();

        if navigation_before_warning {
            self.draw_navigation(frame, line_at(area, used), status.retry, false, hits);
            used += 1;
        }

        if let Some(message) = message {
            let x = status_start.min(tools_row.right());
            let inline = Rect::new(x, tools_row.y, tools_row.right() - x, 1);
            let message_width = Span::raw(message).width();
            let required_width = retry_progress(status, error).map_or(message_width, |progress| {
                (message_width + 2).max(MIN_ERROR_COLUMNS_DURING_RETRY)
                    + Span::raw(progress).width()
            });
            let fits_inline = required_width <= usize::from(inline.width);
            let status_area = if fits_inline && !details_in_status && !navigation_before_warning {
                inline
            } else if area.height.saturating_sub(used) >= 2 {
                let mut status_row = line_at(area, used);
                if details_in_status {
                    draw_status_shortcut(
                        frame,
                        &mut status_row,
                        details_label,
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

        if stacked_navigation && !navigation_before_warning && area.height - used >= 3 {
            self.draw_navigation(frame, line_at(area, used), status.retry, false, hits);
            used += 1;
        }

        if area.height >= MIN_ROWS_FOR_HEADER_RULE {
            frame.render_widget(divider(area.width), line_at(area, used));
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
        let mut line = theme::shortcuts(&[("f", updates)]);

        if line.width() > available {
            line = Line::styled(truncate(updates, available), theme::muted());
        }

        let bounds = Rect {
            width: line.width() as u16,
            ..area
        };
        frame.render_widget(line, bounds);
        hits.commands.push((Command::Filter, bounds));
        bounds.right().saturating_add(CONTROL_GAP)
    }

    fn draw_navigation(
        &self,
        frame: &mut Frame,
        area: Rect,
        retry: bool,
        full: bool,
        hits: &mut HitTargets,
    ) -> u16 {
        let label = self.subject().map(crate::taxonomy::subscription_label);
        let subject = label.as_deref().unwrap_or(if area.width < 31 {
            "Subjects"
        } else {
            "All subjects"
        });
        let date_label = if area.width < 31 {
            "Date"
        } else {
            "Jump to date"
        };
        let refresh_label = if retry { "Retry" } else { "Refresh" };
        let picker_width = theme::subject_picker("s", "").width();
        let mut reserved = picker_width
            + theme::shortcuts(&[("g", date_label)]).width()
            + usize::from(CONTROL_GAP);
        if full {
            reserved +=
                theme::shortcuts(&[("r", refresh_label)]).width() + usize::from(CONTROL_GAP);
        }
        let label_width = usize::from(area.width).saturating_sub(reserved);
        let subject_line = theme::subject_picker("s", &truncate(subject, label_width));

        let mut x = area.x;
        let actions = [
            (Command::Subject, subject_line),
            (Command::Jump, theme::shortcuts(&[("g", date_label)])),
            (Command::Refresh, theme::shortcuts(&[("r", refresh_label)])),
        ];
        for (command, line) in actions {
            let width = line.width() as u16;
            if (full || !matches!(command, Command::Refresh))
                && width <= area.right().saturating_sub(x)
            {
                let bounds = Rect::new(x, area.y, width, 1);
                frame.render_widget(line, bounds);
                hits.commands.push((command, bounds));
                x += width + CONTROL_GAP;
            }
        }

        x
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

        let year = OffsetDateTime::now_utc().year();
        let render_rows = |width: u16| {
            self.rows
                .iter()
                .enumerate()
                .map(|(index, row)| {
                    let columns = usize::from(width.saturating_sub(1));
                    match (&row.kind, &row.key) {
                        (
                            feed::Kind::Day {
                                open,
                                total,
                                unread,
                            },
                            _,
                        ) => {
                            let line =
                                feed::day_line(row.date, *open, *total, *unread, year, columns);
                            let separated = area.height >= MIN_ROWS_FOR_DAY_SPACING;
                            let previous = index.checked_sub(1).map(|index| &self.rows[index]);
                            let after_papers = previous
                                .is_some_and(|row| !matches!(row.kind, feed::Kind::Day { .. }));
                            let mut lines = Vec::new();
                            if separated && after_papers {
                                lines.push(Line::default());
                            }
                            lines.push(line);
                            if separated && *open {
                                lines.push(Line::default());
                            }

                            lines
                        }
                        (feed::Kind::Paper, feed::Key::Paper(id)) => {
                            let event = state
                                .event(id)
                                .expect("inbox view and state updated together");
                            feed::paper_lines(
                                state,
                                event,
                                self.subject(),
                                columns,
                                usize::from(area.height),
                            )
                        }
                        _ => vec![Line::default()],
                    }
                })
                .collect::<Vec<_>>()
        };
        let layout_for = |rows: &[Vec<Line<'static>>]| {
            ListRows::new(rows.iter().map(Vec::len), area.height).with_clipped_records()
        };

        let mut rows = render_rows(area.width);
        let mut layout = layout_for(&rows);
        let body = layout.body(area);
        if body != area {
            rows = render_rows(body.width);
            layout = layout_for(&rows);
        }

        let plus_target = if self.fetch_selected() {
            None
        } else {
            self.more_for_selection()
        };

        let window = scroll.visible(&layout, Some(self.selected));
        for index in window.clone() {
            let (bounds, visible) = scroll.clip_record(&layout, body, window.start, index);
            let selected = index == self.selected;
            match self.rows[index].kind {
                feed::Kind::More { remaining } => draw_more(
                    frame,
                    bounds,
                    Some(remaining),
                    selected,
                    focused,
                    plus_target == Some(index),
                ),
                feed::Kind::Fetch => draw_more(frame, bounds, None, selected, focused, false),
                feed::Kind::Day { .. } => {
                    let lines = &rows[index];
                    let heading = lines
                        .iter()
                        .position(|line| !line.spans.is_empty())
                        .unwrap_or(0);
                    if visible.contains(&heading) {
                        let heading_area = line_at(bounds, (heading - visible.start) as u16);
                        draw_feed_entry(
                            frame,
                            heading_area,
                            vec![lines[heading].clone()],
                            selected,
                            focused,
                        );
                        hits.rows.push((index, heading_area));
                    }
                    continue;
                }
                feed::Kind::Paper => {
                    let lines = std::mem::take(&mut rows[index])
                        .into_iter()
                        .skip(visible.start)
                        .take(visible.len())
                        .collect();
                    draw_feed_entry(frame, bounds, lines, selected, focused);
                }
            }

            hits.rows.push((index, bounds));
        }

        scroll.draw(frame, area, layout, window.start, focused);
    }

    fn draw_footer(
        &self,
        frame: &mut Frame,
        area: Rect,
        state: &InboxState,
        retry: bool,
        paper_controls: &Controls<'_>,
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
        if let Some(row) = self.rows.get(self.selected) {
            match row.kind {
                feed::Kind::Day { open, .. } => {
                    let label = if open { "Collapse day" } else { "Expand day" };
                    controls.push(("↵", label, Command::ToggleDay(row.date)));
                }
                feed::Kind::Fetch => controls.push(("↵", feed::FETCH_LABEL, Command::Fetch)),
                feed::Kind::Paper => controls.push(("↵", "Open", Command::Open)),
                feed::Kind::More { .. } => {
                    controls.push(("↵", "Show more", Command::ShowMore(self.selected)))
                }
            }
        }

        if paper_controls.actions_available && event.is_some() {
            controls.push((ACTIONS_HINT, "Actions", Command::Actions));
            if paper_controls.queued {
                controls.push((
                    OPEN_QUEUE_HINT,
                    PaperCommand::OpenQueue.label(),
                    Command::OpenQueue,
                ));
            }
        }

        let is_drawn = |command| {
            hits.commands
                .iter()
                .any(|&(existing, _)| existing == command)
        };
        if !is_drawn(Command::Filter) {
            controls.push(("f", filter, Command::Filter));
        }

        if self.unread_only && self.rows.is_empty() && self.next_subject(state).is_some() {
            controls.push(("+", feed::FETCH_LABEL, Command::Fetch));
        }

        let refresh = if retry {
            "Retry"
        } else if compact {
            "Check"
        } else {
            "Refresh"
        };
        if !is_drawn(Command::Refresh) && retry {
            controls.push(("r", refresh, Command::Refresh));
        }
        if let Some(event) = event {
            if !hits.inline_preview {
                controls.push(("p", "Preview", Command::Preview));
            }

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

        if !is_drawn(Command::Refresh) && !retry {
            controls.push(("r", refresh, Command::Refresh));
        }
        if !is_drawn(Command::Subject) {
            controls.push(("s", "Subjects", Command::Subject));
        }
        if !is_drawn(Command::Jump) {
            controls.push(("g", "Date", Command::Jump));
        }

        let mut controls: Vec<_> = controls
            .into_iter()
            .map(|(key, label, command)| {
                let line = if command == Command::Open {
                    theme::keycap_action(key, label, theme::primary_action())
                } else {
                    theme::shortcuts(&[(key, label)])
                };
                (key, label, command, line)
            })
            .collect();
        let spaced_width = controls
            .iter()
            .map(|(_, _, _, text)| text.width())
            .sum::<usize>()
            + controls.len().saturating_sub(1);

        // Expand Open only when the other controls can keep their space.
        if let Some((_, label, Command::Open, line)) = controls.first_mut() {
            let full = theme::keycap_action("Enter", label, theme::primary_action());
            if spaced_width - line.width() + full.width() <= usize::from(area.width) {
                *line = full;
            }
        }

        // Each compact shortcut needs one key cell and a gap before the next key.
        let tight = spaced_width > usize::from(area.width);
        const KEY_AND_GAP: usize = 2;
        let max_keys = usize::from(area.width).div_ceil(KEY_AND_GAP);
        let mut controls = controls.into_iter().take(max_keys);
        let mut x = area.x;

        while let Some((key, label, command, mut text)) = controls.next() {
            let reserved = controls.len() * KEY_AND_GAP;
            let remaining = usize::from(area.right().saturating_sub(x)).saturating_sub(reserved);

            if tight && command != Command::Open {
                text = compact_shortcut(key, label);
            }

            if text.width() > remaining {
                text = match command {
                    Command::Open => {
                        Line::from(theme::action_label(label, theme::primary_action()))
                    }
                    Command::ToggleRead => compact_shortcut(key, label.trim_start_matches("Mark ")),
                    _ => text,
                };
            }

            if text.width() > remaining {
                text = Line::from(compact_key(key));
            }

            let width = text.width() as u16;
            let bounds = Rect::new(x, area.y, width, 1);
            frame.render_widget(text, bounds);
            hits.commands.push((command, bounds));
            x += width + 1;
        }
    }
}

fn compact_key(key: &str) -> Span<'static> {
    Span::styled(key.to_owned(), theme::text().bg(theme::KEYCAP))
}

fn compact_shortcut(key: &str, label: &str) -> Line<'static> {
    Line::from(vec![
        compact_key(key),
        Span::styled(format!(" {label}"), theme::muted()),
    ])
}

fn draw_more(
    frame: &mut Frame,
    area: Rect,
    remaining: Option<usize>,
    selected: bool,
    focused: bool,
    show_plus: bool,
) {
    if selected {
        draw_selection(frame, area, focused);
    }

    let line = feed::draw_more_line(remaining, selected, focused, show_plus);
    let indent = usize::from(area.width)
        .saturating_sub(line.width())
        .min(feed::PAPER_TEXT_INDENT) as u16;
    let bounds = Rect::new(area.x + indent, area.y, area.width - indent, 1);
    frame.render_widget(line, bounds);
}

fn draw_feed_entry(
    frame: &mut Frame,
    area: Rect,
    lines: Vec<Line<'_>>,
    selected: bool,
    focused: bool,
) {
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

fn draw_status_shortcut(
    frame: &mut Frame,
    slot: &mut Rect,
    label: &str,
    reserved: u16,
    hits: &mut HitTargets,
) -> bool {
    let line = theme::shortcuts(&[(&NEXT_STATUS_KEY.to_string(), label)]);
    let width = line.width() as u16;
    if slot.width < reserved + width + CONTROL_GAP {
        return false;
    }

    let bounds = Rect::new(slot.right() - width, slot.y, width, 1);
    frame.render_widget(line, bounds);
    hits.commands.push((Command::NextProblem, bounds));
    slot.width -= width + CONTROL_GAP;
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
