use std::ops::Range;

use ratatui::{Frame, layout::Rect, style::Style, text::Line};

use crate::theme;

pub(in crate::workspace) const CONTENT_INSET: u16 = 4;
const PAPER_SELECTION_BAR: &str = "▌";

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
    pub(in crate::workspace) fn region(
        &self,
        columns: Rect,
        rows: Range<u16>,
    ) -> Option<(Rect, Range<u16>)> {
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

pub(in crate::workspace) fn draw_paper_selection(frame: &mut Frame, area: Rect, selected: bool) {
    Selection::new(selected, true).draw(frame, area);
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::workspace) enum Selection {
    None,
    Unfocused,
    Focused,
}

impl Selection {
    pub(in crate::workspace) fn new(selected: bool, pane_focused: bool) -> Self {
        match (selected, pane_focused) {
            (false, _) => Self::None,
            (true, false) => Self::Unfocused,
            (true, true) => Self::Focused,
        }
    }

    pub(in crate::workspace) fn title(self) -> Style {
        theme::title(self == Self::Focused)
    }

    pub(in crate::workspace) fn draw(self, frame: &mut Frame, area: Rect) {
        if self == Self::None || area.is_empty() {
            return;
        }

        frame
            .buffer_mut()
            .set_style(area, Style::new().bg(theme::SELECTION));

        let rail = Rect { width: 1, ..area };
        let style = theme::focus_rail(self == Self::Focused);
        for line in rail.rows() {
            frame.render_widget(Line::styled(PAPER_SELECTION_BAR, style), line);
        }
    }
}
