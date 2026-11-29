use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    text::Line,
    widgets::{Block, Clear, Paragraph, Wrap},
};

use crate::theme;

use super::commands::Command;

const DIALOG_WIDTH: u16 = 62;
const MESSAGE_ROWS: u16 = 3;
const PROVIDERS: &[&str] = &["OpenAI / ChatGPT", "Anthropic / Claude"];
const OPENAI_METHODS: &[&str] = &[
    "Sign in with ChatGPT (opens browser via Codex)",
    "Sign in with a new API key",
    "Use the saved API key",
    "Use OPENAI_API_KEY from the environment",
    "Use the existing Codex login",
];
const ANTHROPIC_METHODS: &[&str] = &[
    "Sign in with a new API key",
    "Use the saved API key",
    "Use ANTHROPIC_API_KEY from the environment",
];

enum Step {
    ChooseProvider,
    ChooseMethod(&'static [&'static str]),
    Message(&'static str),
}

pub(super) struct ProviderDialog {
    step: Step,
    selected: usize,
}

impl ProviderDialog {
    pub(super) fn open(command: Command) -> Self {
        match command {
            Command::Login => Self {
                step: Step::ChooseProvider,
                selected: 0,
            },
            Command::Model | Command::Logout => {
                Self::message("Provider settings are unavailable in this build.")
            }
        }
    }

    pub(super) fn message(message: &'static str) -> Self {
        Self {
            step: Step::Message(message),
            selected: 0,
        }
    }

    /// Return true when the dialog should close.
    pub(super) fn handle(&mut self, event: Event, screen: Rect) -> bool {
        match event {
            Event::Key(KeyEvent {
                code: KeyCode::Esc,
                kind: KeyEventKind::Press,
                ..
            }) => return true,
            Event::Key(KeyEvent {
                code: KeyCode::Char('c'),
                modifiers: KeyModifiers::CONTROL,
                kind: KeyEventKind::Press,
                ..
            }) => return true,
            Event::Key(key) if key.kind != KeyEventKind::Release => match key.code {
                KeyCode::Up | KeyCode::Char('k') | KeyCode::BackTab => self.advance(false),
                KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => self.advance(true),
                KeyCode::Enter if key.kind == KeyEventKind::Press => return self.activate(),
                _ => {}
            },
            Event::Mouse(mouse) => match mouse.kind {
                MouseEventKind::ScrollUp => self.advance(false),
                MouseEventKind::ScrollDown => self.advance(true),
                MouseEventKind::Down(MouseButton::Left) => {
                    let body = self.layout(screen).1;
                    if body.contains(Position::new(mouse.column, mouse.row)) {
                        let selection =
                            self.first_visible(body.height) + usize::from(mouse.row - body.y);
                        if selection < self.choices().len() {
                            self.selected = selection;
                            return self.activate();
                        }
                    }
                }
                _ => {}
            },
            _ => {}
        }

        false
    }

    fn choices(&self) -> &[&str] {
        match self.step {
            Step::ChooseProvider => PROVIDERS,
            Step::ChooseMethod(methods) => methods,
            Step::Message(_) => &[],
        }
    }

    fn advance(&mut self, down: bool) {
        self.selected = if down {
            (self.selected + 1).min(self.choices().len().saturating_sub(1))
        } else {
            self.selected.saturating_sub(1)
        };
    }

    fn activate(&mut self) -> bool {
        self.step = match self.step {
            Step::ChooseProvider if self.selected == 0 => Step::ChooseMethod(OPENAI_METHODS),
            Step::ChooseProvider => Step::ChooseMethod(ANTHROPIC_METHODS),
            Step::ChooseMethod(_) => {
                Step::Message("Provider connections are unavailable in this build.")
            }
            Step::Message(_) => return true,
        };
        self.selected = 0;

        false
    }

    fn layout(&self, screen: Rect) -> (Rect, Rect) {
        let rows = (self.choices().len() as u16).max(MESSAGE_ROWS);
        let width = screen.width.min(DIALOG_WIDTH);
        let height = screen.height.min(rows + 2);
        let area = Rect::new(
            screen.x + (screen.width - width) / 2,
            screen.y + (screen.height - height) / 2,
            width,
            height,
        );
        let body = Block::bordered().inner(area);

        (area, body)
    }

    fn first_visible(&self, rows: u16) -> usize {
        self.selected
            .saturating_sub(usize::from(rows.saturating_sub(1)))
    }

    pub(super) fn draw(&self, frame: &mut Frame) {
        let (area, body) = self.layout(frame.area());
        if area.is_empty() {
            return;
        }

        let title = match self.step {
            Step::ChooseProvider => " Choose a provider ",
            Step::ChooseMethod(_) => " Choose a sign-in method ",
            Step::Message(_) => " Provider settings ",
        };
        frame.render_widget(Clear, area);
        frame.render_widget(
            Block::bordered()
                .title(Line::styled(title, theme::dialog_title()))
                .style(theme::dialog()),
            area,
        );

        if let Step::Message(message) = self.step {
            frame.render_widget(Paragraph::new(message).wrap(Wrap { trim: false }), body);
            return;
        }

        let rows: Vec<_> = self
            .choices()
            .iter()
            .enumerate()
            .skip(self.first_visible(body.height))
            .map(|(index, choice)| {
                if index == self.selected {
                    Line::styled(
                        format!(" › {choice}"),
                        theme::dialog_title().bg(theme::SELECTION),
                    )
                } else {
                    Line::raw(format!("   {choice}"))
                }
            })
            .collect();
        frame.render_widget(Paragraph::new(rows), body);
    }
}
