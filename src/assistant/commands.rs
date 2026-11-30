use ratatui::{
    Frame,
    layout::Rect,
    text::Line,
    widgets::{Clear, Paragraph},
};

use crate::theme;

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

    pub(super) fn draw(&self, frame: &mut Frame, chat: Rect, draft: &str, idle: bool) {
        if chat.is_empty() {
            return;
        }

        let choices = Self::matching(draft);
        let reserved = if idle {
            1
        } else {
            RESERVED_COMPOSER_ROWS.min(chat.height / 2)
        };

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

        let visible = (choices.len() as u16).min(chat.height.saturating_sub(reserved));
        let selected = self.selected.min(choices.len() - 1);
        let start = selected.saturating_sub(usize::from(visible.saturating_sub(1)));
        let area = Rect::new(
            chat.x,
            chat.bottom() - reserved - visible,
            chat.width,
            visible,
        );

        let rows: Vec<_> = choices
            .iter()
            .enumerate()
            .skip(start)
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
        frame.render_widget(Paragraph::new(rows).style(theme::dialog()), area);
    }
}
