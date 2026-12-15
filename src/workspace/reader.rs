// Preview controls adapted from Texo 0.4.0 workspace_view.rs and pdf_toolbar.rs. See LICENSE.

use std::{cell::RefCell, io};

use crossterm::event::KeyCode;
use uuid::Uuid;

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Margin, Position, Rect},
    style::{Style, Stylize},
    text::{Line, Span},
    widgets::{Paragraph, Wrap},
};

use crate::library::ReadingPosition;
use crate::math::render_prose;
use crate::page_graphics::{GraphicsStatus, PageGraphics};
use crate::paper::Paper;
use crate::paper_source::PaperSource;
use crate::pdf::PdfDocument;
use crate::projects::ProjectId;
use crate::theme;

use super::library::{Dashboard, SAVED_STATUS};
use super::pdf_loading::{PdfLoading, Surface};
use super::sidebar::Destination;
use super::view::draw_empty_state;

const MIN_COMPACT_PDF_ROWS: u16 = 3;
const MIN_PDF_ROWS_WITH_HEADER_SPACING: u16 = 6;
const HEADER_GAP_ROWS: u16 = 1;
const PAGE_INDICATOR_ROWS: u16 = 1;
const MAX_TITLE_ROWS: u16 = 2;
const CONTROL_GAP: u16 = 1;
const SHORTCUT_PADDING_COLUMNS: u16 = 4;
const BOOKMARKED: &str = "Bookmarked";

pub(super) struct ReaderPresentation {
    pub(super) focused: bool,
    pub(super) stacked_above_chat: bool,
}

pub(super) struct Reader {
    pub paper: Paper,
    pub position: ReadingPosition,
    pub last_presented_request: ReadingPosition,
    pub(super) focus_notes_on_open: bool,
    pub(super) opened_at: Option<time::OffsetDateTime>,
    state: LoadState,
    purpose: ReaderPurpose,
    toolbar_keys: RefCell<Vec<(Rect, KeyCode)>>,
}

#[derive(Clone, Copy)]
pub(super) struct EvidenceTarget {
    pub(super) project: ProjectId,
    pub(super) question: Uuid,
}

enum ReaderPurpose {
    Reading,
    Pinned(PaperSource),
    Evidence(EvidenceTarget),
}

enum LoadState {
    Loading { downloading: bool },
    Ready(PdfDocument),
    Failed(String),
}

pub(super) enum Action {
    Save,
    Retry,
}

impl Reader {
    pub(super) fn new(paper: Paper) -> Self {
        Self {
            paper,
            toolbar_keys: RefCell::default(),
            state: LoadState::Loading { downloading: false },
            purpose: ReaderPurpose::Reading,
            position: ReadingPosition::default(),
            last_presented_request: ReadingPosition::default(),
            opened_at: None,
            focus_notes_on_open: false,
        }
    }

    pub(super) fn for_source(source: PaperSource) -> Self {
        let mut reader = Self::new(source.opening_paper());
        reader.purpose = ReaderPurpose::Pinned(source);
        reader
    }

    pub(super) fn for_evidence(paper: Paper, target: EvidenceTarget) -> Self {
        let mut reader = Self::new(paper);
        reader.purpose = ReaderPurpose::Evidence(target);
        reader
    }

    pub(super) fn tracks_reading_position(&self) -> bool {
        matches!(self.purpose, ReaderPurpose::Reading)
    }

    pub(super) fn evidence_target(&self) -> Option<EvidenceTarget> {
        if let ReaderPurpose::Evidence(target) = self.purpose {
            Some(target)
        } else {
            None
        }
    }

    pub(super) fn is_loading(&self) -> bool {
        matches!(self.state, LoadState::Loading { .. })
    }

    pub(super) fn begin_retry(&mut self) {
        self.state = LoadState::Loading { downloading: false };
    }

    pub(super) fn set_downloading(&mut self, started: bool) -> bool {
        let LoadState::Loading { downloading } = &mut self.state else {
            return false;
        };

        let changed = *downloading != started;
        *downloading = started;
        changed
    }

    pub(super) fn finish_open(&mut self, result: io::Result<PdfDocument>, resume: ReadingPosition) {
        let result = match &self.purpose {
            ReaderPurpose::Pinned(source) => result
                .map_err(|error| io::Error::new(error.kind(), format!("{source}: {error}")))
                .and_then(|document| {
                    let page = source.page_in(&document)?;
                    let position = ReadingPosition {
                        page: page.get(),
                        ..ReadingPosition::default()
                    };
                    Ok((document, position))
                }),
            _ => result.map(|document| (document, resume)),
        };

        self.state = match result {
            Ok((document, resume)) => {
                self.opened_at = Some(time::OffsetDateTime::now_utc());
                self.position = ReadingPosition {
                    page: resume.page.clamp(1, document.page_count()),
                    ..resume
                };
                self.last_presented_request = self.position;

                LoadState::Ready(document)
            }
            Err(error) => LoadState::Failed(error.to_string()),
        };
    }

    pub(super) fn document(&self) -> Option<&PdfDocument> {
        match &self.state {
            LoadState::Ready(document) => Some(document),
            _ => None,
        }
    }

    pub(super) fn can_retry(&self) -> bool {
        matches!(self.state, LoadState::Failed(_))
    }

    pub(super) fn handle_key(
        &mut self,
        key: KeyCode,
        graphics: &mut PageGraphics,
    ) -> Option<Action> {
        if key == KeyCode::Char('r') && self.can_retry() {
            return Some(Action::Retry);
        }

        let document = self.document()?;
        let previous = self.position;
        let page_count = document.page_count();

        match key {
            KeyCode::Char('+' | '=' | '-') => {
                self.position = graphics.zoom(document, previous, key != KeyCode::Char('-'));
            }
            KeyCode::Char('0') => {
                graphics.fit_page(document, previous.page);
                self.position = ReadingPosition {
                    page: previous.page,
                    ..ReadingPosition::default()
                };
            }
            KeyCode::Char('[') => graphics.pan(previous.page, false),
            KeyCode::Char(']') => graphics.pan(previous.page, true),
            KeyCode::Char('s') => return Some(Action::Save),
            KeyCode::Char('r') => graphics.retry(),
            KeyCode::Left | KeyCode::PageUp | KeyCode::Char('h') if previous.page > 1 => {
                self.turn_to_page(previous.page - 1, graphics);
            }
            KeyCode::Right | KeyCode::PageDown | KeyCode::Char('l')
                if previous.page < page_count =>
            {
                self.turn_to_page(previous.page + 1, graphics);
            }
            KeyCode::Down | KeyCode::Up | KeyCode::Char('j' | 'k') => {
                let rows = if matches!(key, KeyCode::Down | KeyCode::Char('j')) {
                    1
                } else {
                    -1
                };
                self.position = graphics.scroll(previous, rows);
            }
            _ => {}
        }

        None
    }

    pub(super) fn turn_to_page(&mut self, page: usize, graphics: &mut PageGraphics) {
        graphics.reset_pan();
        self.position = ReadingPosition {
            page,
            ..ReadingPosition::default()
        };
    }

    pub(super) fn zoom_at(
        &mut self,
        graphics: &mut PageGraphics,
        point: Position,
        increase: bool,
    ) -> bool {
        let Some(document) = self.document() else {
            return false;
        };
        let Some(position) = graphics.zoom_at(document, point, increase) else {
            return false;
        };

        self.position = position;
        true
    }

    pub(super) fn minimum_compact_height(&self, dashboard: &Dashboard) -> u16 {
        let header_rows = PAGE_INDICATOR_ROWS + MAX_TITLE_ROWS;
        header_rows + self.minimum_compact_body_height(dashboard)
    }

    fn minimum_compact_body_height(&self, dashboard: &Dashboard) -> u16 {
        let notice_rows = u16::from(dashboard.write_error(&self.paper.id).is_some());
        MIN_COMPACT_PDF_ROWS + notice_rows
    }

    pub(super) fn draw(
        &self,
        frame: &mut Frame,
        area: Rect,
        presentation: ReaderPresentation,
        dashboard: &Dashboard,
        graphics: &mut PageGraphics,
        loading: &PdfLoading,
    ) {
        self.toolbar_keys.borrow_mut().clear();
        if area.is_empty() {
            return;
        }

        // Shrink the gutters in very narrow panes so the heading still has a cell.
        let padding = theme::PANEL_PADDING.min(area.width.saturating_sub(1) / 2);
        let padded = area.inner(Margin::new(padding, 0));
        let details_rows = u16::from(area.height > 1);
        let title = Paragraph::new(render_prose(&self.paper.title))
            .style(theme::title(presentation.focused))
            .centered()
            .wrap(Wrap { trim: true });

        // At the shortest split, give the PDF its third row before wrapping the title.
        let body_rows = if presentation.stacked_above_chat {
            self.minimum_compact_body_height(dashboard)
        } else {
            1
        };
        let title_capacity = area.height.saturating_sub(details_rows + body_rows);
        let title_rows = title
            .line_count(padded.width)
            .min(usize::from(MAX_TITLE_ROWS)) as u16;
        let title_rows = title_rows.min(title_capacity);

        let notice_rows = u16::from(dashboard.write_error(&self.paper.id).is_some());
        let pdf_rows = area
            .height
            .saturating_sub(title_rows + details_rows + notice_rows);
        let has_spacing_room = pdf_rows >= MIN_PDF_ROWS_WITH_HEADER_SPACING + 2 * HEADER_GAP_ROWS;
        let gap_rows = if title_rows > 0 && details_rows > 0 && has_spacing_room {
            HEADER_GAP_ROWS
        } else {
            0
        };

        let [heading, _, details, _, body] = Layout::vertical([
            Constraint::Length(title_rows),
            Constraint::Length(gap_rows),
            Constraint::Length(details_rows),
            Constraint::Length(gap_rows),
            Constraint::Fill(1),
        ])
        .areas(area);

        frame.render_widget(title, heading.inner(Margin::new(padding, 0)));

        let status = match &self.state {
            LoadState::Loading { downloading } => {
                graphics.clear();
                let message = if *downloading {
                    "Downloading PDF…"
                } else {
                    "Opening PDF…"
                };
                if !graphics.is_occluded() {
                    loading.draw(frame, body, Surface::Reader, &self.paper.id, Some(message));
                }
                GraphicsStatus::Loading
            }
            LoadState::Ready(document) => {
                self.draw_page(frame, body, document, dashboard, graphics, loading)
            }
            LoadState::Failed(error) => {
                graphics.clear();
                if body.height == 1
                    && let ReaderPurpose::Pinned(source) = &self.purpose
                {
                    let location = format!("{} / page {}", source.paper().id, source.page());
                    draw_empty_state(frame, body, &location);
                } else {
                    draw_empty_state(frame, body, error);
                }
                GraphicsStatus::Failed
            }
        };

        self.draw_controls(frame, details, dashboard, graphics, status);
    }

    fn draw_controls(
        &self,
        frame: &mut Frame,
        area: Rect,
        dashboard: &Dashboard,
        graphics: &PageGraphics,
        status: GraphicsStatus,
    ) {
        let mut label = match (&status, self.document()) {
            (GraphicsStatus::Failed, _) => "PDF failed".to_owned(),
            (GraphicsStatus::Loading, _) => "PDF".to_owned(),
            (GraphicsStatus::Pdf, Some(document)) => {
                let page = graphics.displayed_position().unwrap_or(self.position).page;
                let count = document.page_count();
                match graphics.displayed_percent() {
                    Some(percent) => format!("Page {page} / {count}  {percent}%"),
                    None => format!("Page {page} / {count}"),
                }
            }
            (GraphicsStatus::Pdf, None) => return,
        };

        if area.is_empty() {
            return;
        }

        let save = match dashboard.save_status(&self.paper.id) {
            Some(SAVED_STATUS) => Some((BOOKMARKED, None)),
            Some(status) => Some((status, None)),
            None if self.document().is_some() => Some(("Bookmark", Some(KeyCode::Char('s')))),
            None => None,
        };
        let retry = (self.can_retry() || graphics.can_retry())
            .then_some(("Retry", Some(KeyCode::Char('r'))));
        let back = matches!(self.purpose, ReaderPurpose::Pinned(_))
            .then_some(("Back", Some(KeyCode::Esc)));
        let controls = [retry, back, save];

        let context = if matches!(self.purpose, ReaderPurpose::Evidence(_)) {
            "Choose evidence page".to_owned()
        } else {
            self.paper.id.to_string()
        };
        let context = Span::styled(format!("  {context}"), Style::new().fg(theme::METADATA));

        let controls_width = controls
            .iter()
            .flatten()
            .map(|(name, _)| CONTROL_GAP + Line::raw(*name).width() as u16)
            .sum::<u16>();

        let shortcut_columns = controls
            .iter()
            .flatten()
            .filter_map(|(_, key)| *key)
            .map(|key| key.to_string().len() as u16 + SHORTCUT_PADDING_COLUMNS)
            .sum::<u16>();

        let pager_space = area.width.saturating_sub(controls_width);
        let full_width = Line::raw(&label).width();
        let version_space = pager_space.saturating_sub(shortcut_columns + 2 * theme::PANEL_PADDING);
        let version_hidden = save == Some((BOOKMARKED, None))
            && full_width + context.width() > usize::from(version_space);

        // Shorten the pager only to keep the controls or recover the paper ID.
        let needs_compact = full_width > usize::from(pager_space);
        if (needs_compact || version_hidden)
            && let Some(page) = label.strip_prefix("Page ")
        {
            let compact = page.replace(" / ", "/");
            if needs_compact
                || Line::raw(&compact).width() + context.width() <= usize::from(version_space)
            {
                label = compact;
            }
        }

        let label_width = Line::raw(&label).width() as u16;
        let minimum_width = label_width + controls_width;
        let padding = theme::PANEL_PADDING.min(area.width.saturating_sub(minimum_width) / 2);
        let area = area.inner(Margin::new(padding, 0));

        let show_shortcuts = minimum_width + shortcut_columns <= area.width;
        let controls_start = area.left().saturating_add(label_width + CONTROL_GAP);
        let mut right = area.right();

        let primary_key = retry.or(save).and_then(|(_, key)| key);
        for (name, key) in controls.into_iter().flatten() {
            let label_style = if key.is_some() && key == primary_key {
                theme::primary_action()
            } else if name == BOOKMARKED {
                Style::new().fg(theme::PRIMARY_ACTION)
            } else if key.is_some() {
                theme::title(false)
            } else {
                theme::muted()
            };

            let mut control = match key {
                Some(key) if show_shortcuts => Line::from(vec![
                    Span::styled(format!(" {name} "), label_style),
                    theme::keycap(&key.to_string()),
                ]),
                _ => Line::styled(name, label_style),
            };
            let available = right.saturating_sub(controls_start);

            if name == BOOKMARKED {
                let space = usize::from(available);
                let with_version = control.width() + context.width();

                // Keep the paper ID when it fits beside the plain label.
                let reserved = if with_version <= space {
                    with_version
                } else {
                    control.width()
                };

                let icon = Destination::Saved.heading_prefix();
                if control.width() > space {
                    control = Line::styled(Destination::Saved.icon(), label_style);
                } else if reserved + icon.width() <= space {
                    control.spans.insert(0, icon);
                }
            }

            let width = control.width() as u16;
            if width > available {
                continue;
            }

            let rect = Rect::new(right - width, area.y, width, 1);
            if let Some(key) = key {
                self.toolbar_keys.borrow_mut().push((rect, key));
            }
            frame.render_widget(control, rect);
            right = rect.left().saturating_sub(CONTROL_GAP);
        }

        let info = Rect {
            width: right.saturating_sub(area.left()),
            ..area
        };
        let page_style = if status == GraphicsStatus::Failed {
            Style::new().fg(theme::ERROR)
        } else {
            Style::new().fg(theme::METADATA)
        };

        let mut details = Line::from(Span::styled(label, page_style));
        if details.width() + context.width() <= usize::from(info.width) {
            details.push_span(context);
        }
        frame.render_widget(details, info);
    }

    pub(super) fn hover_actions(&self, frame: &mut Frame, hover: &theme::Hover) {
        let controls = self.toolbar_keys.borrow();
        hover.paint_all(frame, controls.iter().map(|&(area, _)| area));
    }

    pub(super) fn toolbar_key(&self, point: Position) -> Option<KeyCode> {
        self.toolbar_keys
            .borrow()
            .iter()
            .find(|(rect, _)| rect.contains(point))
            .map(|(_, key)| *key)
    }

    fn draw_page(
        &self,
        frame: &mut Frame,
        area: Rect,
        document: &PdfDocument,
        dashboard: &Dashboard,
        graphics: &mut PageGraphics,
        loading: &PdfLoading,
    ) -> GraphicsStatus {
        let page_area = if let Some(error) = dashboard.write_error(&self.paper.id) {
            let [notice, page] =
                Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(area);
            frame.render_widget(Paragraph::new(error).fg(theme::ERROR), notice);
            page
        } else {
            area
        };

        let status = graphics.draw(frame, page_area, document, self.position);
        match status {
            GraphicsStatus::Loading if !graphics.is_occluded() => {
                loading.draw(
                    frame,
                    page_area,
                    Surface::Reader,
                    &self.paper.id,
                    Some("Rendering PDF…"),
                );
            }
            GraphicsStatus::Failed if graphics.displayed_position().is_none() => {
                draw_empty_state(
                    frame,
                    page_area,
                    "Could not render PDF. Rendering requires MuPDF (mutool).",
                );
            }
            _ => {}
        }

        status
    }
}
