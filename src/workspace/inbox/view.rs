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
    workspace::{input::move_list_selection, text::wrapped_excerpt, view::below_header},
};

use super::{EventId, InboxEvent, InboxState};

pub(in crate::workspace) const TITLE: &str = "What's new";

#[derive(Clone, Copy)]
pub(in crate::workspace) enum Command {
    Open,
    Filter,
    ToggleRead,
    Refresh,
    Browse,
    Actions,
}

#[derive(Default)]
pub(in crate::workspace) struct InboxView {
    rows: Vec<EventId>,
    selected: usize,
    unread_only: bool,
    pinned: Option<EventId>,
    marked_last: bool,
    hits: RefCell<HitTargets>,
    scroll: RefCell<ListScroll>,
}

#[derive(Default)]
struct HitTargets {
    area: Rect,
    list: Rect,
    rows: Vec<(usize, Rect)>,
    commands: Vec<(Command, Rect)>,
}

impl InboxView {
    pub(in crate::workspace) fn selected(&self) -> Option<&EventId> {
        self.rows.get(self.selected)
    }

    pub(in crate::workspace) fn update(&mut self, state: &InboxState) {
        let selected = self.selected().cloned();
        self.rows = state.ordered_events(self.unread_only, self.pinned.as_ref());
        let previous_index = self.selected.min(self.rows.len().saturating_sub(1));
        self.selected = selected
            .and_then(|id| self.rows.iter().position(|candidate| *candidate == id))
            .unwrap_or(previous_index);
    }

    pub(in crate::workspace) fn toggle_filter(&mut self, state: &InboxState) {
        self.unread_only = !self.unread_only;
        self.marked_last = false;
        self.update(state);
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

    pub(in crate::workspace) fn mouse(&mut self, mouse: MouseEvent, area: Rect) -> Option<Command> {
        let hits = self.hits.get_mut();
        if hits.area != area {
            self.scroll.get_mut().cancel_drag();
            return None;
        }

        if let Some(scroll) = self.scroll.get_mut().mouse(mouse) {
            if let Scroll::To(window) = scroll {
                self.selected = clamp_selection(self.selected, &window);
            }
            return None;
        }

        let point = Position::new(mouse.column, mouse.row);
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some((command, _)) =
                    hits.commands.iter().find(|(_, rect)| rect.contains(point))
                {
                    return Some(*command);
                }
                if let Some((index, _)) = hits.rows.iter().find(|(_, rect)| rect.contains(point)) {
                    self.selected = *index;
                }
            }
            MouseEventKind::ScrollUp if hits.list.contains(point) => {
                self.selected = self.selected.saturating_sub(1);
            }
            MouseEventKind::ScrollDown if hits.list.contains(point) => {
                self.selected = (self.selected + 1).min(self.rows.len().saturating_sub(1));
            }
            _ => {}
        }

        None
    }

    pub(in crate::workspace) fn draw(
        &self,
        frame: &mut Frame,
        area: Rect,
        state: &InboxState,
        status: &[String],
        focused: bool,
        actions_available: bool,
    ) {
        let mut hits = self.hits.borrow_mut();
        *hits = HitTargets {
            area,
            ..HitTargets::default()
        };
        if area.is_empty() {
            return;
        }

        frame.render_widget(Line::styled(TITLE, theme::text().bold()), line_at(area, 0));
        if actions_available && self.selected().is_some() {
            let actions = " Actions ";
            let width = actions.len() as u16;
            let title_width = TITLE.len() as u16;
            if area.width > width + title_width {
                let label = Rect::new(area.right() - width, area.y, width, 1);
                frame.render_widget(
                    Line::styled(actions, theme::text().bg(theme::BUTTON)),
                    label,
                );
                hits.commands.push((Command::Actions, label));
            }
        }

        let header_height = if area.height >= 7 { 2 } else { 1 };
        let mut body = below_header(area, header_height);
        let footer_height = u16::from(body.height >= 2);
        let footer = Rect::new(
            body.x,
            body.bottom() - footer_height,
            body.width,
            footer_height,
        );
        body.height -= footer_height;

        let status_budget = if self.rows.is_empty() {
            body.height
        } else {
            body.height.saturating_sub(2)
        };
        let statuses = status.iter().take(status_budget.min(3).into());
        let mut status_height = 0;
        for line in statuses {
            frame.render_widget(
                Line::styled(line.as_str(), theme::muted()),
                line_at(body, status_height),
            );
            status_height += 1;
        }
        body = below_header(body, status_height);

        if self.rows.is_empty() && body.height > 0 {
            let empty = if self.marked_last {
                "Marked read"
            } else if self.unread_only && !state.events().is_empty() {
                "No unread papers"
            } else if status.is_empty() {
                "No papers yet"
            } else {
                ""
            };
            frame.render_widget(Line::styled(empty, theme::muted()), line_at(body, 0));
        }

        self.draw_rows(frame, body, state, focused, &mut hits);
        self.draw_footer(frame, footer, state, &mut hits);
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
        hits.list = area;
        if area.is_empty() || self.rows.is_empty() {
            scroll.clear_geometry();
            return;
        }

        let render_rows = |width| {
            self.rows
                .iter()
                .map(|id| {
                    let record = state
                        .event(id)
                        .expect("inbox view and state updated together");
                    paper_lines(record, width, area.height)
                })
                .collect::<Vec<_>>()
        };
        let layout_for =
            |lines: &[Vec<Line<'_>>]| ListRows::new(lines.iter().map(Vec::len), area.height);

        let mut lines = render_rows(area.width);
        let mut layout = layout_for(&lines);
        let body = layout.body(area);
        if body != area {
            lines = render_rows(body.width);
            layout = layout_for(&lines);
        }

        let window = scroll.visible(&layout, Some(self.selected));
        let mut row = body.y;
        for index in window.clone() {
            let lines = std::mem::take(&mut lines[index]);
            let bounds = Rect::new(body.x, row, body.width, lines.len() as u16);
            let selected = index == self.selected;
            let style = if selected && focused {
                theme::text().fg(theme::BACKGROUND).bg(theme::ACCENT)
            } else if selected {
                theme::text().bg(theme::SELECTION)
            } else {
                theme::text()
            };

            frame.render_widget(Paragraph::new(lines).style(style), bounds);
            hits.rows.push((index, bounds));
            row = bounds.bottom();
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

        let filter = if self.marked_last || self.unread_only {
            "Show all"
        } else {
            "All"
        };
        let mut controls = Vec::new();
        if let Some(event) = self.selected().and_then(|id| state.event(id)) {
            let mark = if event.is_read() { "Unread" } else { "Read" };
            controls.extend([
                ("↵", "Open", Command::Open),
                ("m", mark, Command::ToggleRead),
            ]);
        }
        controls.push(("f", filter, Command::Filter));
        controls.push(("r", "Refresh", Command::Refresh));
        if self.rows.is_empty() {
            controls.push(("b", "Browse subjects", Command::Browse));
        }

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
            x += width + 1;
        }
    }
}

fn line_at(area: Rect, offset: u16) -> Rect {
    Rect::new(area.x, area.y + offset, area.width, 1)
}

fn paper_lines(event: &InboxEvent, width: u16, height: u16) -> Vec<Line<'static>> {
    let (status, style) = if event.is_read() {
        ("Read", theme::muted())
    } else {
        ("NEW", theme::text().fg(theme::ACCENT).bold())
    };
    let status_width = 6;
    let title_columns = usize::from(width).saturating_sub(status_width);
    let title_rows = if height >= 8 { 2 } else { 1 };
    let mut title = wrapped_excerpt(&event.paper.title, title_columns, title_rows).into_iter();

    let mut lines = vec![Line::from(vec![
        Span::styled(format!("{status:<status_width$}"), style),
        Span::raw(title.next().unwrap_or_default()),
    ])];
    for continuation in title {
        lines.push(Line::raw(format!("{:status_width$}{continuation}", "")));
    }

    if height > 1 {
        let reasons = event
            .subjects
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        let date = event.event_time().to_offset(UtcOffset::UTC).date();
        lines.push(Line::styled(
            format!("      {date}  {reasons}"),
            theme::muted(),
        ));
    }
    lines
}
