use std::cell::RefCell;

use crossterm::event::MouseEvent;
use ratatui::{
    Frame,
    layout::Rect,
    text::{Line, Span},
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
        self.scroll.get_mut().reveal_selection();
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

    pub(super) fn mouse(&mut self, mouse: MouseEvent, draft: &str) -> bool {
        if !self.open(draft) {
            self.cancel_drag();
            return false;
        }

        if self.scroll.get_mut().wheel(mouse) {
            return true;
        }
        if let Some(update) = self.scroll.get_mut().mouse(mouse) {
            if let Scroll::To(window) = update {
                self.selected = clamp_selection(self.selected, &window);
            }
            return true;
        }

        false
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

        frame.render_widget(Clear, area);
        let choices = choices.iter().enumerate().skip(window.start);
        for ((index, choice), row) in choices.zip(heights.body(area).rows()) {
            let active = index == selected;
            let marker = if active { " › " } else { "   " };
            let background = if active {
                theme::SELECTION
            } else {
                theme::DIALOG_BACKGROUND
            };
            let line = Line::from(vec![
                Span::styled(marker, theme::focus_rail(active)),
                Span::styled(choice.name(), theme::title(active)),
                Span::styled(format!("  {}", choice.description()), theme::muted()),
            ]);

            frame.render_widget(
                Paragraph::new(line).style(theme::dialog().bg(background)),
                row,
            );
        }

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
