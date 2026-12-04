use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Layout, Margin, Rect},
    style::Modifier,
    text::Line,
    widgets::Paragraph,
};

use crate::theme;

use super::Pane;

const LIST_WIDTH: u16 = 24;
const SPLIT_GAP: u16 = 3;
const MIN_SPLIT_WIDTH: u16 = 68;
const MIN_SPLIT_HEIGHT: u16 = 8;
const MIN_SPACED_HEADING_HEIGHT: u16 = 12;
const MIN_HELP_HEIGHT: u16 = 9;
const MIN_BUTTON_HEIGHT: u16 = 5;
const BUTTON_GAP: u16 = 2;
const BUTTON_PADDING: u16 = 4;
const BACK_WIDTH: u16 = 10;
const FINDINGS_BUTTON_WIDTH: u16 = 15;
const TOGGLE_WIDTH: u16 = 12;

pub(super) struct FormLayout {
    pub(super) body: Rect,
    heading: Rect,
    buttons: Rect,
    help: Rect,
}

impl FormLayout {
    pub(super) fn new(area: Rect) -> Self {
        let inner = area.inner(Margin::new(u16::from(area.width > 2), 0));
        let [heading, _, body, buttons, help] = Layout::vertical([
            Constraint::Length(u16::from(inner.height > 1)),
            Constraint::Length(u16::from(inner.height >= MIN_SPACED_HEADING_HEIGHT)),
            Constraint::Min(0),
            Constraint::Length(u16::from(inner.height >= MIN_BUTTON_HEIGHT)),
            Constraint::Length(u16::from(inner.height >= MIN_HELP_HEIGHT)),
        ])
        .areas(inner);

        Self {
            body,
            heading,
            buttons,
            help,
        }
    }

    pub(super) fn content_areas(&self, pane: Pane) -> [Rect; 2] {
        if self.body.width >= MIN_SPLIT_WIDTH && self.body.height >= MIN_SPLIT_HEIGHT {
            let [subjects, _, papers] = Layout::horizontal([
                Constraint::Length(LIST_WIDTH),
                Constraint::Length(SPLIT_GAP),
                Constraint::Fill(1),
            ])
            .areas(self.body);
            return [subjects, papers];
        }

        match pane {
            Pane::Categories => [self.body, Rect::default()],
            Pane::Papers => [Rect::default(), self.body],
        }
    }

    pub(super) fn draw(&self, frame: &mut Frame, toggle: Rect, pane: Pane, help: Line<'_>) {
        frame.render_widget(
            Line::styled("Browse arXiv", theme::pane_title(true)),
            self.heading,
        );
        draw_button(frame, toggle, pane.other().label(), false);
        frame.render_widget(Paragraph::new(help), self.help);
    }

    pub(super) fn toggle_area(&self, visible: bool) -> Rect {
        if !visible || self.heading.width < TOGGLE_WIDTH * 2 {
            return Rect::default();
        }

        button_from_right(self.heading, self.heading.right(), TOGGLE_WIDTH)
    }

    pub(super) fn button_areas(
        &self,
        back: Option<&str>,
        action: Option<&str>,
        show_findings: bool,
    ) -> [Rect; 3] {
        let row = self.buttons;
        let action_width = action.map_or(0, |label| {
            (label.chars().count() as u16 + BUTTON_PADDING).min(row.width / 2)
        });
        let primary = button_from_right(row, row.right(), action_width);
        let right = if action.is_some() {
            primary.x.saturating_sub(BUTTON_GAP)
        } else {
            row.right()
        };
        let available = right.saturating_sub(row.x);
        let back_width = if back.is_some() {
            BACK_WIDTH.min(available)
        } else {
            0
        };
        let findings = if show_findings && available >= back_width + FINDINGS_BUTTON_WIDTH {
            button_from_right(row, right, FINDINGS_BUTTON_WIDTH)
        } else {
            Rect::default()
        };
        let back_edge = if findings.is_empty() {
            right
        } else {
            findings.x.saturating_sub(BUTTON_GAP)
        };
        let back_width = back_width.min(back_edge.saturating_sub(row.x));
        let back = button_from_right(row, back_edge, back_width);

        [back, primary, findings]
    }

    pub(super) fn draw_buttons(
        frame: &mut Frame,
        [back, primary, findings]: [Rect; 3],
        back_label: Option<&str>,
        action: Option<&str>,
        findings_label: Option<&str>,
    ) {
        if let Some(label) = back_label {
            draw_button(frame, back, label, false);
        }
        if let Some(label) = findings_label {
            draw_button(frame, findings, label, false);
        }
        if let Some(label) = action {
            draw_button(frame, primary, label, true);
        }
    }

    pub(super) fn help_width(&self) -> usize {
        usize::from(self.help.width)
    }
}

fn button_from_right(row: Rect, right: u16, width: u16) -> Rect {
    Rect::new(right.saturating_sub(width), row.y, width, row.height)
}

fn draw_button(frame: &mut Frame, area: Rect, label: &str, focused: bool) {
    // A full-cell background keeps the visible button aligned with its hit area.
    let (label, style) = if focused {
        (
            format!("› {label}"),
            theme::dialog()
                .bg(theme::ACCENT)
                .fg(theme::BACKGROUND)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        (label.to_owned(), theme::dialog().bg(theme::SELECTION))
    };

    frame.render_widget(
        Paragraph::new(label)
            .alignment(Alignment::Center)
            .style(style),
        area,
    );
}

pub(super) fn draw_rule(frame: &mut Frame, area: Rect) {
    use ratatui::widgets::{Block, Borders};

    frame.render_widget(
        Block::default()
            .borders(Borders::TOP)
            .border_style(theme::muted()),
        area,
    );
}
