use std::cell::Cell;
use std::io;
use std::num::NonZeroUsize;

use crossterm::event::KeyCode;
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::Stylize,
    text::Line,
    widgets::{Paragraph, Wrap},
};

use crate::library::ReadingPosition;
use crate::page_graphics::{GraphicsStatus, PageGraphics};
use crate::paper::Paper;
use crate::pdf::PdfDocument;

use super::library::Dashboard;
use super::view::{ACCENT, MUTED, draw_empty_state};

pub(super) const TITLE: &str = "Paper";
const MAX_TITLE_ROWS: u16 = 2;

pub(super) struct Reader {
    pub paper: Paper,
    pub position: ReadingPosition,
    state: LoadState,
    show_path: bool,
    wrap_width: Cell<usize>,
}

enum LoadState {
    Loading,
    Ready(PdfDocument),
    Failed(String),
}

pub(super) enum Action {
    Save,
    PositionChanged,
    Retry,
}

impl Reader {
    pub(super) fn new(paper: Paper) -> Self {
        Self {
            paper,
            state: LoadState::Loading,
            position: ReadingPosition::default(),
            show_path: false,
            wrap_width: Cell::new(1),
        }
    }

    pub(super) fn is_loading(&self) -> bool {
        matches!(self.state, LoadState::Loading)
    }

    pub(super) fn begin_retry(&mut self) {
        self.state = LoadState::Loading;
    }

    pub(super) fn finish_open(&mut self, result: io::Result<PdfDocument>, resume: ReadingPosition) {
        self.state = match result {
            Ok(document) => {
                self.position.page = resume.page.clamp(1, document.pages().len());
                let last_line = last_line(&document, self.position.page);
                self.position.line = resume.line.min(last_line);
                self.position.wrapped_line = resume.wrapped_line;
                self.position.pdf_scroll_row = resume.pdf_scroll_row;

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
        let page_count = document.pages().len();

        match key {
            KeyCode::Char('s') => return Some(Action::Save),
            KeyCode::Char('p') => self.show_path = !self.show_path,
            KeyCode::Char('r') => graphics.retry(),
            KeyCode::Char('v') if graphics.toggle() => self.show_path = false,
            KeyCode::Left | KeyCode::PageUp if previous.page > 1 => {
                self.position = ReadingPosition {
                    page: previous.page - 1,
                    ..ReadingPosition::default()
                };
            }
            KeyCode::Right | KeyCode::PageDown if previous.page < page_count => {
                self.position = ReadingPosition {
                    page: previous.page + 1,
                    ..ReadingPosition::default()
                };
            }
            KeyCode::Down | KeyCode::Up => {
                let forward = key == KeyCode::Down;
                let rows = if forward { 1 } else { -1 };

                if let Some(row) = graphics.scroll(previous.page, previous.pdf_scroll_row, rows) {
                    self.position.pdf_scroll_row = row;
                } else {
                    let page = &document.pages()[previous.page - 1];
                    let width = self.wrap_width.get();
                    self.position = scroll(page, previous, width, forward);
                }
            }
            _ => {}
        }

        if self.position != previous {
            self.show_path = false;
            Some(Action::PositionChanged)
        } else {
            None
        }
    }

    pub(super) fn draw(
        &self,
        frame: &mut Frame,
        area: Rect,
        dashboard: &Dashboard,
        graphics: &mut PageGraphics,
    ) {
        // Scroll keys use the width of the most recently displayed reader.
        self.wrap_width.set(usize::from(area.width.max(1)));

        let title = Line::from(self.paper.title.as_str());
        let title_rows = title.width().div_ceil(usize::from(area.width.max(1)));
        let title_rows = title_rows.clamp(1, usize::from(MAX_TITLE_ROWS)) as u16;
        let details_rows = u16::from(area.height > 1);
        let title_rows = title_rows.min(area.height.saturating_sub(details_rows + 1));

        let [heading, details, body] = Layout::vertical([
            Constraint::Length(title_rows),
            Constraint::Length(details_rows),
            Constraint::Fill(1),
        ])
        .areas(area);

        frame.render_widget(
            Paragraph::new(title).bold().wrap(Wrap { trim: true }),
            heading,
        );
        frame.render_widget(Paragraph::new(self.details(dashboard)).fg(MUTED), details);

        match &self.state {
            LoadState::Loading => {
                graphics.clear();
                draw_empty_state(frame, body, "Opening PDF…");
            }
            LoadState::Ready(document) => {
                self.draw_page(frame, body, document, dashboard, graphics);
            }
            LoadState::Failed(error) => {
                graphics.clear();
                draw_empty_state(frame, body, error);
            }
        }
    }

    fn details(&self, dashboard: &Dashboard) -> String {
        let Some(document) = self.document() else {
            return self.paper.id.to_string();
        };

        let page = self.position.page;
        let count = document.pages().len();
        let mut details = format!("Page {page} / {count}   {}", self.paper.id);
        if let Some(status) = dashboard.save_status(&self.paper.id) {
            details.push_str("   ");
            details.push_str(status);
        }

        details
    }

    fn draw_page(
        &self,
        frame: &mut Frame,
        area: Rect,
        document: &PdfDocument,
        dashboard: &Dashboard,
        graphics: &mut PageGraphics,
    ) {
        let text_area = if let Some(error) = dashboard.write_error(&self.paper.id) {
            let [notice, text] =
                Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(area);
            frame.render_widget(Paragraph::new(error).fg(ACCENT), notice);
            text
        } else {
            area
        };

        if self.show_path {
            graphics.clear();
            let path = format!("Cached PDF\n{}", document.path().display());
            draw_empty_state(frame, text_area, &path);
            return;
        }

        let source = NonZeroUsize::new(self.position.page).map(|page| (document.path(), page));
        let message = match graphics.draw(frame, text_area, source, self.position.pdf_scroll_row) {
            GraphicsStatus::Pdf => return,
            GraphicsStatus::Text => None,
            GraphicsStatus::Loading => Some("Rendering PDF page…".to_owned()),
            GraphicsStatus::Failed(error) => Some(format!("PDF view unavailable. {error}")),
        };

        let text_area = if let Some(message) = message {
            let width = usize::from(text_area.width.max(1));
            let lines = textwrap::wrap(&message, width);
            let rows = lines.len().min(usize::from(text_area.height)) as u16;
            let [notice, text] =
                Layout::vertical([Constraint::Length(rows), Constraint::Fill(1)]).areas(text_area);

            let lines = lines.into_iter().map(Line::from).collect::<Vec<_>>();
            frame.render_widget(Paragraph::new(lines).fg(MUTED), notice);
            text
        } else {
            text_area
        };

        self.draw_page_text(frame, text_area, document);
    }

    fn draw_page_text(&self, frame: &mut Frame, text_area: Rect, document: &PdfDocument) {
        let page = &document.pages()[self.position.page - 1];
        if page.is_empty() {
            draw_empty_state(
                frame,
                text_area,
                "This page has no extractable text. It may be blank or image-only.",
            );
            return;
        }

        let width = self.wrap_width.get();
        let mut lines = page.lines().skip(self.position.line);
        let Some(current) = lines.next() else {
            return;
        };
        let wrapped = textwrap::wrap(current, width);
        let offset = self
            .position
            .wrapped_line
            .min(wrapped.len().saturating_sub(1));

        let visible: Vec<_> = wrapped
            .into_iter()
            .skip(offset)
            .chain(lines.flat_map(|line| textwrap::wrap(line, width)))
            .take(usize::from(text_area.height))
            .map(Line::from)
            .collect();
        frame.render_widget(Paragraph::new(visible), text_area);
    }
}

fn scroll(
    page: &str,
    mut position: ReadingPosition,
    width: usize,
    forward: bool,
) -> ReadingPosition {
    let mut lines = page.lines();
    let Some(current) = lines.nth(position.line) else {
        return position;
    };
    let last_row = textwrap::wrap(current, width).len().saturating_sub(1);
    position.wrapped_line = position.wrapped_line.min(last_row);

    if forward {
        if position.wrapped_line < last_row {
            position.wrapped_line += 1;
        } else if lines.next().is_some() {
            position.line += 1;
            position.wrapped_line = 0;
        }
    } else if position.wrapped_line > 0 {
        position.wrapped_line -= 1;
    } else if position.line > 0 {
        position.line -= 1;
        let previous = page.lines().nth(position.line).unwrap_or_default();
        position.wrapped_line = textwrap::wrap(previous, width).len().saturating_sub(1);
    }

    position
}

fn last_line(document: &PdfDocument, page: usize) -> usize {
    document.pages()[page - 1].lines().count().saturating_sub(1)
}
