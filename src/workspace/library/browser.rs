use std::{
    cell::{Cell, RefCell},
    collections::{BTreeSet, HashMap, HashSet},
    ops::Range,
    sync::Arc,
};

use crossterm::event::{KeyCode, MouseEvent};
use ratatui::{
    Frame,
    layout::{Alignment, Margin, Position, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{Paragraph, Wrap},
};

use serde::{Deserialize, Serialize};

use crate::{
    library::{ReadingPosition, SavedPaper, SavedPapers, UNCATEGORIZED},
    math::render_prose,
    paper::{Paper, PaperId},
    scrollbar::{ListPosition, ListRows, ListScroll, Scroll, clamp_selection},
    taxonomy::Taxonomy,
    theme,
    workspace::{
        input::{is_list_navigation, move_list_selection},
        pdf_loading::{PdfLoading, Surface},
        queue::IN_READING_QUEUE,
        text::wrapped_excerpt,
    },
};

use super::{
    Dashboard, METADATA_SEPARATOR, row,
    thumbnails::{Status, Thumbnails},
};

const THUMBNAIL_WIDTH: u16 = 12;
const THUMBNAIL_HEIGHT: u16 = 5;
const MIN_TITLE_WIDTH_WITH_PREVIEW: u16 = 12;
const ROW_PADDING: u16 = 2;
const TEXT_TOP_PADDING: u16 = 1;
const MIN_PREVIEW_ROW_WIDTH: u16 =
    4 * ROW_PADDING + row::CONTENT_INSET + THUMBNAIL_WIDTH + MIN_TITLE_WIDTH_WITH_PREVIEW;
const PROJECT_ROW_GAP: u16 = 1;
const COMPACT_HEIGHT: u16 = 3;
const SAVED_CARD_HEIGHT: u16 = THUMBNAIL_HEIGHT + 2 * TEXT_TOP_PADDING;
const SAVED_COMPACT_HEIGHT: u16 = 4;
const COMPACT_BODY_FOR_TWO_TITLES: u16 = 2 * SAVED_COMPACT_HEIGHT;
const MAX_TITLE_ROWS: usize = 2;
const MAX_SUBJECT_ROWS: usize = 2;
const PAPER_SELECTION_BAR: &str = "▌";
const MIN_PREVIEW_BODY_HEIGHT: u16 = 2 * COMPACT_HEIGHT + 1;

#[derive(Default)]
pub(in crate::workspace) struct Browser {
    rows: Vec<SearchRow>,
    indices: Vec<usize>,
    ids: Arc<[PaperId]>,
    subjects: Vec<String>,
    filters: Filters,
    selected: usize,
    visible_rows: Cell<usize>,
    hits: RefCell<Vec<(Rect, usize)>>,
    scroll: RefCell<ListScroll>,
}

pub(in crate::workspace) enum Cards<'a> {
    Saved(Option<&'a mut Thumbnails>),
    Project(Option<&'a mut Thumbnails>),
}

struct SearchRow {
    index: usize,
    fields: Vec<String>,
}

#[derive(Clone, Default, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Filters {
    pub(super) subject: Option<String>,
    pub(super) query: String,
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
            let matches_subject = self
                .filters
                .subject
                .as_deref()
                .is_none_or(|subject| categories(paper).any(|tag| tag == subject));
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
        for &(area, index) in self.hits.get_mut().iter() {
            if area.contains(point) {
                self.selected = index;
                return;
            }
        }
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
        focused: bool,
        cards: Cards<'_>,
        loading: &PdfLoading,
    ) {
        if area.is_empty() || self.indices.is_empty() {
            self.clear_hits();
            return;
        }

        let saved = dashboard.saved();
        let is_saved = matches!(cards, Cards::Saved(_));
        let mut thumbnails = match cards {
            Cards::Saved(thumbnails) | Cards::Project(thumbnails) => thumbnails,
        };
        let rows = CardRows::new(area, is_saved);
        let heights = ListRows::with_trailing_gap(
            std::iter::repeat_n(usize::from(rows.height + rows.gap), self.indices.len()),
            area.height,
            usize::from(rows.gap),
        )
        .with_clipped_records();
        let mut scroll = self.scroll.borrow_mut();
        let window = scroll.visible(&heights, Some(self.selected));
        let body = CardRows::padded_body(area, &heights);
        self.visible_rows.set(window.len());

        let mut hits = self.hits.borrow_mut();
        hits.clear();

        for index in window.clone() {
            let entry = &saved.entries()[self.indices[index]];
            let (area, visible) = scroll.clip_record(&heights, body, window.start, index);
            let start = visible.start as u16;
            let end = (visible.end as u16).min(rows.height);
            if start >= end {
                continue;
            }
            let row = Rect {
                height: end - start,
                ..area
            };

            let slice = row::Slice::new(row, rows.height, start..end);
            let focus = row::Focus {
                selected: index == self.selected,
                focused,
            };
            if is_saved {
                draw_saved_card(
                    frame,
                    slice,
                    &entry.paper,
                    dashboard,
                    focus,
                    thumbnails.as_deref_mut(),
                    loading,
                );
            } else {
                draw_project_row(
                    frame,
                    slice,
                    entry,
                    dashboard.queue.is_finished(&entry.paper.id),
                    focus,
                    thumbnails.as_deref_mut(),
                    loading,
                );
            }
            hits.push((row, index));
        }

        scroll.draw(frame, area, heights, window.start, focused);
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

struct CardRows {
    height: u16,
    gap: u16,
}

impl CardRows {
    fn new(area: Rect, saved: bool) -> Self {
        if area.height >= MIN_PREVIEW_BODY_HEIGHT && area.width >= MIN_PREVIEW_ROW_WIDTH {
            return Self {
                height: if saved {
                    SAVED_CARD_HEIGHT
                } else {
                    THUMBNAIL_HEIGHT
                },
                gap: if saved { 0 } else { PROJECT_ROW_GAP },
            };
        }

        let height = if saved && area.height >= COMPACT_BODY_FOR_TWO_TITLES {
            SAVED_COMPACT_HEIGHT
        } else if area.height >= COMPACT_HEIGHT {
            COMPACT_HEIGHT
        } else {
            1
        };
        Self { height, gap: 0 }
    }

    fn padded_body(area: Rect, heights: &ListRows) -> Rect {
        let padded = if area.width > ROW_PADDING * 2 {
            area.inner(Margin::new(ROW_PADDING, 0))
        } else {
            area
        };

        padded.intersection(heights.body(area))
    }
}

fn draw_saved_card(
    frame: &mut Frame,
    slice: row::Slice,
    paper: &Paper,
    dashboard: &Dashboard,
    focus: row::Focus,
    thumbnails: Option<&mut Thumbnails>,
    loading: &PdfLoading,
) {
    let area = slice.area;
    if focus.selected {
        frame
            .buffer_mut()
            .set_style(area, Style::new().bg(theme::SELECTION));
        let rail = Rect { width: 1, ..area };
        for line in rail.rows() {
            frame.render_widget(
                Line::styled(PAPER_SELECTION_BAR, Style::new().fg(theme::ACCENT)),
                line,
            );
        }
    }

    let inset = row::CONTENT_INSET.min(area.width.saturating_sub(1));
    let mut text = Rect::new(area.x + inset, area.y, area.width - inset, area.height);
    let title = render_prose(&paper.title);

    if slice.height == 1 {
        let line = format!("{}  {title}", paper.id);
        let excerpt = wrapped_excerpt(&line, usize::from(text.width), 1);
        if let Some(line) = excerpt.into_iter().next() {
            frame.render_widget(
                Line::styled(line, Style::new().fg(theme::TEXT).bold()),
                text,
            );
        }
        return;
    }

    let with_preview = slice.height == SAVED_CARD_HEIGHT;
    let top = u16::from(with_preview) * TEXT_TOP_PADDING;
    if with_preview {
        let columns = Rect {
            width: THUMBNAIL_WIDTH,
            ..text
        };
        if let Some((area, rows)) = slice.region(columns, top..top + THUMBNAIL_HEIGHT) {
            draw_thumbnail(frame, area, rows, &paper.id, thumbnails, loading);
        }

        let preview_columns = THUMBNAIL_WIDTH + ROW_PADDING;
        text.x += preview_columns;
        text.width -= preview_columns;
    }

    let width = usize::from(text.width);
    let title_rows = usize::from(slice.height - top - 2).min(MAX_TITLE_ROWS);
    let mut lines: Vec<_> = wrapped_excerpt(&title, width, title_rows)
        .into_iter()
        .map(|row| Line::styled(row, Style::new().fg(theme::TEXT).bold()))
        .collect();

    let remaining = usize::from(slice.height - top).saturating_sub(lines.len());
    let metadata = saved_metadata(paper, dashboard, width, remaining >= 3);
    let subject_rows = remaining
        .saturating_sub(metadata.len())
        .min(MAX_SUBJECT_ROWS);
    let subjects = categories(paper)
        .map(|code| Taxonomy::bundled().subject_label(code))
        .collect::<Vec<_>>()
        .join(METADATA_SEPARATOR);
    lines.extend(
        wrapped_excerpt(&subjects, width, subject_rows)
            .into_iter()
            .map(|row| Line::styled(row, Style::new().fg(theme::BROWSE_METADATA))),
    );
    lines.extend(metadata);

    let end = top + lines.len() as u16;
    if let Some((area, visible)) = slice.region(text, top..end) {
        let visible = lines.drain(usize::from(visible.start)..usize::from(visible.end));
        frame.render_widget(Paragraph::new(visible.collect::<Vec<_>>()), area);
    }
}

fn saved_metadata(
    paper: &Paper,
    dashboard: &Dashboard,
    width: usize,
    can_stack: bool,
) -> Vec<Line<'static>> {
    let id = &paper.id;
    let mut metadata = Line::default();
    let queue = &dashboard.queue;
    if queue.contains(id) {
        metadata.push_span(Span::styled(IN_READING_QUEUE, theme::pane_title(true)));
    } else if queue.is_finished(id) {
        metadata.push_span(Span::styled("Finished", theme::muted()));
    }

    let position = dashboard.position(id);
    if position != ReadingPosition::default() {
        if metadata.width() > 0 {
            metadata.push_span(Span::styled(METADATA_SEPARATOR, theme::muted()));
        }
        metadata.push_span(Span::styled(
            format!("Last read p. {}", position.page),
            theme::pane_title(true),
        ));
    }

    let arxiv = format!("arXiv {id}");
    if metadata.width() == 0 {
        metadata.push_span(Span::styled(arxiv, theme::muted()));
    } else if metadata.width() + METADATA_SEPARATOR.len() + Line::raw(&arxiv).width() <= width {
        metadata.push_span(Span::styled(METADATA_SEPARATOR, theme::muted()));
        metadata.push_span(Span::styled(arxiv, theme::muted()));
    } else if can_stack {
        return vec![metadata, Line::styled(arxiv, theme::muted())];
    }

    vec![metadata]
}

fn draw_project_row(
    frame: &mut Frame,
    slice: row::Slice,
    entry: &SavedPaper,
    finished: bool,
    focus: row::Focus,
    thumbnails: Option<&mut Thumbnails>,
    loading: &PdfLoading,
) {
    let (content, title_style) = row::prepare(frame, slice.area, focus);

    let paper = &entry.paper;
    let title = render_prose(&paper.title);
    let title = if finished {
        format!("Finished   {title}")
    } else {
        title.into_owned()
    };
    if slice.height == 1 {
        let line = format!("{}  {title}", paper.id);
        frame.render_widget(Line::styled(line, title_style), content);
        return;
    }

    let preview = if slice.height > COMPACT_HEIGHT && content.width >= THUMBNAIL_WIDTH + ROW_PADDING
    {
        let columns = Rect {
            width: THUMBNAIL_WIDTH,
            ..content
        };
        if let Some((area, rows)) = slice.region(columns, 0..THUMBNAIL_HEIGHT) {
            draw_thumbnail(frame, area, rows, &paper.id, thumbnails, loading);
        }
        THUMBNAIL_WIDTH + ROW_PADDING
    } else {
        0
    };
    let text = Rect {
        x: content.x + preview,
        width: content.width - preview,
        ..content
    };
    let title_height = if preview > 0 { 2 } else { 1 };
    let metadata_start = TEXT_TOP_PADDING + title_height;
    if let Some((area, lines)) = slice.region(text, TEXT_TOP_PADDING..metadata_start) {
        frame.render_widget(
            Paragraph::new(title)
                .style(title_style)
                .wrap(Wrap { trim: true })
                .scroll((lines.start, 0)),
            area,
        );
    }

    let Some((metadata_area, visible)) = slice.region(text, metadata_start..slice.height) else {
        return;
    };
    let metadata_color = if focus.selected {
        theme::TEXT
    } else {
        theme::MUTED
    };
    let labels = categories(paper)
        .map(|code| Taxonomy::bundled().subject_label(code))
        .collect::<Vec<_>>()
        .join(", ");
    let metadata = format!("{}   {labels}", paper.id);
    let lines = wrapped_excerpt(
        &metadata,
        usize::from(metadata_area.width),
        usize::from(slice.height - metadata_start),
    )
    .into_iter()
    .skip(usize::from(visible.start))
    .take(visible.len())
    .map(Line::raw)
    .collect::<Vec<_>>();
    frame.render_widget(
        Paragraph::new(lines).style(Style::new().fg(metadata_color)),
        metadata_area,
    );
}

fn draw_thumbnail(
    frame: &mut Frame,
    area: Rect,
    rows: Range<u16>,
    id: &PaperId,
    thumbnails: Option<&mut Thumbnails>,
    loading: &PdfLoading,
) {
    let Some(thumbnails) = thumbnails else {
        return;
    };

    let bounds = Rect {
        height: THUMBNAIL_HEIGHT,
        ..area
    };
    let status = thumbnails.draw(frame, bounds, rows.clone(), id);
    let center = THUMBNAIL_HEIGHT / 2;
    if !rows.contains(&center) {
        return;
    }
    let middle = Rect::new(area.x, area.y + center - rows.start, area.width, 1);
    let label = match status {
        Status::Ready => return,
        Status::Loading { active: true } => {
            loading.draw(frame, middle, Surface::Library, id, None);
            return;
        }
        Status::Loading { active: false } => return,
        Status::Unavailable => "No preview",
    };

    frame.render_widget(
        Line::styled(label, theme::muted()).alignment(Alignment::Center),
        middle,
    );
}

fn categories(paper: &Paper) -> impl Iterator<Item = &str> {
    let uncategorized = paper.categories.is_empty().then_some(UNCATEGORIZED);

    paper
        .categories
        .iter()
        .map(String::as_str)
        .chain(uncategorized)
}
