use std::collections::HashMap;

use ratatui::{Frame, buffer::Buffer, layout::Rect, style::Style, text::Line, widgets::Widget};
use ratatui_textarea::{CursorMove, DataCursor, TextArea};

use crate::{markdown::Markdown, theme};

use super::{draw_editor, editor_widget, gutter, vim::Selection};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Cursor {
    Hidden,
    Block,
    Insert,
}

impl Cursor {
    fn draw(self, frame: &mut Frame, area: Rect, raw: &mut TextArea<'_>) {
        if self != Self::Insert {
            draw_editor(frame, area, raw, self == Self::Block);
            return;
        }

        // Keep the insertion point visible even when the terminal hides its caret.
        raw.set_cursor_style(Style::new().fg(theme::GREEN).bold().underlined());
        frame.render_widget(&*raw, area);

        // Rendering updates the viewport when only the tail of a long line fits.
        let caret = raw.screen_cursor();
        let (top, left) = raw.scroll_offset();
        let x = caret.col.saturating_sub(usize::from(left));
        let y = caret.row.saturating_sub(usize::from(top));
        if x < usize::from(area.width) && y < usize::from(area.height) {
            frame.set_cursor_position((area.x + x as u16, area.y + y as u16));
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LineNumbers {
    Hidden,
    Muted,
    Vim,
}

#[derive(Default)]
pub(super) struct Hybrid {
    width: u16,
    first_line: usize,
    rendered: Vec<Vec<Line<'static>>>,
    height: u16,
    top_line: usize,
    top_wrap: usize,
}

impl Hybrid {
    pub(super) fn draw(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        widget: &TextArea<'_>,
        cursor: Cursor,
        numbers: LineNumbers,
        selection: Option<&Selection>,
    ) {
        let vim = numbers == LineNumbers::Vim;
        let gutter =
            gutter::Gutter::new(area, widget.lines().len(), numbers != LineNumbers::Hidden);
        let area = gutter.text;
        self.height = area.height;
        self.update_markdown(widget, area.width);

        // TextArea learns its wrap width during rendering. Use that same width
        // for the editing buffer and the visible projection of its active line.
        let scratch_area = Rect::new(0, 0, area.width, 1);
        let mut scratch = Buffer::empty(scratch_area);
        widget.render(scratch_area, &mut scratch);

        let DataCursor(source_line, column) = widget.cursor();
        let source = &widget.lines()[source_line];

        // An insertion point just past the right edge needs a cell on the next
        // wrap. Pad only the displayed line, leaving the draft untouched.
        let mut raw = if cursor == Cursor::Insert && column == source.chars().count() {
            editor_widget(&format!("{source} "))
        } else {
            editor_widget(source)
        };

        (&raw).render(scratch_area, &mut scratch);
        raw.move_cursor(CursorMove::End);
        let raw_height = raw.screen_cursor().row + 1;
        copy_line_selection(widget, &mut raw, source_line, column);

        let active = source_line - self.first_line;
        let mut selected = self.selected_source(widget, active, selection, &mut scratch);
        let starts = self.row_starts(active, raw_height, &selected);
        let height = usize::from(area.height);
        let offset = self.keep_cursor_visible(&starts, active, raw.screen_cursor().row, height);
        let mut y = area.y;

        for (index, rows) in self.rendered.iter().enumerate().skip(self.top_line) {
            let skipped = offset.saturating_sub(starts[index]);
            let remaining = starts[index + 1] - starts[index] - skipped;
            let visible = remaining.min(usize::from(area.bottom() - y)) as u16;
            let line_area = Rect::new(area.x, y, area.width, visible);
            let source = self.first_line + index;
            gutter.draw(frame, line_area, source, skipped, vim && index == active);

            if index == active {
                cursor.draw(frame, line_area, &mut raw);
                if vim {
                    gutter::highlight(frame, line_area, &raw, true, selection, source);
                }
            } else if let Some(line) = selected.get_mut(&index) {
                // A clipped first line should show its tail. Other selected lines
                // start at the top, including a partially visible final line.
                if skipped == 0 {
                    line.move_cursor(CursorMove::Head);
                }
                draw_editor(frame, line_area, line, false);
                gutter::highlight(frame, line_area, line, false, selection, source);
            } else {
                for (line, y) in rows.iter().skip(skipped).zip(y..line_area.bottom()) {
                    frame.render_widget(line, Rect::new(area.x, y, area.width, 1));
                }
            }

            y = line_area.bottom();
            if y == area.bottom() {
                break;
            }
        }
    }

    pub(super) fn page_rows(&self) -> usize {
        usize::from(self.height.max(1))
    }

    pub(super) fn page(&self, widget: &mut TextArea<'_>, down: bool) {
        let height = i16::try_from(self.page_rows()).unwrap_or(i16::MAX);
        let rows = if down { height } else { -height };
        widget.scroll((rows, 0));
    }

    pub(super) fn invalidate(&mut self) {
        self.rendered.clear();
    }

    fn update_markdown(&mut self, widget: &TextArea<'_>, width: u16) {
        // Each source line occupies at least one display row. One page on either
        // side covers every possible viewport containing the cursor.
        let active = widget.cursor().0;
        let count = widget.lines().len();
        let page = self.page_rows();
        let start = active.saturating_sub(page);
        let end = (active + page + 1).min(count);

        if self.width == width
            && start >= self.first_line
            && end <= self.first_line + self.rendered.len()
        {
            return;
        }

        // Keep another page on each side so scrolling normally reuses the cache.
        let window = start.saturating_sub(page)..(end + page).min(count);
        let source = widget.lines().join("\n");
        let top_source_line = self.first_line + self.top_line;
        self.first_line = window.start;
        self.top_line = top_source_line.saturating_sub(self.first_line);
        self.rendered = Markdown::rows_by_source_line(&source, usize::from(width), window);
        self.width = width;
    }

    // Reveal the Markdown source inside a Visual range. The cache already
    // bounds this projection to a few pages even for a whole-document selection.
    fn selected_source(
        &self,
        widget: &TextArea<'_>,
        active: usize,
        selection: Option<&Selection>,
        scratch: &mut Buffer,
    ) -> HashMap<usize, TextArea<'static>> {
        let mut selected = HashMap::new();
        let Some(selection) = selection else {
            return selected;
        };

        for index in 0..self.rendered.len() {
            let row = self.first_line + index;
            let text = &widget.lines()[row];
            if index == active || selection.row_columns(row, text).is_none() {
                continue;
            }

            let mut line = editor_widget(text);
            (&line).render(scratch.area, scratch);
            line.move_cursor(CursorMove::End);
            selected.insert(index, line);
        }

        selected
    }

    fn row_starts(
        &self,
        active: usize,
        raw_height: usize,
        selected: &HashMap<usize, TextArea<'_>>,
    ) -> Vec<usize> {
        let mut starts = Vec::with_capacity(self.rendered.len() + 1);
        let mut next = 0;

        for (index, rows) in self.rendered.iter().enumerate() {
            starts.push(next);
            next += if index == active {
                raw_height
            } else if let Some(line) = selected.get(&index) {
                line.screen_cursor().row + 1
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

#[cfg(test)]
mod tests {
    use ratatui::{Terminal, backend::TestBackend};

    use super::LineNumbers::{Hidden, Muted, Vim};
    use super::*;

    fn render(
        hybrid: &mut Hybrid,
        widget: &TextArea<'_>,
        size: (u16, u16),
        numbers: LineNumbers,
        selection: Option<&Selection>,
    ) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(size.0, size.1)).unwrap();
        terminal
            .draw(|frame| {
                hybrid.draw(
                    frame,
                    frame.area(),
                    widget,
                    Cursor::Block,
                    numbers,
                    selection,
                )
            })
            .unwrap();

        terminal.backend().buffer().clone()
    }

    #[test]
    fn insert_caret_stays_visible_at_a_wrap_boundary() {
        let mut widget = editor_widget("abcdefgh");
        widget.move_cursor(CursorMove::End);
        let mut hybrid = Hybrid::default();
        let mut terminal = Terminal::new(TestBackend::new(10, 2)).unwrap();
        terminal
            .draw(|frame| {
                hybrid.draw(frame, frame.area(), &widget, Cursor::Insert, Vim, None);
            })
            .unwrap();

        let backend = terminal.backend();
        assert!(backend.cursor_visible());
        assert_eq!(widget.lines(), &["abcdefgh"]);
        let cell = &backend.buffer()[backend.cursor_position()];
        assert_eq!(cell.symbol(), " ");
        assert_eq!(cell.fg, theme::GREEN);
    }

    #[test]
    fn source_numbers_skip_wraps_and_follow_resize_and_mode_changes() {
        let widget = editor_widget("alpha beta gamma\n\ntail");
        let mut hybrid = Hybrid::default();

        let wrapped = render(&mut hybrid, &widget, (10, 6), Vim, None);
        assert_eq!(wrapped[(0, 0)].symbol(), "1");
        for y in 1..3 {
            assert_eq!(wrapped[(0, y)].symbol(), " ");
            assert_eq!(wrapped[(9, y)].bg, theme::ELEVATED);
        }
        assert_eq!(wrapped[(0, 3)].symbol(), "2");
        assert_eq!(wrapped[(0, 4)].symbol(), "3");
        assert_eq!(wrapped[(2, 0)].bg, theme::FOCUS);

        let muted = render(&mut hybrid, &widget, (10, 6), Muted, None);
        assert_eq!(muted[(0, 0)].symbol(), "1");
        assert_eq!(muted[(0, 1)].symbol(), " ");
        assert_eq!(muted[(0, 3)].symbol(), "2");
        assert_eq!(muted[(0, 4)].symbol(), "3");
        assert_ne!(muted[(9, 0)].bg, theme::ELEVATED);

        let wide = render(&mut hybrid, &widget, (25, 4), Vim, None);
        assert_eq!(wide[(0, 1)].symbol(), "2");
        let standard = render(&mut hybrid, &widget, (25, 4), Hidden, None);
        assert_eq!(standard[(0, 0)].symbol(), "a");
        assert_ne!(standard[(24, 0)].bg, theme::ELEVATED);

        let tiny = render(&mut hybrid, &widget, (3, 1), Vim, None);
        assert_eq!(tiny[(0, 0)].symbol(), "a");
    }

    #[test]
    fn viewport_shows_absolute_numbers_and_omits_a_clipped_wrap_label() {
        let text = format!("{}alpha beta gamma", "row\n".repeat(99));
        let mut widget = editor_widget(&text);
        let mut hybrid = Hybrid::default();
        widget.move_cursor(CursorMove::Bottom);
        widget.move_cursor(CursorMove::Head);

        let bottom = render(&mut hybrid, &widget, (30, 3), Vim, None);
        assert_eq!(bottom[(0, 2)].symbol(), "1");
        assert_eq!(bottom[(1, 2)].symbol(), "0");
        assert_eq!(bottom[(2, 2)].symbol(), "0");
        assert_eq!(bottom[(1, 1)].symbol(), "9");

        widget.move_cursor(CursorMove::End);
        let clipped = render(&mut hybrid, &widget, (12, 2), Vim, None);
        assert_eq!(clipped[(2, 0)].symbol(), " ");
        assert_eq!(clipped[(2, 1)].symbol(), " ");
        assert_eq!(clipped[(4, 1)].symbol(), "g");
    }

    #[test]
    fn visual_block_uses_source_columns_across_wide_glyphs_and_wraps() {
        let mut widget = editor_widget("abc界efghij\nabcdefghij");
        widget.move_cursor(CursorMove::Jump(1, 6));
        let selection = Selection::Block {
            rows: 0..2,
            columns: 3..7,
        };
        let selected = theme::selected_control(theme::TEXT).bg.unwrap();
        let mut hybrid = Hybrid::default();
        let buffer = render(&mut hybrid, &widget, (8, 5), Vim, Some(&selection));

        let highlighted: String = buffer
            .content()
            .iter()
            .filter(|cell| cell.bg == selected || cell.bg == theme::FOCUS)
            .map(|cell| cell.symbol().trim())
            .collect();
        assert_eq!(highlighted, "界efgdefg");
    }

    #[test]
    fn visual_selection_reveals_source_and_highlights_only_selected_cells() {
        let mut widget = editor_widget("**bold**\nnext\n**last**");
        widget.move_cursor(CursorMove::Jump(1, 1));
        let mut hybrid = Hybrid::default();
        let range = Selection::Characters(DataCursor(0, 2)..DataCursor(1, 2));
        let selected = theme::selected_control(theme::TEXT).bg.unwrap();

        let buffer = render(&mut hybrid, &widget, (20, 4), Vim, Some(&range));
        assert_eq!(buffer[(2, 0)].symbol(), "*");
        assert_ne!(buffer[(3, 0)].bg, selected);
        assert_eq!(buffer[(4, 0)].bg, selected);
        assert_eq!(buffer[(2, 1)].bg, selected);
        assert_eq!(buffer[(3, 1)].bg, theme::FOCUS);
        assert_eq!(buffer[(4, 1)].bg, theme::ELEVATED);
        assert_eq!(buffer[(2, 2)].symbol(), "l");

        let lines = Selection::Lines(0..2);
        let buffer = render(&mut hybrid, &widget, (20, 4), Vim, Some(&lines));
        assert_eq!(buffer[(19, 0)].bg, selected);
        assert_eq!(buffer[(19, 1)].bg, selected);
        assert_ne!(buffer[(19, 2)].bg, selected);
    }
}
