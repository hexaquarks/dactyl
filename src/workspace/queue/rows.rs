use std::ops::Range;

use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::Paragraph,
};

use crate::{
    math::render_prose,
    paper::Paper,
    scrollbar::ListRows,
    theme,
    workspace::{
        Workspace,
        library::{row, thumbnails},
        queue_worker::{QueueDetails, QueuePdfStatus},
        text::{truncate, wrapped_excerpt},
    },
};

use super::{Geometry, HEADING_ROWS, QueueView};

const TITLE_ROWS: usize = 2;
const PREVIEW_PADDING: u16 = 1;
const PREVIEW_GAP: u16 = 2;
const PREVIEW_CARD_ROWS: u16 = thumbnails::HEIGHT + 2 * PREVIEW_PADDING;
const PREVIEW_CARDS_BEFORE_SCROLL: usize = 2;
const MIN_PREVIEW_TEXT_COLUMNS: u16 = 16;
const MIN_PREVIEW_COLUMNS: u16 =
    row::CONTENT_INSET + thumbnails::WIDTH + PREVIEW_GAP + MIN_PREVIEW_TEXT_COLUMNS;
const MIN_HEADED_ROWS: u16 = HEADING_ROWS + 2;
const NUMBER_MIN_COLUMNS: usize = 2;
const MIN_ROWS_WITH_SECTION_RULES: u16 = 18;

#[derive(Clone, Copy)]
struct Heading {
    title: &'static str,
    count: usize,
    leading_gap: u16,
    show_rule: bool,
}

impl Heading {
    fn height(self) -> u16 {
        HEADING_ROWS + self.leading_gap + u16::from(self.show_rule)
    }

    fn draw(self, frame: &mut Frame, area: Rect, visible: &Range<u16>) {
        let title = self.leading_gap;
        if visible.contains(&title) {
            let bounds = Rect::new(area.x, area.y + title - visible.start, area.width, 1);
            let title = Span::styled(self.title, theme::title(true));
            let mut line = Line::from(title);
            let count = Span::styled(format!("  {}", self.count), theme::muted());
            if line.width() + count.width() <= usize::from(bounds.width) {
                line.push_span(count);
            }

            frame.render_widget(line, bounds);
        }

        let rule = title + 1;
        if self.show_rule && visible.contains(&rule) {
            let line = Rect::new(area.x, area.y + rule - visible.start, area.width, 1);
            frame.render_widget(
                Line::styled(
                    "─".repeat(usize::from(area.width)),
                    theme::muted().fg(theme::DIVIDER),
                ),
                line,
            );
        }
    }
}

#[derive(Clone, Copy)]
struct RowLayout {
    heading: Option<Heading>,
    number: Option<usize>,
    height: u16,
    reading: bool,
    preview: bool,
}

impl RowLayout {
    fn heading_height(self) -> u16 {
        self.heading.map_or(0, Heading::height)
    }

    fn height_with_heading(self) -> usize {
        usize::from(self.height + self.heading_height())
    }
}

impl QueueView {
    pub(super) fn draw_rows(
        &self,
        frame: &mut Frame,
        area: Rect,
        workspace: &Workspace,
        focused: bool,
        geometry: &mut Geometry,
    ) {
        if area.is_empty() {
            geometry.scroll.clear_geometry();
            return;
        }

        let layouts = self.row_layouts(area);
        let number_columns = self.number_columns();
        let heights = ListRows::new(
            layouts.iter().map(|layout| layout.height_with_heading()),
            area.height,
        )
        .with_clipped_records();
        let body = heights.body(area);
        let window = geometry.scroll.visible(&heights, Some(self.selected));
        let show_workspace = !workspace.overlay_open();
        let mut previews = show_workspace.then(|| workspace.dashboard.thumbnails.borrow_mut());
        let hover = show_workspace.then(|| workspace.hover.borrow());

        for index in window.clone() {
            let (area, visible) = geometry
                .scroll
                .clip_record(&heights, body, window.start, index);
            let layout = layouts[index];

            let mut visible = visible.start as u16..visible.end as u16;
            if let Some(heading) = layout.heading {
                heading.draw(frame, area, &visible);
            }

            let heading = layout.heading_height();
            if visible.end <= heading {
                continue;
            }

            let skipped = heading.saturating_sub(visible.start);
            visible.start = visible.start.saturating_sub(heading);
            visible.end -= heading;
            let row_area = Rect::new(area.x, area.y + skipped, area.width, visible.len() as u16);
            let slice = row::Slice::new(row_area, layout.height, visible);

            let id = &self.paper_ids[index];
            let Some(record) = workspace
                .dashboard
                .saved()
                .entries()
                .iter()
                .find(|entry| &entry.paper.id == id)
            else {
                continue;
            };

            let selection = row::Selection::new(index == self.selected, focused);
            selection.draw(frame, row_area);

            let content = row_text_area(frame, &slice, layout.number, number_columns);
            let text = if layout.preview {
                let offset = thumbnails::WIDTH + PREVIEW_GAP;
                Rect::new(
                    content.x + offset,
                    content.y,
                    content.width - offset,
                    content.height,
                )
            } else {
                content
            };

            let page = workspace.dashboard.position(id).page;
            let details = self.details.get(id);
            let title = Span::styled(render_prose(&record.paper.title), selection.title());
            draw_text(frame, &slice, layout, text, title, page, details);
            geometry.hits.push((row_area, index));

            if let Some(hover) = &hover {
                hover.paint_row(frame, row_area);
            }
            if layout.preview {
                draw_preview(
                    frame,
                    &slice,
                    content,
                    &record.paper,
                    previews.as_deref_mut(),
                    workspace,
                );
            }
        }

        geometry
            .scroll
            .draw(frame, area, heights, window.start, focused);
    }

    fn row_layouts(&self, area: Rect) -> Vec<RowLayout> {
        let show_headings = area.height >= MIN_HEADED_ROWS;
        let show_details = show_headings;
        let show_rules = area.height >= MIN_ROWS_WITH_SECTION_RULES;
        let show_notes = area.height > MIN_HEADED_ROWS;
        let has_note = |id| {
            self.details
                .get(id)
                .is_some_and(|details| details.latest_note.is_some())
        };

        // Budget for two reading cards and the first Up next entry. Longer queues can scroll.
        let reading_heading_rows = HEADING_ROWS + u16::from(show_rules);
        let mut preview_rows = self.reading_count.min(PREVIEW_CARDS_BEFORE_SCROLL) as u16
            * PREVIEW_CARD_ROWS
            + reading_heading_rows;
        if let Some(first_up_next) = self.paper_ids.get(self.reading_count) {
            let up_next_heading_rows = reading_heading_rows + u16::from(show_rules);
            let up_next_rows = 2 + u16::from(show_notes && has_note(first_up_next));
            preview_rows += up_next_heading_rows + up_next_rows;
        }
        let show_preview = area.height >= preview_rows && area.width > MIN_PREVIEW_COLUMNS;
        let up_next_count = self.paper_ids.len() - self.reading_count;

        self.paper_ids
            .iter()
            .enumerate()
            .map(|(index, id)| {
                let reading = index < self.reading_count;
                let preview = reading && show_preview;
                let first_up_next = index == self.reading_count;
                let heading = if show_headings && (index == 0 || first_up_next) {
                    let (title, count) = if reading {
                        ("Continue reading", self.reading_count)
                    } else {
                        ("Up next", up_next_count)
                    };
                    let follows_reading = first_up_next && self.reading_count > 0;
                    Some(Heading {
                        title,
                        count,
                        leading_gap: u16::from(show_rules && follows_reading),
                        show_rule: show_rules,
                    })
                } else {
                    None
                };

                let height = if preview {
                    PREVIEW_CARD_ROWS
                } else {
                    let title_rows = 1 + u16::from(reading && show_notes);
                    title_rows + u16::from(show_details) + u16::from(show_notes && has_note(id))
                };
                let heading_height = heading.map_or(0, Heading::height);
                let height = height.min(area.height - heading_height);
                let number = (!reading).then(|| index - self.reading_count + 1);

                RowLayout {
                    heading,
                    number,
                    height,
                    reading,
                    preview,
                }
            })
            .collect()
    }

    fn number_columns(&self) -> usize {
        let up_next = self.paper_ids.len() - self.reading_count;
        up_next.to_string().len().max(NUMBER_MIN_COLUMNS)
    }
}

fn row_text_area(
    frame: &mut Frame,
    slice: &row::Slice,
    number: Option<usize>,
    digits: usize,
) -> Rect {
    let area = slice.area;
    let mut inset = row::CONTENT_INSET;
    if let Some(number) = number {
        let number_width = digits as u16;
        let number_inset = 1;
        let number_gap = 2;
        let numbered_inset = number_inset + number_width + number_gap;

        if area.width > numbered_inset {
            if slice.lines.start == 0 {
                let bounds = Rect::new(area.x + number_inset, area.y, number_width, 1);
                let label = format!("{number:0digits$}");
                frame.render_widget(Line::styled(label, theme::muted()), bounds);
            }
            inset = numbered_inset;
        }
    }

    let inset = inset.min(area.width.saturating_sub(1));
    Rect::new(area.x + inset, area.y, area.width - inset, area.height)
}

fn draw_preview(
    frame: &mut Frame,
    slice: &row::Slice,
    text: Rect,
    paper: &Paper,
    previews: Option<&mut thumbnails::Thumbnails>,
    workspace: &Workspace,
) {
    let columns = Rect {
        width: thumbnails::WIDTH,
        ..text
    };
    if let Some((image, rows)) = slice.region(
        columns,
        PREVIEW_PADDING..PREVIEW_PADDING + thumbnails::HEIGHT,
    ) {
        thumbnails::draw_thumbnail(
            frame,
            image,
            rows,
            &paper.id,
            previews,
            &workspace.pdf_loading,
        );
    }
}

fn draw_text(
    frame: &mut Frame,
    slice: &row::Slice,
    layout: RowLayout,
    text: Rect,
    title: Span<'_>,
    page: usize,
    details: Option<&QueueDetails>,
) {
    let top = u16::from(layout.preview) * PREVIEW_PADDING;
    let width = usize::from(text.width);
    let note = details.and_then(|details| details.latest_note.as_deref());
    let title_budget = if layout.reading && layout.height > TITLE_ROWS as u16 {
        TITLE_ROWS
    } else {
        1
    };
    let mut lines: Vec<_> = wrapped_excerpt(&title.content, width, title_budget)
        .into_iter()
        .map(|line| Line::styled(line, title.style))
        .collect();

    if layout.height > 1 {
        let availability = match details.map(|details| details.pdf_status) {
            Some(QueuePdfStatus::Ready) => "PDF on disk",
            Some(QueuePdfStatus::Missing) => "PDF downloads on open",
            Some(QueuePdfStatus::Unavailable) | None => "Cached PDF unavailable",
        };
        lines.push(Line::from(vec![
            Span::styled(format!("Page {page}"), Style::new().fg(theme::METADATA)),
            Span::styled(format!("  |  {availability}"), theme::muted()),
        ]));
    }
    if let Some(note) = note
        && lines.len() < usize::from(layout.height - top)
    {
        let label = "Note  ";
        let excerpt = truncate(&format!("{label}{note}"), width);
        let note_line = if let Some(text) = excerpt.strip_prefix(label) {
            Line::from(vec![
                Span::styled(label, Style::new().fg(theme::METADATA)),
                Span::styled(text.to_owned(), theme::muted()),
            ])
        } else {
            Line::styled(excerpt, theme::muted())
        };
        lines.push(note_line);
    }

    let end = top + lines.len() as u16;
    if let Some((area, rows)) = slice.region(text, top..end) {
        let lines = lines.drain(usize::from(rows.start)..usize::from(rows.end));
        frame.render_widget(Paragraph::new(lines.collect::<Vec<_>>()), area);
    }
}
