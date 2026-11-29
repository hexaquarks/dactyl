use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position, Rect},
    style::{Color, Style, Stylize},
    text::{Line, Span},
    widgets::{Paragraph, Wrap},
};

use super::Assistant;
use super::prompt::Turn;
use super::session::Conversation;

const COMPOSER_HEIGHT: u16 = 1;
const MIN_HINTS_HEIGHT: u16 = 7;
const HINT_ROWS: u16 = 2;
const FULL_HINTS_WIDTH: u16 = 22;

impl Assistant {
    pub fn draw(
        &self,
        frame: &mut Frame,
        area: Rect,
        current_page: Option<usize>,
        focused: bool,
        accent: Color,
        muted: Color,
    ) {
        if area.is_empty() {
            return;
        }

        let (Some(conversation), Some(page)) = (self.conversation(), current_page) else {
            frame.render_widget(wrapped("Open a paper to ask about it.").fg(muted), area);
            return;
        };

        let feedback = self.feedback().fg(accent);
        let heading_height = u16::from(area.height > COMPOSER_HEIGHT);
        let feedback_capacity = feedback_capacity(area);
        let feedback_height = line_count(&feedback, area.width).min(feedback_capacity);
        let hints_height = if area.height >= MIN_HINTS_HEIGHT
            && feedback_capacity.saturating_sub(feedback_height) >= HINT_ROWS
        {
            HINT_ROWS
        } else {
            0
        };

        let [heading, transcript, feedback_area, composer, hints] = Layout::vertical([
            Constraint::Length(heading_height),
            Constraint::Fill(1),
            Constraint::Length(feedback_height),
            Constraint::Length(COMPOSER_HEIGHT),
            Constraint::Length(hints_height),
        ])
        .areas(area);

        draw_heading(frame, heading, conversation, page, accent, muted);
        draw_transcript(frame, transcript, conversation, self.turns(), accent, muted);
        frame.render_widget(feedback, feedback_area);
        draw_composer(
            frame,
            composer,
            &conversation.draft,
            focused && !self.is_pending(),
            accent,
            muted,
        );
        draw_hints(frame, hints, muted);
    }

    pub(crate) fn feedback_fits(&self, area: Rect) -> bool {
        line_count(&self.feedback(), area.width) <= feedback_capacity(area)
    }

    fn feedback(&self) -> Paragraph<'static> {
        let status = if self.is_pending() {
            "Waiting for Codex. Esc cancels.".to_owned()
        } else {
            self.notice()
                .map(|notice| notice.to_string())
                .unwrap_or_default()
        };

        wrapped(status)
    }
}

fn feedback_capacity(area: Rect) -> u16 {
    let heading_height = u16::from(area.height > COMPOSER_HEIGHT);

    area.height.saturating_sub(heading_height + COMPOSER_HEIGHT)
}

fn draw_heading(
    frame: &mut Frame,
    area: Rect,
    conversation: &Conversation,
    page: usize,
    accent: Color,
    muted: Color,
) {
    let heading = Line::from(vec![
        Span::styled(conversation.level.label(), Style::new().fg(accent).bold()),
        Span::styled(format!("  PDF {page}"), Style::new().fg(muted)),
    ]);

    frame.render_widget(heading, area);
}

fn draw_transcript(
    frame: &mut Frame,
    area: Rect,
    conversation: &Conversation,
    turns: &[Turn],
    accent: Color,
    muted: Color,
) {
    if area.is_empty() {
        return;
    }
    if turns.is_empty() {
        frame.render_widget(
            wrapped("Ask about a result, method, or passage.").fg(muted),
            area,
        );
        return;
    }

    let mut lines = Vec::new();
    let mut latest_turn = 0;

    for turn in turns {
        latest_turn = lines.len();
        lines.push(Line::styled(&turn.question, Style::new().fg(accent).bold()));
        lines.extend(turn.answer.lines().map(Line::raw));
        lines.push(Line::default());
    }
    lines.pop();

    let offset = conversation.scroll.get().unwrap_or_else(|| {
        // A new reply starts at its first line so long answers do not open at the end.
        let earlier_turns = Paragraph::new(lines[..latest_turn].to_vec()).wrap(Wrap { trim: true });

        line_count(&earlier_turns, area.width)
    });
    let transcript = Paragraph::new(lines).wrap(Wrap { trim: true });
    let last_offset = line_count(&transcript, area.width).saturating_sub(area.height);
    let offset = offset.min(last_offset);

    conversation.scroll.set(Some(offset));
    frame.render_widget(transcript.scroll((offset, 0)), area);
}

fn draw_composer(
    frame: &mut Frame,
    area: Rect,
    draft: &str,
    focused: bool,
    accent: Color,
    muted: Color,
) {
    if area.is_empty() {
        return;
    }

    let text = if draft.is_empty() {
        Span::styled("Type a question", Style::new().fg(muted))
    } else {
        Span::raw(draft)
    };
    let composer = Line::from(vec![Span::styled("> ", Style::new().fg(accent)), text]);
    let draft_width = Line::raw(draft).width();
    let cursor_column = "> ".len() + draft_width;
    let last_column = area.width.saturating_sub(1);
    let cursor_column = u16::try_from(cursor_column).unwrap_or(u16::MAX);
    let horizontal_offset = cursor_column.saturating_sub(last_column);

    frame.render_widget(
        Paragraph::new(composer).scroll((0, horizontal_offset)),
        area,
    );

    if focused {
        frame.set_cursor_position(Position::new(
            area.x + cursor_column.min(last_column),
            area.y,
        ));
    }
}

fn draw_hints(frame: &mut Frame, area: Rect, muted: Color) {
    if area.is_empty() {
        return;
    }

    let hints = if area.width >= FULL_HINTS_WIDTH {
        "Enter Ask   ←→ Level\nCtrl+E Explain ↑↓ Read"
    } else {
        "Enter Ask\nCtrl+E Explain"
    };

    frame.render_widget(Paragraph::new(hints).fg(muted), area);
}

fn wrapped(text: impl Into<ratatui::text::Text<'static>>) -> Paragraph<'static> {
    Paragraph::new(text).wrap(Wrap { trim: true })
}

fn line_count(paragraph: &Paragraph<'_>, width: u16) -> u16 {
    u16::try_from(paragraph.line_count(width)).unwrap_or(u16::MAX)
}
