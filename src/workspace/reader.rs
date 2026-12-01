// Preview controls adapted from Texo 0.4.0 workspace_view.rs and pdf_toolbar.rs. See LICENSE.

use std::io;

use crossterm::event::KeyCode;
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position, Rect},
    style::{Style, Stylize},
    text::Line,
    widgets::{Paragraph, Wrap},
};

use crate::library::ReadingPosition;
use crate::page_graphics::{GraphicsStatus, PageGraphics};
use crate::paper::Paper;
use crate::pdf::PdfDocument;
use crate::theme;

use super::library::Dashboard;
use super::view::draw_empty_state;

const MIN_COMPACT_PDF_ROWS: u16 = 3;
const PAGE_INDICATOR_ROWS: u16 = 1;
const MAX_TITLE_ROWS: u16 = 2;
const TOOLBAR_HEIGHT: u16 = 2;
const BUTTON_GAP: u16 = 1;
const TOOLBAR_LEFT_PADDING: u16 = 1;
const MIN_TOOLBAR_WIDTH: u16 = 18;
const MIN_TOOLBAR_HEIGHT: u16 = 6;

pub(super) struct Reader {
    pub paper: Paper,
    pub position: ReadingPosition,
    state: LoadState,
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
            state: LoadState::Loading { downloading: false },
            position: ReadingPosition::default(),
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
        self.state = match result {
            Ok(document) => {
                self.position = ReadingPosition {
                    page: resume.page.clamp(1, document.page_count()),
                    ..resume
                };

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
                graphics.reset_pan();
                self.position = ReadingPosition {
                    page: previous.page - 1,
                    ..ReadingPosition::default()
                };
            }
            KeyCode::Right | KeyCode::PageDown | KeyCode::Char('l')
                if previous.page < page_count =>
            {
                graphics.reset_pan();
                self.position = ReadingPosition {
                    page: previous.page + 1,
                    ..ReadingPosition::default()
                };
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
        let header_rows = TOOLBAR_HEIGHT + PAGE_INDICATOR_ROWS + MAX_TITLE_ROWS;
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
        stacked_above_chat: bool,
        dashboard: &Dashboard,
        graphics: &mut PageGraphics,
    ) {
        if area.is_empty() {
            return;
        }

        let toolbar_height = self.toolbar_height(area);
        let details_rows = u16::from(area.height > 1);
        let title = Paragraph::new(self.paper.title.as_str())
            .style(theme::text().bold())
            .wrap(Wrap { trim: true });

        // At the shortest split, give the PDF its third row before wrapping the title.
        let body_rows = if stacked_above_chat {
            self.minimum_compact_body_height(dashboard)
        } else {
            1
        };
        let title_capacity = area
            .height
            .saturating_sub(toolbar_height + details_rows + body_rows);
        let title_rows = title
            .line_count(area.width)
            .min(usize::from(MAX_TITLE_ROWS)) as u16;
        let title_rows = title_rows.min(title_capacity);

        let [toolbar, details, heading, body] = Layout::vertical([
            Constraint::Length(toolbar_height),
            Constraint::Length(details_rows),
            Constraint::Length(title_rows),
            Constraint::Fill(1),
        ])
        .areas(area);

        frame.render_widget(title, heading);

        let status = match &self.state {
            LoadState::Loading { downloading } => {
                graphics.clear();
                let message = if *downloading {
                    "Downloading PDF…"
                } else {
                    "Opening PDF…"
                };
                draw_empty_state(frame, body, message);
                GraphicsStatus::Loading
            }
            LoadState::Ready(document) => {
                self.draw_page(frame, body, document, dashboard, graphics)
            }
            LoadState::Failed(error) => {
                graphics.clear();
                draw_empty_state(frame, body, error);
                GraphicsStatus::Failed
            }
        };

        self.draw_preview_title(frame, details, dashboard, graphics, status);
        self.draw_toolbar(frame, toolbar, graphics);
    }

    fn draw_preview_title(
        &self,
        frame: &mut Frame,
        area: Rect,
        dashboard: &Dashboard,
        graphics: &PageGraphics,
        status: GraphicsStatus,
    ) {
        let label = match (status, self.document()) {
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

        let paper = &self.paper.id;
        let full = format!("{label}  {paper}");
        let saved = dashboard.save_status(paper);
        let with_save_status = saved.map(|saved| format!("{full}  {saved}"));
        let available = usize::from(area.width);

        let label = if let Some(with_save_status) = with_save_status
            && Line::raw(with_save_status.as_str()).width() <= available
        {
            with_save_status
        } else if Line::raw(full.as_str()).width() <= available {
            full
        } else {
            label
        };

        frame.render_widget(Paragraph::new(label).style(theme::pane_title(true)), area);
    }

    fn toolbar_height(&self, area: Rect) -> u16 {
        if !self.is_loading()
            && area.width >= MIN_TOOLBAR_WIDTH
            && area.height >= MIN_TOOLBAR_HEIGHT
        {
            TOOLBAR_HEIGHT
        } else {
            0
        }
    }

    fn toolbar_layout(
        &self,
        area: Rect,
        graphics: &PageGraphics,
    ) -> Vec<(Rect, ToolbarButton, String)> {
        if area.is_empty() {
            return Vec::new();
        }

        let mut buttons = Vec::new();
        if self.can_retry() || graphics.can_retry() {
            buttons.push(ToolbarButton {
                title: "Retry",
                key: 'r',
            });
        }
        if self.document().is_some() {
            buttons.push(ToolbarButton {
                title: "Save",
                key: 's',
            });
        }

        let width = area.width.saturating_sub(TOOLBAR_LEFT_PADDING);
        let full_width = buttons
            .iter()
            .map(|button| button.label(true).len())
            .sum::<usize>()
            + buttons.len().saturating_sub(1) * usize::from(BUTTON_GAP);
        let show_shortcuts = full_width <= usize::from(width);
        let mut x = area.x + TOOLBAR_LEFT_PADDING.min(area.width);
        let mut layout = Vec::new();

        for button in buttons {
            let label = button.label(show_shortcuts);
            let label_width = label.len() as u16;
            if x.saturating_add(label_width) > area.right() {
                break;
            }

            layout.push((Rect::new(x, area.y, label_width, 1), button, label));
            x += label_width + BUTTON_GAP;
        }

        layout
    }

    pub(super) fn toolbar_key(
        &self,
        area: Rect,
        column: u16,
        row: u16,
        graphics: &PageGraphics,
    ) -> Option<KeyCode> {
        let toolbar = Rect {
            height: self.toolbar_height(area),
            ..area
        };
        self.toolbar_layout(toolbar, graphics)
            .into_iter()
            .find(|(rect, _, _)| rect.contains(Position::new(column, row)))
            .map(|(_, button, _)| KeyCode::Char(button.key))
    }

    fn draw_toolbar(&self, frame: &mut Frame, area: Rect, graphics: &PageGraphics) {
        let style = Style::new().fg(theme::BACKGROUND).bg(theme::GREEN).bold();

        for (rect, _, label) in self.toolbar_layout(area, graphics) {
            frame.render_widget(Paragraph::new(label).style(style), rect);
        }
    }

    fn draw_page(
        &self,
        frame: &mut Frame,
        area: Rect,
        document: &PdfDocument,
        dashboard: &Dashboard,
        graphics: &mut PageGraphics,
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
            GraphicsStatus::Pdf => {}
            GraphicsStatus::Loading => draw_empty_state(frame, page_area, "Rendering PDF…"),
            GraphicsStatus::Failed => draw_empty_state(frame, page_area, "Could not render PDF."),
        }

        status
    }
}

struct ToolbarButton {
    title: &'static str,
    key: char,
}

impl ToolbarButton {
    fn label(&self, show_shortcut: bool) -> String {
        if show_shortcut {
            format!(" {}  {} ", self.title, self.key)
        } else {
            format!(" {} ", self.title)
        }
    }
}
