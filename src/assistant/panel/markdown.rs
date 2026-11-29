// Adapted from Texo 0.4.0 chat_markdown.rs. See the repository LICENSE.

use std::ops::Range;

use crate::theme;
use pulldown_cmark::{BlockQuoteKind, CodeBlockKind, CowStr, Event, Options, Parser, Tag, TagEnd};
use ratatui::style::{Color, Modifier, Style};
use unicode_segmentation::UnicodeSegmentation;

const TAB_SPACES: &str = "    ";
const LIST_INDENT: &str = "  ";
const BLOCK_BREAKS: usize = 2;

#[derive(Clone)]
pub(super) struct Markdown {
    pub(super) text: String,
    pub(super) styles: Vec<StyledText>,
}

#[derive(Clone)]
pub(super) struct StyledText {
    pub(super) bytes: Range<usize>,
    pub(super) style: Style,
}

impl Markdown {
    pub(super) fn parse(source: &str) -> Self {
        Self::parse_with_fences(source, false)
    }

    pub(super) fn parse_partial(source: &str) -> Self {
        Self::parse_with_fences(source, true)
    }

    fn parse_with_fences(source: &str, show_code_fences: bool) -> Self {
        let mut renderer = Renderer {
            source,
            show_code_fences,
            ..Renderer::default()
        };
        let options = Options::ENABLE_STRIKETHROUGH
            | Options::ENABLE_TASKLISTS
            | Options::ENABLE_TABLES
            | Options::ENABLE_GFM
            | Options::ENABLE_MATH;

        for (event, range) in Parser::new_ext(source, options).into_offset_iter() {
            renderer.render(event, range);
        }

        renderer.finish()
    }

    pub(super) fn literal(source: &str) -> Self {
        let mut renderer = Renderer::default();
        renderer.write(source);
        renderer.finish()
    }
}

#[derive(Default)]
struct Renderer<'a> {
    source: &'a str,
    show_code_fences: bool,
    text: String,
    styles: Vec<StyledText>,
    style_stack: Vec<Style>,
    destinations: Vec<Destination<'a>>,
    lists: Vec<Option<u64>>,
    quote_colors: Vec<Color>,
    pending_breaks: usize,
    table_cells: usize,
    visible_fence: Option<VisibleFence<'a>>,
}

struct Destination<'a> {
    text: CowStr<'a>,
    label_start: usize,
}

struct VisibleFence<'a> {
    opening_markers: &'a str,
    content_end: usize,
}

impl<'a> Renderer<'a> {
    fn render(&mut self, event: Event<'a>, range: Range<usize>) {
        match event {
            Event::Start(tag) => self.start(tag, range),
            Event::End(tag) => self.end(tag, range.end),
            Event::Text(text) => {
                if let Some(fence) = &mut self.visible_fence {
                    fence.content_end = range.end;
                }

                self.write(&text);
            }
            Event::Html(text) | Event::InlineHtml(text) => self.write(&text),
            Event::Code(code) => self.write_styled(&code, code_style()),
            Event::InlineMath(body) => self.write_math(&body, "$"),
            Event::DisplayMath(body) => self.write_math(&body, "$$"),
            Event::SoftBreak | Event::HardBreak => self.write("\n"),
            Event::Rule => {
                self.space_after_block();
                self.write("───");
                self.space_after_block();
            }
            Event::TaskListMarker(checked) => {
                self.write(if checked { "[x] " } else { "[ ] " });
            }
            _ => {}
        }
    }

    fn start(&mut self, tag: Tag<'a>, range: Range<usize>) {
        match tag {
            Tag::Heading { .. } => {
                let style = Style::new().fg(theme::ACCENT).add_modifier(Modifier::BOLD);
                self.push_style(style);
            }
            Tag::BlockQuote(kind) => self.start_quote(kind),
            Tag::CodeBlock(kind) => self.start_code_block(kind, range),
            Tag::List(first) => {
                if !self.lists.is_empty() && !self.text.is_empty() {
                    self.pending_breaks = 1;
                }
                self.lists.push(first);
            }
            Tag::Item => self.start_item(),
            Tag::Emphasis => self.push_style(Style::new().add_modifier(Modifier::ITALIC)),
            Tag::Strong => self.push_style(Style::new().add_modifier(Modifier::BOLD)),
            Tag::Strikethrough => self.push_style(Style::new().add_modifier(Modifier::CROSSED_OUT)),
            Tag::Link { dest_url, .. } => self.start_destination(dest_url, true),
            Tag::Image { dest_url, .. } => self.start_destination(dest_url, false),
            Tag::TableHead => {
                self.table_cells = 0;
                self.push_style(Style::new().add_modifier(Modifier::BOLD));
            }
            Tag::TableRow => self.table_cells = 0,
            Tag::TableCell => {
                if self.table_cells > 0 {
                    self.write(" | ");
                }
                self.table_cells += 1;
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd, offset: usize) {
        match tag {
            TagEnd::Heading(_) => {
                self.style_stack.pop();
                self.space_after_block();
            }
            TagEnd::Paragraph | TagEnd::HtmlBlock | TagEnd::Table => self.space_after_block(),
            TagEnd::BlockQuote(_) => {
                self.quote_colors.pop();
                self.space_after_block();
            }
            TagEnd::CodeBlock => {
                self.write_fence_closer(offset);
                self.style_stack.pop();
                self.space_after_block();
            }
            TagEnd::List(_) => {
                self.lists.pop();
                if self.lists.is_empty() {
                    self.space_after_block();
                } else {
                    self.pending_breaks = 1;
                }
            }
            TagEnd::Item | TagEnd::TableRow => self.pending_breaks = 1,
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {
                self.style_stack.pop();
            }
            TagEnd::Link | TagEnd::Image => self.end_destination(),
            TagEnd::TableHead => {
                self.style_stack.pop();
                self.pending_breaks = 1;
            }
            _ => {}
        }
    }

    fn start_quote(&mut self, kind: Option<BlockQuoteKind>) {
        self.space_after_block();
        let Some(kind) = kind else {
            self.quote_colors.push(theme::MUTED);
            return;
        };

        let (label, color) = match kind {
            BlockQuoteKind::Note => ("Note", theme::ACCENT),
            BlockQuoteKind::Tip => ("Tip", theme::TEAL),
            BlockQuoteKind::Important => ("Important", theme::LAVENDER),
            BlockQuoteKind::Warning => ("Warning", theme::ERROR),
            BlockQuoteKind::Caution => ("Caution", theme::ERROR),
        };
        self.quote_colors.push(color);
        self.write_styled(label, Style::new().fg(color).add_modifier(Modifier::BOLD));
        self.pending_breaks = 1;
    }

    fn start_code_block(&mut self, kind: CodeBlockKind<'a>, range: Range<usize>) {
        self.space_after_block();
        self.push_style(code_style());

        let CodeBlockKind::Fenced(info) = kind else {
            return;
        };
        let block = &self.source[range.clone()];
        // Keep the source fence visible for diagrams and while a reply is growing.
        let is_mermaid = info.split_whitespace().next() == Some("mermaid");
        if !is_mermaid && !self.show_code_fences {
            return;
        }

        let opening = block
            .lines()
            .next()
            .expect("fenced code has an opening line");
        let marker = opening.as_bytes()[0];
        let marker_count = opening.bytes().take_while(|&byte| byte == marker).count();
        self.visible_fence = Some(VisibleFence {
            opening_markers: &opening[..marker_count],
            content_end: range.start + opening.len(),
        });
        self.write(opening);
        self.pending_breaks = 1;
    }

    fn write_fence_closer(&mut self, offset: usize) {
        let Some(fence) = self.visible_fence.take() else {
            return;
        };

        // CommonMark also ends an unfinished block at EOF. Look for real closing markers
        // after its last text event so a partial delimiter remains part of the source.
        let suffix = self.source[fence.content_end..offset].trim_end();
        let Some(line) = suffix.lines().last() else {
            return;
        };
        let closing = line.trim_start_matches([' ', '\t', '>']);
        if closing.starts_with(fence.opening_markers)
            && closing.bytes().all(|byte| byte == closing.as_bytes()[0])
        {
            self.pending_breaks = 1;
            self.write(closing);
        }
    }

    fn start_item(&mut self) {
        self.flush_breaks();
        let indent = LIST_INDENT.repeat(self.lists.len().saturating_sub(1));
        self.write_quote_prefix();
        self.append(&indent);

        let marker = match self.lists.last_mut() {
            Some(Some(number)) => {
                let marker = format!("{number}. ");
                *number = number.saturating_add(1);
                marker
            }
            _ => "• ".into(),
        };
        self.append(&marker);
    }

    fn start_destination(&mut self, text: CowStr<'a>, clickable: bool) {
        self.flush_breaks();
        self.write_prefix();

        let style = if clickable {
            Style::new()
                .fg(theme::ACCENT)
                .add_modifier(Modifier::UNDERLINED)
        } else {
            Style::new()
        };

        self.push_style(style);
        self.destinations.push(Destination {
            text,
            label_start: self.text.len(),
        });
    }

    fn end_destination(&mut self) {
        let Some(destination) = self.destinations.pop() else {
            return;
        };
        let label = &self.text[destination.label_start..];

        if label.is_empty() {
            self.write(&destination.text);
        } else if !destination.text.is_empty() && label != destination.text.as_ref() {
            self.write(" (");
            self.write(&destination.text);
            self.write(")");
        }

        self.style_stack.pop();
    }

    fn push_style(&mut self, style: Style) {
        let parent = self.style_stack.last().copied().unwrap_or_default();
        self.style_stack.push(parent.patch(style));
    }

    fn space_after_block(&mut self) {
        self.pending_breaks = BLOCK_BREAKS;
    }

    fn flush_breaks(&mut self) {
        let pending = std::mem::take(&mut self.pending_breaks);
        if pending == 0 || self.text.is_empty() {
            return;
        }

        let existing = self
            .text
            .bytes()
            .rev()
            .take(pending)
            .take_while(|&byte| byte == b'\n')
            .count();
        self.append(&"\n".repeat(pending - existing));
    }

    fn write_prefix(&mut self) {
        if self.text.is_empty() || self.text.ends_with('\n') {
            self.write_quote_prefix();
            let indent = LIST_INDENT.repeat(self.lists.len());
            self.append(&indent);
        }
    }

    fn write_quote_prefix(&mut self) {
        for index in 0..self.quote_colors.len() {
            let color = self.quote_colors[index];
            self.push_style(Style::new().fg(color));
            self.append("│ ");
            self.style_stack.pop();
        }
    }

    fn write_styled(&mut self, text: &str, style: Style) {
        self.push_style(style);
        self.write(text);
        self.style_stack.pop();
    }

    fn write_math(&mut self, body: &str, delimiter: &str) {
        // The parser keeps TeX escapes in the body and strips surrounding quote or list markers.
        let source = format!("{delimiter}{body}{delimiter}");
        self.write_styled(&source, Style::new().fg(theme::TEAL));
    }

    fn write(&mut self, text: &str) {
        self.flush_breaks();

        for line in text.split_inclusive('\n') {
            if line != "\n" && line != "\r\n" {
                self.write_prefix();
            }

            // Terminal control characters in provider text and HTML stay inert.
            let mut start = 0;
            for (index, character) in line.char_indices() {
                if character == '\n' || !character.is_control() {
                    continue;
                }

                self.append(&line[start..index]);
                match character {
                    '\t' => self.append(TAB_SPACES),
                    '\r' if &line[index..] == "\r\n" => {}
                    _ => self.append("�"),
                }
                start = index + character.len_utf8();
            }
            self.append(&line[start..]);
        }
    }

    fn append(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }

        let start = self.text.len();
        self.text.push_str(text);
        let end = self.text.len();
        let style = self.style_stack.last().copied().unwrap_or_default();

        if let Some(previous) = self.styles.last_mut()
            && previous.style == style
        {
            previous.bytes.end = end;
        } else {
            self.styles.push(StyledText {
                bytes: start..end,
                style,
            });
        }
    }

    fn finish(mut self) -> Markdown {
        // A style boundary can fall between a base character and a combining mark.
        // Keep each displayed grapheme together and give it the style of its first character.
        let mut boundaries = self
            .text
            .grapheme_indices(true)
            .map(|(byte, _)| byte)
            .peekable();
        let mut start = 0;

        for span in &mut self.styles {
            while boundaries.next_if(|byte| *byte < span.bytes.end).is_some() {}

            let end = boundaries.peek().copied().unwrap_or(self.text.len());
            span.bytes = start..end;
            start = end;
        }
        self.styles.retain(|span| !span.bytes.is_empty());

        Markdown {
            text: self.text,
            styles: self.styles,
        }
    }
}

fn code_style() -> Style {
    Style::new().fg(theme::TEAL).bg(theme::ELEVATED)
}
