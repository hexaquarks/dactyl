use ratatui::{
    Frame,
    layout::{Position, Rect},
    text::{Line, Span},
};

use crate::theme;

const SEGMENT_PADDING: &str = " ";
const SEPARATOR: &str = " | ";
const HEADER_GAP: &str = "  ";
const COMPACT_HEADER_GAP: &str = " ";
const CHAT_WIDTH: u16 = segment_width(PaperSideMode::Chat);
const NOTES_OFFSET: u16 = CHAT_WIDTH + SEPARATOR.len() as u16;
pub(super) const SEGMENTS_WIDTH: u16 = NOTES_OFFSET + segment_width(PaperSideMode::Notes);
pub(super) const SWITCH_KEY: &str = "Ctrl-x m";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PaperSideMode {
    Chat,
    Notes,
}

impl PaperSideMode {
    const fn label(self) -> &'static str {
        match self {
            Self::Chat => "AI Chat",
            Self::Notes => "Notes",
        }
    }

    pub(super) fn opposite(self) -> Self {
        match self {
            Self::Chat => Self::Notes,
            Self::Notes => Self::Chat,
        }
    }

    fn segment(self, active: Self) -> Span<'static> {
        let style = if self == active {
            theme::text().fg(theme::BACKGROUND).bg(theme::ACCENT).bold()
        } else {
            theme::text()
        };
        Span::styled(
            format!("{SEGMENT_PADDING}{}{SEGMENT_PADDING}", self.label()),
            style,
        )
    }
}

const fn segment_width(mode: PaperSideMode) -> u16 {
    (mode.label().len() + 2 * SEGMENT_PADDING.len()) as u16
}

pub(super) fn mode_at(area: Rect, point: Position) -> Option<PaperSideMode> {
    if !area.contains(point) {
        return None;
    }

    let column = point.x - area.x;
    if column < CHAT_WIDTH {
        Some(PaperSideMode::Chat)
    } else if (NOTES_OFFSET..SEGMENTS_WIDTH).contains(&column) {
        Some(PaperSideMode::Notes)
    } else {
        None
    }
}

pub(super) fn draw_heading(frame: &mut Frame, area: Rect, active: PaperSideMode, page: usize) {
    if area.is_empty() {
        return;
    }

    let mut heading = Line::from(vec![
        PaperSideMode::Chat.segment(active),
        Span::styled(SEPARATOR, theme::muted()),
        PaperSideMode::Notes.segment(active),
    ]);
    let keycap = theme::keycap(SWITCH_KEY);
    // Reserve the longer destination in both modes so the PDF context stays in place.
    let switch_width = keycap.width() + 1 + PaperSideMode::Chat.label().len();
    let has_shortcut = heading.width() + HEADER_GAP.len() + switch_width <= usize::from(area.width);
    let context_width = if has_shortcut {
        usize::from(area.width) - switch_width - COMPACT_HEADER_GAP.len()
    } else {
        usize::from(area.width)
    };

    let context = Span::styled(format!("PDF {page}"), theme::muted());
    let context_gap = if heading.width() + HEADER_GAP.len() + context.width() <= context_width {
        HEADER_GAP
    } else {
        COMPACT_HEADER_GAP
    };
    if heading.width() + context_gap.len() + context.width() <= context_width {
        heading.push_span(context_gap);
        heading.push_span(context);
    }
    frame.render_widget(heading, area);

    if has_shortcut {
        let destination = format!(" {}", active.opposite().label());
        let switch =
            Line::from(vec![keycap, Span::styled(destination, theme::text())]).right_aligned();
        frame.render_widget(switch, area);
    }
}

impl super::Workspace {
    pub(super) fn paper_side_mode(&self) -> PaperSideMode {
        if self.notes.visible {
            PaperSideMode::Notes
        } else {
            PaperSideMode::Chat
        }
    }
}
