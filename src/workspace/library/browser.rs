use std::{
    cell::{Cell, RefCell},
    collections::{BTreeSet, HashMap, HashSet},
    ops::Range,
    sync::Arc,
};

use crossterm::event::{KeyCode, MouseEvent};
use ratatui::{
    Frame,
    layout::{Margin, Position, Rect},
    style::Style,
    text::{Line, Span},
};

use serde::{Deserialize, Serialize};

use crate::{
    library::{ReadingProgress, SavedPapers, UNCATEGORIZED},
    math::render_prose,
    paper::{Paper, PaperId},
    scrollbar::{ListPosition, ListRows, ListScroll, Scroll, clamp_selection},
    taxonomy::BrowseTree,
    theme,
    workspace::{
        input::{is_list_navigation, move_list_selection},
        pdf_loading::PdfLoading,
        text::{truncate, wrapped_excerpt},
    },
};

use super::{
    Dashboard, METADATA_SEPARATOR, row,
    thumbnails::{HEIGHT as THUMBNAIL_HEIGHT, WIDTH as THUMBNAIL_WIDTH, draw_thumbnail},
    view::subject_excerpt,
};

const MIN_TITLE_WIDTH_WITH_PREVIEW: u16 = 12;
const ROW_PADDING: u16 = 2;
const TEXT_TOP_PADDING: u16 = 1;
const MIN_PREVIEW_ROW_WIDTH: u16 =
    4 * ROW_PADDING + row::CONTENT_INSET + THUMBNAIL_WIDTH + MIN_TITLE_WIDTH_WITH_PREVIEW;
const PREVIEW_CARD_HEIGHT: u16 = THUMBNAIL_HEIGHT + 2 * TEXT_TOP_PADDING;
const SUPPLEMENTAL_ROWS: u16 = 3;
const COMPACT_CARD_HEIGHT: u16 = 4;
const WRAPPED_CARD_HEIGHT: u16 = COMPACT_CARD_HEIGHT + 1;
const COMPACT_BODY_FOR_TWO_TITLES: u16 = 2 * WRAPPED_CARD_HEIGHT;
const MAX_TITLE_ROWS: usize = 2;
const MAX_SUBJECT_ROWS: usize = 2;
// One subject row, one status row and one optional line for the edition or note.
const MIN_ROWS_FOR_STACKED_METADATA: usize = 3;
const MIN_ROWS_FOR_SUBJECT_AND_NOTE: usize = 2;
const COMPACT_METADATA_SEPARATOR: &str = " | ";
const NOTE_INDICATOR: &str = "Notes";
const FINISHED_LABEL: &str = "Finished";
const MIN_PREVIEW_BODY_HEIGHT: u16 = 2 * COMPACT_CARD_HEIGHT + 1;

pub(in crate::workspace) struct CardPresentation<'a> {
    pub focused: bool,
    pub show_progress: bool,
    pub workspace_visible: bool,
    pub hover: &'a theme::Hover,
    pub loading: &'a PdfLoading,
}

#[derive(Default)]
pub(in crate::workspace) struct Browser {
    rows: Vec<SearchRow>,
    indices: Vec<usize>,
    ids: Arc<[PaperId]>,
    subjects: Vec<String>,
    filters: Filters,
    selected: usize,
    visible_rows: Cell<usize>,
    hits: RefCell<Vec<row::Hit>>,
    scroll: RefCell<ListScroll>,
}

struct SearchRow {
    index: usize,
    fields: Vec<String>,
}

#[derive(Clone, Default, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Filters {
    // Keep the existing bookmark field for the first checked subject.
    subject: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    additional_subjects: BTreeSet<String>,
    pub(super) query: String,
}

impl Filters {
    pub(super) fn subjects(&self) -> impl Iterator<Item = &str> {
        self.subject
            .iter()
            .chain(&self.additional_subjects)
            .map(String::as_str)
    }

    pub(super) fn subject_count(&self) -> usize {
        usize::from(self.subject.is_some()) + self.additional_subjects.len()
    }

    pub(super) fn set_subjects(&mut self, mut subjects: BTreeSet<String>) {
        self.subject = subjects.pop_first();
        self.additional_subjects = subjects;
    }

    fn matches_subject(&self, paper: &Paper) -> bool {
        self.subject_count() == 0
            || categories(paper).any(|code| self.subjects().any(|subject| subject == code))
    }
}

#[derive(Clone, Default)]
pub(in crate::workspace) struct Origin {
    filters: Filters,
    cursor: Cursor,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub(in crate::workspace) struct Bookmark {
    filters: Filters,
    selected: RowAnchor,
    top: RowAnchor,
    skipped_lines: usize,
    detached: bool,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
struct RowAnchor {
    id: PaperId,
    index: usize,
}

impl RowAnchor {
    fn at(ids: &[PaperId], index: usize) -> Option<Self> {
        let id = ids.get(index)?.clone();
        Some(Self { id, index })
    }

    fn resolve(&self, ids: &[PaperId]) -> usize {
        ids.iter()
            .position(|id| *id == self.id)
            .unwrap_or_else(|| self.index.min(ids.len().saturating_sub(1)))
    }
}

impl Origin {
    pub(super) fn bookmark(&self) -> Option<Bookmark> {
        let cursor = &self.cursor;
        let selected = RowAnchor::at(&cursor.ids, cursor.selected)?;
        let viewport = cursor.viewport;
        let top = RowAnchor::at(&cursor.ids, viewport.record).unwrap_or_else(|| selected.clone());

        Some(Bookmark {
            filters: self.filters.clone(),
            selected,
            top,
            skipped_lines: viewport.skipped_lines,
            detached: viewport.detached,
        })
    }
}

#[derive(Clone, Default)]
struct Cursor {
    ids: Arc<[PaperId]>,
    selected: usize,
    viewport: ListPosition,
}

impl Browser {
    pub(super) fn subjects(&self) -> &[String] {
        &self.subjects
    }

    pub(super) fn restore_bookmark(&mut self, bookmark: Bookmark, saved: &SavedPapers) {
        self.filter(bookmark.filters, saved);
        self.selected = bookmark.selected.resolve(&self.ids);

        let viewport = ListPosition {
            record: bookmark.top.resolve(&self.ids),
            skipped_lines: bookmark.skipped_lines,
            detached: bookmark.detached,
        };
        *self.scroll.get_mut() = ListScroll::at(viewport);
    }

    pub(super) fn filters(&self) -> &Filters {
        &self.filters
    }

    pub(super) fn counts(&self) -> (usize, usize) {
        (self.indices.len(), self.rows.len())
    }

    pub(super) fn origin(&self) -> Origin {
        Origin {
            filters: self.filters.clone(),
            cursor: Cursor {
                ids: self.ids.clone(),
                selected: self.selected,
                viewport: self.scroll.borrow().position(),
            },
        }
    }

    pub(super) fn restore(&mut self, origin: Origin, saved: &SavedPapers) {
        self.filters = origin.filters;
        self.reindex(saved, &origin.cursor);
    }

    pub(super) fn filter(&mut self, filters: Filters, saved: &SavedPapers) {
        if self.filters == filters {
            return;
        }

        let mut origin = self.origin();
        origin.filters = filters;
        self.restore(origin, saved);
        self.scroll.get_mut().reveal_selection();
    }

    pub(super) fn refresh(&mut self, saved: &SavedPapers) {
        self.refresh_scoped(saved, None);
    }

    pub(in crate::workspace) fn refresh_project(
        &mut self,
        saved: &SavedPapers,
        members: &[PaperId],
    ) {
        self.refresh_scoped(saved, Some(members));
    }

    fn refresh_scoped(&mut self, saved: &SavedPapers, members: Option<&[PaperId]>) {
        let mut seen = HashSet::new();
        let mut subjects = BTreeSet::new();
        self.rows.clear();

        for (index, entry) in saved.entries().iter().enumerate() {
            let paper = &entry.paper;
            if members.is_none_or(|scope| scope.contains(&paper.id)) && seen.insert(&paper.id) {
                subjects.extend(categories(paper));
                self.rows.push(SearchRow::new(index, paper));
            }
        }

        self.subjects = subjects.into_iter().map(str::to_owned).collect();
        self.reindex(saved, &self.origin().cursor);
    }

    fn reindex(&mut self, saved: &SavedPapers, cursor: &Cursor) {
        let query = self.filters.query.to_lowercase();
        let terms: Vec<_> = query.split_whitespace().collect();
        let mut ids = Vec::new();
        self.indices.clear();

        for row in &self.rows {
            let paper = &saved.entries()[row.index].paper;
            let matches_subject = self.filters.matches_subject(paper);
            let matches_query = terms
                .iter()
                .all(|term| row.fields.iter().any(|field| field.contains(term)));

            if matches_subject && matches_query {
                self.indices.push(row.index);
                ids.push(paper.id.clone());
            }
        }

        let (selected, viewport) = cursor.resolve(&ids);
        self.selected = selected;
        self.ids = ids.into();
        *self.scroll.get_mut() = ListScroll::at(viewport);
        self.clear_hits();
    }

    pub(in crate::workspace) fn selected<'a>(&self, saved: &'a SavedPapers) -> Option<&'a Paper> {
        let index = *self.indices.get(self.selected)?;
        Some(&saved.entries()[index].paper)
    }

    pub(in crate::workspace) fn handle_key(&mut self, key: KeyCode) {
        if is_list_navigation(key) {
            self.scroll.get_mut().reveal_selection();
        }
        self.selected = move_list_selection(
            key,
            self.selected,
            self.indices.len(),
            self.visible_rows.get(),
        );
    }

    pub(in crate::workspace) fn select_at(&mut self, point: Position) {
        for hit in self.hits.get_mut().iter() {
            if hit.area.contains(point) {
                self.selected = hit.index;
                return;
            }
        }
    }

    pub(super) fn notes_at(&self, point: Position) -> bool {
        self.hits
            .borrow()
            .iter()
            .any(|hit| hit.notes.is_some_and(|area| area.contains(point)))
    }

    pub(super) fn cancel_scroll_drag(&mut self) {
        self.scroll.get_mut().cancel_drag();
    }

    pub(in crate::workspace) fn scroll_mouse(&mut self, mouse: MouseEvent) -> bool {
        if self.scroll.get_mut().wheel(mouse) {
            return true;
        }
        match self.scroll.get_mut().mouse(mouse) {
            Some(Scroll::To(window)) => self.selected = clamp_selection(self.selected, &window),
            Some(Scroll::Consumed) => {}
            None => return false,
        }

        true
    }

    pub(in crate::workspace) fn clear_hits(&self) {
        self.hits.borrow_mut().clear();
        let mut scroll = self.scroll.borrow_mut();
        scroll.clear_geometry();
        scroll.cancel_drag();
    }

    pub(in crate::workspace) fn draw(
        &self,
        frame: &mut Frame,
        area: Rect,
        dashboard: &Dashboard,
        presentation: CardPresentation<'_>,
    ) {
        if area.is_empty() || self.indices.is_empty() {
            self.clear_hits();
            return;
        }

        let saved = dashboard.saved();
        let thumbnails = dashboard.thumbnails.borrow_mut();
        let mut thumbnails =
            (presentation.workspace_visible || thumbnails.behind_settings).then_some(thumbnails);
        let card_height = card_height(area);
        let heights = ListRows::new(
            std::iter::repeat_n(usize::from(card_height), self.indices.len()),
            area.height,
        )
        .with_clipped_records();
        let mut scroll = self.scroll.borrow_mut();
        let window = scroll.visible_with_partial_tail(&heights, Some(self.selected));
        let body = padded_body(area, &heights);
        self.visible_rows.set(window.len());

        let mut hits = self.hits.borrow_mut();
        hits.clear();

        for index in window.clone() {
            let entry = &saved.entries()[self.indices[index]];
            let (area, visible) = scroll.clip_record(&heights, body, window.start, index);
            let start = visible.start as u16;
            let end = (visible.end as u16).min(card_height);
            if start >= end {
                continue;
            }
            let row = Rect {
                height: end - start,
                ..area
            };

            let mut hit = row::Hit {
                area: row,
                index,
                notes: None,
            };
            let image = draw_paper_card(
                &mut hit,
                frame,
                row::Slice::new(row, card_height, start..end),
                &entry.paper,
                presentation.show_progress.then_some(&entry.progress),
                dashboard,
                row::Selection::new(index == self.selected, presentation.focused),
            );

            if presentation.workspace_visible {
                hit.paint_hover(frame, presentation.hover);
            }
            hits.push(hit);

            // The thumbnail can render as colored cells, so draw it over the row tint.
            if let Some((area, rows)) = image {
                draw_thumbnail(
                    frame,
                    area,
                    rows,
                    &entry.paper,
                    thumbnails.as_deref_mut(),
                    presentation.loading,
                );
            }
        }

        scroll.draw(frame, area, heights, window.start, presentation.focused);
    }
}

impl SearchRow {
    fn new(index: usize, paper: &Paper) -> Self {
        let mut fields = vec![
            paper.title.to_lowercase(),
            paper.id.to_string().to_lowercase(),
        ];
        fields.extend(paper.authors.iter().map(|author| author.to_lowercase()));

        Self { index, fields }
    }
}

impl Cursor {
    fn resolve(&self, ids: &[PaperId]) -> (usize, ListPosition) {
        let positions: HashMap<_, _> = ids.iter().zip(0..).collect();
        let position_of = |old| positions.get(self.ids.get(old)?).copied();

        // Prefer neighbors from the old result set when an edition disappeared.
        // A newly saved revision may occupy the old index without being that row.
        let selected = position_of(self.selected)
            .or_else(|| {
                let distance = self
                    .selected
                    .max(self.ids.len().saturating_sub(self.selected));
                (1..=distance).find_map(|offset| {
                    position_of(self.selected + offset)
                        .or_else(|| self.selected.checked_sub(offset).and_then(position_of))
                })
            })
            .unwrap_or_else(|| self.selected.min(ids.len().saturating_sub(1)));

        let mut viewport = self.viewport;
        let old_offset = self.selected.saturating_sub(viewport.record);
        viewport.record =
            position_of(viewport.record).unwrap_or_else(|| selected.saturating_sub(old_offset));
        (selected, viewport)
    }
}

fn card_height(area: Rect) -> u16 {
    if area.height >= MIN_PREVIEW_BODY_HEIGHT && area.width >= MIN_PREVIEW_ROW_WIDTH {
        PREVIEW_CARD_HEIGHT
    } else if area.height >= COMPACT_BODY_FOR_TWO_TITLES {
        WRAPPED_CARD_HEIGHT
    } else if area.height >= 2 {
        COMPACT_CARD_HEIGHT
    } else {
        1
    }
}

fn padded_body(area: Rect, heights: &ListRows) -> Rect {
    let padded = if area.width > ROW_PADDING * 2 {
        area.inner(Margin::new(ROW_PADDING, 0))
    } else {
        area
    };

    padded.intersection(heights.body(area))
}

fn draw_paper_card(
    hit: &mut row::Hit,
    frame: &mut Frame,
    slice: row::Slice,
    paper: &Paper,
    progress: Option<&ReadingProgress>,
    dashboard: &Dashboard,
    selection: row::Selection,
) -> Option<(Rect, Range<u16>)> {
    let area = slice.area;
    selection.draw(frame, area);

    let inset = row::CONTENT_INSET.min(area.width.saturating_sub(1));
    let mut text = Rect::new(area.x + inset, area.y, area.width - inset, area.height);
    let title = render_prose(&paper.title);
    if slice.height == 1 {
        let notes = if progress.is_none() && dashboard.note_summaries.contains_key(&paper.id) {
            "Notes  |  "
        } else {
            ""
        };
        let prefix = Span::styled(format!("{}  {notes}", paper.id), theme::muted());
        let width = usize::from(text.width).saturating_sub(prefix.width());
        let line = Line::from(vec![
            prefix,
            Span::styled(truncate(&title, width), selection.title()),
        ]);
        frame.render_widget(line, text);
        return None;
    }

    let with_preview = slice.height == PREVIEW_CARD_HEIGHT;
    let top = u16::from(with_preview) * TEXT_TOP_PADDING;
    let image = if with_preview {
        let columns = Rect {
            width: THUMBNAIL_WIDTH,
            ..text
        };
        let preview_columns = THUMBNAIL_WIDTH + ROW_PADDING;
        text.x += preview_columns;
        text.width -= preview_columns;
        slice.region(columns, top..top + THUMBNAIL_HEIGHT)
    } else {
        None
    };

    let width = usize::from(text.width);
    let title_rows = usize::from(slice.height - top - SUPPLEMENTAL_ROWS).min(MAX_TITLE_ROWS);
    let mut lines: Vec<_> = wrapped_excerpt(&title, width, title_rows)
        .into_iter()
        .map(|row| Line::styled(row, selection.title()))
        .collect();

    let (byline, edition) = row::saved_publication_line(paper, width);
    let note = dashboard
        .note_summaries
        .get(&paper.id)
        .filter(|_| progress.is_some());

    let reserved = lines.len() + 1 + usize::from(note.is_some());
    let remaining = usize::from(slice.height - top) - reserved;
    let metadata = paper_metadata(paper, progress, dashboard, width, remaining, edition);

    if metadata.len() <= remaining {
        lines.push(byline);
    }
    let subject_rows = remaining
        .saturating_sub(metadata.len())
        .min(MAX_SUBJECT_ROWS);

    let mut subjects = String::new();
    let mut code_ranges = Vec::new();
    let mut seen = HashSet::new();
    for key in &paper.categories {
        let Some(tag) = BrowseTree::bundled().paper_tag(key) else {
            continue;
        };

        if !seen.insert(tag) {
            continue;
        }

        if !subjects.is_empty() {
            subjects.push_str(METADATA_SEPARATOR);
        }

        let start = subjects.len();
        subjects.push_str(tag);
        code_ranges.push(start..subjects.len());
    }

    if paper.categories.is_empty() {
        subjects.push_str(UNCATEGORIZED);
    }

    lines.extend(subject_excerpt(
        &subjects,
        &code_ranges,
        width,
        subject_rows,
        Style::new().fg(theme::METADATA),
    ));

    // Keep a separate edition above the link and progress at the bottom.
    let mut metadata = metadata.into_iter();
    let progress_line = note.and_then(|_| metadata.next());
    lines.extend(metadata);

    let note_row = top + lines.len() as u16;
    if let Some(progress_line) = progress_line {
        lines.push(Line::default());
        lines.push(progress_line);
    }

    slice.draw_lines(frame, text, top, lines);

    if let Some(note) = note {
        let label = row::note_link(note.words, width);
        hit.notes = slice.draw_note_link(frame, text, note_row, label);
    }

    image
}

fn paper_metadata(
    paper: &Paper,
    progress: Option<&ReadingProgress>,
    dashboard: &Dashboard,
    width: usize,
    remaining: usize,
    edition: Option<String>,
) -> Vec<Line<'static>> {
    let id = &paper.id;

    // Project cards retain their existing note excerpts.
    let note = dashboard
        .note_summaries
        .get(id)
        .filter(|_| progress.is_none())
        .map(|summary| &summary.excerpt);

    // In a short card, leave a row for subjects and fit the edition and note beside progress.
    let compact = remaining < MIN_ROWS_FOR_STACKED_METADATA;
    let edition_width = if compact && note.is_some() {
        width.saturating_sub(COMPACT_METADATA_SEPARATOR.len() + NOTE_INDICATOR.len())
    } else {
        width
    };
    let status_width = if compact && edition.is_some() {
        edition_width.saturating_sub(COMPACT_METADATA_SEPARATOR.len() + id.to_string().len())
    } else {
        edition_width
    };

    let mut lines = Vec::new();
    let mut status = if let Some(progress) = progress {
        let finished = dashboard.queue.is_finished(id);
        // A compact edition already separates the percentage from the edge.
        let progress_width = status_width.min(width.saturating_sub(row::METADATA_RIGHT_INSET));
        let status = row::progress_line(progress, finished, progress_width);

        if status.width() == 0 && status_width < width {
            let separate_width = width.saturating_sub(row::METADATA_RIGHT_INSET);
            let separate = row::progress_line(progress, finished, separate_width);
            if separate.width() > 0 {
                lines.push(separate);
            }
        }

        status
    } else {
        project_reading_status(dashboard, id, status_width)
    };

    if let Some(edition) = edition {
        let fits =
            status.width() + COMPACT_METADATA_SEPARATOR.len() + edition.len() <= edition_width;
        if !fits && status.width() > 0 && !compact {
            lines.push(status);
            status = Line::default();
        }

        let fits_alone = status.width() == 0 && edition.len() <= edition_width;
        let label = if fits || fits_alone {
            edition
        } else {
            id.to_string()
        };
        append_status(&mut status, Span::styled(label, theme::muted()), width);
    }

    if let Some(text) = note {
        let available = remaining.saturating_sub(lines.len() + usize::from(status.width() > 0));
        if available >= MIN_ROWS_FOR_SUBJECT_AND_NOTE {
            if status.width() > 0 {
                lines.push(status);
            }
            lines.push(row::note_excerpt(
                "Notes  ",
                paper,
                text.trim_start_matches(['>', ' ']),
                width,
            ));
            return lines;
        }

        append_status(
            &mut status,
            Span::styled(NOTE_INDICATOR, theme::muted()),
            width,
        );
    }

    if status.width() > 0 {
        lines.push(status);
    }

    lines
}

fn project_reading_status(dashboard: &Dashboard, id: &PaperId, width: usize) -> Line<'static> {
    let mut status = Line::default();
    if dashboard.queue.is_finished(id) && FINISHED_LABEL.len() <= width {
        status.push_span(Span::styled(
            FINISHED_LABEL,
            Style::new().fg(theme::GREEN).bold(),
        ));
    }

    if let Some(page) = dashboard.resume_page(id) {
        let progress = format!("Last read p. {page}");
        let separator = if status.width() == 0 {
            0
        } else {
            COMPACT_METADATA_SEPARATOR.len()
        };
        let label = if status.width() + separator + progress.len() <= width {
            progress
        } else {
            format!("p. {page}")
        };
        let style = Style::new().fg(theme::METADATA);
        if label.len() <= width {
            append_status(&mut status, Span::styled(label, style), width);
        }
    }

    status
}

fn append_status(line: &mut Line<'static>, field: Span<'static>, width: usize) {
    if line.width() == 0 {
        line.push_span(field);
    } else if line.width() + COMPACT_METADATA_SEPARATOR.len() + field.width() <= width {
        line.push_span(Span::styled(COMPACT_METADATA_SEPARATOR, theme::muted()));
        line.push_span(field);
    }
}

fn categories(paper: &Paper) -> impl Iterator<Item = &str> {
    let uncategorized = paper.categories.is_empty().then_some(UNCATEGORIZED);

    paper
        .categories
        .iter()
        .map(String::as_str)
        .chain(uncategorized)
}
