use std::ops::Range;

use ratatui::{Frame, layout::Rect, style::Style, text::Line};
use ratatui_textarea::TextArea;

use crate::theme;

use super::vim::Selection;

const NUMBER_GAP: u16 = 1;
const MIN_TEXT_COLUMNS: u16 = 4;

pub(super) struct Gutter {
    numbers: Rect,
    pub(super) text: Rect,
}

impl Gutter {
    pub(super) fn new(area: Rect, lines: usize, numbered: bool) -> Self {
        let digits = lines.to_string().len() as u16;
        let width = if numbered && area.width >= digits + NUMBER_GAP + MIN_TEXT_COLUMNS {
            digits + NUMBER_GAP
        } else {
            0
        };

        let numbers = Rect::new(area.x, area.y, width, area.height);
        let text = Rect::new(numbers.right(), area.y, area.width - width, area.height);

        Self { numbers, text }
    }

    pub(super) fn draw(
        &self,
        frame: &mut Frame,
        visible: Rect,
        source_line: usize,
        skipped: usize,
        active: bool,
    ) {
        if self.numbers.width == 0 {
            return;
        }

        let number = Rect::new(
            self.numbers.x,
            visible.y,
            self.numbers.width,
            visible.height,
        );
        if active {
            frame
                .buffer_mut()
                .set_style(number, Style::new().bg(theme::ELEVATED));
        }
        if skipped != 0 {
            return;
        }

        let style = if active {
            theme::focus_rail(true).bold()
        } else {
            theme::muted()
        };
        let label = Line::styled((source_line + 1).to_string(), style).right_aligned();
        let digits = Rect::new(number.x, number.y, number.width - NUMBER_GAP, 1);
        frame.render_widget(label, digits);
    }
}

pub(super) fn highlight(
    frame: &mut Frame,
    area: Rect,
    raw: &TextArea<'_>,
    active: bool,
    selected: Option<&Selection>,
    source_line: usize,
) {
    let columns =
        selected.and_then(|selection| selection.row_columns(source_line, &raw.lines()[0]));
    let whole_line = matches!(selected, Some(Selection::Lines(_)));
    let top = usize::from(raw.scroll_offset().0);
    let buffer = frame.buffer_mut();

    for y in area.top()..area.bottom() {
        let row = top + usize::from(y - area.y);
        let selection = columns
            .as_ref()
            .map(|range| selected_cells(raw, row, area.width, range));

        for x in area.left()..area.right() {
            let cell = &mut buffer[(x, y)];
            if cell.bg == theme::FOCUS {
                continue;
            }

            if whole_line
                || selection
                    .as_ref()
                    .is_some_and(|cells| cells.contains(&(x - area.x)))
            {
                cell.set_style(theme::selected_control(theme::TEXT));
            } else if active {
                cell.set_bg(theme::ELEVATED);
            }
        }
    }
}

// The editor owns tab expansion, wide glyphs and wrapping. Locate the selection
// edges in its screen map so the paint and the subsequent edit cover the same text.
pub(super) fn selected_cells(
    raw: &TextArea<'_>,
    row: usize,
    width: u16,
    columns: &Range<usize>,
) -> Range<u16> {
    let boundary = |column: usize| {
        let mut left = 0;
        let mut right = width;
        while left < right {
            let middle = left + (right - left) / 2;
            if raw.screen_to_data(row, usize::from(middle)).1 < column {
                left = middle + 1;
            } else {
                right = middle;
            }
        }
        left
    };

    boundary(columns.start)..boundary(columns.end)
}
