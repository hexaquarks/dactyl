use crossterm::event::{MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    text::{Line, Span},
    widgets::Paragraph,
};

use crate::{
    assistant::Findings,
    scrollbar::{ListRows, ListScroll, Scroll},
    theme,
    workspace::view::below_header,
};

const FULL_SOURCE_HEADING_WIDTH: usize = "Findings  Full paper (PDF excerpts)".len();

#[derive(Default)]
pub(super) struct Viewport {
    body: Rect,
    offset: usize,
    limit: usize,
    scrollbar: ListScroll,
}

impl Viewport {
    pub(super) fn draw(&mut self, frame: &mut Frame, area: Rect, findings: &Findings) {
        if area.is_empty() {
            return;
        }

        let mut heading = Line::from(Span::styled("Findings", theme::dialog_title().bold()));
        let width = usize::from(area.width);
        if let Some(source) = findings.source_label(width < FULL_SOURCE_HEADING_WIDTH) {
            let source = Span::styled(source, theme::muted());
            if heading.width() + 2 + source.width() <= width {
                heading.push_span(Span::raw("  "));
                heading.push_span(source);
            } else {
                heading = Line::from(source);
            }
        }
        frame.render_widget(heading, Rect::new(area.x, area.y, area.width, 1));

        let header_rows = if area.height >= 3 { 2 } else { 1 };
        let body = below_header(area, header_rows);
        if body.is_empty() {
            return;
        }

        let mut lines = findings_rows(findings, body.width);
        let mut rows = ListRows::single_lines(lines.len(), body.height);
        let text_area = rows.body(body);
        if text_area != body {
            lines = findings_rows(findings, text_area.width);
            rows = ListRows::single_lines(lines.len(), body.height);
        }

        let height = usize::from(body.height);
        self.body = body;
        self.limit = lines.len().saturating_sub(height);
        self.offset = self.offset.min(self.limit);

        let visible: Vec<_> = lines.into_iter().skip(self.offset).take(height).collect();
        frame.render_widget(Paragraph::new(visible), text_area);
        self.scrollbar.draw(frame, body, rows, self.offset, true);
    }

    pub(super) fn clear_geometry(&mut self) {
        self.body = Rect::default();
        self.scrollbar.clear_geometry();
    }

    pub(super) fn end_drag(&mut self) {
        self.scrollbar.cancel_drag();
    }

    pub(super) fn page(&mut self, down: bool) {
        let rows = self.body.height.saturating_sub(1).max(1);
        self.scroll(down, usize::from(rows));
    }

    fn scroll(&mut self, down: bool, rows: usize) {
        self.offset = if down {
            self.offset.saturating_add(rows).min(self.limit)
        } else {
            self.offset.saturating_sub(rows)
        };
    }

    pub(super) fn mouse(&mut self, mouse: MouseEvent) -> bool {
        let point = Position::new(mouse.column, mouse.row);
        if matches!(
            mouse.kind,
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
        ) && self.body.contains(point)
        {
            self.scroll(mouse.kind == MouseEventKind::ScrollDown, 1);
            return true;
        }

        let Some(scroll) = self.scrollbar.mouse(mouse) else {
            return false;
        };
        if let Scroll::To(window) = scroll {
            self.offset = window.start;
        }

        true
    }
}

fn findings_rows(findings: &Findings, width: u16) -> Vec<Line<'static>> {
    let mut rows = Vec::new();
    let width = usize::from(width);
    if let Some(feedback) = findings.feedback() {
        let style = if findings.is_pending() {
            theme::muted()
        } else {
            theme::dialog()
        };
        for line in textwrap::wrap(&feedback, width) {
            rows.push(Line::styled(line.into_owned(), style));
        }
    }

    rows.extend(findings.rows(width));
    rows
}
