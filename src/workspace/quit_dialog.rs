use crossterm::event::{Event, KeyCode, KeyEventKind, MouseButton, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Alignment, Margin, Position, Rect},
    style::Modifier,
    widgets::{Block, BorderType, Borders, Clear, Paragraph, Wrap},
};

use crate::theme;

const FORM_WIDTH: u16 = 76;
const FORM_MARGIN: Margin = Margin::new(2, 1);
const FOOTER_HEIGHT: u16 = 4;
const BUTTON_GAP: u16 = 2;
const CANCEL_WIDTH: u16 = 12;
const CANCEL_LABEL: &str = "Cancel";
const QUIT_LABEL: &str = "Quit & discard";
const MESSAGE: &str = "Quitting will discard paper chats, drafts, and any pending AI work.\n\nCancel to return to the workspace.";

#[derive(Default)]
pub(super) struct QuitDialog {
    discard_focused: bool,
    scroll: u16,
}

pub(super) enum DialogAction {
    Cancel,
    Submit,
}

struct FormLayout {
    area: Rect,
    body: Rect,
    buttons: [Rect; 2],
    help: Rect,
    max_scroll: u16,
}

impl FormLayout {
    fn new(screen: Rect) -> Self {
        let width = screen.width.min(FORM_WIDTH);
        let content_width = width.saturating_sub(2 * FORM_MARGIN.horizontal).max(1);
        let lines = Paragraph::new(MESSAGE).wrap(Wrap { trim: false });
        let rows = lines.line_count(content_width) as u16;
        let height = screen.height.min(rows + FOOTER_HEIGHT + 4);
        let area = Rect::new(
            screen.x + (screen.width - width) / 2,
            screen.y + (screen.height - height) / 2,
            width,
            height,
        );
        let inner = area.inner(FORM_MARGIN);
        let body = Rect {
            height: inner.height.saturating_sub(FOOTER_HEIGHT),
            ..inner
        };
        let button_height = inner.height.min(1);
        let action_width = (QUIT_LABEL.len() as u16 + 4).min(inner.width / 2);
        let cancel_width = CANCEL_WIDTH.min(inner.width.saturating_sub(action_width + BUTTON_GAP));
        let quit_x = inner.right().saturating_sub(action_width);
        let buttons = [
            Rect::new(
                quit_x.saturating_sub(cancel_width + BUTTON_GAP),
                body.bottom(),
                cancel_width,
                button_height,
            ),
            Rect::new(quit_x, body.bottom(), action_width, button_height),
        ];
        let help = if inner.height >= FOOTER_HEIGHT {
            Rect::new(inner.x, inner.bottom() - 1, inner.width, 1)
        } else {
            Rect::default()
        };
        Self {
            area,
            body,
            buttons,
            help,
            max_scroll: rows.saturating_sub(body.height),
        }
    }
}

impl QuitDialog {
    pub(super) fn handle(&mut self, event: Event, screen: Rect) -> Option<DialogAction> {
        let layout = FormLayout::new(screen);
        match event {
            Event::Key(key) if key.kind == KeyEventKind::Press => match key.code {
                KeyCode::Esc => return Some(DialogAction::Cancel),
                KeyCode::Left => self.discard_focused = false,
                KeyCode::Right => self.discard_focused = true,
                KeyCode::Up => self.scroll = self.scroll.saturating_sub(1),
                KeyCode::Down => self.scroll = self.scroll.saturating_add(1),
                KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(layout.body.height),
                KeyCode::PageDown => self.scroll = self.scroll.saturating_add(layout.body.height),
                KeyCode::Tab | KeyCode::BackTab => self.discard_focused = !self.discard_focused,
                KeyCode::Enter => {
                    return Some(if self.discard_focused {
                        DialogAction::Submit
                    } else {
                        DialogAction::Cancel
                    });
                }
                _ => {}
            },
            Event::Mouse(mouse) => match mouse.kind {
                MouseEventKind::ScrollUp => self.scroll = self.scroll.saturating_sub(1),
                MouseEventKind::ScrollDown => self.scroll = self.scroll.saturating_add(1),
                MouseEventKind::Down(MouseButton::Left) => {
                    let point = Position::new(mouse.column, mouse.row);
                    let [cancel, quit] = layout.buttons;
                    if cancel.contains(point) {
                        return Some(DialogAction::Cancel);
                    }
                    if quit.contains(point) {
                        return Some(DialogAction::Submit);
                    }
                }
                _ => {}
            },
            _ => {}
        }
        self.scroll = self.scroll.min(layout.max_scroll);
        None
    }

    pub(super) fn draw(&self, frame: &mut Frame) {
        let layout = FormLayout::new(frame.area());
        frame.render_widget(Clear, layout.area);
        frame.render_widget(
            Block::bordered()
                .border_type(BorderType::Rounded)
                .title(" Quit Dactyl? ")
                .style(theme::dialog())
                .border_style(theme::dialog_title()),
            layout.area,
        );
        frame.render_widget(
            Paragraph::new(MESSAGE)
                .wrap(Wrap { trim: false })
                .scroll((self.scroll.min(layout.max_scroll), 0)),
            layout.body,
        );

        let [cancel, quit] = layout.buttons;
        draw_button(frame, cancel, CANCEL_LABEL, !self.discard_focused, false);
        draw_button(frame, quit, QUIT_LABEL, self.discard_focused, true);
        if !layout.help.is_empty() {
            let rule = Rect::new(layout.help.x, layout.help.y - 1, layout.help.width, 1);
            frame.render_widget(
                Block::default()
                    .borders(Borders::TOP)
                    .border_style(theme::muted()),
                rule,
            );
            frame.render_widget(
                Paragraph::new(theme::shortcuts(&[
                    ("←/→", "move"),
                    ("Enter", "activate"),
                    ("Esc", "cancel"),
                ])),
                layout.help,
            );
        }
    }
}

fn draw_button(frame: &mut Frame, area: Rect, label: &str, focused: bool, destructive: bool) {
    let style = match (destructive, focused) {
        (true, true) => theme::dialog().bg(theme::ERROR).fg(theme::BACKGROUND),
        (true, false) => theme::dialog().bg(theme::SELECTION).fg(theme::ERROR),
        (false, true) => theme::dialog().bg(theme::ACCENT).fg(theme::BACKGROUND),
        (false, false) => theme::dialog().bg(theme::SELECTION),
    };
    let label = if focused {
        format!("› {label}")
    } else {
        label.to_owned()
    };
    let style = if focused {
        style.add_modifier(Modifier::BOLD)
    } else {
        style
    };
    frame.render_widget(
        Paragraph::new(label)
            .alignment(Alignment::Center)
            .style(style),
        area,
    );
}
