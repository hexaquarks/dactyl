//! Chat links come only from validated passage endings, never from rendered Markdown.

use std::num::NonZeroUsize;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use pulldown_cmark::{Event, Parser, Tag, TagEnd};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::Style,
    text::{Line, Span},
};

use super::Assistant;
use crate::theme;

const PDF_CITATION_PREFIX: &str = "[PDF p. ";

pub(super) fn validated_pages(line: &str, cited_pages: &[usize]) -> Option<Vec<NonZeroUsize>> {
    let mut pages = Vec::new();
    for label in line.strip_suffix(']')?.split("] ") {
        let number = label.strip_prefix(PDF_CITATION_PREFIX)?;
        let page = number.parse::<NonZeroUsize>().ok()?;
        if number != page.to_string() || !cited_pages.contains(&page.get()) {
            return None;
        }

        if !pages.contains(&page) {
            pages.push(page);
        }
    }

    Some(pages)
}

pub(super) struct Placement {
    pub continues_section: bool,
    pub inline: bool,
}

// Never infer a new source for a sentence. Only merge adjacent prose with
// identical evidence. Keep standalone results and quotes beside their source.
pub(super) fn placement(passage: &str) -> Placement {
    let mut continues_section = true;
    let mut specific = false;
    let mut in_prose = false;
    let mut ends_in_prose = false;

    for event in Parser::new(passage) {
        match event {
            Event::Start(Tag::Heading { .. }) | Event::Rule => continues_section = false,
            Event::Start(Tag::BlockQuote(_)) => specific = true,
            Event::Start(Tag::Paragraph | Tag::Item) => in_prose = true,
            Event::Start(Tag::CodeBlock(_)) => in_prose = false,
            Event::Text(text) if in_prose => {
                specific |= text.contains(['"', '“', '”']) || text.contains(char::is_numeric);
            }
            Event::End(tag) => {
                if matches!(tag, TagEnd::Paragraph | TagEnd::Item) {
                    in_prose = false;
                }

                ends_in_prose = matches!(
                    tag,
                    TagEnd::Paragraph | TagEnd::BlockQuote(_) | TagEnd::List(_)
                );
            }
            _ => {}
        }
    }

    Placement {
        continues_section: continues_section && !specific,
        inline: specific && ends_in_prose,
    }
}

pub(super) struct Link {
    page: NonZeroUsize,
    row: usize,
    column: usize,
    width: usize,
}

impl Link {
    pub(super) fn place_in_transcript(&mut self, start: usize, indent: usize) {
        self.row += start;
        self.column += indent;
    }

    fn area(&self, history: Rect, offset: usize) -> Option<Rect> {
        let row = self.row.checked_sub(offset)?;
        if row >= usize::from(history.height)
            || self.column + self.width > usize::from(history.width)
        {
            return None;
        }

        Some(Rect::new(
            history.x + self.column as u16,
            history.y + row as u16,
            self.width as u16,
            1,
        ))
    }
}

pub(super) fn append_links(
    rows: &mut Vec<Line<'static>>,
    links: &mut Vec<Link>,
    pages: &[NonZeroUsize],
    width: usize,
    inline: bool,
) {
    let style = Style::new().fg(theme::REFERENCE_TEXT).underlined();
    if !inline || rows.is_empty() {
        rows.push(Line::default());
    }

    for page in pages {
        let label = format!("[p. {page}]");
        let line = rows.last_mut().unwrap();
        if line.width() > 0 {
            if line.width() + 1 + label.len() > width {
                rows.push(Line::default());
            } else {
                line.push_span(" ");
            }
        }

        let row = rows.len() - 1;
        let line = &mut rows[row];
        links.push(Link {
            page: *page,
            row,
            column: line.width(),
            width: label.len(),
        });
        line.push_span(Span::styled(label, style));
    }
}

#[derive(Default)]
pub(super) struct Citations {
    links: Vec<Link>,
    history: Rect,
    offset: usize,
    focused: Option<usize>,
    pressed: Option<usize>,
}

impl Citations {
    pub(super) fn has_focus(&self) -> bool {
        self.focused.is_some()
    }

    pub(super) fn update(&mut self, links: Vec<Link>, history: Rect, offset: usize) -> usize {
        self.links = links;
        self.focused = self.focused.filter(|&index| index < self.links.len());
        let offset = self.visible_offset(history, offset);

        if self.history != history || self.offset != offset {
            self.pressed = None;
        }

        self.history = history;
        self.offset = offset;
        offset
    }

    // Reflow can move the focused link. Keep Enter bound to it even with a draft.
    fn visible_offset(&self, history: Rect, offset: usize) -> usize {
        let Some(index) = self.focused else {
            return offset;
        };

        let row = self.links[index].row;
        let first_visible = (row + 1).saturating_sub(usize::from(history.height));
        offset.clamp(first_visible, row)
    }

    fn area(&self, index: usize) -> Option<Rect> {
        self.links.get(index)?.area(self.history, self.offset)
    }

    fn at(&self, point: Position) -> Option<usize> {
        self.links.iter().position(|link| {
            link.area(self.history, self.offset)
                .is_some_and(|area| area.contains(point))
        })
    }

    pub(super) fn paint_focus(&self, frame: &mut Frame) {
        if let Some(area) = self.focused.and_then(|index| self.area(index)) {
            frame
                .buffer_mut()
                .set_style(area, theme::selected_control(theme::ACCENT));
        }
    }

    fn move_focus(&mut self, forward: bool) -> Option<u16> {
        if self.history.is_empty() || self.links.is_empty() {
            return None;
        }

        let last = self.links.len() - 1;
        let index = match self.focused {
            None => self
                .links
                .partition_point(|link| link.row < self.offset)
                .min(last),
            Some(index) if forward => (index + 1).min(last),
            Some(index) => index.saturating_sub(1),
        };
        self.focused = Some(index);
        u16::try_from(self.visible_offset(self.history, self.offset)).ok()
    }
}

pub(crate) enum CitationKey {
    Pass,
    Handled,
    Open(NonZeroUsize),
}

impl Assistant {
    pub(crate) fn hover_citations(&self, frame: &mut Frame, hover: &theme::Hover) {
        if self.command_suggestions_open() {
            return;
        }

        let citations = self.citations.borrow();
        let visible = citations
            .links
            .iter()
            .filter_map(|link| link.area(citations.history, citations.offset));
        hover.paint_all(frame, visible);
    }

    pub(crate) fn clear_citation_focus(&mut self) {
        let citations = self.citations.get_mut();
        citations.focused = None;
        citations.pressed = None;
    }

    pub(crate) fn press_citation(&mut self, point: Position) {
        self.clear_citation_focus();
        if !self.command_suggestions_open() {
            let citations = self.citations.get_mut();
            citations.pressed = citations.at(point);
        }
    }

    pub(crate) fn release_citation(&mut self, point: Position) -> Option<NonZeroUsize> {
        let citations = self.citations.get_mut();
        let index = citations.pressed.take()?;
        if citations.at(point) != Some(index) {
            return None;
        }

        Some(citations.links[index].page)
    }

    pub(crate) fn citation_key(&mut self, key: KeyEvent) -> CitationKey {
        if self.command_suggestions_open() {
            return CitationKey::Pass;
        }

        let citations = self.citations.get_mut();
        let forward = match (key.code, key.modifiers) {
            (KeyCode::Char('f'), KeyModifiers::CONTROL) => true,
            _ if citations.focused.is_none() => return CitationKey::Pass,
            (KeyCode::Left | KeyCode::Up, KeyModifiers::NONE) => false,
            (KeyCode::Right | KeyCode::Down, KeyModifiers::NONE) => true,
            (KeyCode::Enter, KeyModifiers::NONE) if key.kind == KeyEventKind::Press => {
                let index = citations.focused.take().unwrap();
                return CitationKey::Open(citations.links[index].page);
            }
            (KeyCode::Esc, KeyModifiers::NONE) => {
                self.clear_citation_focus();
                return CitationKey::Handled;
            }
            _ => {
                self.clear_citation_focus();
                return CitationKey::Pass;
            }
        };

        if let Some(offset) = citations.move_focus(forward) {
            self.set_chat_scroll(offset);
        }

        CitationKey::Handled
    }
}
