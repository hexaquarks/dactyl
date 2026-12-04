use std::ops::Range;

use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::{Color, Style},
};

use crate::theme;

// Herdr's Catppuccin Mocha overlay0. Dactyl already uses overlay1 for muted text.
const OVERLAY: Color = Color::Rgb(108, 112, 134);

/// Terminal row positions for a list that keeps complete records in view.
pub(crate) struct ListRows {
    starts: Vec<usize>,
    height: usize,
    trailing_gap: usize,
    last_start: usize,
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
        }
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
        area.width > 1 && self.height > 0 && self.total() > self.height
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

    fn page_from(&self, index: usize, forward: bool) -> usize {
        if forward {
            let last = self.starts.len() - 2;
            return self.end_from(index).max(index + 1).min(last);
        }

        let top = self.starts[index].saturating_sub(self.height);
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
        if !rows.has_track(area) {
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

        let row = row.clamp(self.track.y, self.track.bottom() - 1);
        let offset = row - self.track.y;
        // A resize can shorten the thumb during a drag.
        let anchor = grab.map_or(length / 2, |offset| offset.min(length - 1));
        let top = offset.saturating_sub(anchor).min(travel);
        let start = self
            .rows
            .nearest_start(usize::from(top), usize::from(travel));

        self.rows.window(start, None)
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
    bar: Option<Scrollbar>,
    grab: Option<Grab>,
}

struct Grab {
    offset: u16,
    last_row: u16,
}

pub(crate) enum Scroll {
    Consumed,
    To(Range<usize>),
}

impl ListScroll {
    pub(crate) fn start(&self) -> usize {
        self.start
    }

    pub(crate) fn at(start: usize) -> Self {
        Self {
            start,
            ..Self::default()
        }
    }

    pub(crate) fn visible(&self, rows: &ListRows, selected: Option<usize>) -> Range<usize> {
        rows.window(self.start, selected)
    }

    pub(crate) fn page(&mut self, selected: usize, forward: bool) -> Option<usize> {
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
        self.start = start;
        let next = Scrollbar::new(area, rows, start);
        if let Some(bar) = &next {
            bar.draw(frame, focused);
        } else {
            self.cancel_drag();
        }
        self.bar = next;
    }

    pub(crate) fn clear_geometry(&mut self) {
        self.bar = None;
    }

    pub(crate) fn cancel_drag(&mut self) {
        self.grab = None;
    }

    pub(crate) fn on_track(&self, position: Position) -> bool {
        self.bar
            .as_ref()
            .is_some_and(|bar| bar.track.contains(position))
    }

    pub(crate) fn mouse(&mut self, mouse: MouseEvent) -> Option<Scroll> {
        let point = Position::new(mouse.column, mouse.row);
        let Some(bar) = &self.bar else {
            self.cancel_drag();
            return None;
        };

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
                    });
                    return Some(Scroll::Consumed);
                }
                bar.window_at(mouse.row, None)
            }
            MouseEventKind::Drag(MouseButton::Left) | MouseEventKind::Up(MouseButton::Left) => {
                let grab = self.grab.as_mut()?;
                let moved = mouse.row != grab.last_row;
                let offset = grab.offset;
                grab.last_row = mouse.row;

                if mouse.kind == MouseEventKind::Up(MouseButton::Left) {
                    self.grab = None;
                }
                if !moved {
                    return Some(Scroll::Consumed);
                }
                bar.window_at(mouse.row, Some(offset))
            }
            _ => return None,
        };

        self.start = window.start;
        Some(Scroll::To(window))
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
