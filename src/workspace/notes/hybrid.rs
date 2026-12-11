use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Frame, buffer::Buffer, layout::Rect, text::Line, widgets::Widget};
use ratatui_textarea::{CursorMove, DataCursor, TextArea};

use crate::markdown::Markdown;

use super::{draw_editor, editor_widget};

#[derive(Default)]
pub(super) struct Hybrid {
    source: String,
    width: u16,
    rendered: Vec<Vec<Line<'static>>>,
    height: u16,
    top_line: usize,
    top_wrap: usize,
}

pub(super) fn navigate(widget: &mut TextArea<'_>, key: KeyEvent) {
    if key.modifiers != KeyModifiers::NONE {
        return;
    }

    let movement = match key.code {
        KeyCode::Char('h') | KeyCode::Left => CursorMove::Back,
        KeyCode::Char('j') | KeyCode::Down => CursorMove::Down,
        KeyCode::Char('k') | KeyCode::Up => CursorMove::Up,
        KeyCode::Char('l') | KeyCode::Right => CursorMove::Forward,
        KeyCode::Char('w') => CursorMove::WordForward,
        KeyCode::Char('b') => CursorMove::WordBack,
        KeyCode::Home => CursorMove::Head,
        KeyCode::End => CursorMove::End,
        _ => return,
    };
    widget.move_cursor(movement);
}

impl Hybrid {
    pub(super) fn draw(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        widget: &TextArea<'_>,
        focused: bool,
    ) {
        self.height = area.height;
        self.update_markdown(widget, area.width);

        // TextArea learns its wrap width during rendering. Use that same width
        // for the editing buffer and the visible projection of its active line.
        let scratch_area = Rect::new(0, 0, area.width, 1);
        let mut scratch = Buffer::empty(scratch_area);
        widget.render(scratch_area, &mut scratch);

        let DataCursor(active, column) = widget.cursor();
        let mut raw = editor_widget(&widget.lines()[active]);
        (&raw).render(scratch_area, &mut scratch);
        raw.move_cursor(CursorMove::End);
        let raw_height = raw.screen_cursor().row + 1;
        copy_line_selection(widget, &mut raw, active, column);

        let starts = self.row_starts(active, raw_height);
        let height = usize::from(area.height);
        let offset = self.keep_cursor_visible(&starts, active, raw.screen_cursor().row, height);
        let mut y = area.y;

        for (index, rows) in self.rendered.iter().enumerate().skip(self.top_line) {
            let skipped = offset.saturating_sub(starts[index]);
            if index == active {
                let visible = (raw_height - skipped).min(usize::from(area.bottom() - y)) as u16;
                draw_editor(
                    frame,
                    Rect::new(area.x, y, area.width, visible),
                    &mut raw,
                    focused,
                );
                y += visible;
            } else {
                for line in rows
                    .iter()
                    .skip(skipped)
                    .take(usize::from(area.bottom() - y))
                {
                    frame.render_widget(line, Rect::new(area.x, y, area.width, 1));
                    y += 1;
                }
            }

            if y == area.bottom() {
                break;
            }
        }
    }

    pub(super) fn page(&self, widget: &mut TextArea<'_>, down: bool) {
        let height = i16::try_from(self.height).unwrap_or(i16::MAX).max(1);
        let rows = if down { height } else { -height };
        widget.scroll((rows, 0));
    }

    fn update_markdown(&mut self, widget: &TextArea<'_>, width: u16) {
        let source = widget.lines().join("\n");
        if self.width == width && self.source == source {
            return;
        }

        self.rendered = Markdown::rows_by_source_line(&source, usize::from(width));
        self.source = source;
        self.width = width;
    }

    fn row_starts(&self, active: usize, raw_height: usize) -> Vec<usize> {
        let mut starts = Vec::with_capacity(self.rendered.len() + 1);
        let mut next = 0;

        for (index, rows) in self.rendered.iter().enumerate() {
            starts.push(next);
            next += if index == active {
                raw_height
            } else {
                rows.len()
            };
        }

        starts.push(next);
        starts
    }

    fn keep_cursor_visible(
        &mut self,
        starts: &[usize],
        active: usize,
        raw_caret_row: usize,
        height: usize,
    ) -> usize {
        let active_start = starts[active];
        let active_end = starts[active + 1];

        // Anchor the viewport to source so swaps between raw and rendered wraps
        // above the viewport do not shift the visible part of the document.
        let top = self.top_line.min(self.rendered.len() - 1);
        let last_row = starts[self.rendered.len()];
        let previous = (starts[top] + self.top_wrap)
            .min(starts[top + 1] - 1)
            .min(last_row.saturating_sub(height));
        let offset = if active_end - active_start <= height {
            previous.clamp(active_end.saturating_sub(height), active_start)
        } else {
            active_start + raw_caret_row.saturating_sub(height - 1)
        };

        self.top_line = starts.partition_point(|&start| start <= offset) - 1;
        self.top_wrap = offset - starts[self.top_line];

        offset
    }
}

fn copy_line_selection(
    widget: &TextArea<'_>,
    raw: &mut TextArea<'_>,
    active: usize,
    column: usize,
) {
    if let Some((start, end)) = widget.selection_range() {
        let anchor = if end == (active, column) { start } else { end };
        if anchor.0 < active {
            raw.move_cursor(CursorMove::Head);
        } else if anchor.0 == active {
            raw.move_cursor(CursorMove::Jump(0, anchor.1 as u16));
        }
        raw.start_selection();
    }

    raw.move_cursor(CursorMove::Jump(0, column as u16));
}
