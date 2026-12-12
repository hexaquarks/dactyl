use ratatui::{
    Frame,
    layout::{Constraint, Layout, Margin, Rect},
    text::Line,
};

use crate::{theme, workspace::sidebar::Destination};

use super::{
    Discovery, Pane,
    mouse::HitAreas,
    view::{MIN_DETAILS_COLUMNS, MIN_FINDINGS_COLUMNS, MIN_INLINE_PREVIEW_COLUMNS},
};

const LIST_WIDTH: u16 = 28;
pub(super) const SUBJECT_SCROLLBAR_COLUMNS: u16 = 1;
const SPLIT_GAP: u16 = 3;
const MIN_SPLIT_WIDTH: u16 = 68;
const MIN_SPLIT_HEIGHT: u16 = 8;
const MIN_SPACED_HEADING_HEIGHT: u16 = 12;
const MIN_FOOTER_HEIGHT: u16 = 5;
const MIN_DIVIDER_HEIGHT: u16 = 9;
const HEADER_GAP: u16 = 2;
const BROWSE_TITLE: &str = "Browse arXiv";
const MIN_PADDED_WIDTH: u16 = 24;
// Preserve the result details and thumbnail budget in short Browse panes.
const MIN_INSET_BROWSE_HEIGHT: u16 = 27;

pub(super) struct FormLayout {
    pub(super) body: Rect,
    heading: Rect,
    pub(super) divider: Rect,
    pub(super) footer: Rect,
}

impl FormLayout {
    pub(super) fn new(area: Rect, framed: bool, discovery: &Discovery) -> Self {
        let inset = if framed {
            framed_inset(area)
        } else {
            Margin::new(u16::from(area.width >= MIN_PADDED_WIDTH), 0)
        };
        let inner = area.inner(inset);
        let show_footer = inner.height >= MIN_FOOTER_HEIGHT;
        let paper_actions = discovery.actions_available() && discovery.selected_paper().is_some();
        let show_divider = show_footer && (paper_actions || inner.height >= MIN_DIVIDER_HEIGHT);

        let [heading, _, body, divider, footer] = Layout::vertical([
            Constraint::Length(u16::from(inner.height > 2)),
            Constraint::Length(u16::from(inner.height >= MIN_SPACED_HEADING_HEIGHT)),
            Constraint::Min(0),
            Constraint::Length(u16::from(show_divider)),
            Constraint::Length(u16::from(show_footer)),
        ])
        .areas(inner);

        Self {
            body,
            heading,
            divider,
            footer,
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

    pub(super) fn draw_heading(
        &self,
        frame: &mut Frame,
        destination: Destination,
        toggle: Option<Pane>,
        show_search: bool,
        hits: &mut HitAreas,
    ) {
        let mut heading = self.heading;
        if heading.is_empty() {
            return;
        }

        let title_width = Line::raw(BROWSE_TITLE).width() as u16;
        if let Some(pane) = toggle {
            let label = pane.label();
            let mut control = theme::shortcuts(&[("Tab", label)]);
            if control.width() as u16 + HEADER_GAP + title_width > heading.width {
                control = Line::styled(label, theme::title(false).bg(theme::SELECTION));
            }

            hits.pane_toggle = draw_header_control(frame, &mut heading, control);
        }

        if show_search {
            let available = heading.width.saturating_sub(title_width + HEADER_GAP);
            let mut search = theme::shortcuts(&[("/", "Search")]);
            if search.width() > usize::from(available) {
                search = Line::from(theme::keycap("/"));
            }

            if search.width() <= usize::from(available) {
                hits.search = draw_header_control(frame, &mut heading, search);
            }
        }

        if heading.width >= title_width {
            let title = Line::styled(BROWSE_TITLE, theme::pane_title(true));
            frame.render_widget(destination.heading(title, heading.width), heading);
        }
    }
}

fn draw_header_control(frame: &mut Frame, heading: &mut Rect, line: Line<'_>) -> Rect {
    let width = heading.width.min(line.width() as u16);
    let area = Rect::new(heading.right() - width, heading.y, width, 1);
    frame.render_widget(line, area);
    heading.width = heading.width.saturating_sub(width + HEADER_GAP);
    area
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

pub(super) fn draw_rule(frame: &mut Frame, area: Rect) {
    use ratatui::widgets::{Block, Borders};

    frame.render_widget(
        Block::default()
            .borders(Borders::TOP)
            .border_style(theme::muted()),
        area,
    );
}
