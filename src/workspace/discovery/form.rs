use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Layout, Margin, Rect},
    text::{Line, Span},
    widgets::Paragraph,
};

use crate::{
    theme,
    workspace::{keybindings::ABSTRACT_HINT, sidebar::Destination},
};

use super::{
    Pane,
    view::{MIN_DETAILS_COLUMNS, MIN_FINDINGS_COLUMNS, MIN_INLINE_PREVIEW_COLUMNS},
};

const LIST_WIDTH: u16 = 28;
pub(super) const SUBJECT_SCROLLBAR_COLUMNS: u16 = 1;
const SPLIT_GAP: u16 = 3;
const MIN_SPLIT_WIDTH: u16 = 68;
const MIN_SPLIT_HEIGHT: u16 = 8;
const MIN_SPACED_HEADING_HEIGHT: u16 = 12;
const MIN_HELP_HEIGHT: u16 = 6;
const MIN_SUBJECT_HELP_HEIGHT: u16 = 9;
const MIN_BUTTON_HEIGHT: u16 = 5;
const BUTTON_GAP: u16 = 2;
const BUTTON_PADDING: u16 = 4;
const BACK_WIDTH: u16 = 12;
const FINDINGS_BUTTON_WIDTH: u16 = 15;
const TOGGLE_WIDTH: u16 = 12;
const BROWSE_TITLE: &str = "Browse arXiv";
const TITLE_TOGGLE_GAP: u16 = 1;
const ABSTRACT_WIDTH: u16 = 12;
const MIN_PADDED_WIDTH: u16 = 24;
// Preserve the result details and thumbnail budget in short Browse panes.
const MIN_INSET_BROWSE_HEIGHT: u16 = 27;

pub(super) struct FormLayout {
    pub(super) body: Rect,
    heading: Rect,
    buttons: Rect,
    help: Rect,
}

impl FormLayout {
    pub(super) fn new(area: Rect, pane: Pane, framed: bool) -> Self {
        let inset = if framed {
            framed_inset(area)
        } else {
            Margin::new(u16::from(area.width >= MIN_PADDED_WIDTH), 0)
        };
        let inner = area.inner(inset);
        let min_help_height = match pane {
            Pane::Categories => MIN_SUBJECT_HELP_HEIGHT,
            Pane::Papers => MIN_HELP_HEIGHT,
        };
        let [heading, _, body, buttons, help] = Layout::vertical([
            Constraint::Length(u16::from(inner.height > 2)),
            Constraint::Length(u16::from(inner.height >= MIN_SPACED_HEADING_HEIGHT)),
            Constraint::Min(0),
            Constraint::Length(u16::from(inner.height >= MIN_BUTTON_HEIGHT)),
            Constraint::Length(u16::from(inner.height >= min_help_height)),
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
                Constraint::Length(LIST_WIDTH + SUBJECT_SCROLLBAR_COLUMNS),
                Constraint::Length(SPLIT_GAP - SUBJECT_SCROLLBAR_COLUMNS),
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

    pub(super) fn draw(
        &self,
        frame: &mut Frame,
        toggle: Rect,
        pane: Pane,
        help: Line<'_>,
        destination: Destination,
    ) {
        let mut heading = self.heading;
        if !toggle.is_empty() {
            heading.width = toggle.x.saturating_sub(heading.x + TITLE_TOGGLE_GAP);
        }
        if !heading.is_empty() {
            let title = Line::styled(BROWSE_TITLE, theme::pane_title(true));
            frame.render_widget(destination.heading(title, heading.width), heading);
        }

        draw_button(frame, toggle, pane.other().label(), false);
        frame.render_widget(Paragraph::new(help), self.help);
    }

    pub(super) fn toggle_area(&self, visible: bool, pane: Pane) -> Rect {
        if !visible || self.heading.is_empty() {
            return Rect::default();
        }

        let label_width = Line::raw(pane.other().label()).width() as u16;
        let title_width = Line::raw(BROWSE_TITLE).width() as u16;
        let remaining = self
            .heading
            .width
            .saturating_sub(title_width + TITLE_TOGGLE_GAP);
        if remaining < label_width {
            // The pane switch is the only action in this row.
            return self.heading;
        }

        let width = TOGGLE_WIDTH.min(remaining);
        button_from_right(self.heading, self.heading.right(), width)
    }

    pub(super) fn button_areas(
        &self,
        back: Option<&str>,
        action: Option<&str>,
        show_findings: bool,
        show_abstract: bool,
    ) -> [Rect; 4] {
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
        let abstract_width = if show_abstract && available >= ABSTRACT_WIDTH {
            ABSTRACT_WIDTH
        } else {
            0
        };
        let findings_width = abstract_width + back_width + FINDINGS_BUTTON_WIDTH + BUTTON_GAP;
        let findings = if show_findings && available >= findings_width {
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
        let abstract_button = Rect {
            width: abstract_width,
            ..row
        };
        [back, primary, findings, abstract_button]
    }

    pub(super) fn draw_buttons(
        frame: &mut Frame,
        [back, primary, findings, abstract_button]: [Rect; 4],
        back_label: Option<&str>,
        action: Option<&str>,
        findings_label: Option<&str>,
    ) {
        if !abstract_button.is_empty() {
            let label = format!("Abstract [{ABSTRACT_HINT}]");
            draw_shortcut_button(frame, abstract_button, &label);
        }
        if let Some(label) = back_label {
            draw_button(frame, back, label, false);
        }
        if let Some(label) = findings_label {
            draw_shortcut_button(frame, findings, label);
        }
        if let Some(label) = action {
            draw_button(frame, primary, label, true);
        }
    }

    pub(super) fn help_area(&self) -> Rect {
        self.help
    }

    pub(super) fn help_width(&self) -> usize {
        usize::from(self.help.width)
    }
}

fn framed_inset(area: Rect) -> Margin {
    if area.height < MIN_INSET_BROWSE_HEIGHT {
        return Margin::new(0, 0);
    }

    // Keep the richest layout that already fits beside the subject column.
    let subjects_width = if area.width >= MIN_SPLIT_WIDTH {
        LIST_WIDTH + SPLIT_GAP
    } else {
        0
    };
    let minimum_width = [
        MIN_SPLIT_WIDTH,
        subjects_width + MIN_INLINE_PREVIEW_COLUMNS,
        subjects_width + MIN_DETAILS_COLUMNS,
        subjects_width + MIN_FINDINGS_COLUMNS,
    ]
    .into_iter()
    .filter(|&width| area.width >= width)
    .max()
    .unwrap_or_default();

    let mut inset = theme::pane_inset(area);
    inset.horizontal = inset.horizontal.min((area.width - minimum_width) / 2);
    inset
}

fn button_from_right(row: Rect, right: u16, width: u16) -> Rect {
    Rect::new(right.saturating_sub(width), row.y, width, row.height)
}

fn draw_button(frame: &mut Frame, area: Rect, label: &str, primary: bool) {
    // A full-cell background keeps the visible button aligned with its hit area.
    let (label, style) = if primary {
        (format!("› {label}"), theme::primary_action())
    } else {
        (label.to_owned(), theme::title(false).bg(theme::SELECTION))
    };

    frame.render_widget(
        Paragraph::new(label)
            .alignment(Alignment::Center)
            .style(style),
        area,
    );
}

fn draw_shortcut_button(frame: &mut Frame, area: Rect, label: &str) {
    // The narrow Findings control may omit its bracketed shortcut.
    let line = if let Some((label, shortcut)) = label.rsplit_once(' ') {
        Line::from(vec![
            Span::raw(label),
            Span::raw(" "),
            Span::styled(shortcut, theme::title(false).bg(theme::KEYCAP)),
        ])
    } else {
        Line::raw(label)
    };

    frame.render_widget(Paragraph::new(line.centered()).style(theme::text()), area);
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
