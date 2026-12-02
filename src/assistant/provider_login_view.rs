use std::ops::Range;

use ratatui::{
    Frame,
    layout::Rect,
    text::Line,
    widgets::{Block, Clear, Paragraph, Wrap},
};

use crate::{scrollbar::ListRows, theme};

use super::{ProviderDialog, Step};

const DIALOG_WIDTH: u16 = 62;
const MESSAGE_ROWS: u16 = 3;
const ERROR_ROWS: u16 = 2;
const CLOSE_BUTTON_LABEL: &str = " Close ";

impl ProviderDialog {
    pub(super) fn layout(&self, screen: Rect) -> (Rect, Rect) {
        let width = screen.width.min(DIALOG_WIDTH);
        let rows = if self.step == Step::Message {
            let message = Paragraph::new(self.message.as_str()).wrap(Wrap { trim: false });
            let text_width = width.saturating_sub(2).max(1);
            let message_rows = message.line_count(text_width);

            u16::try_from(message_rows.saturating_add(1)).unwrap_or(u16::MAX)
        } else {
            self.choices().len() as u16
        };
        let extra = if !self.message.is_empty()
            && matches!(
                self.step,
                Step::ChooseMethod | Step::ChooseModel | Step::EnterKey
            ) {
            ERROR_ROWS
        } else {
            0
        };
        let height = screen
            .height
            .min(rows.max(MESSAGE_ROWS).saturating_add(2 + extra));
        let area = Rect::new(
            screen.x + (screen.width - width) / 2,
            screen.y + (screen.height - height) / 2,
            width,
            height,
        );
        let body = Block::bordered().inner(area);

        (area, body)
    }

    pub(super) fn choice_window(&self, area: Rect, count: usize) -> Range<usize> {
        let rows = ListRows::single_lines(count, area.height);
        self.scroll.borrow().visible(&rows, Some(self.selected))
    }

    pub(in crate::assistant) fn draw(&self, frame: &mut Frame) {
        self.scroll.borrow_mut().clear_geometry();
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
            Step::Message => self.draw_message(frame, body),
            Step::ConnectingCodex => draw_text(frame, body, "Waiting for Codex sign-in…"),
            Step::LoadingModels => draw_text(frame, body, "Loading available models…"),
            Step::Saving => draw_text(frame, body, "Saving provider preferences…"),
            Step::EnterKey => self.draw_key(frame, body),
            _ => self.draw_choices(frame, body),
        }
    }

    fn draw_message(&self, frame: &mut Frame, body: Rect) {
        let button = self.close_button(body);
        let message = Rect {
            height: body.height.saturating_sub(button.height),
            ..body
        };
        draw_text(frame, message, &self.message);

        let style = theme::dialog().fg(theme::BACKGROUND).bg(theme::ACCENT);
        frame.render_widget(Paragraph::new(CLOSE_BUTTON_LABEL).style(style), button);
    }

    pub(super) fn close_button(&self, body: Rect) -> Rect {
        let width = body.width.min(CLOSE_BUTTON_LABEL.len() as u16);
        let height = u16::from(body.height > 1);

        Rect::new(body.right() - width, body.bottom() - height, width, height)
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
        let choices = self.choices();
        let rows = ListRows::single_lines(choices.len(), list.height);
        let mut scroll = self.scroll.borrow_mut();
        let window = scroll.visible(&rows, Some(self.selected));
        let lines = choices
            .into_iter()
            .enumerate()
            .skip(window.start)
            .take(window.len())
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
            .collect::<Vec<_>>();
        frame.render_widget(Paragraph::new(lines), rows.body(list));
        scroll.draw(frame, list, rows, window.start, true);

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
