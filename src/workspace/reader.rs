// Preview controls adapted from Texo 0.4.0 workspace_view.rs and pdf_toolbar.rs. See LICENSE.

use std::cell::Cell;
use std::io;
use std::num::NonZeroUsize;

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

pub(super) const TITLE: &str = "Paper";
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
        if area.is_empty() {
            return;
        }

        let toolbar_height = self.toolbar_height(area);
        let details_rows = u16::from(area.height > 1);
        let title = Paragraph::new(self.paper.title.as_str())
            .style(theme::text().bold())
            .wrap(Wrap { trim: true });
        let title_capacity = area
            .height
            .saturating_sub(toolbar_height + details_rows + 1);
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

        self.draw_toolbar(frame, toolbar, graphics);
        self.draw_preview_title(frame, details, dashboard);
        frame.render_widget(title, heading);

        // Scroll keys use the width of the most recently displayed reader.
        self.wrap_width.set(usize::from(body.width.max(1)));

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

    fn draw_preview_title(&self, frame: &mut Frame, area: Rect, dashboard: &Dashboard) {
        let (title, compact_title) = match &self.state {
            LoadState::Loading => ("PDF loading".to_owned(), "PDF loading".to_owned()),
            LoadState::Failed(_) => ("PDF failed".to_owned(), "PDF failed".to_owned()),
            LoadState::Ready(document) => {
                let page = self.position.page;
                let count = document.pages().len();
                let mut compact = format!("Page {page} / {count}");
                if let Some(status) = dashboard.save_status(&self.paper.id) {
                    compact.push_str("  ");
                    compact.push_str(status);
                }

                (format!("PDF current  {compact}"), compact)
            }
        };

        let full_hint = theme::shortcuts(&[("←→", "Page"), ("↑↓", "Scroll")]);
        let compact_hint = theme::shortcuts(&[("←→", "Page")]);
        let title_width = Line::raw(title.as_str()).width();
        let available = usize::from(area.width);
        let mut title_area = area;

        if self.document().is_some() {
            let hint = if title_width + full_hint.width() + 2 <= available {
                Some(full_hint)
            } else if Line::raw(compact_title.as_str()).width() + compact_hint.width() + 2
                <= available
            {
                Some(compact_hint)
            } else {
                None
            };

            if let Some(hint) = hint {
                let [label, controls] = Layout::horizontal([
                    Constraint::Fill(1),
                    Constraint::Length(hint.width() as u16),
                ])
                .spacing(2)
                .areas(area);
                title_area = label;
                frame.render_widget(hint, controls);
            }
        }

        let full_title = format!("{title}  {}", self.paper.id);
        let available = usize::from(title_area.width);
        let label = if Line::raw(full_title.as_str()).width() <= available {
            full_title
        } else if title_width <= available {
            title
        } else {
            compact_title
        };
        frame.render_widget(
            Paragraph::new(label).style(theme::pane_title(true)),
            title_area,
        );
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
                primary: true,
            });
        }
        if self.document().is_some() {
            buttons.push(ToolbarButton {
                title: "Save",
                key: 's',
                primary: true,
            });
            buttons.push(ToolbarButton {
                title: "PDF path",
                key: 'p',
                primary: false,
            });
            if graphics.can_toggle() {
                buttons.push(ToolbarButton {
                    title: "PDF/Text",
                    key: 'v',
                    primary: false,
                });
            }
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

    #[allow(
        dead_code,
        reason = "Workspace mouse routing is integrated with the outer pane layout"
    )]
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
        for (rect, button, label) in self.toolbar_layout(area, graphics) {
            let style = if button.primary {
                Style::new().fg(theme::BACKGROUND).bg(theme::GREEN).bold()
            } else {
                theme::text().bg(theme::KEYCAP).bold()
            };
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
    ) {
        let text_area = if let Some(error) = dashboard.write_error(&self.paper.id) {
            let [notice, text] =
                Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(area);
            frame.render_widget(Paragraph::new(error).fg(theme::ERROR), notice);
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
            frame.render_widget(Paragraph::new(lines).style(theme::muted()), notice);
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

struct ToolbarButton {
    title: &'static str,
    key: char,
    primary: bool,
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
