// Adapted from Texo 0.4.0 chat_view.rs and chat_transcript.rs. See LICENSE.

mod composer;

use std::borrow::Cow;

use ratatui::{
    Frame,
    buffer::CellWidth,
    layout::{Constraint, Layout, Margin, Position, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph, Wrap},
};
use unicode_segmentation::UnicodeSegmentation;

use crate::markdown::{self, wrap_text};
use crate::theme;

use self::composer::DraftRows;
use super::Assistant;
use super::citations::{self, Link};
use super::prompt::{ExplanationLevel, Turn};
use super::provider::has_inline_pdf_citation;
use super::session::{AnswerJob, Conversation, Notice, PendingReply};

const CONTINUATION: &str = "   ";
const MIN_COMPOSER_ROWS: u16 = 1;
const HEADING_AND_STATUS_ROWS: u16 = 2;
const MAX_COMPOSER_ROWS: u16 = 6;
const INPUT_VERTICAL_PADDING: u16 = 1;
const MIN_DRAFT_ROWS_BEFORE_HEADER_GAP: u16 = 3;
const MIN_PADDED_COMPOSER_WIDTH: u16 = 38;
const MIN_HISTORY_ROWS: u16 = 6;
const CHAT_TAB_SPACES: &str = "    ";
// Reserve a separator, an answer heading, its blank line, and the first body row.
const PENDING_REPLY_ROWS: usize = 4;
const EVIDENCE_LIMIT_HEADING: &str = "Evidence limit";
const THINKING_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

impl Assistant {
    pub fn draw(
        &self,
        frame: &mut Frame,
        area: Rect,
        current_page: Option<usize>,
        focused: bool,
        _accent: Color,
        _muted: Color,
    ) {
        if area.is_empty() {
            return;
        }

        frame.render_widget(Block::default().style(theme::text()), area);
        let inner = theme::paper_side_content(area);
        let (Some(conversation), Some(_)) = (self.conversation(), current_page) else {
            let message_area = Rect::new(
                inner.x,
                inner.y + 1,
                inner.width,
                inner.height.saturating_sub(1),
            );
            frame.render_widget(
                Paragraph::new("No paper open").style(theme::muted()),
                message_area,
            );
            return;
        };

        let feedback = self.feedback(inner.width);
        let feedback_height = self.feedback_height(inner, &feedback);
        let layout = ChatLayout::new(
            inner,
            feedback_height,
            conversation,
            self.is_question_pending(),
        );

        if !self.turns().is_empty() || self.is_pending() {
            let mut citations = self.citations.borrow_mut();
            draw_transcript(
                frame,
                layout.history,
                conversation,
                self.turns(),
                self.pending_question()
                    .map(|question| (question, self.pending_answer())),
                layout.compact,
                &mut citations,
            );

            if focused {
                citations.paint_focus(frame);
            }
        }

        frame.render_widget(feedback, layout.feedback);

        let composer = Block::default().style(Style::new().bg(theme::ELEVATED));
        frame.render_widget(composer, layout.input);

        layout.draft.draw(
            frame,
            layout.input,
            layout.padding,
            focused && !self.is_pending() && !self.citations.borrow().has_focus(),
        );
        draw_chat_status(
            frame,
            layout.status,
            self.model_label(),
            conversation.selected_level,
        );

        if focused && !self.is_pending() {
            let menu = layout.history.union(layout.feedback);
            self.suggestions
                .draw(frame, menu, &conversation.draft, layout.padding);
        }
    }

    pub(crate) fn place_draft_caret(&mut self, area: Rect, point: Position) {
        if self.is_pending() {
            return;
        }

        let inner = theme::paper_side_content(area);
        let feedback = self.feedback(inner.width);
        let feedback_height = self.feedback_height(inner, &feedback);

        let Some(conversation) = self.conversation_mut() else {
            return;
        };

        let layout = ChatLayout::new(inner, feedback_height, conversation, false);
        if let Some(byte) = layout.draft.byte_at(layout.input, layout.padding, point) {
            conversation.caret = byte;
        }
    }

    pub(crate) fn feedback_fits(&self, area: Rect) -> bool {
        let inner = theme::paper_side_content(area);
        line_count(&self.feedback(inner.width), inner.width) <= feedback_capacity(inner)
    }

    pub(crate) fn heading_fits(&self, inner: Rect) -> bool {
        let feedback = self.feedback(inner.width);
        heading_fits(inner, self.feedback_height(inner, &feedback))
    }

    fn feedback_height(&self, inner: Rect, feedback: &Paragraph<'_>) -> u16 {
        let mut rows = line_count(feedback, inner.width);

        // Normally suggestions overlay history. If no history fits, reserve a
        // selection row before allocating space to the heading and status.
        if inner.height <= MIN_COMPOSER_ROWS + HEADING_AND_STATUS_ROWS
            && let Some(chat) = self.conversation()
            && self.suggestions.open(&chat.draft)
        {
            rows = rows.max(1);
        }

        rows.min(feedback_capacity(inner))
    }

    fn feedback(&self, width: u16) -> Paragraph<'static> {
        if let Some(reply) = self.pending_reply() {
            let width = usize::from(width);
            let label = Line::styled(reply.activity_label(width), theme::muted());
            return Paragraph::new(label);
        }

        let Some(notice) = self.notice() else {
            return Paragraph::default();
        };
        let (marker, style) = match notice {
            Notice::Failed(_) => ("! ", Style::new().fg(theme::ERROR)),
            Notice::Cancelled => ("– ", theme::muted()),
            Notice::NoEvidence => ("", theme::muted()),
        };

        wrapped(format!("{marker}{notice}")).style(style)
    }
}

struct ChatLayout<'a> {
    history: Rect,
    feedback: Rect,
    input: Rect,
    status: Rect,
    padding: u16,
    compact: bool,
    draft: DraftRows<'a>,
}

impl<'a> ChatLayout<'a> {
    fn new(
        inner: Rect,
        feedback_height: u16,
        conversation: &'a Conversation,
        question_pending: bool,
    ) -> Self {
        let remaining = inner
            .height
            .saturating_sub(feedback_height + MIN_COMPOSER_ROWS);
        let heading_height = u16::from(heading_fits(inner, feedback_height));
        let status_height = u16::from(remaining > 0);
        let spare_rows = remaining.saturating_sub(heading_height + status_height);
        let padded = inner.width >= MIN_PADDED_COMPOSER_WIDTH && spare_rows > MIN_HISTORY_ROWS;

        let padding = if padded && spare_rows >= MIN_HISTORY_ROWS + INPUT_VERTICAL_PADDING * 2 {
            INPUT_VERTICAL_PADDING
        } else {
            0
        };

        // Give wrapped questions room before adding a blank line under the chat tabs.
        let extra_rows = spare_rows.saturating_sub(MIN_HISTORY_ROWS + padding * 2);
        let draft_rows = MIN_COMPOSER_ROWS + extra_rows;
        let header_gap = u16::from(padded && draft_rows > MIN_DRAFT_ROWS_BEFORE_HEADER_GAP);
        let capacity = (draft_rows - header_gap).min(MAX_COMPOSER_ROWS);

        let width = composer::input_block(padding).inner(inner).width;
        let draft = DraftRows::new(&conversation.draft, conversation.caret, width);
        let composer_rows = if question_pending {
            MIN_COMPOSER_ROWS
        } else {
            draft.height().min(usize::from(capacity)) as u16
        };

        let [_, _, history, feedback_area, input, status] = Layout::vertical([
            Constraint::Length(heading_height),
            Constraint::Length(header_gap),
            Constraint::Fill(1),
            Constraint::Length(feedback_height),
            Constraint::Length(composer_rows + padding * 2),
            Constraint::Length(status_height),
        ])
        .areas(inner);

        let mut draft = if question_pending && !history.is_empty() {
            DraftRows::new("", 0, width)
        } else {
            draft
        };

        let content = composer::input_block(padding).inner(input);
        draft.fit_viewport(content.height, &conversation.draft_top_row);

        Self {
            history,
            feedback: feedback_area,
            input,
            status,
            padding,
            compact: !padded,
            draft,
        }
    }
}

pub(super) fn draw_chat_status(
    frame: &mut Frame,
    area: Rect,
    model: &str,
    selected_level: Option<ExplanationLevel>,
) {
    // Anchor the label independently of the draft height, including while the picker is open.
    let inset = u16::from(area.width >= MIN_PADDED_COMPOSER_WIDTH);
    let area = area.inner(Margin::new(inset, 0));
    let model_area = if let Some(level) = selected_level {
        let available = area.width.saturating_sub(model.cell_width());
        let level_text = status_level_label(level, available);
        let label = Line::styled(format!(" {level_text}"), theme::muted());

        let [model_area, level_area] = Layout::horizontal([
            Constraint::Fill(1),
            Constraint::Length(label.width() as u16),
        ])
        .areas(area);

        frame.render_widget(label, level_area);
        model_area
    } else {
        area
    };

    // Drop the provider prefix before clipping the model version.
    let model = if model.cell_width() > model_area.width {
        model.strip_prefix("Claude ").unwrap_or(model)
    } else {
        model
    };

    // Align with the draft when possible, yielding the indent before clipping a name.
    let draft_indent = composer::PROMPT.cell_width();
    let indent = draft_indent.min(model_area.width.saturating_sub(model.cell_width()));
    let label = Line::from(vec![
        Span::raw(" ".repeat(usize::from(indent))),
        Span::raw(model),
    ]);
    frame.render_widget(label.style(theme::text()), model_area);
}

fn status_level_label(level: ExplanationLevel, available: u16) -> &'static str {
    // Leave one cell between the model and the level.
    if level.label().cell_width() < available {
        return level.label();
    }

    match level {
        ExplanationLevel::Beginner => "Beg.",
        ExplanationLevel::Novice => "Nov.",
        ExplanationLevel::Intermediate => "Int.",
        ExplanationLevel::Advanced => "Adv.",
        ExplanationLevel::Expert => "Exp.",
    }
}

fn feedback_capacity(area: Rect) -> u16 {
    area.height.saturating_sub(MIN_COMPOSER_ROWS)
}

fn heading_fits(area: Rect, feedback_height: u16) -> bool {
    area.height >= feedback_height.saturating_add(MIN_COMPOSER_ROWS + HEADING_AND_STATUS_ROWS)
}

fn draw_transcript(
    frame: &mut Frame,
    area: Rect,
    conversation: &Conversation,
    turns: &[Turn],
    pending: Option<(&str, Option<&str>)>,
    compact: bool,
    citations: &mut citations::Citations,
) {
    let mut links = Vec::new();
    if area.is_empty() || (turns.is_empty() && pending.is_none()) {
        return;
    }

    let width = usize::from(area.width)
        .saturating_sub(CONTINUATION.len() + 1)
        .max(1);
    let mut rows = Vec::new();
    let mut default_offset = 0;

    for turn in turns {
        default_offset = rows.len();
        rows.extend(prompt_rows(&turn.question, width, compact));
        append_reply_rows(&mut rows, &mut links, Reply::Complete(turn), width);
        rows.push(Line::default());
    }

    let height = usize::from(area.height);
    if let Some((question, partial_answer)) = pending {
        let question_start = rows.len();
        rows.extend(prompt_rows(question, width, compact));

        // Keep as much previous history visible as will fit above the first reply lines.
        let reserved_end = rows.len() + PENDING_REPLY_ROWS;
        default_offset = reserved_end.saturating_sub(height).min(question_start);

        if let Some(source) = partial_answer {
            append_reply_rows(&mut rows, &mut links, Reply::Partial(source), width);
        }
    } else {
        rows.pop();
    }

    // Open each new turn at its beginning so long replies can be read in order.
    let mut last_offset = rows.len().saturating_sub(height);
    if pending.is_some() {
        last_offset = last_offset.max(default_offset);
    }

    let offset = conversation
        .scroll
        .get()
        .map(usize::from)
        .unwrap_or(default_offset);
    let offset = citations.update(links, area, offset.min(last_offset));
    let offset = offset.min(usize::from(u16::MAX));

    // Several wheel reports can reach the bottom and reverse before the next draw.
    conversation
        .scroll_limit
        .set(u16::try_from(last_offset).unwrap_or(u16::MAX));
    conversation.scroll.set(Some(offset as u16));
    for (row, line) in (area.top()..area.bottom()).zip(rows.iter().skip(offset)) {
        let row_area = Rect::new(area.x, row, area.width, 1);
        frame.buffer_mut().set_style(row_area, line.style);
        frame.render_widget(line, row_area);
    }
}

enum Reply<'a> {
    Complete(&'a Turn),
    Partial(&'a str),
}

impl PendingReply {
    pub(super) fn activity_label(&self, width: usize) -> String {
        let elapsed = format!("{}s", self.reply.elapsed_seconds());
        let activity = match self.reply.thinking_step() {
            Some(step) => format!("{} Waiting", thinking_frame(step)),
            None => "  Writing".to_owned(),
        };

        let status = format!("{activity} {elapsed}");
        if Line::from(status.as_str()).width() > width {
            return elapsed;
        }

        let pages = self.supplied_page_count;
        let unit = if pages == 1 { "page" } else { "pages" };
        let detail = format!("{status}  Context from {pages} {unit}");

        if Line::from(detail.as_str()).width() <= width {
            return detail;
        }

        status
    }
}

impl AnswerJob {
    pub(super) fn progress_label(&self, width: usize) -> String {
        let seconds = self.elapsed_seconds();
        let spinner = self.thinking_step().map_or(" ", thinking_frame);
        let label = format!("{spinner} Working ({seconds}s)");

        if Line::from(label.as_str()).width() <= width {
            return label;
        }

        format!("{seconds}s")
    }
}

fn thinking_frame(step: u128) -> &'static str {
    let frame = (step % THINKING_FRAMES.len() as u128) as usize;

    THINKING_FRAMES[frame]
}

pub(super) fn findings_rows(
    text: &str,
    cited_pages: Option<&[usize]>,
    width: usize,
) -> Vec<Line<'static>> {
    match cited_pages {
        Some(pages) => {
            completed_answer_rows(text, pages, width, AnswerView::Findings, &mut Vec::new())
        }
        None => {
            let markdown = markdown::Markdown::parse_partial(text, width);
            protect_citation_text(text, markdown).rows(width)
        }
    }
}

pub(super) fn partial_reply_has_body(source: &str) -> bool {
    // A one-cell width checks for body text without fitting it to a particular pane.
    let markdown = markdown::Markdown::parse_partial(source, 1);
    let markdown = protect_citation_text(source, markdown);

    markdown
        .text
        .graphemes(true)
        .any(|grapheme| !grapheme.trim().is_empty() && grapheme.cell_width() > 0)
}

fn append_reply_rows(
    rows: &mut Vec<Line<'static>>,
    links: &mut Vec<Link>,
    reply: Reply<'_>,
    width: usize,
) {
    let first_link = links.len();
    let answer = layout_reply(reply, width, links);
    if answer.is_empty() {
        return;
    }

    rows.push(Line::default());
    for link in &mut links[first_link..] {
        link.place_in_transcript(rows.len(), CONTINUATION.len());
    }

    let reply_marker = Span::styled(" • ", Style::new().fg(theme::PRIMARY_ACTION));
    rows.extend(with_marker(answer, reply_marker, theme::text()));
}

fn prompt_rows(question: &str, width: usize, compact: bool) -> Vec<Line<'static>> {
    let prompt_style = theme::text().bg(theme::ELEVATED);
    let mut rows = Vec::new();

    if !compact {
        rows.push(Line::styled("", prompt_style));
    }

    let question = display_question_text(question);
    let wrapped = wrap_text(&question, width, &[], &[]);
    rows.extend(with_marker(
        wrapped,
        Span::styled(" > ", theme::muted()),
        prompt_style,
    ));

    if !compact {
        rows.push(Line::styled("", prompt_style));
    }

    rows
}

fn with_marker<'a>(
    rows: Vec<Line<'a>>,
    first_marker: Span<'a>,
    style: Style,
) -> impl Iterator<Item = Line<'a>> {
    rows.into_iter().enumerate().map(move |(index, mut line)| {
        let marker = if index == 0 {
            first_marker.clone()
        } else {
            Span::raw(CONTINUATION)
        };
        line.spans.insert(0, marker);
        line.style(style)
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AnswerView {
    Chat,
    Findings,
}

fn layout_reply(reply: Reply<'_>, width: usize, links: &mut Vec<Link>) -> Vec<Line<'static>> {
    match reply {
        Reply::Complete(turn) => completed_answer_rows(
            &turn.answer,
            &turn.cited_pages,
            width,
            AnswerView::Chat,
            links,
        ),
        Reply::Partial(source) => {
            let markdown = markdown::Markdown::parse_chat(source, width);
            protect_chat_text(source, markdown).chat_rows(width)
        }
    }
}

fn completed_answer_rows(
    source: &str,
    cited_pages: &[usize],
    width: usize,
    view: AnswerView,
    links: &mut Vec<Link>,
) -> Vec<Line<'static>> {
    let mut rows = Vec::new();
    let mut passage_start = 0;
    let mut line_start = 0;
    let mut pending: Option<Vec<std::num::NonZeroUsize>> = None;

    // Find Didakt's validated rows before parsing Markdown. An open fence in a
    // provider passage must never swallow the citation or create a new link.
    for line in source.split_inclusive('\n') {
        let line_end = line_start + line.len();
        let content = line.trim_end_matches('\n');
        if let Some(pages) = citations::validated_pages(content, cited_pages) {
            let passage = source[passage_start..line_start].trim_end_matches('\n');
            let placement = citations::placement(passage);
            if let Some(previous) = pending.take()
                && (previous != pages || !placement.continues_section)
            {
                citations::append_links(&mut rows, links, &previous, width, false);
            }

            append_completed_markdown(&mut rows, passage, width, view);
            if view == AnswerView::Findings {
                let style = Style::new().fg(theme::REFERENCE_TEXT);
                rows.extend(styled_plain_rows(content, width, style));
            } else if placement.inline {
                citations::append_links(&mut rows, links, &pages, width, true);
            } else {
                pending = Some(pages);
            }

            passage_start = line_end;
        }

        line_start = line_end;
    }

    if let Some(pages) = pending {
        citations::append_links(&mut rows, links, &pages, width, false);
    }

    append_answer_tail(&mut rows, &source[passage_start..], width, view);
    rows
}

fn append_answer_tail(rows: &mut Vec<Line<'static>>, tail: &str, width: usize, view: AnswerView) {
    let body = tail
        .trim_start_matches('\n')
        .strip_prefix(EVIDENCE_LIMIT_HEADING)
        .and_then(|rest| rest.strip_prefix('\n'));
    let Some(body) = body else {
        append_completed_markdown(rows, tail, width, view);
        return;
    };

    if !rows.is_empty() {
        rows.push(Line::default());
    }

    let style = theme::muted().add_modifier(Modifier::BOLD);
    rows.extend(styled_plain_rows(EVIDENCE_LIMIT_HEADING, width, style));
    if view == AnswerView::Chat {
        rows.push(Line::default());
    }

    append_completed_markdown(rows, body, width, view);
}

fn styled_plain_rows(text: &str, width: usize, style: Style) -> Vec<Line<'static>> {
    let span = markdown::StyledText {
        bytes: 0..text.len(),
        style,
    };
    wrap_text(text, width, &[span], &[])
}

fn append_completed_markdown(
    rows: &mut Vec<Line<'static>>,
    source: &str,
    width: usize,
    view: AnswerView,
) {
    let markdown = match view {
        AnswerView::Chat => markdown::Markdown::parse_chat(source, width),
        AnswerView::Findings => markdown::Markdown::parse(source, width),
    };
    let markdown = match view {
        AnswerView::Chat => protect_chat_text(source, markdown),
        AnswerView::Findings => protect_citation_text(source, markdown),
    };
    if markdown.text.is_empty() {
        return;
    }

    if !rows.is_empty() && source.starts_with('\n') {
        rows.push(Line::default());
    }

    rows.extend(match view {
        AnswerView::Chat => markdown.chat_rows(width),
        AnswerView::Findings => markdown.rows(width),
    });
}

fn protect_chat_text(source: &str, markdown: markdown::Markdown) -> markdown::Markdown {
    let markdown = protect_citation_text(source, markdown);
    if markdown.text.contains("[p. ") {
        return markdown::Markdown::literal(
            &source.trim_start_matches('\n').replace("[p. ", "［p. "),
        );
    }

    markdown
}

fn protect_citation_text(source: &str, markdown: markdown::Markdown) -> markdown::Markdown {
    // Markdown can decode brackets and remove emphasis around a reserved citation.
    // Fall back to literal source and neutralize raw citation markers in partial text.
    let raw_citation = has_inline_pdf_citation(source);
    if raw_citation || has_inline_pdf_citation(&markdown.text) {
        let source = source.trim_start_matches('\n');
        if raw_citation {
            markdown::Markdown::literal(&source.replace('[', "［"))
        } else {
            markdown::Markdown::literal(source)
        }
    } else {
        markdown
    }
}

fn display_question_text(text: &str) -> Cow<'_, str> {
    if text.contains('\t') {
        Cow::Owned(text.replace('\t', CHAT_TAB_SPACES))
    } else {
        Cow::Borrowed(text)
    }
}

fn wrapped(text: impl Into<ratatui::text::Text<'static>>) -> Paragraph<'static> {
    Paragraph::new(text).wrap(Wrap { trim: true })
}

fn line_count(paragraph: &Paragraph<'_>, width: u16) -> u16 {
    u16::try_from(paragraph.line_count(width)).unwrap_or(u16::MAX)
}

#[cfg(test)]
mod tests;
