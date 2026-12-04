// Adapted from Texo v0.4.0 dialog_ui.rs and template_gallery.rs (MIT).
use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Layout, Margin, Rect},
    style::Modifier,
    text::Line,
    widgets::{Block, BorderType, Borders, Clear, Paragraph},
};

use crate::theme;

use super::Pane;

const BASE_FORM_WIDTH: u16 = 76;
const MAX_FORM_WIDTH: u16 = 112;
const WORKSPACE_GUTTER: u16 = 4;
const BODY_ROWS: u16 = 26;
const FORM_MARGIN: Margin = Margin::new(2, 1);
const FOOTER_HEIGHT: u16 = 4;
const LIST_WIDTH: u16 = 23;
const SPLIT_GAP: u16 = 3;

// The right column needs room for titles and a separate line of metadata.
const MIN_SPLIT_WIDTH: u16 = 68;
const MIN_SPLIT_HEIGHT: u16 = 5;
const MIN_BORDER_HEIGHT: u16 = 6;
const MIN_BORDER_WIDTH: u16 = 24;
const MIN_BUTTON_HEIGHT: u16 = 12;
const MIN_SPACED_FOOTER_HEIGHT: u16 = 17;
const MIN_RULE_HEIGHT: u16 = 9;
const CANCEL_WIDTH: u16 = 12;
const BUTTON_GAP: u16 = 2;
const BUTTON_PADDING: u16 = 4;
const FINDINGS_BUTTON_WIDTH: u16 = 15;

pub(super) struct FormLayout {
    area: Rect,
    bordered: bool,
    pub(super) body: Rect,
    buttons: Rect,
    rule: Rect,
    help: Rect,
}

impl FormLayout {
    pub(super) fn new(screen: Rect) -> Self {
        // Keep the compact layout and leave the workspace visible as the dialog grows.
        let width = screen
            .width
            .saturating_sub(2 * WORKSPACE_GUTTER)
            .clamp(BASE_FORM_WIDTH, MAX_FORM_WIDTH)
            .min(screen.width);
        let height = screen.height.min(BODY_ROWS + FOOTER_HEIGHT + 4);
        let area = Rect::new(
            screen.x + (screen.width - width) / 2,
            screen.y + (screen.height - height) / 2,
            width,
            height,
        );
        let bordered = width >= MIN_BORDER_WIDTH && height >= MIN_BORDER_HEIGHT;
        let inner = if bordered {
            area.inner(FORM_MARGIN)
        } else {
            area
        };
        let has_buttons = bordered && height >= MIN_BUTTON_HEIGHT;
        let has_footer_gap = has_buttons && height >= MIN_SPACED_FOOTER_HEIGHT;
        let has_rule = bordered && height >= MIN_RULE_HEIGHT;
        let [body, buttons, _, rule, help] = Layout::vertical([
            Constraint::Min(0),
            Constraint::Length(u16::from(has_buttons)),
            Constraint::Length(u16::from(has_footer_gap)),
            Constraint::Length(u16::from(has_rule)),
            Constraint::Length(u16::from(inner.height > 1)),
        ])
        .areas(inner);

        Self {
            area,
            bordered,
            body,
            buttons,
            rule,
            help,
        }
    }

    pub(super) fn content_areas(&self, pane: Pane) -> [Rect; 2] {
        if self.body.width >= MIN_SPLIT_WIDTH && self.body.height >= MIN_SPLIT_HEIGHT {
            let body = self.body.inner(Margin::new(0, 1));
            let [categories, _, papers] = Layout::horizontal([
                Constraint::Length(LIST_WIDTH),
                Constraint::Length(SPLIT_GAP),
                Constraint::Min(0),
            ])
            .areas(body);
            return [categories, papers];
        }

        match pane {
            Pane::Categories => [self.body, Rect::default()],
            Pane::Papers => [Rect::default(), self.body],
        }
    }

    pub(super) fn draw(&self, frame: &mut Frame, pane: Pane, help: Line<'_>) {
        frame.render_widget(Clear, self.area);
        let surface = Block::default().style(theme::dialog());

        if self.bordered {
            frame.render_widget(
                surface
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .title(" Discover ")
                    .border_style(theme::dialog_title()),
                self.area,
            );
        } else {
            frame.render_widget(surface, self.area);

            // A small unbordered frame spends its first row on the focused panel.
            frame.render_widget(Self::compact_heading(pane), self.body);
        }

        draw_rule(frame, self.rule);
        frame.render_widget(Paragraph::new(help), self.help);
    }

    pub(super) fn compact_heading(pane: Pane) -> Line<'static> {
        Line::styled(
            format!("Discover / {}", pane.label()),
            theme::dialog_title(),
        )
    }

    pub(super) fn button_areas(&self, action: Option<&str>, show_findings: bool) -> [Rect; 3] {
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
        let has_findings =
            show_findings && available >= CANCEL_WIDTH + BUTTON_GAP + FINDINGS_BUTTON_WIDTH;
        let findings = if has_findings {
            button_from_right(row, right, FINDINGS_BUTTON_WIDTH)
        } else {
            Rect::default()
        };
        let cancel_edge = if has_findings {
            findings.x - BUTTON_GAP
        } else {
            right
        };
        let cancel_width = CANCEL_WIDTH.min(cancel_edge.saturating_sub(row.x));
        let cancel = button_from_right(row, cancel_edge, cancel_width);

        [cancel, primary, findings]
    }

    pub(super) fn draw_buttons(
        frame: &mut Frame,
        [cancel, primary, findings]: [Rect; 3],
        cancel_label: &str,
        action: Option<&str>,
        findings_label: Option<&str>,
    ) {
        draw_button(frame, cancel, cancel_label, false);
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

    pub(super) fn compact_title(&self) -> bool {
        !self.bordered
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
    frame.render_widget(
        Block::default()
            .borders(Borders::TOP)
            .border_style(theme::muted()),
        area,
    );
}
