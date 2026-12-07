//! Visual draft rows borrow byte ranges so wrapping and clicks never rewrite the question.

use std::cell::Cell;
use std::ops::Range;

use ratatui::{
    Frame,
    buffer::CellWidth,
    layout::{Position, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{Block, Borders, Padding},
};
use unicode_segmentation::UnicodeSegmentation;

use super::display_question_text;
use crate::theme;

const PROMPT: &str = "› ";

pub(super) fn input_block(padding: u16) -> Block<'static> {
    let inset = u16::from(padding > 0);
    Block::default()
        .style(Style::new().bg(theme::ELEVATED))
        .padding(Padding::new(
            PROMPT.cell_width() + inset,
            inset,
            padding,
            padding,
        ))
}

pub(super) struct DraftRows<'a> {
    text: &'a str,
    rows: Vec<Range<usize>>,
    caret_row: usize,
    caret_column: u16,
    first_visible: usize,
}

impl<'a> DraftRows<'a> {
    pub(super) fn new(text: &'a str, caret: usize, width: u16) -> Self {
        let mut rows = Vec::new();
        let mut line_start = 0;

        for line in text.split('\n') {
            let caret_at_end = caret == line_start + line.len();
            wrap_line(&mut rows, line, line_start, width.max(1), caret_at_end);
            line_start += line.len() + 1;
        }

        let caret_row = rows.partition_point(|row| row.start <= caret) - 1;
        let before_caret = &text[rows[caret_row].start..caret];
        let caret_column = before_caret.graphemes(true).map(draft_cell_width).sum();

        Self {
            text,
            rows,
            caret_row,
            caret_column,
            first_visible: 0,
        }
    }

    pub(super) fn height(&self) -> usize {
        self.rows.len()
    }

    pub(super) fn fit_viewport(&mut self, height: u16, top_row: &Cell<usize>) {
        let height = usize::from(height.max(1));
        let earliest = (self.caret_row + 1).saturating_sub(height);
        let latest = self.caret_row.min(self.height().saturating_sub(height));

        // Moving the caret within the visible rows should leave the clicked text in place.
        self.first_visible = top_row.get().clamp(earliest, latest);
        top_row.set(self.first_visible);
    }

    pub(super) fn byte_at(&self, input: Rect, padding: u16, point: Position) -> Option<usize> {
        let content = input_block(padding).inner(input);
        if content.is_empty()
            || !input.contains(point)
            || !(content.top()..content.bottom()).contains(&point.y)
        {
            return None;
        }

        let visual_row = self.first_visible + usize::from(point.y - content.y);
        let row = self.rows.get(visual_row)?;
        let click_column = point.x.saturating_sub(content.x);
        let mut column = 0;

        for (offset, grapheme) in self.text[row.clone()].grapheme_indices(true) {
            column += draft_cell_width(grapheme);
            if click_column < column {
                return Some(row.start + offset);
            }
        }

        Some(row.end)
    }

    pub(super) fn draw(&self, frame: &mut Frame, input: Rect, padding: u16, focused: bool) {
        if input.is_empty() {
            return;
        }

        let block = input_block(padding);
        let content = block.inner(input);
        frame.render_widget(block, input);

        if padding > 0 {
            let rule = Rect::new(input.x, input.y, input.width, 1);
            frame.render_widget(
                Block::default()
                    .borders(Borders::TOP)
                    .border_style(Style::new().fg(theme::DIVIDER)),
                rule,
            );
        }

        let prompt = Rect::new(
            input.x + u16::from(padding > 0),
            content.y,
            PROMPT.cell_width().min(input.width),
            1,
        );
        frame.render_widget(Span::styled(PROMPT, theme::focus_rail(focused)), prompt);

        if content.is_empty() {
            return;
        }

        let first = self.first_visible;
        if self.text.is_empty() {
            frame.render_widget(Line::styled("Type a question", theme::muted()), content);
        } else {
            for (y, bytes) in (content.top()..content.bottom()).zip(&self.rows[first..]) {
                let area = Rect::new(content.x, y, content.width, 1);
                let text = display_question_text(&self.text[bytes.clone()]);
                frame.render_widget(Line::styled(text, Style::new().fg(theme::TEXT)), area);
            }
        }

        if focused {
            let column = self.caret_column.min(content.width - 1);
            let row = (self.caret_row - first) as u16;
            frame.set_cursor_position(Position::new(content.x + column, content.y + row));
        }
    }
}

fn draft_cell_width(grapheme: &str) -> u16 {
    display_question_text(grapheme).cell_width()
}

fn wrap_line(
    rows: &mut Vec<Range<usize>>,
    line: &str,
    line_start: usize,
    width: u16,
    caret_at_end: bool,
) {
    let word_starts: Vec<_> = line
        .split_word_bound_indices()
        .map(|(byte, _)| byte)
        .collect();
    let mut row_start = line_start;
    let mut columns = 0;
    let mut word_break = None;

    // Word boundaries can fall inside a grapheme. Only consider breaks at whole visible characters.
    for (offset, grapheme) in line.grapheme_indices(true) {
        let byte = line_start + offset;
        if byte > row_start && word_starts.binary_search(&offset).is_ok() {
            word_break = Some((byte, columns));
        }

        let cells = draft_cell_width(grapheme);
        if columns > 0 && columns + cells > width {
            if let Some((next_word, prefix_width)) = word_break.take() {
                rows.push(row_start..next_word);
                row_start = next_word;
                columns -= prefix_width;
            }

            // An unbroken word or whitespace run can itself be wider than the composer.
            if columns > 0 && columns + cells > width {
                rows.push(row_start..byte);
                row_start = byte;
                columns = 0;
            }
        }

        columns += cells;
    }

    let end = line_start + line.len();
    rows.push(row_start..end);

    // A full last row needs another cell to display the caret after its final grapheme.
    if caret_at_end && columns >= width {
        rows.push(end..end);
    }
}
