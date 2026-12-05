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
    text::Line,
    widgets::{Paragraph, Wrap},
};

use crate::{
    library::{SavedPaper, SavedPapers, UNCATEGORIZED},
    math::render_prose,
    paper::{Paper, PaperId},
    scrollbar::{ListPosition, ListRows, ListScroll, Scroll, clamp_selection},
    taxonomy::Taxonomy,
    theme,
    workspace::{
        input::{is_list_navigation, move_list_selection},
        pdf_loading::{PdfLoading, Surface},
        text::wrapped_excerpt,
    },
};

use super::{
    Dashboard, row,
    thumbnails::{Status, Thumbnails},
};

const THUMBNAIL_WIDTH: u16 = 12;
const THUMBNAIL_HEIGHT: u16 = 5;
const MIN_TITLE_WIDTH_WITH_PREVIEW: u16 = 12;
const ROW_PADDING: u16 = 2;
const TEXT_TOP_PADDING: u16 = 1;
const MIN_PREVIEW_ROW_WIDTH: u16 =
    4 * ROW_PADDING + row::CONTENT_INSET + THUMBNAIL_WIDTH + MIN_TITLE_WIDTH_WITH_PREVIEW;
const ROW_GAP: u16 = 1;
const COMPACT_HEIGHT: u16 = 3;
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

struct SearchRow {
    index: usize,
    fields: Vec<String>,
}

#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct Filters {
    pub(super) subject: Option<String>,
    pub(super) query: String,
}

#[derive(Clone, Default)]
pub(in crate::workspace) struct Origin {
    filters: Filters,
    cursor: Cursor,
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
        mut thumbnails: Option<&mut Thumbnails>,
        loading: &PdfLoading,
    ) {
        if area.is_empty() || self.indices.is_empty() {
            self.clear_hits();
            return;
        }

        let saved = dashboard.saved();
        let rows = CardRows::new(area);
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

            draw_row(
                frame,
                row::Slice::new(row, rows.height, start..end),
                entry,
                dashboard.queue.is_finished(&entry.paper.id),
                row::Focus {
                    selected: index == self.selected,
                    focused,
                },
                thumbnails.as_deref_mut(),
                loading,
            );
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
    fn new(area: Rect) -> Self {
        if area.height >= MIN_PREVIEW_BODY_HEIGHT && area.width >= MIN_PREVIEW_ROW_WIDTH {
            Self {
                height: THUMBNAIL_HEIGHT,
                gap: ROW_GAP,
            }
        } else if area.height >= COMPACT_HEIGHT {
            Self {
                height: COMPACT_HEIGHT,
                gap: 0,
            }
        } else {
            Self { height: 1, gap: 0 }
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
}

fn draw_row(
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
