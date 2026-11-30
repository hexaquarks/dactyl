use std::cell::RefCell;

use crossterm::event::{MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    text::Line,
    widgets::{Clear, Paragraph},
};

use crate::{
    scrollbar::{ListRows, ListScroll, Scroll, clamp_selection},
    theme,
};

const RESERVED_COMPOSER_ROWS: u16 = 4;

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Command {
    Login,
    Logout,
    Model,
}

const COMMANDS: [Command; 3] = [Command::Login, Command::Logout, Command::Model];

impl Command {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Login => "/login",
            Self::Logout => "/logout",
            Self::Model => "/model",
        }
    }

    fn description(self) -> &'static str {
        match self {
            Self::Login => "Connect or switch providers",
            Self::Logout => "Disconnect the current provider",
            Self::Model => "Choose a model",
        }
    }
}

#[derive(Default)]
pub(super) struct Suggestions {
    selected: usize,
    dismissed: bool,
    scroll: RefCell<ListScroll>,
}

impl Suggestions {
    pub(super) fn matching(input: &str) -> Vec<Command> {
        let draft = input.trim();
        if input.contains('\n') || !draft.starts_with('/') || draft.contains(char::is_whitespace) {
            return Vec::new();
        }

        COMMANDS
            .into_iter()
            .filter(|command| command.name().starts_with(draft))
            .collect()
    }

    pub(super) fn open(&self, input: &str) -> bool {
        !self.dismissed && !Self::matching(input).is_empty()
    }

    pub(super) fn selected(&self, input: &str) -> Option<Command> {
        let choices = Self::matching(input);
        if self.dismissed {
            return choices
                .into_iter()
                .find(|command| command.name() == input.trim());
        }

        choices
            .get(self.selected.min(choices.len().saturating_sub(1)))
            .copied()
    }

    pub(super) fn advance(&mut self, input: &str, down: bool) {
        let count = Self::matching(input).len();
        self.selected = if down {
            (self.selected + 1).min(count.saturating_sub(1))
        } else {
            self.selected.saturating_sub(1)
        };
    }

    pub(super) fn dismiss(&mut self) {
        self.dismissed = true;
    }

    pub(super) fn cancel_drag(&mut self) {
        self.scroll.get_mut().cancel_drag();
    }

    pub(super) fn mouse(&mut self, mouse: MouseEvent, chat: Rect, draft: &str, idle: bool) -> bool {
        if !self.open(draft) {
            self.cancel_drag();
            return false;
        }

        if let Some(update) = self.scroll.get_mut().mouse(mouse) {
            if let Scroll::To(window) = update {
                self.selected = clamp_selection(self.selected, &window);
            }
            return true;
        }

        let point = Position::new(mouse.column, mouse.row);
        let area = suggestion_area(chat, Self::matching(draft).len(), idle);
        if !area.contains(point) {
            return false;
        }
        match mouse.kind {
            MouseEventKind::ScrollUp => self.advance(draft, false),
            MouseEventKind::ScrollDown => self.advance(draft, true),
            _ => return false,
        }
        true
    }

    pub(super) fn draw(&self, frame: &mut Frame, chat: Rect, draft: &str, idle: bool) {
        let mut scroll = self.scroll.borrow_mut();
        scroll.clear_geometry();
        if chat.is_empty() {
            return;
        }

        let choices = Self::matching(draft);
        if idle && !draft.is_empty() {
            let input = Rect::new(chat.x, chat.bottom() - 1, chat.width, 1);
            frame.render_widget(
                Paragraph::new(format!(" › {draft}")).style(theme::text()),
                input,
            );
        }
        if self.dismissed || choices.is_empty() {
            return;
        }

        let area = suggestion_area(chat, choices.len(), idle);
        let selected = self.selected.min(choices.len() - 1);
        let heights = ListRows::single_lines(choices.len(), area.height);
        let window = scroll.visible(&heights, Some(selected));

        let rows: Vec<_> = choices
            .iter()
            .enumerate()
            .skip(window.start)
            .take(window.len())
            .map(|(index, choice)| {
                let active = index == selected;
                let marker = if active { "›" } else { " " };
                let style = if active {
                    theme::text().fg(theme::ACCENT).bg(theme::SELECTION)
                } else {
                    theme::muted().bg(theme::ELEVATED)
                };

                Line::styled(
                    format!(" {marker} {}  {}", choice.name(), choice.description()),
                    style,
                )
            })
            .collect();

        frame.render_widget(Clear, area);
        frame.render_widget(
            Paragraph::new(rows).style(theme::dialog()),
            heights.body(area),
        );
        scroll.draw(frame, area, heights, window.start, true);
    }
}

fn suggestion_area(chat: Rect, choices: usize, idle: bool) -> Rect {
    let reserved = if idle {
        chat.height.min(1)
    } else {
        RESERVED_COMPOSER_ROWS.min(chat.height / 2)
    };
    let visible = (choices as u16).min(chat.height - reserved);

    Rect::new(
        chat.x,
        chat.bottom() - reserved - visible,
        chat.width,
        visible,
    )
}
