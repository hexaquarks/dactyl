use std::ops::Range;

use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::{Block, BorderType, Clear, Paragraph, Wrap},
};

use crate::assistant::{ExplanationLevel, panel::draw_chat_status};
use crate::{scrollbar::ListRows, theme};

use super::{Command, ProviderDialog, Step};

const DIALOG_WIDTH: u16 = 62;
const MESSAGE_ROWS: u16 = 3;
const ERROR_ROWS: u16 = 2;
const MODEL_HEADING_ROWS: u16 = 2;
const CURRENT_MODEL_SUFFIX: &str = " (current)";
const CLOSE_BUTTON_LABEL: &str = " Close ";

impl ProviderDialog {
    fn centered_layout(&self, screen: Rect) -> (Rect, Rect) {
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

    pub(in crate::assistant) fn hover_actions(&self, frame: &mut Frame, hover: &theme::Hover) {
        let body = self.body.get();
        if self.step == Step::Message {
            hover.paint(frame, self.close_button(body));
            return;
        }

        let area = self.choice_area(body);
        let count = self.choices().len();
        let window = self.choice_window(area, count);
        let body = ListRows::single_lines(count, area.height).body(area);

        hover.paint_rows(frame, body.rows().take(window.len()));
    }

    pub(in crate::assistant) fn draw(
        &self,
        frame: &mut Frame,
        chat: Rect,
        model: &str,
        level: Option<ExplanationLevel>,
    ) {
        self.scroll.borrow_mut().clear_geometry();
        let body = if self.picking_model() && !chat.is_empty() {
            self.draw_model_panel(frame, theme::paper_side_content(chat), model, level)
        } else {
            self.draw_centered_panel(frame)
        };

        // Clicks and hover must use the same rows as the last rendered frame.
        if self.body.replace(body) != body {
            self.scroll.borrow_mut().reveal_selection();
        }
        if body.is_empty() {
            return;
        }

        match self.step {
            Step::Message => self.draw_message(frame, body),
            Step::ConnectingCodex => {
                draw_text(frame, body, "Waiting for Codex sign-in…", theme::muted())
            }
            Step::LoadingModels => {
                draw_text(frame, body, "Loading available models…", theme::muted())
            }
            Step::Saving => draw_text(frame, body, "Saving provider preferences…", theme::muted()),
            Step::EnterKey => self.draw_key(frame, body),
            _ => self.draw_choices(frame, body, model),
        }
    }

    fn draw_model_panel(
        &self,
        frame: &mut Frame,
        chat: Rect,
        model: &str,
        level: Option<ExplanationLevel>,
    ) -> Rect {
        // Replace the composer while picking. Keep the committed model below the list.
        let status_height = u16::from(chat.height > 1);
        let bottom = chat.bottom() - status_height;
        let status = Rect::new(chat.x, bottom, chat.width, status_height);
        frame.render_widget(Clear, status);
        draw_chat_status(frame, status, model, level);

        let available = chat.height - status_height;
        let error_rows = self.error_rows(chat.width);
        let rows = (self.models.len() as u16)
            .max(MESSAGE_ROWS)
            .saturating_add(error_rows);
        let heading = if available.saturating_sub(error_rows) > MODEL_HEADING_ROWS {
            MODEL_HEADING_ROWS
        } else {
            0
        };
        let height = available.min(rows.saturating_add(heading));
        let area = Rect::new(chat.x, bottom - height, chat.width, height);

        frame.render_widget(Clear, area);
        frame.render_widget(Block::default().style(theme::dialog()), area);
        if heading > 0 {
            let title = Line::styled("   Choose a model", theme::title(true));
            frame.render_widget(title, area);
        }

        Rect::new(area.x, area.y + heading, area.width, area.height - heading)
    }

    fn draw_centered_panel(&self, frame: &mut Frame) -> Rect {
        let (area, body) = self.centered_layout(frame.area());
        if area.is_empty() {
            return body;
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
                .border_type(BorderType::Rounded)
                .border_style(theme::focus_rail(true))
                .title(Line::styled(title, theme::title(true)))
                .style(theme::dialog()),
            area,
        );

        body
    }

    fn draw_message(&self, frame: &mut Frame, body: Rect) {
        let button = self.close_button(body);
        let message = Rect {
            height: body.height.saturating_sub(button.height),
            ..body
        };
        draw_text(frame, message, &self.message, theme::title(false));
        frame.render_widget(
            Line::styled(CLOSE_BUTTON_LABEL, theme::primary_action()),
            button,
        );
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
            Line::from(vec![
                Span::styled(" › ", theme::focus_rail(true)),
                Span::styled(mask, theme::title(false)),
            ])
            .style(theme::dialog().bg(theme::SELECTION)),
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
        draw_text(
            frame,
            below_input,
            &self.message,
            Style::new().fg(theme::ERROR),
        );
    }

    fn draw_choices(&self, frame: &mut Frame, body: Rect, model: &str) {
        let list = self.choice_area(body);
        let choices = self.choices();
        let rows = ListRows::single_lines(choices.len(), list.height);
        let mut scroll = self.scroll.borrow_mut();
        let window = scroll.visible(&rows, Some(self.selected));
        let choices = choices.into_iter().enumerate().skip(window.start);

        for ((index, choice), row) in choices.zip(rows.body(list).rows()) {
            let selected = index == self.selected;
            let line = if self.step == Step::ChooseModel {
                let current = self.command == Command::Model && choice == model;
                model_row(choice, selected, current, row.width)
            } else {
                provider_row(choice, selected)
            };

            let style = line.style;
            frame.render_widget(Paragraph::new(line).style(style), row);
        }

        scroll.draw(frame, list, rows, window.start, true);

        let feedback = Rect::new(body.x, list.bottom(), body.width, body.height - list.height);
        draw_text(
            frame,
            feedback,
            &self.message,
            Style::new().fg(theme::ERROR),
        );
    }

    fn error_rows(&self, width: u16) -> u16 {
        if self.message.is_empty() {
            return 0;
        }
        if self.step != Step::ChooseModel {
            return ERROR_ROWS;
        }

        let message = Paragraph::new(self.message.as_str()).wrap(Wrap { trim: false });
        u16::try_from(message.line_count(width.max(1))).unwrap_or(u16::MAX)
    }

    pub(super) fn choice_area(&self, body: Rect) -> Rect {
        let keep_choice = self.step != Step::ChooseModel || !self.models.is_empty();
        let available = body.height.saturating_sub(u16::from(keep_choice));
        let message_rows = self.error_rows(body.width).min(available);

        Rect {
            height: body.height - message_rows,
            ..body
        }
    }
}

fn model_row(label: &str, selected: bool, current: bool, width: u16) -> Line<'_> {
    let marker = if selected { " › " } else { "   " };
    let mut line = Line::from(vec![Span::raw(marker), Span::raw(label)]);
    if current && line.width() + CURRENT_MODEL_SUFFIX.len() <= usize::from(width) {
        line.push_span(CURRENT_MODEL_SUFFIX);
    }

    if selected {
        line.style(Style::new().fg(theme::CANVAS).bg(theme::ACCENT).bold())
    } else {
        line.style(theme::dialog())
    }
}

fn provider_row(choice: &str, selected: bool) -> Line<'_> {
    let marker = if selected { " › " } else { "   " };
    let background = if selected {
        theme::SELECTION
    } else {
        theme::DIALOG_BACKGROUND
    };

    Line::from(vec![
        Span::styled(marker, theme::focus_rail(selected)),
        Span::styled(choice, theme::title(selected)),
    ])
    .style(theme::dialog().bg(background))
}

fn draw_text(frame: &mut Frame, area: Rect, text: &str, style: Style) {
    if !area.is_empty() && !text.is_empty() {
        frame.render_widget(
            Paragraph::new(text).style(style).wrap(Wrap { trim: false }),
            area,
        );
    }
}
