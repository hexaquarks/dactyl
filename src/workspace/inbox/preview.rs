use std::cell::{Cell, RefCell};

use crossterm::event::{Event, KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Constraint, Position, Rect},
    widgets::{Block, Clear},
};

use crate::workspace::view::{dialog_content, draw_footer_rule, shortcut_rows};
use crate::{
    paper::{Paper, PaperId},
    scrollbar::{ListPosition, ListScroll},
    theme,
    workspace::{
        actions::Command,
        discovery::{
            preview::Preview,
            view::{draw_paper_details, draw_preview_thumbnail},
        },
        keybindings::{OPEN_QUEUE_HINT, OPEN_QUEUE_KEY},
        pdf_loading::{PdfLoading, Surface},
    },
};

const DIALOG_WIDTH: u16 = 64;
const DIALOG_HEIGHT: u16 = 29;
const MIN_FEED_COLUMNS: u16 = 49;
const MIN_PREVIEW_COLUMNS: u16 = 27;
const MIN_WIDE_ROWS: u16 = 13;
const PREVIEW_GAP: u16 = 3;
const COLUMNS_PER_PREVIEW_SHARE: u16 = 4;

#[derive(Default)]
pub(super) struct Details {
    paper: Option<PaperId>,
    scroll: ListScroll,
}

pub(super) fn split(area: Rect) -> Option<(Rect, Rect)> {
    if area.width < MIN_FEED_COLUMNS + MIN_PREVIEW_COLUMNS + PREVIEW_GAP
        || area.height < MIN_WIDE_ROWS
    {
        return None;
    }

    let width = (area.width / COLUMNS_PER_PREVIEW_SHARE).max(MIN_PREVIEW_COLUMNS);
    let preview = Rect::new(area.right() - width, area.y, width, area.height);
    let feed = Rect {
        width: area.width - width - PREVIEW_GAP,
        ..area
    };

    Some((feed, preview))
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
    queue: Cell<Rect>,
}

impl Dialog {
    pub fn new(paper: Paper) -> Self {
        Self {
            paper,
            details: RefCell::default(),
            close: Cell::default(),
            queue: Cell::default(),
        }
    }

    pub fn paper_id(&self) -> &PaperId {
        &self.paper.id
    }

    pub fn draw(&self, frame: &mut Frame, panel: Panel<'_>, queued: bool) {
        self.close.set(Rect::default());
        self.queue.set(Rect::default());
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

        let mut body = dialog_content(area);
        if body.is_empty() {
            return;
        }

        if body.height > 3 {
            let [details, rule, footer] = shortcut_rows(body, 1, 1);
            body = details;
            draw_footer_rule(frame, rule);

            let queue = theme::shortcuts(&[(OPEN_QUEUE_HINT, Command::OpenQueue.label())]);
            let mut line = theme::shortcuts(&[("Esc", "Close preview")]);
            let gap = 2;
            if queued && line.width() + gap + queue.width() > usize::from(footer.width) {
                line = theme::shortcuts(&[("Esc", "Close")]);
            }
            let width = body.width.min(line.width() as u16);
            let close = Rect { width, ..footer };
            frame.render_widget(line, close);
            self.close.set(close);

            if queued {
                let x = close.right() + gap as u16;
                let available = footer.right().saturating_sub(x);
                let line = if queue.width() <= usize::from(available) {
                    queue
                } else {
                    ratatui::text::Line::from(theme::keycap(OPEN_QUEUE_HINT))
                };
                if line.width() <= usize::from(available) {
                    let bounds = Rect::new(x, footer.y, line.width() as u16, 1);
                    frame.render_widget(line, bounds);
                    self.queue.set(bounds);
                }
            }
        }

        self.details
            .borrow_mut()
            .draw(frame, body, &self.paper, panel, true);
    }

    pub fn hover_actions(&self, frame: &mut Frame, hover: &theme::Hover) {
        hover.paint(frame, self.close.get());
        hover.paint(frame, self.queue.get());
    }

    pub fn opens_queue(&self, event: &Event) -> bool {
        match event {
            Event::Key(key) => {
                key.code == KeyCode::Char(OPEN_QUEUE_KEY) && key.modifiers == KeyModifiers::NONE
            }
            Event::Mouse(mouse) => {
                mouse.kind == MouseEventKind::Down(MouseButton::Left)
                    && self
                        .queue
                        .get()
                        .contains(Position::new(mouse.column, mouse.row))
            }
            _ => false,
        }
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
