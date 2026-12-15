use std::ops::Range;

use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::{Color, Style},
};

use crate::theme;

// Herdr's Catppuccin Mocha overlay0. Didakt already uses overlay1 for muted text.
const OVERLAY: Color = Color::Rgb(108, 112, 134);

/// Terminal row positions for list records, including their spacing.
pub(crate) struct ListRows {
    starts: Vec<usize>,
    height: usize,
    trailing_gap: usize,
    last_start: usize,
    clip_records: bool,
    has_preview: bool,
}

impl ListRows {
    pub(crate) fn new(heights: impl IntoIterator<Item = usize>, height: u16) -> Self {
        Self::with_trailing_gap(heights, height, 0)
    }

    /// Include inter-record spacing in the row heights while letting the last visible gap fall below the list.
    pub(crate) fn with_trailing_gap(
        heights: impl IntoIterator<Item = usize>,
        height: u16,
        trailing_gap: usize,
    ) -> Self {
        let mut starts = vec![0];
        let mut total = 0;
        for rows in heights {
            total += rows;
            starts.push(total);
        }

        let height = usize::from(height);
        let overflow = total.saturating_sub(height + trailing_gap);
        let last_start = starts
            .partition_point(|&row| row < overflow)
            .min(starts.len().saturating_sub(2));
        Self {
            starts,
            height,
            trailing_gap,
            last_start,
            clip_records: false,
            has_preview: false,
        }
    }

    /// Text renderers can expose partially visible records during wheel scrolling.
    pub(crate) fn with_clipped_records(mut self) -> Self {
        self.clip_records = true;
        self
    }

    fn range_height(&self, records: &Range<usize>) -> usize {
        self.starts[records.end] - self.starts[records.start]
    }

    pub(crate) fn single_lines(count: usize, height: u16) -> Self {
        Self::new(std::iter::repeat_n(1, count), height)
    }

    pub(crate) fn body(&self, mut area: Rect) -> Rect {
        if self.has_track(area) {
            area.width -= 1;
        }
        area
    }

    fn has_track(&self, area: Rect) -> bool {
        area.width > 1 && self.overflows()
    }

    fn overflows(&self) -> bool {
        self.height > 0 && self.total() > self.height
    }

    fn total(&self) -> usize {
        self.starts[self.starts.len() - 1].saturating_sub(self.trailing_gap)
    }

    fn window(&self, offset: usize, selected: Option<usize>) -> Range<usize> {
        let mut start = offset.min(self.last_start);
        let count = self.starts.len() - 1;
        let selected = selected.filter(|&index| index < count);
        if let Some(index) = selected {
            start = start.min(index);
        }

        let end = self.end_from(start);
        if let Some(index) = selected.filter(|&index| index >= end) {
            // Skip just enough complete records to reveal the selection.
            let end = index + 1;
            let first_row = self.starts[end].saturating_sub(self.height + self.trailing_gap);
            start = self.starts[..end]
                .partition_point(|&row| row < first_row)
                .min(self.last_start);
            if index < self.end_from(start) {
                return start..end;
            }
        }

        start..self.end_from(start)
    }

    fn end_from(&self, start: usize) -> usize {
        let bottom = self.starts[start] + self.height + self.trailing_gap;
        self.starts.partition_point(|&row| row <= bottom) - 1
    }

    fn last_top(&self) -> usize {
        self.total().saturating_sub(self.height)
    }

    fn record_at(&self, row: usize) -> usize {
        self.starts
            .partition_point(|&start| start <= row)
            .saturating_sub(1)
    }

    fn clipped_window(&self, top: usize) -> Range<usize> {
        let start = self.record_at(top);
        let bottom = (top + self.height).min(self.total());
        let end = self.starts.partition_point(|&row| row < bottom);
        start..end.max(start)
    }

    fn page_from(&self, index: usize, forward: bool) -> usize {
        if forward {
            let last = self.starts.len() - 2;
            return self.end_from(index).max(index + 1).min(last);
        }

        let top = self.starts[index].saturating_sub(self.height + self.trailing_gap);
        let first = self.starts.partition_point(|&row| row < top);
        first.min(index.saturating_sub(1))
    }

    fn nearest_start(&self, thumb_top: usize, thumb_travel: usize) -> usize {
        // Compare in common units before rounding so a drag can return to the drawn thumb cell.
        let position = thumb_top * self.starts[self.last_start];
        let track_position = |start| start * thumb_travel;
        let next = self.starts[..=self.last_start]
            .partition_point(|&start| track_position(start) < position)
            .min(self.last_start);
        let previous = next.saturating_sub(1);
        let distance_before = position.abs_diff(track_position(self.starts[previous]));
        let distance_after = position.abs_diff(track_position(self.starts[next]));

        if distance_before <= distance_after {
            previous
        } else {
            next
        }
    }
}

struct Scrollbar {
    track: Rect,
    thumb: Range<u16>,
    rows: ListRows,
}

impl Scrollbar {
    fn new(area: Rect, rows: ListRows, start: usize) -> Option<Self> {
        if area.is_empty() || !rows.overflows() {
            return None;
        }

        let track = Rect::new(area.right() - 1, area.y, 1, area.height);
        let height = usize::from(track.height);
        let length = scaled(rows.height, height, rows.total()).clamp(1, height);
        let travel = height - length;
        let top = scaled(rows.starts[start], travel, rows.starts[rows.last_start]);
        let thumb_start = track.y + top as u16;
        let thumb = thumb_start..thumb_start + length as u16;

        Some(Self { track, thumb, rows })
    }

    fn position_thumb(&mut self, top: usize) {
        let length = self.thumb.len();
        let travel = usize::from(self.track.height) - length;
        let offset = scaled(top, travel, self.rows.last_top()) as u16;
        let start = self.track.y + offset;
        self.thumb = start..start + length as u16;
    }

    fn draw(&self, frame: &mut Frame, focused: bool) {
        let (track_color, thumb_color, thumb_symbol) = if focused {
            (OVERLAY, theme::MUTED, "▐")
        } else {
            (theme::SELECTION, OVERLAY, "▕")
        };

        for row in self.track.y..self.track.bottom() {
            let (symbol, color) = if self.thumb.contains(&row) {
                (thumb_symbol, thumb_color)
            } else {
                ("▕", track_color)
            };
            frame.buffer_mut()[(self.track.x, row)]
                .set_symbol(symbol)
                .set_style(Style::new().fg(color));
        }
    }

    fn window_at(&self, row: u16, grab: Option<u16>) -> Range<usize> {
        let length = self.thumb.end - self.thumb.start;
        let travel = self.track.height - length;
        if travel == 0 {
            // A one-row viewport can still reach either end by dragging outside it.
            let start = if row > self.track.y {
                self.rows.last_start
            } else {
                0
            };
            return self.rows.window(start, None);
        }

        let top = self.thumb_at(row, grab);
        let start = self
            .rows
            .nearest_start(usize::from(top), usize::from(travel));

        self.rows.window(start, None)
    }

    fn clipped_top_at(&self, row: u16, grab: Option<u16>) -> usize {
        let travel = self.track.height - self.thumb.len() as u16;
        if travel == 0 {
            return if row > self.track.y {
                self.rows.last_top()
            } else {
                0
            };
        }

        let thumb = usize::from(self.thumb_at(row, grab));
        scaled(thumb, self.rows.last_top(), usize::from(travel))
    }

    fn thumb_at(&self, row: u16, grab: Option<u16>) -> u16 {
        let length = self.thumb.len() as u16;
        let travel = self.track.height - length;
        let row = row.clamp(self.track.y, self.track.bottom() - 1);
        let offset = row - self.track.y;
        // A resize can shorten the thumb during a drag.
        let anchor = grab.map_or(length / 2, |offset| offset.min(length - 1));
        offset.saturating_sub(anchor).min(travel)
    }
}

fn scaled(value: usize, scale: usize, total: usize) -> usize {
    if total == 0 {
        return 0;
    }

    (value * scale + total / 2) / total
}

#[derive(Default)]
pub(crate) struct ListScroll {
    start: usize,
    skipped_lines: usize,
    detached: bool,
    area: Rect,
    bar: Option<Scrollbar>,
    grab: Option<Grab>,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct ListPosition {
    pub(crate) record: usize,
    pub(crate) skipped_lines: usize,
    pub(crate) detached: bool,
}

struct Grab {
    offset: u16,
    last_row: u16,
    initial_row: u16,
    initial_top: usize,
}

pub(crate) enum Scroll {
    Consumed,
    To(Range<usize>),
}

impl ListScroll {
    pub(crate) fn start(&self) -> usize {
        self.start
    }

    /// Wheel reports can arrive in a batch before the next draw.
    pub(crate) fn visible_end(&self, count: usize) -> usize {
        self.bar
            .as_ref()
            .map_or(count, |bar| self.visible(&bar.rows, None).end)
    }

    pub(crate) fn position(&self) -> ListPosition {
        ListPosition {
            record: self.start,
            skipped_lines: self.skipped_lines,
            detached: self.detached,
        }
    }

    pub(crate) fn at(position: ListPosition) -> Self {
        Self {
            start: position.record,
            skipped_lines: position.skipped_lines,
            detached: position.detached,
            ..Self::default()
        }
    }

    pub(crate) fn visible(&self, rows: &ListRows, selected: Option<usize>) -> Range<usize> {
        if self.detached {
            if rows.clip_records && rows.overflows() {
                return rows.clipped_window(self.clipped_top(rows));
            }
            return rows.window(self.start, None);
        }

        rows.window(self.start, selected)
    }

    /// Keep the selected record in view and use spare rows to show the start of the next record.
    pub(crate) fn visible_with_partial_tail(
        &self,
        rows: &ListRows,
        selected: Option<usize>,
    ) -> Range<usize> {
        let window = self.visible(rows, selected);
        if self.detached {
            return window;
        }

        // A short viewport may only have room for the first lines of the selected record.
        let first = if window.is_empty() {
            selected.unwrap_or(window.start)
        } else {
            window.start
        };
        let first = first.min(rows.starts.len().saturating_sub(2));

        rows.clipped_window(rows.starts[first])
    }

    /// The preview shares the list's scroll offset. Once it reaches the bottom
    /// naturally, the two ranges join and the remaining records scroll into view.
    pub(crate) fn visible_with_bottom_preview(
        &mut self,
        rows: &mut ListRows,
        selected: usize,
        preview: Range<usize>,
    ) -> (Range<usize>, Range<usize>) {
        rows.has_preview = !preview.is_empty();
        if preview.is_empty() {
            let window = self.visible_with_partial_tail(rows, Some(selected));
            return (window, 0..0);
        }

        let mut top = self.clipped_top(rows);
        let preview_height = rows.range_height(&preview);
        let preview_end = rows.starts[preview.end];

        if !self.detached {
            let available = if selected < preview.start {
                rows.height - preview_height
            } else {
                rows.height
            };
            let pinned_selection = preview.contains(&selected) && top + rows.height < preview_end;

            if !pinned_selection {
                let first = rows.starts[selected + 1].saturating_sub(available);
                top = top.max(first).min(rows.starts[selected]);
            }
        }

        self.start = rows.record_at(top);
        self.skipped_lines = top - rows.starts[self.start];

        if top + rows.height < preview_end {
            let bottom = top + rows.height - preview_height;
            let end = rows.starts.partition_point(|&row| row < bottom);
            return (self.start..end, preview);
        }

        (rows.clipped_window(top), 0..0)
    }

    fn uses_line_offsets(&self, rows: &ListRows) -> bool {
        rows.clip_records && (self.detached || rows.has_preview)
    }

    fn clipped_top(&self, rows: &ListRows) -> usize {
        let start = self.start.min(rows.starts.len().saturating_sub(2));
        let record_height = rows.starts[start + 1] - rows.starts[start];
        let skipped = self.skipped_lines.min(record_height.saturating_sub(1));
        (rows.starts[start] + skipped).min(rows.last_top())
    }

    pub(crate) fn clip_with_preview(
        &self,
        rows: &ListRows,
        mut body: Rect,
        first: usize,
        index: usize,
        pinned: &Range<usize>,
    ) -> (Rect, Range<usize>) {
        if pinned.contains(&index) {
            let offset = rows.starts[pinned.end] - rows.starts[index];
            let height = rows.starts[index + 1] - rows.starts[index];
            let area = Rect::new(
                body.x,
                body.bottom() - offset as u16,
                body.width,
                height as u16,
            );
            return (area, 0..height);
        }

        body.height -= rows.range_height(pinned) as u16;
        self.clip_record(rows, body, first, index)
    }

    /// Return the visible rectangle and the local line range for a displayed record.
    pub(crate) fn clip_record(
        &self,
        rows: &ListRows,
        body: Rect,
        first: usize,
        index: usize,
    ) -> (Rect, Range<usize>) {
        let top = if self.uses_line_offsets(rows) && rows.overflows() {
            self.clipped_top(rows)
        } else {
            rows.starts[first]
        };
        let bottom = top + usize::from(body.height);
        let record_top = rows.starts[index];
        let visible_top = record_top.max(top);
        let visible_bottom = rows.starts[index + 1].min(bottom);
        let lines = visible_top - record_top..visible_bottom - record_top;
        let area = Rect::new(
            body.x,
            body.y + (visible_top - top) as u16,
            body.width,
            lines.len() as u16,
        );
        (area, lines)
    }

    pub(crate) fn reveal_selection(&mut self) {
        self.detached = false;

        // A pinned section can be selected without moving the partially visible card above it.
        if self.bar.as_ref().is_none_or(|bar| !bar.rows.has_preview) {
            self.skipped_lines = 0;
        }
    }

    pub(crate) fn reveal_end(&mut self) {
        self.reveal_selection();
        if let Some(bar) = &self.bar {
            self.start = bar.rows.last_start;
            self.skipped_lines = 0;
        }
    }

    pub(crate) fn keep_viewport(&mut self) {
        self.detached = true;
    }

    /// Consume a wheel report over the last drawn list without touching its selection.
    pub(crate) fn wheel(&mut self, mouse: MouseEvent) -> bool {
        if !self.area.contains(Position::new(mouse.column, mouse.row)) {
            return false;
        }
        let forward = match mouse.kind {
            MouseEventKind::ScrollUp => false,
            MouseEventKind::ScrollDown => true,
            _ => return false,
        };
        let Some(bar) = &self.bar else {
            return true;
        };

        let rows = &bar.rows;
        if rows.clip_records {
            let top = if self.uses_line_offsets(rows) {
                self.clipped_top(rows)
            } else {
                rows.starts[self.start]
            };
            // Keyboard navigation can align the last record past the wheel's bottom bound.
            if forward && top >= rows.last_top() {
                return true;
            }
            let next = step(top, forward, rows.last_top());
            if next != top {
                self.start = rows.record_at(next);
                self.skipped_lines = next - rows.starts[self.start];
                self.detached = true;
            }
        } else {
            let next = step(self.start, forward, rows.last_start);
            self.detached |= next != self.start;
            self.start = next;
        }
        true
    }

    pub(crate) fn page(&mut self, selected: usize, forward: bool) -> Option<usize> {
        if self.detached {
            self.start = selected;
            self.reveal_selection();
        }
        let rows = &self.bar.as_ref()?.rows;
        let start = rows.page_from(self.start, forward).min(rows.last_start);

        // Move the viewport as well as the selection so paging shows a new set of rows.
        let window = rows.window(start, None);
        let next = rows.page_from(selected, forward);
        self.start = window.start;
        Some(clamp_selection(next, &window))
    }

    pub(crate) fn draw(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        rows: ListRows,
        start: usize,
        focused: bool,
    ) {
        self.area = area;
        let clipped_top =
            (self.uses_line_offsets(&rows) && rows.overflows()).then(|| self.clipped_top(&rows));
        self.skipped_lines = clipped_top.map_or(0, |top| top - rows.starts[start]);
        self.start = start;

        let has_track = rows.has_track(area);
        let mut next = Scrollbar::new(area, rows, start);
        if let Some(bar) = &mut next {
            if let Some(top) = clipped_top {
                bar.position_thumb(top);
            }
            if has_track {
                bar.draw(frame, focused);
            }
        } else {
            self.cancel_drag();
        }
        self.bar = next;
    }

    pub(crate) fn clear_geometry(&mut self) {
        self.area = Rect::default();
        self.bar = None;
    }

    pub(crate) fn cancel_drag(&mut self) {
        self.grab = None;
    }

    pub(crate) fn mouse(&mut self, mouse: MouseEvent) -> Option<Scroll> {
        let point = Position::new(mouse.column, mouse.row);
        let Some(bar) = self.bar.as_ref().filter(|_| self.area.width > 1) else {
            self.cancel_drag();
            return None;
        };

        let clipped = self.uses_line_offsets(&bar.rows);
        let mut initial_top = None;
        let window = match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.grab = None;
                if !bar.track.contains(point) {
                    return None;
                }
                if bar.thumb.contains(&mouse.row) {
                    self.grab = Some(Grab {
                        offset: mouse.row - bar.thumb.start,
                        last_row: mouse.row,
                        initial_row: mouse.row,
                        initial_top: self.clipped_top(&bar.rows),
                    });
                    return Some(Scroll::Consumed);
                }
                None
            }
            MouseEventKind::Drag(MouseButton::Left) | MouseEventKind::Up(MouseButton::Left) => {
                let grab = self.grab.as_mut()?;
                let moved = mouse.row != grab.last_row;
                let offset = grab.offset;
                grab.last_row = mouse.row;
                if mouse.row == grab.initial_row {
                    initial_top = Some(grab.initial_top);
                }

                if mouse.kind == MouseEventKind::Up(MouseButton::Left) {
                    self.grab = None;
                }
                if !moved {
                    return Some(Scroll::Consumed);
                }
                Some(offset)
            }
            _ => return None,
        };

        if clipped {
            self.detached = true;
            let top = initial_top
                .map(|top| top.min(bar.rows.last_top()))
                .unwrap_or_else(|| bar.clipped_top_at(mouse.row, window));
            self.start = bar.rows.record_at(top);
            self.skipped_lines = top - bar.rows.starts[self.start];
            return Some(Scroll::Consumed);
        }

        let window = bar.window_at(mouse.row, window);
        self.start = window.start;
        self.reveal_selection();
        Some(Scroll::To(window))
    }
}

pub(crate) fn is_wheel(mouse: MouseEvent) -> bool {
    matches!(
        mouse.kind,
        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
    )
}

fn step(position: usize, forward: bool, last: usize) -> usize {
    if forward {
        position.saturating_add(1).min(last)
    } else {
        position.saturating_sub(1).min(last)
    }
}

pub(crate) fn clamp_selection(selected: usize, window: &Range<usize>) -> usize {
    if window.is_empty() {
        return selected;
    }

    selected.clamp(window.start, window.end - 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyModifiers;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn pinned_records_join_the_scrolling_list_without_a_gap_or_overlap() {
        let area = Rect::new(0, 0, 20, 12);
        let rows = || ListRows::new([6, 5, 5, 4, 2, 3], area.height).with_clipped_records();
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
        let mut scroll = ListScroll::default();
        let mut mouse = MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: area.right() - 1,
            row: area.y,
            modifiers: KeyModifiers::NONE,
        };

        let last = rows().last_top();
        for top in (0..=last).chain((0..last).rev()) {
            let mut list = rows();
            let (window, pinned) = scroll.visible_with_bottom_preview(&mut list, 0, 3..5);
            assert_eq!(scroll.clipped_top(&list), top);
            assert!(pinned.is_empty() || window.end <= pinned.start);

            let first = window.start;
            let mut next_line = area.y;
            for index in window.chain(pinned.clone()) {
                let (bounds, lines) = scroll.clip_with_preview(&list, area, first, index, &pinned);
                assert_eq!(bounds.y, next_line);
                assert!(!lines.is_empty());
                next_line = bounds.bottom();
            }
            assert_eq!(next_line, area.bottom());

            terminal
                .draw(|frame| scroll.draw(frame, area, list, first, true))
                .unwrap();
            if top == last {
                mouse.kind = MouseEventKind::ScrollUp;
            }
            assert!(scroll.wheel(mouse));
        }

        mouse.kind = MouseEventKind::Down(MouseButton::Left);
        assert!(matches!(scroll.mouse(mouse), Some(Scroll::Consumed)));

        mouse.kind = MouseEventKind::Drag(MouseButton::Left);
        mouse.row = area.bottom() - 1;
        assert!(matches!(scroll.mouse(mouse), Some(Scroll::Consumed)));
        assert_eq!(scroll.clipped_top(&rows()), last);
    }

    #[test]
    fn wheel_down_at_the_last_keyboard_record_never_reveals_earlier_rows() {
        let area = Rect::new(0, 0, 10, 5);
        let rows = || ListRows::new([3, 3, 3], area.height).with_clipped_records();
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
        let mut scroll = ListScroll::default();
        let end = scroll.visible(&rows(), Some(2));
        assert_eq!(end, 2..3);
        terminal
            .draw(|frame| scroll.draw(frame, area, rows(), end.start, true))
            .unwrap();

        let wheel = MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: area.x,
            row: area.y,
            modifiers: KeyModifiers::NONE,
        };
        assert!(scroll.wheel(wheel));
        assert_eq!(scroll.visible(&rows(), Some(2)), end);

        assert!(scroll.wheel(MouseEvent {
            kind: MouseEventKind::ScrollUp,
            ..wheel
        }));
        assert_eq!(scroll.visible(&rows(), Some(2)), 1..3);
    }

    #[test]
    fn wheel_clips_wrapped_records_and_clamps_at_the_last_physical_row() {
        let area = Rect::new(0, 0, 10, 5);
        let rows = || ListRows::with_trailing_gap([4, 4, 4], area.height, 1).with_clipped_records();
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
        let mut scroll = ListScroll::default();
        terminal
            .draw(|frame| scroll.draw(frame, area, rows(), 0, true))
            .unwrap();
        let wheel = MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: area.x,
            row: area.y,
            modifiers: KeyModifiers::NONE,
        };

        assert!(scroll.wheel(wheel));
        let window = scroll.visible(&rows(), Some(0));
        assert_eq!(window, 0..2);
        let (first, lines) = scroll.clip_record(&rows(), area, window.start, 0);
        assert_eq!(first.height, 3);
        assert_eq!(lines, 1..4);

        for _ in 0..20 {
            assert!(scroll.wheel(wheel));
        }
        let window = scroll.visible(&rows(), Some(0));
        assert_eq!(window, 1..3);
        let (_, tail) = scroll.clip_record(&rows(), area, window.start, 2);
        assert_eq!(tail, 0..3);
        terminal
            .draw(|frame| scroll.draw(frame, area, rows(), window.start, true))
            .unwrap();
        assert_eq!(
            terminal.backend().buffer()[(area.right() - 1, area.bottom() - 1)].symbol(),
            "▐"
        );

        let restored = ListScroll::at(scroll.position());
        assert_eq!(restored.visible(&rows(), Some(0)), window);

        scroll.reveal_selection();
        assert!(scroll.visible(&rows(), Some(0)).contains(&0));
    }

    #[test]
    fn a_card_keeps_its_pixels_visible_when_only_its_trailing_gap_overflows() {
        let area = Rect::new(0, 0, 50, 20);
        let fits = ListRows::with_trailing_gap([7; 3], area.height, 1);
        assert_eq!(fits.window(0, Some(2)), 0..3);
        assert_eq!(fits.body(area), area);

        let overflows = ListRows::with_trailing_gap([7; 5], area.height, 1);
        assert_eq!(overflows.window(0, Some(0)), 0..3);
        assert_eq!(overflows.window(0, Some(4)), 2..5);
        assert_eq!(overflows.body(area).width, area.width - 1);

        let two_cards = ListRows::with_trailing_gap([7; 5], 13, 1);
        assert_eq!(two_cards.window(0, Some(0)), 0..2);
        assert_eq!(two_cards.window(0, Some(4)), 3..5);
    }

    #[test]
    fn paging_counts_the_same_inter_record_gap_in_both_directions() {
        let rows = ListRows::with_trailing_gap([3; 6], 5, 1);

        assert_eq!(rows.page_from(0, true), 2);
        assert_eq!(rows.page_from(2, false), 0);
    }

    #[test]
    fn wrapped_records_shorten_the_thumb_and_keep_both_ends_aligned() {
        let area = Rect::new(4, 8, 12, 10);
        let short = ListRows::single_lines(20, area.height);
        let short = Scrollbar::new(area, short, 0).unwrap();
        assert_eq!(short.thumb, 8..13);

        let heights = [2; 20];
        let wrapped = ListRows::new(heights, area.height);
        let start = wrapped.window(0, Some(9)).start;
        let wrapped = Scrollbar::new(area, wrapped, start).unwrap();
        assert_eq!(wrapped.thumb, 10..13);

        let first = wrapped.window_at(area.top(), None);
        assert_eq!(first, 0..5);
        let last = wrapped.window_at(area.bottom() - 1, None);
        assert_eq!(last, 15..20);
    }

    #[test]
    fn dragging_to_a_wrapped_records_thumb_cell_restores_its_position() {
        let area = Rect::new(0, 0, 25, 8);
        let heights = [3, 3, 3, 4, 3, 3, 3, 3];
        let rows = ListRows::new(heights, area.height);
        let scrollbar = Scrollbar::new(area, rows, 4).unwrap();
        let grab_row = scrollbar.thumb.start;

        assert!(scrollbar.window_at(area.bottom(), Some(0)).start > 4);
        assert_eq!(scrollbar.window_at(grab_row, Some(0)).start, 4);
    }

    #[test]
    fn dragging_after_a_resize_uses_a_grab_offset_inside_the_new_thumb() {
        let original = Rect::new(0, 0, 30, 20);
        let rows = ListRows::single_lines(100, original.height);
        let scrollbar = Scrollbar::new(original, rows, 0).unwrap();
        let grab = scrollbar.thumb.end - scrollbar.thumb.start - 1;

        let shorter = Rect::new(0, 0, 30, 10);
        let rows = ListRows::single_lines(100, shorter.height);
        let resized = Scrollbar::new(shorter, rows, 0).unwrap();
        assert_eq!(resized.thumb.len(), 1);
        assert_eq!(resized.window_at(shorter.bottom(), Some(grab)), 90..100);
    }
}
