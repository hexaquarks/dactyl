use std::{
    cell::{Cell, RefCell},
    collections::BTreeSet,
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
    scrollbar::{ListRows, ListScroll, Scroll, clamp_selection},
    taxonomy::Taxonomy,
    theme,
    workspace::{
        input::move_list_selection,
        pdf_loading::{PdfLoading, Surface},
        text::wrapped_excerpt,
    },
};

use super::thumbnails::{Status, Thumbnails};

const THUMBNAIL_WIDTH: u16 = 12;
const THUMBNAIL_HEIGHT: u16 = 5;
const MIN_TITLE_WIDTH_WITH_PREVIEW: u16 = 12;
const ROW_PADDING: u16 = 2;
const CARD_CONTENT_INSET: u16 = 4;
const POINTER_INSET: u16 = 1;
const TEXT_TOP_PADDING: u16 = 1;
const MIN_PREVIEW_ROW_WIDTH: u16 =
    4 * ROW_PADDING + CARD_CONTENT_INSET + THUMBNAIL_WIDTH + MIN_TITLE_WIDTH_WITH_PREVIEW;
const ROW_GAP: u16 = 1;
const COMPACT_HEIGHT: u16 = 3;
const MIN_PREVIEW_BODY_HEIGHT: u16 = 2 * COMPACT_HEIGHT + 1;

#[derive(Default)]
pub(super) struct Browser {
    indices: Vec<usize>,
    subjects: Vec<String>,
    subject: Option<String>,
    selected: usize,
    visible_rows: Cell<usize>,
    hits: RefCell<Vec<(Rect, usize)>>,
    scroll: RefCell<ListScroll>,
}

impl Browser {
    pub(super) fn subjects(&self) -> &[String] {
        &self.subjects
    }

    pub(super) fn subject(&self) -> Option<&str> {
        self.subject.as_deref()
    }

    pub(super) fn filter(&mut self, subject: Option<String>, saved: &SavedPapers) {
        if self.subject == subject {
            return;
        }

        self.subject = subject;
        self.selected = 0;
        *self.scroll.get_mut() = ListScroll::default();
        self.reindex(saved, None);
    }

    pub(super) fn refresh(&mut self, saved: &SavedPapers, previous: Option<&PaperId>) {
        let subjects: BTreeSet<_> = saved
            .entries()
            .iter()
            .flat_map(|entry| categories(&entry.paper))
            .collect();
        self.subjects = subjects.into_iter().map(str::to_owned).collect();

        if self
            .subject
            .as_ref()
            .is_some_and(|subject| !self.subjects.contains(subject))
        {
            self.subject = None;
        }

        self.reindex(saved, previous);
    }

    fn reindex(&mut self, saved: &SavedPapers, previous: Option<&PaperId>) {
        self.indices.clear();

        for (index, entry) in saved.entries().iter().enumerate() {
            if self
                .subject
                .as_deref()
                .is_none_or(|subject| categories(&entry.paper).any(|tag| tag == subject))
            {
                self.indices.push(index);
                if previous == Some(&entry.paper.id) {
                    self.selected = self.indices.len() - 1;
                }
            }
        }

        self.selected = self.selected.min(self.indices.len().saturating_sub(1));
        self.clear_hits();
    }

    pub(super) fn selected<'a>(&self, saved: &'a SavedPapers) -> Option<&'a Paper> {
        let index = *self.indices.get(self.selected)?;
        Some(&saved.entries()[index].paper)
    }

    pub(super) fn handle_key(&mut self, key: KeyCode) {
        self.selected = move_list_selection(
            key,
            self.selected,
            self.indices.len(),
            self.visible_rows.get(),
        );
    }

    pub(super) fn select_at(&mut self, point: Position) {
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

    pub(super) fn scroll_mouse(&mut self, mouse: MouseEvent) -> bool {
        match self.scroll.get_mut().mouse(mouse) {
            Some(Scroll::To(window)) => self.selected = clamp_selection(self.selected, &window),
            Some(Scroll::Consumed) => {}
            None => return false,
        }

        true
    }

    pub(super) fn clear_hits(&self) {
        self.hits.borrow_mut().clear();
        let mut scroll = self.scroll.borrow_mut();
        scroll.clear_geometry();
        scroll.cancel_drag();
    }

    pub(super) fn draw(
        &self,
        frame: &mut Frame,
        area: Rect,
        saved: &SavedPapers,
        focused: bool,
        mut thumbnails: Option<&mut Thumbnails>,
        loading: &PdfLoading,
    ) {
        if area.is_empty() || self.indices.is_empty() {
            self.clear_hits();
            return;
        }

        let rows = CardRows::new(area);
        let heights = ListRows::with_trailing_gap(
            std::iter::repeat_n(usize::from(rows.height + rows.gap), self.indices.len()),
            area.height,
            usize::from(rows.gap),
        );
        let mut scroll = self.scroll.borrow_mut();
        let window = scroll.visible(&heights, Some(self.selected));
        let body = CardRows::padded_body(area, &heights);
        self.visible_rows.set(window.len());

        let mut hits = self.hits.borrow_mut();
        hits.clear();

        for (slot, index) in window.clone().enumerate() {
            let entry = &saved.entries()[self.indices[index]];
            let row = rows.at(body, slot);

            draw_row(
                frame,
                row,
                entry,
                index == self.selected,
                focused,
                thumbnails.as_deref_mut(),
                loading,
            );
            hits.push((row, index));
        }

        scroll.draw(frame, area, heights, window.start, focused);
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

    fn at(&self, body: Rect, slot: usize) -> Rect {
        Rect {
            y: body.y + slot as u16 * (self.height + self.gap),
            height: self.height,
            ..body
        }
    }
}

fn draw_row(
    frame: &mut Frame,
    area: Rect,
    entry: &SavedPaper,
    selected: bool,
    focused: bool,
    thumbnails: Option<&mut Thumbnails>,
    loading: &PdfLoading,
) {
    let active = selected && focused;
    let background = if selected {
        theme::SELECTION
    } else {
        theme::BACKGROUND
    };
    frame
        .buffer_mut()
        .set_style(area, Style::new().bg(background));

    let padded = area.width > CARD_CONTENT_INSET + ROW_PADDING;
    let left_padding = if padded {
        CARD_CONTENT_INSET
    } else {
        u16::from(area.width > 1)
    };
    let right_padding = if padded { ROW_PADDING } else { 0 };
    let content = Rect::new(
        area.x + left_padding,
        area.y,
        area.width - left_padding - right_padding,
        area.height,
    );

    if selected && left_padding > 0 {
        let x = area.x + u16::from(padded) * POINTER_INSET;
        let y = area.y + (area.height - 1) / 2;
        let marker = Rect::new(x, y, 1, 1);
        frame.render_widget(
            Line::styled(theme::LIST_POINTER, theme::pane_title(active).bold()),
            marker,
        );
    }

    let paper = &entry.paper;
    let title = render_prose(&paper.title);
    let title_style = if active {
        Style::new().fg(theme::ACCENT).bold()
    } else {
        Style::new().fg(theme::TEXT).bold()
    };

    if content.height == 1 {
        let line = format!("{}  {title}", paper.id);
        frame.render_widget(Line::styled(line, title_style), content);
        return;
    }

    let preview =
        if content.height > COMPACT_HEIGHT && content.width >= THUMBNAIL_WIDTH + ROW_PADDING {
            let bounds = Rect::new(content.x, content.y, THUMBNAIL_WIDTH, THUMBNAIL_HEIGHT);
            draw_thumbnail(frame, bounds, &paper.id, thumbnails, loading);
            bounds.width + ROW_PADDING
        } else {
            0
        };
    let text = Rect::new(
        content.x + preview,
        content.y + TEXT_TOP_PADDING,
        content.width - preview,
        content.height - TEXT_TOP_PADDING,
    );
    let title_height = if preview > 0 { 2 } else { 1 };
    let title_area = Rect {
        height: title_height,
        ..text
    };
    frame.render_widget(
        Paragraph::new(title)
            .style(title_style)
            .wrap(Wrap { trim: true }),
        title_area,
    );

    let metadata_area = Rect {
        y: text.y + title_height,
        height: text.height - title_height,
        ..text
    };
    let metadata_color = if selected { theme::TEXT } else { theme::MUTED };
    let labels = categories(paper)
        .map(|code| Taxonomy::bundled().subject_label(code))
        .collect::<Vec<_>>()
        .join(", ");
    let metadata = format!("{}   {labels}", paper.id);
    let lines = wrapped_excerpt(
        &metadata,
        usize::from(metadata_area.width),
        usize::from(metadata_area.height),
    )
    .into_iter()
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
    id: &PaperId,
    thumbnails: Option<&mut Thumbnails>,
    loading: &PdfLoading,
) {
    let Some(thumbnails) = thumbnails else {
        return;
    };

    let label = match thumbnails.draw(frame, area, id) {
        Status::Ready => return,
        Status::Loading { active: true } => {
            loading.draw(frame, area, Surface::Library, id, None);
            return;
        }
        Status::Loading { active: false } => return,
        Status::Unavailable => "No preview",
    };

    let middle = Rect::new(area.x, area.y + area.height / 2, area.width, 1);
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
