use std::ops::Range;

use ratatui::{Frame, layout::Rect, style::Style, text::Line};

use crate::theme;

pub(in crate::workspace) const CONTENT_INSET: u16 = 4;
const RIGHT_PADDING: u16 = 2;
const POINTER_INSET: u16 = 1;

#[derive(Clone, Copy)]
pub(in crate::workspace) struct Focus {
    pub(in crate::workspace) selected: bool,
    pub(in crate::workspace) focused: bool,
}

pub(in crate::workspace) struct Slice {
    pub(in crate::workspace) area: Rect,
    pub(in crate::workspace) height: u16,
    pub(in crate::workspace) lines: Range<u16>,
}

impl Slice {
    pub(in crate::workspace) fn new(area: Rect, height: u16, lines: Range<u16>) -> Self {
        Self {
            area,
            height,
            lines,
        }
    }

    /// Translate a region of the complete record into the visible frame.
    pub(super) fn region(&self, columns: Rect, rows: Range<u16>) -> Option<(Rect, Range<u16>)> {
        let start = rows.start.max(self.lines.start);
        let end = rows.end.min(self.lines.end);
        if start >= end {
            return None;
        }

        let area = Rect::new(
            columns.x,
            self.area.y + start - self.lines.start,
            columns.width,
            end - start,
        );
        Some((area, start - rows.start..end - rows.start))
    }
}

pub(in crate::workspace) fn prepare(frame: &mut Frame, area: Rect, focus: Focus) -> (Rect, Style) {
    let active = focus.selected && focus.focused;
    let background = if focus.selected {
        theme::SELECTION
    } else {
        theme::BACKGROUND
    };
    frame
        .buffer_mut()
        .set_style(area, Style::new().bg(background));

    let padded = area.width > CONTENT_INSET + RIGHT_PADDING;
    let left_padding = if padded {
        CONTENT_INSET
    } else {
        u16::from(area.width > 1)
    };
    let right_padding = if padded { RIGHT_PADDING } else { 0 };
    let content = Rect::new(
        area.x + left_padding,
        area.y,
        area.width - left_padding - right_padding,
        area.height,
    );

    if focus.selected && left_padding > 0 {
        let x = area.x + u16::from(padded) * POINTER_INSET;
        let y = area.y + (area.height - 1) / 2;
        let marker = Rect::new(x, y, 1, 1);
        frame.render_widget(
            Line::styled(theme::LIST_POINTER, theme::pane_title(active).bold()),
            marker,
        );
    }

    let title_color = if active { theme::ACCENT } else { theme::TEXT };
    let title_style = Style::new().fg(title_color).bold();

    (content, title_style)
}
