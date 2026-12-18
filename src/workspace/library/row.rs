use std::ops::Range;

use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    symbols::line::THICK_HORIZONTAL,
    text::{Line, Span},
    widgets::Paragraph,
};

use crate::{
    library::ReadingProgress,
    paper::Paper,
    theme,
    workspace::{sidebar::Destination, text::truncate},
};

pub(in crate::workspace) const CONTENT_INSET: u16 = 4;
const PAPER_SELECTION_BAR: &str = "▌";
const METADATA_GAP: usize = 2;
pub(super) const METADATA_RIGHT_INSET: usize = 1;
const MIN_AUTHOR_COLUMNS_WITH_DATE: usize = 4;

const BAR_COLUMNS: usize = 40;
const PERCENT_COLUMNS: usize = " 100%".len();
const MIN_BAR_COLUMNS: usize = 2;

pub(in crate::workspace) fn progress_line(
    progress: &ReadingProgress,
    finished: bool,
    width: usize,
) -> Line<'static> {
    let fully_viewed = progress.page_count > 0 && progress.viewed.len() >= progress.page_count;
    if finished || fully_viewed {
        let mint = Style::new().fg(theme::READING_FILL);
        let label = Line::styled("✓ Finished", mint);
        return if label.width() <= width {
            label
        } else {
            Line::default()
        };
    }

    progress_bar(progress, width)
}

// Continue reading tracks page coverage independently of the queue's Finish action.
pub(in crate::workspace) fn progress_bar(
    progress: &ReadingProgress,
    width: usize,
) -> Line<'static> {
    let viewed = progress.viewed.len();
    let total = progress.page_count;
    let mint = Style::new().fg(theme::READING_FILL);
    let columns = width.saturating_sub(PERCENT_COLUMNS).min(BAR_COLUMNS);
    if columns < MIN_BAR_COLUMNS {
        return Line::default();
    }

    let (filled, percent) = if viewed == 0 || total == 0 {
        (0, 0.0)
    } else if viewed >= total {
        (columns, 100.0)
    } else {
        // Keep partial progress distinguishable from both untouched and finished.
        let ratio = viewed as f64 / total as f64;
        let filled = (ratio * columns as f64).round() as usize;
        let percent = (ratio * 100.0).round().clamp(1.0, 99.0);

        (filled.clamp(1, columns - 1), percent)
    };

    Line::from(vec![
        Span::styled(THICK_HORIZONTAL.repeat(filled), mint),
        Span::styled(
            THICK_HORIZONTAL.repeat(columns - filled),
            Style::new().fg(theme::READING_TRACK),
        ),
        Span::styled(format!(" {percent:3.0}%"), theme::muted()),
    ])
}

pub(in crate::workspace) struct Hit {
    pub area: Rect,
    pub index: usize,
    pub notes: Option<Rect>,
}

impl Hit {
    pub(in crate::workspace) fn paint_hover(&self, frame: &mut Frame, hover: &theme::Hover) {
        if let Some(notes) = self.notes {
            hover.paint(frame, notes);
        }
        hover.paint_row(frame, self.area);
    }
}

pub(in crate::workspace) fn note_link(words: usize, width: usize) -> Line<'static> {
    let unit = if words == 1 { "word" } else { "words" };
    let mut label = Line::from(vec![
        Destination::AllNotes.heading_prefix(),
        Span::raw("Notes"),
    ])
    .style(Style::new().fg(theme::METADATA));

    // Never clip a count to a smaller, misleading number.
    let full = format!("  {words} {unit}");
    let compact = format!(" {words}");
    let available = width.saturating_sub(label.width());
    if full.len() <= available {
        label.push_span(Span::styled(full, theme::muted()));
    } else if compact.len() <= available {
        label.push_span(Span::styled(compact, theme::muted()));
    }

    label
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

    pub(in crate::workspace) fn draw_note_link(
        &self,
        frame: &mut Frame,
        columns: Rect,
        line: u16,
        label: Line<'static>,
    ) -> Option<Rect> {
        let width = label.width().min(usize::from(columns.width)) as u16;
        let bounds = Rect { width, ..columns };
        let (area, _) = self.region(bounds, line..line + 1)?;
        frame.render_widget(label, area);
        Some(area)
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
pub(in crate::workspace) fn saved_publication_line(
    paper: &Paper,
    width: usize,
) -> (Line<'static>, Option<String>) {
    const MIN_AUTHOR_COLUMNS_WITH_EDITION: usize = 12;

    let date = publication_date(paper);
    let date_columns = date
        .as_ref()
        .map_or(0, |date| date.len() + METADATA_RIGHT_INSET + METADATA_GAP);
    let edition = paper.id.label();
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
    let date = date.filter(|date| minimum_byline + date.len() + METADATA_RIGHT_INSET <= width);
    let leading_columns = date
        .as_ref()
        .map_or(width, |date| width - date.len() - METADATA_RIGHT_INSET);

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
    paper: &Paper,
    note: &str,
    width: usize,
) -> Line<'static> {
    let note = crate::workspace::notes::display_excerpt(
        note,
        Some(paper),
        width.saturating_sub(label.len()),
    );
    let excerpt = truncate(&format!("{label}{note}"), width);
    let Some(text) = excerpt.strip_prefix(label) else {
        return Line::styled(excerpt, theme::muted());
    };

    Line::from(vec![
        Span::styled(label, Style::new().fg(theme::METADATA)),
        Span::styled(text.to_owned(), theme::muted()),
    ])
}

#[cfg(test)]
mod progress_tests {
    use super::*;

    #[test]
    fn progress_adapts_to_the_card_and_manual_completion_takes_precedence() {
        let mut progress = ReadingProgress::default();
        let untouched = progress_line(&progress, false, 80);
        assert_eq!(untouched.width(), BAR_COLUMNS + PERCENT_COLUMNS);
        assert!(untouched.to_string().ends_with("  0%"));

        let track = &untouched.spans[1];
        assert_eq!(track.width(), BAR_COLUMNS);
        assert_eq!(track.style.fg, Some(theme::READING_TRACK));

        progress.page_count = 8;
        assert_eq!(progress_line(&progress, false, 80), untouched);

        progress.viewed.insert(6);
        progress.viewed.insert(2);

        for width in [20, 45, 80] {
            let line = progress_line(&progress, false, width);
            assert_eq!(line.width(), width.min(BAR_COLUMNS + PERCENT_COLUMNS));
            assert!(line.to_string().ends_with("25%"));
        }

        let finished = progress_line(&progress, true, 80);
        assert_eq!(finished.to_string(), "✓ Finished");

        progress.viewed.extend(1..=8);
        assert_eq!(progress_line(&progress, false, 80), finished);

        let narrow = MIN_BAR_COLUMNS + PERCENT_COLUMNS;
        let complete = progress_bar(&progress, narrow);
        assert_eq!(complete.width(), narrow);
        assert!(complete.to_string().ends_with(" 100%"));
    }
}
