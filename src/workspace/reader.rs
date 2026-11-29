use std::cell::Cell;
use std::io;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;

use crossterm::event::KeyCode;
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::Stylize,
    text::Line,
    widgets::{Paragraph, Wrap},
};

use crate::library::ReadingPosition;
use crate::paper::Paper;
use crate::pdf::{PdfCache, PdfDocument};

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
    Loading(Receiver<io::Result<PdfDocument>>),
    Ready(PdfDocument),
    Failed(String),
}

pub(super) enum Action {
    Save,
    PositionChanged,
    Retry,
}

impl Reader {
    pub(super) fn open(paper: Paper, cache: Option<&PdfCache>) -> Self {
        let state = match cache {
            Some(cache) => start_loading(&paper, cache),
            None => LoadState::Failed("PDF cache is unavailable.".into()),
        };

        Self {
            paper,
            state,
            position: ReadingPosition::default(),
            show_path: false,
            wrap_width: Cell::new(1),
        }
    }

    pub(super) fn poll(&mut self, resume: ReadingPosition) -> bool {
        let LoadState::Loading(results) = &self.state else {
            return false;
        };

        match results.try_recv() {
            Ok(Ok(document)) => {
                self.position.page = resume.page.clamp(1, document.pages().len());
                let last_line = last_line(&document, self.position.page);
                self.position.line = resume.line.min(last_line);
                self.position.wrapped_line = resume.wrapped_line;
                self.state = LoadState::Ready(document);
            }
            Ok(Err(error)) => self.state = LoadState::Failed(error.to_string()),
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => {
                self.state =
                    LoadState::Failed("PDF reader stopped before opening the paper.".into());
            }
        }

        true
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

    pub(super) fn handle_key(&mut self, key: KeyCode) -> Option<Action> {
        if key == KeyCode::Char('r') && self.can_retry() {
            return Some(Action::Retry);
        }

        let document = self.document()?;
        let previous = self.position;
        let page_count = document.pages().len();

        match key {
            KeyCode::Char('s') => return Some(Action::Save),
            KeyCode::Char('p') => self.show_path = !self.show_path,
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
                let page = &document.pages()[previous.page - 1];
                let width = self.wrap_width.get();
                self.position = scroll(page, previous, width, key == KeyCode::Down);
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

    pub(super) fn draw(&self, frame: &mut Frame, area: Rect, dashboard: &Dashboard) {
        // Scroll keys use the width of the most recently displayed reader.
        self.wrap_width.set(usize::from(area.width.max(1)));

        let title = Line::from(self.paper.title.as_str());
        let title_rows = title.width().div_ceil(usize::from(area.width.max(1)));
        let title_rows = title_rows.clamp(1, usize::from(MAX_TITLE_ROWS)) as u16;
        let [heading, details, body] = Layout::vertical([
            Constraint::Length(title_rows),
            Constraint::Length(1),
            Constraint::Fill(1),
        ])
        .areas(area);

        frame.render_widget(
            Paragraph::new(title).bold().wrap(Wrap { trim: true }),
            heading,
        );
        frame.render_widget(Paragraph::new(self.details(dashboard)).fg(MUTED), details);

        match &self.state {
            LoadState::Loading(_) => {
                draw_empty_state(frame, body, "Opening PDF…");
            }
            LoadState::Ready(document) => {
                self.draw_page(frame, body, document, dashboard);
            }
            LoadState::Failed(error) => {
                draw_empty_state(frame, body, &format!("Could not open PDF. {error}"))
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
            let path = format!("Cached PDF\n{}", document.path().display());
            draw_empty_state(frame, text_area, &path);
            return;
        }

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

fn start_loading(paper: &Paper, cache: &PdfCache) -> LoadState {
    let (finished, results) = mpsc::channel();
    let cache = cache.clone();
    let id = paper.id.clone();
    let url = paper.pdf_url.clone();

    // Each open has its own receiver. Replacing or closing the reader discards obsolete replies.
    let spawn = thread::Builder::new()
        .name("paper-pdf".into())
        .spawn(move || {
            let _ = finished.send(cache.open(&id, &url));
        });

    match spawn {
        Ok(_) => LoadState::Loading(results),
        Err(error) => LoadState::Failed(format!("Could not start the PDF reader: {error}")),
    }
}
