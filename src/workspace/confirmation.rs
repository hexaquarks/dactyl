use crossterm::event::{Event, KeyCode, KeyEventKind, MouseButton, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Alignment, Margin, Position, Rect},
    style::{Modifier, Style},
    text::Line,
    widgets::{Block, BorderType, Clear, Paragraph, Wrap},
};

use super::research::SavedMemberships;
use crate::math::render_prose;
use crate::paper::{Paper, PaperId};
use crate::theme;

const FORM_WIDTH: u16 = 76;
const FORM_MARGIN: Margin = Margin::new(theme::PANEL_PADDING, 1);
const FOOTER_HEIGHT: u16 = 4;
const BUTTON_RULE_AND_HELP_ROWS: u16 = 3;
const BUTTON_GAP: u16 = 2;
const CANCEL_WIDTH: u16 = 12;
const BUTTON_PADDING: u16 = 4;
const BODY_SPACING_ROWS: u16 = 2;
const CANCEL_LABEL: &str = "Cancel";

pub(super) enum ConfirmedAction {
    Quit,
    Remove(PaperId, SavedMemberships),
}

pub(super) struct Confirmation {
    action: ConfirmedAction,
    message: String,
    submit_focused: bool,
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
    rule: Rect,
    help: Rect,
    max_scroll: u16,
}

impl FormLayout {
    fn new(screen: Rect, message: &str, submit_label: &str) -> Self {
        let width = screen.width.min(FORM_WIDTH);
        let content_width = width.saturating_sub(2 * FORM_MARGIN.horizontal).max(1);
        let lines = Paragraph::new(message).wrap(Wrap { trim: false });
        let rows = u16::try_from(lines.line_count(content_width)).unwrap_or(u16::MAX);
        let form_chrome = FOOTER_HEIGHT + 2 * FORM_MARGIN.vertical + BODY_SPACING_ROWS;
        let height = screen.height.min(rows.saturating_add(form_chrome));

        let area = Rect::new(
            screen.x + (screen.width - width) / 2,
            screen.y + (screen.height - height) / 2,
            width,
            height,
        );
        let inner = area.inner(FORM_MARGIN);
        // Give up the gap, then the shortcuts, before scrolling the message.
        let available = inner.height.saturating_sub(rows);
        let compact_footer = available < BUTTON_RULE_AND_HELP_ROWS
            || usize::from(inner.width) < confirmation_shortcuts("select").width();
        let footer = if compact_footer {
            1
        } else {
            available.min(FOOTER_HEIGHT)
        };
        let body = Rect {
            height: inner.height.saturating_sub(footer),
            ..inner
        };

        let button_height = inner.height.min(1);
        let action_width = (submit_label.len() as u16 + BUTTON_PADDING).min(inner.width / 2);
        let cancel_width = CANCEL_WIDTH.min(inner.width.saturating_sub(action_width + BUTTON_GAP));
        let submit_x = inner.right().saturating_sub(action_width);
        let buttons = [
            Rect::new(
                submit_x.saturating_sub(cancel_width + BUTTON_GAP),
                body.bottom(),
                cancel_width,
                button_height,
            ),
            Rect::new(submit_x, body.bottom(), action_width, button_height),
        ];

        let help_rows = u16::from(!compact_footer);
        let mut shortcuts = super::view::dialog_content(area);

        // Compact confirmations need the full message width for all three bindings.
        if usize::from(shortcuts.width) < confirmation_shortcuts("select").width() {
            shortcuts = inner;
        }

        let [_, rule, help] = super::view::shortcut_rows(shortcuts, help_rows, 1);

        Self {
            area,
            body,
            buttons,
            rule,
            help,
            max_scroll: rows.saturating_sub(body.height),
        }
    }
}

impl Confirmation {
    pub(super) fn quit() -> Self {
        Self {
            action: ConfirmedAction::Quit,
            message: "Unsaved paper chats, drafts, and pending AI work will be discarded.".into(),
            submit_focused: false,
            scroll: 0,
        }
    }

    pub(super) fn remove(paper: &Paper, memberships: SavedMemberships) -> Self {
        let finished = if memberships.finished {
            "\nFinished status cleared"
        } else {
            ""
        };
        Self {
            action: ConfirmedAction::Remove(paper.id.clone(), memberships),
            message: format!(
                "{}\nMemberships removed\n{} active, {} archived, {} queue{finished}\n\n{}\n\nThe PDF, notes, and chat are kept.",
                paper.id,
                memberships.projects.active,
                memberships.projects.archived,
                usize::from(memberships.queued),
                render_prose(&paper.title)
            ),
            submit_focused: false,
            scroll: 0,
        }
    }

    pub(super) fn into_action(self) -> ConfirmedAction {
        self.action
    }

    fn labels(&self) -> (&'static str, &'static str) {
        match self.action {
            ConfirmedAction::Quit => (" Quit Didakt? ", "Quit & discard"),
            ConfirmedAction::Remove(..) => (" Remove from Library? ", "Remove"),
        }
    }

    pub(super) fn handle(&mut self, event: Event, screen: Rect) -> Option<DialogAction> {
        let (_, submit_label) = self.labels();
        let layout = FormLayout::new(screen, &self.message, submit_label);

        match event {
            Event::Key(key) if key.kind == KeyEventKind::Press => match key.code {
                KeyCode::Esc => return Some(DialogAction::Cancel),
                KeyCode::Left => self.submit_focused = false,
                KeyCode::Right => self.submit_focused = true,
                KeyCode::Up => self.scroll = self.scroll.saturating_sub(1),
                KeyCode::Down => self.scroll = self.scroll.saturating_add(1),
                KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(layout.body.height),
                KeyCode::PageDown => self.scroll = self.scroll.saturating_add(layout.body.height),
                KeyCode::Tab | KeyCode::BackTab => self.submit_focused = !self.submit_focused,
                KeyCode::Enter => {
                    return Some(if self.submit_focused {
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
                    let [cancel, submit] = layout.buttons;
                    if cancel.contains(point) {
                        return Some(DialogAction::Cancel);
                    }
                    if submit.contains(point) {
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

    pub(super) fn hover_actions(&self, frame: &mut Frame, hover: &theme::Hover) {
        let (_, submit_label) = self.labels();
        let layout = FormLayout::new(frame.area(), &self.message, submit_label);
        hover.paint_all(frame, layout.buttons);
    }

    pub(super) fn draw(&self, frame: &mut Frame) {
        let (title, submit_label) = self.labels();
        let layout = FormLayout::new(frame.area(), &self.message, submit_label);

        frame.render_widget(Clear, layout.area);
        frame.render_widget(
            Block::bordered()
                .border_type(BorderType::Rounded)
                .title(Line::styled(title, theme::title(true)))
                .style(theme::dialog())
                .border_style(theme::focus_rail(true)),
            layout.area,
        );
        frame.render_widget(
            Paragraph::new(self.message.as_str())
                .wrap(Wrap { trim: false })
                .scroll((self.scroll.min(layout.max_scroll), 0)),
            layout.body,
        );

        let [cancel, submit] = layout.buttons;
        draw_button(frame, cancel, CANCEL_LABEL, !self.submit_focused, false);
        draw_button(frame, submit, submit_label, self.submit_focused, true);
        if !layout.help.is_empty() {
            super::view::draw_footer_rule(frame, layout.rule);

            let mut help = confirmation_shortcuts("activate");
            if help.width() > usize::from(layout.help.width) {
                help = confirmation_shortcuts("select");
            }

            frame.render_widget(Paragraph::new(help), layout.help);
        }
    }
}

fn confirmation_shortcuts(enter_label: &str) -> Line<'static> {
    theme::shortcuts(&[("←/→", "move"), ("Enter", enter_label), ("Esc", "cancel")])
}

fn draw_button(frame: &mut Frame, area: Rect, label: &str, focused: bool, destructive: bool) {
    let style = match (destructive, focused) {
        (true, true) => Style::new().bg(theme::ERROR).fg(theme::CANVAS),
        (true, false) => Style::new().fg(theme::ERROR),
        (false, true) => theme::focus_rail(true).bg(theme::SELECTION),
        (false, false) => theme::title(false),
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
