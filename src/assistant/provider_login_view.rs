use ratatui::{
    Frame,
    layout::Rect,
    text::Line,
    widgets::{Block, Clear, Paragraph, Wrap},
};

use crate::theme;

use super::{ProviderDialog, Step};

const DIALOG_WIDTH: u16 = 62;
const MESSAGE_ROWS: u16 = 3;
const ERROR_ROWS: u16 = 2;

impl ProviderDialog {
    pub(super) fn layout(&self, screen: Rect) -> (Rect, Rect) {
        let rows = (self.choices().len() as u16).max(MESSAGE_ROWS);
        let extra = if !self.message.is_empty()
            && matches!(
                self.step,
                Step::ChooseMethod | Step::ChooseModel | Step::EnterKey
            ) {
            ERROR_ROWS
        } else {
            0
        };
        let width = screen.width.min(DIALOG_WIDTH);
        let height = screen.height.min(rows + 2 + extra);
        let area = Rect::new(
            screen.x + (screen.width - width) / 2,
            screen.y + (screen.height - height) / 2,
            width,
            height,
        );
        let body = Block::bordered().inner(area);

        (area, body)
    }

    pub(super) fn first_visible(&self, rows: u16) -> usize {
        self.selected
            .saturating_sub(usize::from(rows.saturating_sub(1)))
    }

    pub(in crate::assistant) fn draw(&self, frame: &mut Frame) {
        let (area, body) = self.layout(frame.area());
        if area.is_empty() {
            return;
        }

        let title = match self.step {
            Step::ChooseProvider => " Choose a provider ",
            Step::ChooseMethod => " Choose a sign-in method ",
            Step::EnterKey => " Enter an API key ",
            Step::ChooseModel | Step::LoadingModels => " Choose a model ",
            Step::ConnectingCodex => " ChatGPT / Codex ",
            Step::Saving | Step::Message => " Provider settings ",
        };
        frame.render_widget(Clear, area);
        frame.render_widget(
            Block::bordered()
                .title(Line::styled(title, theme::dialog_title()))
                .style(theme::dialog()),
            area,
        );

        match self.step {
            Step::Message => draw_text(frame, body, &self.message),
            Step::ConnectingCodex => draw_text(frame, body, "Waiting for Codex sign-in…"),
            Step::LoadingModels => draw_text(frame, body, "Loading available models…"),
            Step::Saving => draw_text(frame, body, "Saving provider preferences…"),
            Step::EnterKey => self.draw_key(frame, body),
            _ => self.draw_choices(frame, body),
        }
    }

    fn draw_key(&self, frame: &mut Frame, body: Rect) {
        let mask = "*".repeat(
            self.key
                .len()
                .min(usize::from(body.width.saturating_sub(3))),
        );
        frame.render_widget(
            Paragraph::new(format!(" › {mask}")),
            Rect {
                height: body.height.min(1),
                ..body
            },
        );
        let below_input = Rect::new(
            body.x,
            body.y + body.height.min(1),
            body.width,
            body.height.saturating_sub(1),
        );
        draw_text(frame, below_input, &self.message);
    }

    fn draw_choices(&self, frame: &mut Frame, body: Rect) {
        let list = self.choice_area(body);
        let rows: Vec<_> = self
            .choices()
            .into_iter()
            .enumerate()
            .skip(self.first_visible(list.height))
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
        frame.render_widget(Paragraph::new(rows), list);

        let feedback = Rect::new(body.x, list.bottom(), body.width, body.height - list.height);
        draw_text(frame, feedback, &self.message);
    }

    pub(super) fn choice_area(&self, body: Rect) -> Rect {
        let message_rows = if self.message.is_empty() {
            0
        } else {
            ERROR_ROWS.min(body.height.saturating_sub(1))
        };
        Rect {
            height: body.height - message_rows,
            ..body
        }
    }
}

fn draw_text(frame: &mut Frame, area: Rect, text: &str) {
    if !area.is_empty() && !text.is_empty() {
        frame.render_widget(Paragraph::new(text).wrap(Wrap { trim: false }), area);
    }
}
