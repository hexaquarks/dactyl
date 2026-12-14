use std::ops::Range;

use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::Paragraph,
};

use crate::{paper::Paper, theme, workspace::text::truncate};

pub(in crate::workspace) const CONTENT_INSET: u16 = 4;
const PAPER_SELECTION_BAR: &str = "▌";
const METADATA_GAP: usize = 2;
const DATE_RIGHT_INSET: usize = 1;
const MIN_AUTHOR_COLUMNS_WITH_DATE: usize = 4;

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

    pub(in crate::workspace) fn draw_lines(
        &self,
        frame: &mut Frame,
        columns: Rect,
        top: u16,
        mut lines: Vec<Line<'_>>,
    ) {
        let end = top + lines.len() as u16;
        if let Some((area, visible)) = self.region(columns, top..end) {
            let lines = lines.drain(usize::from(visible.start)..usize::from(visible.end));
            frame.render_widget(Paragraph::new(lines.collect::<Vec<_>>()), area);
        }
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

pub(in crate::workspace) fn publication_line(paper: &Paper, width: usize) -> Line<'static> {
    metadata_line(
        paper,
        None,
        publication_date(paper),
        "Unknown author",
        width,
        None,
    )
}

fn publication_date(paper: &Paper) -> Option<String> {
    paper
        .published_at
        .map(|published| published.date().to_string())
}

/// Keep short bylines readable and move the entire edition to the status row if needed.
pub(super) fn saved_publication_line(
    paper: &Paper,
    width: usize,
) -> (Line<'static>, Option<String>) {
    const MIN_AUTHOR_COLUMNS_WITH_EDITION: usize = 12;

    let date = publication_date(paper);
    let date_columns = date
        .as_ref()
        .map_or(0, |date| date.len() + DATE_RIGHT_INSET + METADATA_GAP);
    let edition = format!("arXiv {}", paper.id);
    let reserved = MIN_AUTHOR_COLUMNS_WITH_EDITION + METADATA_GAP + date_columns;
    let id = paper.id.to_string();
    let label = if reserved + edition.len() <= width {
        &edition
    } else if reserved + id.len() <= width {
        &id
    } else {
        return (publication_line(paper, width), Some(edition));
    };

    let line = metadata_line(paper, None, date, "Unknown author", width, Some(label));
    (line, None)
}

pub(in crate::workspace) fn metadata_line(
    paper: &Paper,
    subject: Option<&str>,
    date: Option<String>,
    unavailable: &str,
    width: usize,
    edition: Option<&str>,
) -> Line<'static> {
    let authors = author_label(paper, unavailable);
    let author_columns = Span::raw(&authors)
        .width()
        .min(MIN_AUTHOR_COLUMNS_WITH_DATE);
    let subject_columns = subject.map_or(0, |code| Span::raw(code).width() + METADATA_GAP);

    // Reserve the inset inside the painted row only when the full date fits.
    let minimum_byline = subject_columns + author_columns + METADATA_GAP;
    let date = date.filter(|date| minimum_byline + date.len() + DATE_RIGHT_INSET <= width);
    let leading_columns = date
        .as_ref()
        .map_or(width, |date| width - date.len() - DATE_RIGHT_INSET);

    let mut spans = Vec::new();
    let mut columns = leading_columns;
    if date.is_some() {
        columns -= METADATA_GAP;
    }

    if let Some(subject) = subject {
        let code = truncate(subject, columns);
        let code_width = Span::raw(&code).width();
        spans.push(Span::styled(code, Style::new().fg(theme::ACCENT)));
        columns -= code_width;
        if columns > METADATA_GAP {
            spans.push(Span::raw(" ".repeat(METADATA_GAP)));
            columns -= METADATA_GAP;
        } else {
            columns = 0;
        }
    }

    if let Some(edition) = edition {
        columns -= METADATA_GAP + edition.len();
    }

    let color = if paper.authors.is_empty() {
        theme::METADATA
    } else {
        theme::LAVENDER
    };
    spans.push(Span::styled(
        truncate(&authors, columns),
        Style::new().fg(color),
    ));

    if let Some(edition) = edition {
        spans.push(Span::raw(" ".repeat(METADATA_GAP)));
        spans.push(Span::styled(edition.to_owned(), theme::muted()));
    }

    if let Some(date) = date {
        let used: usize = spans.iter().map(Span::width).sum();
        spans.push(Span::raw(" ".repeat(leading_columns - used)));
        spans.push(Span::styled(date, Style::new().fg(theme::METADATA)));
    }

    Line::from(spans)
}

fn author_label(paper: &Paper, unavailable: &str) -> String {
    match paper.authors.as_slice() {
        [] => unavailable.into(),
        [author] => author.clone(),
        [first, second] => format!("{first}, {second}"),
        [first, ..] => format!("{first} et al."),
    }
}

pub(in crate::workspace) fn note_excerpt(
    label: &'static str,
    note: &str,
    width: usize,
) -> Line<'static> {
    let excerpt = truncate(&format!("{label}{note}"), width);
    let Some(text) = excerpt.strip_prefix(label) else {
        return Line::styled(excerpt, theme::muted());
    };

    Line::from(vec![
        Span::styled(label, Style::new().fg(theme::METADATA)),
        Span::styled(text.to_owned(), theme::muted()),
    ])
}
