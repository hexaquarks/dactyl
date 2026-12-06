use std::cell::RefCell;

use crossterm::event::{KeyCode, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    text::{Line, Span},
    widgets::Paragraph,
};
use time::UtcOffset;

use crate::{
    scrollbar::{ListRows, ListScroll, Scroll, clamp_selection},
    theme,
    workspace::{
        input::{is_list_navigation, move_list_selection},
        library::thumbnails::Thumbnails,
        text::{truncate, wrapped_excerpt},
        view::below_header,
    },
};

use super::{EventId, InboxEvent, InboxState};

pub(in crate::workspace) const TITLE: &str = "What's new";
pub(super) const BROWSE_CURRENT: &str = "Browse current papers";
const COVER_WIDTH: u16 = 20;
const MIN_WIDTH_WITH_COVER: u16 = 78;
const MIN_HEIGHT_WITH_COVER: u16 = 8;
const MAX_STATUS_ROWS: u16 = 6;
const MIN_FULL_STATUS_HEIGHT: u16 = 18;
const SPACED_HEADER_ROWS: u16 = 2;

pub(in crate::workspace) fn inset_content(inner: Rect) -> Rect {
    let mut inset = theme::pane_inset(inner);
    if inner.width >= MIN_WIDTH_WITH_COVER {
        inset.horizontal = inset
            .horizontal
            .min((inner.width - MIN_WIDTH_WITH_COVER) / 2);
    }

    // Keep the full status and cover budget when a pane is just tall enough.
    if inner.height.saturating_sub(2 * inset.vertical) < MIN_FULL_STATUS_HEIGHT {
        inset.vertical = 0;
    }

    inner.inner(inset)
}

pub(in crate::workspace) struct Controls {
    pub focused: bool,
    pub actions_available: bool,
}

#[derive(Default)]
pub(in crate::workspace) struct Status {
    pub lines: Vec<String>,
    pub(super) problems: Vec<CoverageProblem>,
    pub(super) limited: bool,
    pub(super) offline: Option<&'static str>,
    pub(super) checking: Option<String>,
    pub last_success: Option<String>,
}

pub(super) struct CoverageProblem {
    pub subject: String,
    pub message: String,
    pub short_kind: &'static str,
}

impl Status {
    fn summarize_problems(&self, rows: u16) -> bool {
        let available =
            usize::from(rows).saturating_sub(usize::from(rows > 1 && self.last_success.is_some()));
        let needed = self.problems.len() + self.lines.len() + usize::from(self.checking.is_some());
        self.problems.len() > 1 && needed > available
    }

    fn visible(
        &self,
        rows: u16,
        summarized: bool,
        inspected: Option<usize>,
    ) -> impl Iterator<Item = &str> {
        let rows = usize::from(rows);
        let checking_line = self
            .checking
            .as_deref()
            .filter(|_| !summarized || inspected.is_none());
        let other_status = if summarized {
            inspected.is_some()
        } else {
            !self.problems.is_empty() || !self.lines.is_empty()
        };
        let show_success =
            self.last_success.is_some() && (rows > 1 || (!other_status && checking_line.is_none()));
        let available = rows.saturating_sub(usize::from(show_success));

        self.problems
            .iter()
            .enumerate()
            .filter(move |(index, _)| !summarized || inspected == Some(*index))
            .map(|(_, problem)| problem.message.as_str())
            .chain(checking_line)
            .chain(self.lines.iter().map(String::as_str))
            .take(available)
            .chain(
                self.last_success
                    .as_deref()
                    .filter(|_| show_success && rows > 0),
            )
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
}

#[derive(Default)]
pub(in crate::workspace) struct InboxView {
    rows: Vec<EventId>,
    selected: usize,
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
}

impl InboxView {
    pub(in crate::workspace) fn selected(&self) -> Option<&EventId> {
        self.rows.get(self.selected)
    }

    pub(in crate::workspace) fn update(&mut self, state: &InboxState) {
        let rows = state.ordered_events(self.unread_only, self.pinned.as_ref());
        if rows == self.rows {
            return;
        }

        let position_of = |index| {
            let id = self.rows.get(index)?;
            rows.iter().position(|candidate| candidate == id)
        };
        let previous_selection = position_of(self.selected);
        self.selected =
            previous_selection.unwrap_or_else(|| self.selected.min(rows.len().saturating_sub(1)));

        let scroll = self.scroll.get_mut();
        let mut viewport = scroll.position();
        viewport.record = position_of(viewport.record).unwrap_or(self.selected);
        *scroll = ListScroll::at(viewport);
        if previous_selection.is_none() {
            scroll.reveal_selection();
        }

        self.rows = rows;
        self.hits.get_mut().rows.clear();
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
            KeyCode::Enter => Command::Open,
            KeyCode::Char('f') => Command::Filter,
            KeyCode::Char('m') => Command::ToggleRead,
            KeyCode::Char('r') => Command::Refresh,
            KeyCode::Char('b') => Command::Browse,
            KeyCode::Char('c') => Command::NextProblem,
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
                    self.selected = next;
                }
                return None;
            }
            _ => {
                if is_list_navigation(key) {
                    self.scroll.get_mut().reveal_selection();
                }
                let visible = self.hits.get_mut().rows.len();
                self.selected = move_list_selection(key, self.selected, self.rows.len(), visible);
                return None;
            }
        };
        Some(command)
    }

    pub(in crate::workspace) fn cancel_drag(&mut self) {
        self.scroll.get_mut().cancel_drag();
    }

    pub(super) fn next_problem(&mut self, count: usize) {
        if count > 0 {
            self.inspected_problem = Some(
                self.inspected_problem
                    .map_or(0, |index| (index + 1) % count),
            );
        }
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
                self.selected = clamp_selection(self.selected, &window);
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
        controls: Controls,
        thumbnails: &mut Thumbnails,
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

        let mode = if self.unread_only { "Unread" } else { "All" };
        let title = Line::from(vec![
            Span::styled(TITLE, theme::text().bold()),
            Span::styled(format!("  {mode}"), theme::muted()),
        ]);
        let title_width = title.width() as u16;
        frame.render_widget(title, line_at(area, 0));
        if controls.actions_available && self.selected().is_some() {
            let actions = " Actions ";
            let width = actions.len() as u16;
            if area.width > width + title_width {
                let label = Rect::new(area.right() - width, area.y, width, 1);
                frame.render_widget(
                    Line::styled(actions, theme::text().bg(theme::BUTTON)),
                    label,
                );
                hits.commands.push((Command::Actions, label));
            }
        }

        let header_height = if area.height >= 7 {
            SPACED_HEADER_ROWS
        } else {
            1
        };
        let mut body = below_header(area, header_height);
        let footer_height = u16::from(body.height >= 2);
        let footer = Rect::new(
            body.x,
            body.bottom() - footer_height,
            body.width,
            footer_height,
        );
        body.height -= footer_height;

        let empty = if !self.rows.is_empty() {
            None
        } else if self.marked_last {
            Some("Marked read")
        } else if self.unread_only && !state.events().is_empty() {
            Some("No unread papers")
        } else if state
            .follows
            .values()
            .any(|follow| follow.checkpoint.is_some())
        {
            Some("No papers yet")
        } else {
            None
        };
        if let Some(message) = empty.filter(|_| !body.is_empty()) {
            frame.render_widget(Line::styled(message, theme::muted()), line_at(body, 0));
            body = below_header(body, 1);
        }

        let status_budget = if self.rows.is_empty() {
            body.height
        } else if !status.problems.is_empty() && body.height == 2 {
            1
        } else {
            body.height.saturating_sub(2)
        };
        let status_cap = if area.height >= MIN_FULL_STATUS_HEIGHT {
            MAX_STATUS_ROWS
        } else {
            3
        };
        let status_height = self.draw_status(
            frame,
            body,
            status_budget.min(status_cap),
            status,
            &mut hits,
        );
        body = below_header(body, status_height);

        if body.width >= MIN_WIDTH_WITH_COVER
            && body.height >= MIN_HEIGHT_WITH_COVER
            && let Some(event) = self.selected().and_then(|id| state.event(id))
            && thumbnails.has_stored(&event.paper.id)
        {
            let cover = Rect::new(
                body.right() - COVER_WIDTH,
                body.y,
                COVER_WIDTH,
                MIN_HEIGHT_WITH_COVER,
            );
            thumbnails.draw_stored(frame, cover, &event.paper.id);
            body.width -= COVER_WIDTH + 1;
        }

        self.draw_rows(frame, body, state, controls.focused, &mut hits);
        self.draw_footer(frame, footer, state, &mut hits);
    }

    fn draw_status(
        &self,
        frame: &mut Frame,
        body: Rect,
        rows: u16,
        status: &Status,
        hits: &mut HitTargets,
    ) -> u16 {
        let summarized = rows > 0 && status.summarize_problems(rows);
        let inspected = self
            .inspected_problem
            .filter(|&index| index < status.problems.len());
        let mut used = 0;
        if summarized {
            let heading = match (status.limited, status.offline) {
                (true, Some(_)) => "Limited coverage / Offline",
                (true, None) => "Limited coverage",
                (false, Some(label)) => label,
                (false, None) => "Checks need attention",
            };
            let problem = inspected.map(|index| &status.problems[index]);
            let title = match problem {
                Some(problem) if rows == 1 => {
                    let prefix = if status.limited { "Partial  " } else { "" };
                    format!("{prefix}{} {}", problem.short_kind, problem.subject)
                }
                _ => heading.to_owned(),
            };
            let progress = status
                .checking
                .as_deref()
                .filter(|_| problem.is_some() && rows > 1)
                .map(|checking| checking.strip_suffix(" subjects").unwrap_or(checking));
            draw_coverage_summary(
                frame,
                line_at(body, 0),
                title,
                progress,
                problem.is_some(),
                hits,
            );
            used += 1;
        }

        for line in status.visible(rows - used, summarized, inspected) {
            draw_status_line(frame, line_at(body, used), line, hits);
            used += 1;
        }
        used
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

        let render_rows = |width| {
            self.rows
                .iter()
                .enumerate()
                .map(|(index, id)| {
                    let record = state
                        .event(id)
                        .expect("inbox view and state updated together");
                    paper_lines(state, record, width, area.height, index == self.selected)
                })
                .collect::<Vec<_>>()
        };
        let layout_for = |lines: &[Vec<Line<'_>>]| {
            ListRows::new(lines.iter().map(Vec::len), area.height).with_clipped_records()
        };

        let mut lines = render_rows(area.width);
        let mut layout = layout_for(&lines);
        let body = layout.body(area);
        if body != area {
            lines = render_rows(body.width);
            layout = layout_for(&lines);
        }

        let window = scroll.visible(&layout, Some(self.selected));
        for index in window.clone() {
            let (bounds, visible) = scroll.clip_record(&layout, body, window.start, index);
            let lines = std::mem::take(&mut lines[index])
                .into_iter()
                .skip(visible.start)
                .take(visible.len())
                .collect::<Vec<_>>();
            let selected = index == self.selected;
            let style = if selected {
                theme::text().bg(theme::SELECTION)
            } else {
                theme::text()
            };

            frame.render_widget(Paragraph::new(lines).style(style), bounds);
            hits.rows.push((index, bounds));
        }

        scroll.draw(frame, area, layout, window.start, focused);
    }

    fn draw_footer(
        &self,
        frame: &mut Frame,
        area: Rect,
        state: &InboxState,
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
        if state.follows.is_empty() {
            let browse = if compact { "Browse" } else { "Browse subjects" };
            controls.push(("b", browse, Command::Browse));
        }
        if let Some(event) = self.selected().and_then(|id| state.event(id)) {
            let mark = if event.is_read() && !compact {
                "Unread"
            } else if event.is_read() {
                "New"
            } else {
                "Read"
            };
            controls.extend([
                ("↵", "Open", Command::Open),
                ("m", mark, Command::ToggleRead),
            ]);
        }
        controls.push(("f", filter, Command::Filter));
        let refresh = if compact { "Check" } else { "Refresh" };
        controls.push(("r", refresh, Command::Refresh));

        let mut x = area.x;
        for (key, label, command) in controls {
            let text = theme::shortcuts(&[(key, label)]);
            let width = text.width() as u16;
            if x.saturating_add(width) > area.right() {
                continue;
            }
            let bounds = Rect::new(x, area.y, width, 1);
            frame.render_widget(text, bounds);
            hits.commands.push((command, bounds));
            x += width + u16::from(!compact);
        }
    }
}

fn draw_coverage_summary(
    frame: &mut Frame,
    area: Rect,
    title: String,
    progress: Option<&str>,
    inspecting: bool,
    hits: &mut HitTargets,
) {
    let label = if inspecting { " Next " } else { " Details " };
    let width = label.len() as u16;
    if area.width <= width {
        frame.render_widget(Line::styled(title, theme::muted()), area);
        return;
    }

    let button = Rect::new(area.right() - width, area.y, width, 1);
    let text = Rect::new(area.x, area.y, area.width - width, 1);
    let title = if let Some(progress) = progress {
        let available = usize::from(text.width);
        let progress_width = Line::raw(progress).width();
        let heading_width = available.saturating_sub(progress_width + 2);

        // Clip the heading first. A truncated count can describe the wrong batch.
        if progress_width > available {
            truncate("Checking", available)
        } else if heading_width == 0 {
            progress.to_owned()
        } else {
            format!("{}  {progress}", truncate(&title, heading_width))
        }
    } else {
        title
    };
    frame.render_widget(Line::styled(title, theme::text().bold()), text);
    frame.render_widget(Line::styled(label, theme::text().bg(theme::BUTTON)), button);
    hits.commands.push((Command::NextProblem, button));
}

fn draw_status_line(frame: &mut Frame, area: Rect, message: &str, hits: &mut HitTargets) {
    let Some(prefix) = message
        .strip_suffix(BROWSE_CURRENT)
        .filter(|text| text.starts_with("Following since "))
    else {
        frame.render_widget(Line::styled(message, theme::muted()), area);
        return;
    };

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
            Span::styled(label, theme::muted().fg(theme::ACCENT)),
        ]),
        area,
    );
}

fn line_at(area: Rect, offset: u16) -> Rect {
    Rect::new(area.x, area.y + offset, area.width, 1)
}

fn paper_lines(
    state: &InboxState,
    event: &InboxEvent,
    width: u16,
    height: u16,
    selected: bool,
) -> Vec<Line<'static>> {
    let (status, style) = if event.is_read() {
        ("Read", theme::muted())
    } else {
        ("NEW", theme::muted().fg(theme::ACCENT).bold())
    };
    let status_width = 6;
    let indent = status_width + 2;
    let title_columns = usize::from(width).saturating_sub(indent);
    let title_rows = if height >= 8 { 2 } else { 1 };
    let mut title = wrapped_excerpt(&event.paper.title, title_columns, title_rows).into_iter();

    let pointer = if selected { "❯ " } else { "  " };
    let mut lines = vec![Line::from(vec![
        Span::styled(pointer, theme::muted().fg(theme::ACCENT)),
        Span::styled(format!("{status:<status_width$}"), style),
        Span::raw(title.next().unwrap_or_default()),
    ])];
    for continuation in title {
        lines.push(Line::raw(format!("{:indent$}{continuation}", "")));
    }

    if height > 1 {
        let reasons = state
            .matching_subjects(event)
            .into_iter()
            .collect::<Vec<_>>()
            .join(", ");
        let date = event.event_time().to_offset(UtcOffset::UTC).date();
        let metadata = format!("{date}  {reasons}");
        for line in wrapped_excerpt(&metadata, title_columns, 1) {
            lines.push(Line::styled(
                format!("{:indent$}{line}", ""),
                theme::muted(),
            ));
        }
    }
    lines
}
