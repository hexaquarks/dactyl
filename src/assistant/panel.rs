// Adapted from Texo 0.4.0 chat_view.rs and chat_transcript.rs. See LICENSE.

mod markdown;
mod math;

use std::borrow::Cow;
use std::ops::Range;

use ratatui::{
    Frame,
    buffer::CellWidth,
    layout::{Constraint, Layout, Margin, Position, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Padding, Paragraph, Wrap},
};
use unicode_segmentation::UnicodeSegmentation;

use crate::theme;

use super::Assistant;
use super::prompt::Turn;
use super::provider::has_inline_pdf_citation;
use super::session::{Conversation, Notice};

const CHAT_TITLE: &str = "dactyl / chat";
const PROMPT: &str = "› ";
const CONTINUATION: &str = "   ";
const PROMPT_WIDTH: u16 = 2;
const COMPOSER_ROWS: u16 = 1;
const INPUT_VERTICAL_PADDING: u16 = 1;
const MIN_PADDED_COMPOSER_WIDTH: u16 = 38;
const MIN_PADDED_CHAT_HEIGHT: u16 = 15;
const MIN_HISTORY_ROWS: u16 = 6;
const CHAT_TAB_SPACES: &str = "    ";
// Reserve a separator, an answer heading, its blank line, and the first body row.
const PENDING_REPLY_ROWS: usize = 4;
const PDF_CITATION_PREFIX: &str = "[PDF p. ";
const EVIDENCE_LIMIT_HEADING: &str = "Evidence limit";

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
        let inner = chat_content(area);
        let (Some(conversation), Some(page)) = (self.conversation(), current_page) else {
            draw_heading(frame, first_row(inner), focused, None);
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

        let feedback = self.feedback();
        let feedback_height = line_count(&feedback, inner.width).min(feedback_capacity(inner));
        let remaining = inner.height.saturating_sub(feedback_height + COMPOSER_ROWS);
        let heading_height = u16::from(remaining >= 1);
        let model_height = u16::from(remaining >= 2);
        let spare_rows = remaining.saturating_sub(heading_height + model_height);
        let padded = inner.width >= MIN_PADDED_COMPOSER_WIDTH && spare_rows > MIN_HISTORY_ROWS;

        let padding = if padded && spare_rows >= MIN_HISTORY_ROWS + INPUT_VERTICAL_PADDING * 2 {
            INPUT_VERTICAL_PADDING
        } else {
            0
        };
        let header_gap = u16::from(padded && spare_rows > MIN_HISTORY_ROWS + padding * 2);

        let extra_composer_rows =
            spare_rows.saturating_sub(MIN_HISTORY_ROWS + padding * 2 + header_gap);
        let composer_rows = if self.is_question_pending() {
            COMPOSER_ROWS
        } else {
            let draft_rows = conversation.draft.split('\n').count();
            draft_rows.min(usize::from(COMPOSER_ROWS + extra_composer_rows)) as u16
        };

        let [heading, _, history, feedback_area, input, model] = Layout::vertical([
            Constraint::Length(heading_height),
            Constraint::Length(header_gap),
            Constraint::Fill(1),
            Constraint::Length(feedback_height),
            Constraint::Length(composer_rows + padding * 2),
            Constraint::Length(model_height),
        ])
        .areas(inner);

        draw_heading(frame, heading, focused, Some(page));
        draw_transcript(
            frame,
            history,
            conversation,
            self.turns(),
            self.pending_question()
                .map(|question| (question, self.pending_answer())),
            !padded,
        );
        frame.render_widget(feedback, feedback_area);

        let (draft, caret) = if self.is_question_pending() && !history.is_empty() {
            ("", 0)
        } else {
            (conversation.draft.as_str(), conversation.caret)
        };
        draw_composer(
            frame,
            input,
            draft,
            caret,
            focused && !self.is_pending(),
            padding,
        );
        frame.render_widget(
            Paragraph::new(format!(" {}", self.model_label())).style(theme::muted()),
            model,
        );
    }

    pub(crate) fn feedback_fits(&self, area: Rect) -> bool {
        let inner = chat_content(area);
        line_count(&self.feedback(), inner.width) <= feedback_capacity(inner)
    }

    fn feedback(&self) -> Paragraph<'static> {
        if self.is_pending() {
            let mut label = Line::from(vec![
                Span::styled(" ◦ ", theme::muted()),
                Span::styled("Waiting for reply  ", theme::muted()),
            ]);
            label.extend(theme::shortcuts(&[("Esc", "cancel")]).spans);
            return wrapped(label);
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

fn chat_content(area: Rect) -> Rect {
    if area.height >= MIN_PADDED_CHAT_HEIGHT && area.width >= MIN_PADDED_COMPOSER_WIDTH {
        area.inner(Margin::new(theme::PANEL_PADDING, INPUT_VERTICAL_PADDING))
    } else {
        area
    }
}

fn first_row(area: Rect) -> Rect {
    Rect::new(area.x, area.y, area.width, area.height.min(1))
}

fn feedback_capacity(area: Rect) -> u16 {
    area.height.saturating_sub(COMPOSER_ROWS)
}

fn draw_heading(frame: &mut Frame, area: Rect, focused: bool, page: Option<usize>) {
    frame.render_widget(
        Paragraph::new(CHAT_TITLE).style(theme::pane_title(focused)),
        area,
    );

    if let Some(page) = page {
        let context = Line::styled(format!("PDF {page}"), theme::muted());
        if CHAT_TITLE.len() + 2 + context.width() <= usize::from(area.width) {
            let width = context.width() as u16;
            let context_area = Rect::new(area.right() - width, area.y, width, area.height);
            frame.render_widget(context, context_area);
        }
    }
}

fn draw_transcript(
    frame: &mut Frame,
    area: Rect,
    conversation: &Conversation,
    turns: &[Turn],
    pending: Option<(&str, Option<&str>)>,
    compact: bool,
) {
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
        append_reply_rows(&mut rows, Reply::Complete(turn), width);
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
            append_reply_rows(&mut rows, Reply::Partial(source), width);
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
    let offset = offset.min(last_offset).min(usize::from(u16::MAX));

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

fn append_reply_rows(rows: &mut Vec<Line<'static>>, reply: Reply<'_>, width: usize) {
    let answer = answer_rows(reply, width);
    if answer.is_empty() {
        return;
    }

    rows.push(Line::default());
    let reply_marker = Span::styled(" • ", Style::new().fg(theme::GREEN));
    rows.extend(with_marker(answer, reply_marker, theme::text()));
}

fn prompt_rows(question: &str, width: usize, compact: bool) -> Vec<Line<'static>> {
    let prompt_style = theme::text().fg(theme::ACCENT).bg(theme::ELEVATED);
    let mut rows = Vec::new();

    if !compact {
        rows.push(Line::styled("", prompt_style));
    }

    let question = display_question_text(question);
    let wrapped = wrap_text(&question, width, &[], &[]);
    rows.extend(with_marker(wrapped, Span::raw(" > "), prompt_style));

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

fn answer_rows(reply: Reply<'_>, width: usize) -> Vec<Line<'static>> {
    let mut rows = Vec::new();
    let turn = match reply {
        Reply::Complete(turn) => turn,
        Reply::Partial(source) => {
            let markdown = markdown::Markdown::parse_partial(source, width);
            append_markdown_rows(&mut rows, source, markdown, width);
            return rows;
        }
    };

    // Dactyl appends physical page citations after validation. Keep these rows outside
    // Markdown so a provider's open fence or reference definitions cannot absorb them.
    let mut passage_start = 0;
    let mut line_start = 0;

    for line in turn.answer.split_inclusive('\n') {
        let line_end = line_start + line.len();
        let content = line.trim_end_matches('\n');

        if is_validated_citation_row(content, &turn.cited_pages) {
            let passage = turn.answer[passage_start..line_start].trim_end_matches('\n');
            append_completed_markdown(&mut rows, passage, width);
            let style = Style::new().fg(theme::ACCENT);
            rows.extend(styled_plain_rows(content, width, style));
            passage_start = line_end;
        }

        line_start = line_end;
    }

    append_answer_tail(&mut rows, &turn.answer[passage_start..], width);
    rows
}

fn is_validated_citation_row(mut line: &str, cited_pages: &[usize]) -> bool {
    while let Some(citation) = line.strip_prefix(PDF_CITATION_PREFIX) {
        let Some((number, rest)) = citation.split_once(']') else {
            return false;
        };
        let Ok(page) = number.parse::<usize>() else {
            return false;
        };
        if !cited_pages.contains(&page) {
            return false;
        }
        if rest.is_empty() {
            return true;
        }

        let Some(next_citation) = rest.strip_prefix(' ') else {
            return false;
        };
        line = next_citation;
    }

    false
}

fn append_answer_tail(rows: &mut Vec<Line<'static>>, tail: &str, width: usize) {
    let body = tail
        .trim_start_matches('\n')
        .strip_prefix(EVIDENCE_LIMIT_HEADING)
        .and_then(|rest| rest.strip_prefix('\n'));
    let Some(body) = body else {
        append_completed_markdown(rows, tail, width);
        return;
    };

    if !rows.is_empty() {
        rows.push(Line::default());
    }

    let style = theme::muted().add_modifier(Modifier::BOLD);
    rows.extend(styled_plain_rows(EVIDENCE_LIMIT_HEADING, width, style));
    append_completed_markdown(rows, body, width);
}

fn styled_plain_rows(text: &str, width: usize, style: Style) -> Vec<Line<'static>> {
    let span = markdown::StyledText {
        bytes: 0..text.len(),
        style,
    };
    wrap_text(text, width, &[span], &[])
}

fn append_completed_markdown(rows: &mut Vec<Line<'static>>, source: &str, width: usize) {
    append_markdown_rows(
        rows,
        source,
        markdown::Markdown::parse(source, width),
        width,
    );
}

fn append_markdown_rows(
    rows: &mut Vec<Line<'static>>,
    source: &str,
    markdown: markdown::Markdown,
    width: usize,
) {
    let leading_gap = !rows.is_empty() && source.starts_with('\n');

    // Markdown can decode brackets and remove emphasis around a reserved citation.
    // Fall back to literal source and neutralize raw citation markers in partial text.
    let raw_citation = has_inline_pdf_citation(source);
    let markdown = if raw_citation || has_inline_pdf_citation(&markdown.text) {
        let source = source.trim_start_matches('\n');
        if raw_citation {
            markdown::Markdown::literal(&source.replace('[', "［"))
        } else {
            markdown::Markdown::literal(source)
        }
    } else {
        markdown
    };
    if markdown.text.is_empty() {
        return;
    }

    if leading_gap {
        rows.push(Line::default());
    }
    rows.extend(wrap_text(
        &markdown.text,
        width,
        &markdown.styles,
        &markdown.fitted_row_starts,
    ));
}

fn wrap_text(
    text: &str,
    width: usize,
    styles: &[markdown::StyledText],
    fitted_row_starts: &[usize],
) -> Vec<Line<'static>> {
    let mut rows = Vec::new();
    let mut line_start = 0;
    let options = textwrap::Options::new(width)
        .word_splitter(textwrap::WordSplitter::NoHyphenation)
        .break_words(false);

    for physical_line in text.split_inclusive('\n') {
        let paragraph = physical_line.trim_end_matches('\n');
        if fitted_row_starts.binary_search(&line_start).is_ok() {
            // Preserve math rows already fitted to the terminal's grapheme widths.
            rows.push(styled_row(
                text,
                styles,
                line_start,
                line_start + paragraph.len(),
            ));
        } else {
            for bytes in paragraph_rows(paragraph, &options) {
                rows.push(styled_row(
                    text,
                    styles,
                    line_start + bytes.start,
                    line_start + bytes.end,
                ));
            }
        }

        line_start += physical_line.len();
    }

    rows
}

fn paragraph_rows(paragraph: &str, options: &textwrap::Options<'_>) -> Vec<Range<usize>> {
    let mut rows = Vec::new();
    let mut source_graphemes = paragraph.grapheme_indices(true).peekable();
    let mut next_byte = 0;

    for wrapped in textwrap::wrap(paragraph, options) {
        // With no inserted hyphens or indentation, each wrapped row is a source slice.
        let skipped = paragraph[next_byte..]
            .find(wrapped.as_ref())
            .expect("wrapped transcript text is a source slice");
        let start = next_byte + skipped;
        let end = start + wrapped.len();
        next_byte = end;

        // Skip only whole clusters when word wrapping has trimmed whitespace.
        while source_graphemes
            .next_if(|(offset, grapheme)| offset + grapheme.len() <= start)
            .is_some()
        {}
        let graphemes =
            std::iter::from_fn(|| source_graphemes.next_if(|(offset, _)| *offset < end));
        append_grapheme_rows(&mut rows, graphemes, options.width);
    }

    if rows.is_empty() {
        rows.push(0..0);
    }

    rows
}

fn append_grapheme_rows<'a>(
    rows: &mut Vec<Range<usize>>,
    graphemes: impl Iterator<Item = (usize, &'a str)>,
    width: usize,
) {
    let mut graphemes = graphemes.peekable();
    let Some(&(start, _)) = graphemes.peek() else {
        return;
    };

    let mut current = start..start;
    let mut columns = 0;

    for (offset, grapheme) in graphemes {
        let grapheme_width = usize::from(grapheme.cell_width());
        if columns > 0 && columns + grapheme_width > width {
            rows.push(current);
            current = offset..offset;
            columns = 0;
        }

        current.end = offset + grapheme.len();
        columns += grapheme_width;
    }

    rows.push(current);
}

fn styled_row(
    text: &str,
    styles: &[markdown::StyledText],
    start: usize,
    end: usize,
) -> Line<'static> {
    if styles.is_empty() {
        return Line::raw(text[start..end].to_owned());
    }

    let first = styles.partition_point(|span| span.bytes.end <= start);
    let spans = styles[first..]
        .iter()
        .take_while(|span| span.bytes.start < end)
        .map(|span| {
            let start = span.bytes.start.max(start);
            let end = span.bytes.end.min(end);

            Span::styled(text[start..end].to_owned(), span.style)
        })
        .collect::<Vec<_>>();
    Line::from(spans)
}

fn input_block(padding: u16, inset: u16) -> Block<'static> {
    Block::default()
        .style(Style::new().bg(theme::BUTTON))
        .padding(Padding::new(PROMPT_WIDTH + inset, inset, padding, padding))
}

fn draw_composer(
    frame: &mut Frame,
    area: Rect,
    draft: &str,
    caret: usize,
    focused: bool,
    padding: u16,
) {
    let inset = u16::from(padding > 0);
    let block = input_block(padding, inset);
    let content = block.inner(area);
    frame.render_widget(block, area);

    let prompt = Rect::new(
        area.x + inset,
        area.y + padding,
        area.width.min(PROMPT_WIDTH),
        1,
    );
    frame.render_widget(
        Span::styled(PROMPT, Style::new().fg(theme::TEAL).bg(theme::BUTTON)),
        prompt,
    );
    if content.is_empty() {
        return;
    }

    let (text, style) = if draft.is_empty() {
        ("Type a question", theme::muted())
    } else {
        (draft, Style::new().fg(theme::TEXT))
    };

    let before_caret = &draft[..caret];
    let caret_row = before_caret.matches('\n').count();
    let caret_line = before_caret.rsplit('\n').next().unwrap_or_default();
    let caret_column = display_question_text(caret_line).cell_width();
    let top_row = caret_row.saturating_sub(usize::from(content.height - 1));
    let last_column = content.width - 1;
    let horizontal_scroll = caret_column.saturating_sub(last_column);

    let visible_lines = text.split('\n').enumerate().skip(top_row);
    for ((row, line), y) in visible_lines.zip(content.top()..content.bottom()) {
        let offset = if row == caret_row {
            horizontal_scroll
        } else {
            0
        };
        let area = Rect::new(content.x, y, content.width, 1);
        let paragraph =
            Paragraph::new(Line::styled(display_question_text(line), style)).scroll((0, offset));
        frame.render_widget(paragraph, area);
    }

    if focused {
        frame.set_cursor_position(Position::new(
            content.x + caret_column.min(last_column),
            content.y + (caret_row - top_row) as u16,
        ));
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
