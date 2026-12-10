use std::cell::{Cell, RefCell};

use crossterm::event::{Event, KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Constraint, Margin, Position, Rect},
    text::Line,
    widgets::{Block, Clear},
};

use crate::{
    paper::{Paper, PaperId},
    scrollbar::{ListPosition, ListScroll},
    theme,
    workspace::{
        discovery::{
            preview::Preview,
            view::{draw_paper_details, draw_preview_thumbnail},
        },
        pdf_loading::{PdfLoading, Surface},
    },
};

const DIALOG_WIDTH: u16 = 64;
const DIALOG_HEIGHT: u16 = 29;
const MIN_FEED_COLUMNS: u16 = 49;
const MIN_PREVIEW_COLUMNS: u16 = 27;
const MIN_WIDE_ROWS: u16 = 13;
const DIVIDER_GUTTER: u16 = 2;
const FEED_GUTTER: u16 = 1;
const COLUMNS_PER_PREVIEW_SHARE: u16 = 4;

#[derive(Default)]
pub(super) struct Details {
    paper: Option<PaperId>,
    scroll: ListScroll,
}

pub(super) fn split(area: Rect) -> Option<(Rect, Rect, Rect)> {
    if area.width < MIN_FEED_COLUMNS + MIN_PREVIEW_COLUMNS + DIVIDER_GUTTER + FEED_GUTTER
        || area.height < MIN_WIDE_ROWS
    {
        return None;
    }

    let width = (area.width / COLUMNS_PER_PREVIEW_SHARE).max(MIN_PREVIEW_COLUMNS);
    let preview = Rect::new(area.right() - width, area.y, width, area.height);
    let divider = Rect::new(preview.x - DIVIDER_GUTTER, area.y, 1, area.height);
    let feed = Rect {
        width: divider.x - area.x - FEED_GUTTER,
        ..area
    };

    Some((feed, divider, preview))
}

pub(super) struct Panel<'a> {
    pub preview: &'a RefCell<Preview>,
    pub loading: &'a PdfLoading,
}

impl Details {
    pub fn begin_frame(&mut self) {
        self.scroll.clear_geometry();
    }

    pub fn draw(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        paper: &Paper,
        panel: Panel<'_>,
        visible: bool,
    ) {
        if self.paper.as_ref() != Some(&paper.id) {
            self.paper = Some(paper.id.clone());
            self.scroll = ListScroll::default();
        }

        let bounds = draw_paper_details(frame, area, paper, &mut self.scroll);
        if area.height >= 2 {
            let rule = Line::styled(
                "─".repeat(usize::from(area.width)),
                theme::muted().fg(theme::DIVIDER),
            );
            frame.render_widget(rule, Rect::new(area.x, area.y + 1, area.width, 1));
        }

        if visible {
            let mut preview = panel.preview.borrow_mut();
            draw_preview_thumbnail(
                frame,
                bounds,
                paper,
                &mut preview,
                panel.loading,
                Surface::Inbox,
            );
        }
    }

    pub fn mouse(&mut self, mouse: MouseEvent) -> bool {
        self.scroll.wheel(mouse) || self.scroll.mouse(mouse).is_some()
    }

    pub fn cancel_drag(&mut self) {
        self.scroll.cancel_drag();
    }
}

pub(super) struct Dialog {
    paper: Paper,
    details: RefCell<Details>,
    close: Cell<Rect>,
}

impl Dialog {
    pub fn new(paper: Paper) -> Self {
        Self {
            paper,
            details: RefCell::default(),
            close: Cell::default(),
        }
    }

    pub fn draw(&self, frame: &mut Frame, panel: Panel<'_>) {
        let area = frame.area().centered(
            Constraint::Length(DIALOG_WIDTH),
            Constraint::Length(DIALOG_HEIGHT),
        );
        if area.is_empty() {
            return;
        }

        frame.render_widget(Clear, area);
        frame.render_widget(
            Block::bordered()
                .border_style(theme::focus_rail(true))
                .style(theme::dialog()),
            area,
        );

        let mut body = area.inner(Margin::new(2, 1));
        if body.is_empty() {
            return;
        }

        self.close.set(Rect::default());
        if body.height > 3 {
            body.height -= 1;
            let line = theme::shortcuts(&[("Esc", "Close preview")]);
            let width = body.width.min(line.width() as u16);
            let close = Rect::new(body.x, body.bottom(), width, 1);
            frame.render_widget(line, close);
            self.close.set(close);
        }

        self.details
            .borrow_mut()
            .draw(frame, body, &self.paper, panel, true);
    }

    pub fn dismiss(&mut self, event: Event) -> bool {
        let details = self.details.get_mut();
        match event {
            Event::Key(key) if key.modifiers == KeyModifiers::NONE => match key.code {
                KeyCode::Esc | KeyCode::Char('p') => return true,
                KeyCode::Up | KeyCode::Down | KeyCode::Char('j' | 'k') => {
                    let record = details.scroll.start();
                    let forward = matches!(key.code, KeyCode::Down | KeyCode::Char('j'));
                    let next = if forward {
                        record.saturating_add(1)
                    } else {
                        record.saturating_sub(1)
                    };
                    details.scroll = ListScroll::at(ListPosition {
                        record: next,
                        ..ListPosition::default()
                    });
                }
                KeyCode::PageUp | KeyCode::PageDown => {
                    let current = details.scroll.start();
                    details.scroll.page(current, key.code == KeyCode::PageDown);
                }
                _ => {}
            },
            Event::Mouse(mouse) => {
                let point = Position::new(mouse.column, mouse.row);
                if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                    && self.close.get_mut().contains(point)
                {
                    return true;
                }
                details.mouse(mouse);
            }
            _ => {}
        }

        false
    }
}
