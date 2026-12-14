use std::{cell::RefCell, num::NonZeroUsize, ops::Range};

use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use pulldown_cmark::{
    BrokenLink, BrokenLinkCallback, CowStr, Event, LinkType, Parser, Tag, TagEnd,
};
use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Layout, Position, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{Block, BorderType, Clear, Paragraph, Wrap},
};
use ratatui_textarea::TextArea;
use uuid::Uuid;

use crate::conversation_storage::CompletedTurn;
use crate::markdown::{self, Markdown};
use crate::paper::Paper;
use crate::projects::ProjectId;
use crate::scrollbar::{ListRows, ListScroll, Scroll, clamp_selection};
use crate::theme;
use crate::workspace::view::{dialog_content, draw_footer_rule, shortcut_rows};

use super::notebook_sources::SourceLink;
use super::notes::{clipboard_markdown, editor_widget};

const DIALOG_WIDTH: u16 = 76;
const COMPACT_DIALOG_HEIGHT: u16 = 7;
// Heading, space below it, one content row and the action buttons.
const MIN_CONTENT_ROWS: u16 = 4;
const DIALOG_CHROME_ROWS: u16 = 6; // Borders, heading, gap, buttons and divider.
const EXCERPT_ROWS: u16 = 7;
const PREVIEW_ROWS: u16 = 16;
const MAX_CHOICE_ROWS: u16 = 12;
const BUTTON_GAP: u16 = 1;
const BUTTON_PADDING: u16 = 4;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Target {
    pub(super) id: ProjectId,
    pub(super) name: String,
}

pub(super) enum Command {
    Cancel,
    Append {
        target: Target,
        transfer: Uuid,
        markdown: String,
    },
}

pub(super) struct Capture {
    content: Content,
    targets: Vec<Target>,
    step: Step,
    choice: usize,
    target_index: usize,
    button: Option<Button>,
    view: RefCell<BodyView>,
    preview: String,
    preview_offset: usize,
    attempt: Option<Attempt>,
    pending: bool,
    error: Option<String>,
}

enum Content {
    Page(Excerpt),
    Note(Excerpt),
    Chat {
        paper: Paper,
        turns: Vec<CompletedTurn>,
    },
    Question {
        text: String,
        answer: Option<String>,
        sources: Vec<QuestionSource>,
    },
}

struct Excerpt {
    paper: Paper,
    page: NonZeroUsize,
    editor: Box<TextArea<'static>>,
}

struct QuestionSource {
    paper: Paper,
    page: NonZeroUsize,
    included: bool,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Step {
    Excerpt,
    NoteSource,
    ChatTurn,
    QuestionSources,
    Project,
    Preview,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Button {
    Primary,
    Back,
    Cancel,
}

struct Attempt {
    target: ProjectId,
    id: Uuid,
    markdown: String,
}

#[derive(Default)]
struct BodyView {
    scroll: ListScroll,
    visible: Range<usize>,
    width: u16,
    height: u16,
    preview_rows: Vec<Line<'static>>,
}

struct DialogLayout {
    area: Rect,
    context: Rect,
    body: Rect,
    buttons: Rect,
    rule: Rect,
    hint: Rect,
}

impl Capture {
    pub(super) fn page(
        paper: Paper,
        page: NonZeroUsize,
        excerpt: &str,
        targets: Vec<Target>,
    ) -> Self {
        Self::new(Content::Page(Excerpt::new(paper, page, excerpt)), targets)
    }

    pub(super) fn note(
        paper: Paper,
        page: NonZeroUsize,
        selection: &str,
        targets: Vec<Target>,
    ) -> Self {
        Self::new(Content::Note(Excerpt::new(paper, page, selection)), targets)
    }

    pub(super) fn chat(paper: Paper, turns: Vec<CompletedTurn>, targets: Vec<Target>) -> Self {
        let latest = turns.len().saturating_sub(1);
        let mut capture = Self::new(Content::Chat { paper, turns }, targets);
        capture.choice = latest;
        capture
    }

    pub(super) fn question(
        text: &str,
        answer: Option<&str>,
        sources: Vec<(Paper, NonZeroUsize)>,
        targets: Vec<Target>,
    ) -> Self {
        let sources = sources
            .into_iter()
            .map(|(paper, page)| QuestionSource {
                paper,
                page,
                included: true,
            })
            .collect();
        let content = Content::Question {
            text: text.to_owned(),
            answer: answer.map(str::to_owned),
            sources,
        };

        Self::new(content, targets)
    }

    fn new(content: Content, targets: Vec<Target>) -> Self {
        let step = content.initial_step();
        let mut capture = Self {
            content,
            targets,
            step,
            choice: 0,
            target_index: 0,
            button: None,
            view: RefCell::default(),
            preview: String::new(),
            preview_offset: 0,
            attempt: None,
            pending: false,
            error: None,
        };
        capture.focus(None);

        capture
    }

    pub(super) fn failed(&mut self, message: String) {
        self.pending = false;
        self.error = Some(message);
        self.focus(Some(Button::Primary));
    }

    pub(super) fn paste(&mut self, text: &str) -> bool {
        if self.pending || self.step != Step::Excerpt || self.button.is_some() {
            return false;
        }

        let Some(excerpt) = self.content.excerpt_mut() else {
            return false;
        };
        let text = clipboard_markdown(text);
        !text.is_empty() && excerpt.editor.insert_str(text)
    }

    pub(super) fn handle_key(&mut self, key: KeyEvent) -> Option<Command> {
        if self.pending || key.kind == KeyEventKind::Release {
            return None;
        }
        if key.kind == KeyEventKind::Press {
            match key.code {
                KeyCode::Esc => return Some(Command::Cancel),
                KeyCode::Tab | KeyCode::BackTab => {
                    let reverse =
                        key.code == KeyCode::BackTab || key.modifiers.contains(KeyModifiers::SHIFT);
                    self.move_focus(reverse);
                    return None;
                }
                KeyCode::Enter => {
                    if let Some(button) = self.button {
                        return self.activate(button);
                    }
                }
                _ => {}
            }
        }

        if self.step == Step::Excerpt {
            if self.button.is_none()
                && let Some(excerpt) = self.content.excerpt_mut()
            {
                excerpt.editor.input(key);
            }
            return None;
        }

        match key.code {
            KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown => {
                let forward = matches!(key.code, KeyCode::Down | KeyCode::PageDown);
                let page = matches!(key.code, KeyCode::PageUp | KeyCode::PageDown);
                self.move_body(forward, page);
            }
            KeyCode::Char('j' | 'k') if key.modifiers.is_empty() => {
                self.move_body(key.code == KeyCode::Char('j'), false);
            }
            KeyCode::Char(' ') if key.kind == KeyEventKind::Press && self.button.is_none() => {
                self.toggle_source();
            }
            KeyCode::Enter if key.kind == KeyEventKind::Press && self.step != Step::Preview => {
                return self.activate(Button::Primary);
            }
            _ => {}
        }

        None
    }

    pub(super) fn handle_mouse(&mut self, mouse: MouseEvent, screen: Rect) -> Option<Command> {
        if self.pending {
            return None;
        }

        let layout = self.dialog_layout(screen);
        let point = Position::new(mouse.column, mouse.row);
        if self.choice_count() > 0 && self.view.get_mut().scroll.wheel(mouse) {
            return None;
        }
        let scroll = self.view.get_mut().scroll.mouse(mouse);
        if let Some(scroll) = scroll {
            if let Scroll::To(window) = scroll {
                if self.step == Step::Preview {
                    self.preview_offset = window.start;
                } else {
                    self.select(clamp_selection(self.selection(), &window));
                }
            }
            return None;
        }

        if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
            for (button, area) in self.button_areas(layout.buttons) {
                if area.contains(point) {
                    return self.activate(button);
                }
            }
        }

        if layout.body.contains(point) {
            self.handle_body_mouse(mouse, layout.body);
        }

        None
    }

    fn handle_body_mouse(&mut self, mouse: MouseEvent, area: Rect) {
        match mouse.kind {
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                if self.step == Step::Excerpt {
                    if let Some(excerpt) = self.content.excerpt_mut() {
                        excerpt.editor.input(mouse);
                    }
                } else if self.step == Step::Preview {
                    self.move_body(mouse.kind == MouseEventKind::ScrollDown, false);
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                self.focus(None);
                let visible = &self.view.get_mut().visible;
                let row = visible.start + usize::from(mouse.row - area.y);
                if self.step != Step::Preview && visible.contains(&row) {
                    self.select(row);
                    self.toggle_source();
                }
            }
            _ => {}
        }
    }

    fn move_focus(&mut self, reverse: bool) {
        let mut stops = vec![None];
        stops.extend(self.buttons().into_iter().map(Some));
        let current = stops
            .iter()
            .position(|&focus| focus == self.button)
            .unwrap_or(0);
        let movement = if reverse { stops.len() - 1 } else { 1 };

        self.focus(stops[(current + movement) % stops.len()]);
    }

    fn focus(&mut self, button: Option<Button>) {
        self.button = button;

        if let Some(excerpt) = self.content.excerpt_mut() {
            let cursor = if button.is_none() {
                Style::new().fg(theme::CANVAS).bg(theme::FOCUS)
            } else {
                Style::default()
            };
            excerpt.editor.set_cursor_style(cursor);
        }
    }

    fn move_body(&mut self, forward: bool, page: bool) {
        if self.step == Step::Preview {
            let view = self.view.get_mut();
            let height = usize::from(view.height).max(1);
            let last = view.preview_rows.len().saturating_sub(height);
            let amount = if page { height } else { 1 };

            self.preview_offset = moved_index(self.preview_offset.min(last), forward, amount, last);
            return;
        }

        let selected = self.selection();
        let last = self.choice_count().saturating_sub(1);
        let next = if page {
            self.view.get_mut().scroll.page(selected, forward)
        } else {
            None
        };

        self.focus(None);
        self.select(next.unwrap_or_else(|| moved_index(selected, forward, 1, last)));
    }

    fn selection(&self) -> usize {
        if self.step == Step::Project {
            self.target_index
        } else {
            self.choice
        }
    }

    fn select(&mut self, index: usize) {
        self.view.get_mut().scroll.reveal_selection();
        if self.step == Step::Project {
            self.target_index = index;
        } else {
            self.choice = index;
        }
    }

    fn choice_count(&self) -> usize {
        match (&self.content, self.step) {
            (_, Step::Project) => self.targets.len(),
            (Content::Note(_), Step::NoteSource) => 2,
            (Content::Chat { turns, .. }, Step::ChatTurn) => turns.len(),
            (Content::Question { sources, .. }, Step::QuestionSources) => sources.len(),
            _ => 0,
        }
    }

    fn toggle_source(&mut self) {
        if self.step == Step::QuestionSources
            && let Content::Question { sources, .. } = &mut self.content
            && let Some(source) = sources.get_mut(self.choice)
        {
            source.included = !source.included;
        }
    }

    fn buttons(&self) -> Vec<Button> {
        let mut buttons = Vec::new();
        if !matches!(self.step, Step::ChatTurn | Step::Project) || self.choice_count() > 0 {
            buttons.push(Button::Primary);
        }
        if self.step != self.content.initial_step() {
            buttons.push(Button::Back);
        }

        buttons.push(Button::Cancel);
        buttons
    }

    fn button_areas(&self, area: Rect) -> Vec<(Button, Rect)> {
        let mut x = area.x;

        self.buttons()
            .into_iter()
            .map(|button| {
                let label = self.button_label(button);
                let width =
                    (label.len() as u16 + BUTTON_PADDING).min(area.right().saturating_sub(x));
                let button_area = Rect::new(x, area.y, width, area.height);
                x = (x + width + BUTTON_GAP).min(area.right());

                (button, button_area)
            })
            .collect()
    }

    fn button_label(&self, button: Button) -> &'static str {
        match (button, self.step) {
            (Button::Back, _) => "Back",
            (Button::Cancel, _) => "Cancel",
            (Button::Primary, Step::Preview) if self.pending => "Appending",
            (Button::Primary, Step::Preview) if self.error.is_some() => "Retry append",
            (Button::Primary, Step::Preview) => "Append",
            (Button::Primary, Step::Project) => "Preview",
            (Button::Primary, _) => "Next",
        }
    }

    fn activate(&mut self, button: Button) -> Option<Command> {
        match button {
            Button::Cancel => Some(Command::Cancel),
            Button::Back => {
                let previous = match (&self.content, self.step) {
                    (_, Step::Preview) => Step::Project,
                    (Content::Note(_), Step::Project) => Step::NoteSource,
                    _ => self.content.initial_step(),
                };
                self.go_to(previous);
                None
            }
            Button::Primary => self.continue_capture(),
        }
    }

    fn continue_capture(&mut self) -> Option<Command> {
        if self.step == Step::Preview {
            return self.append();
        }

        let next = match (&self.content, self.step) {
            (Content::Note(excerpt), Step::Excerpt) if excerpt.is_blank() => {
                self.error = Some("Enter a note excerpt.".into());
                self.focus(None);
                return None;
            }
            (Content::Note(_), Step::Excerpt) => Step::NoteSource,
            (_, Step::ChatTurn | Step::Project) if self.choice_count() == 0 => return None,
            (_, Step::Project) => {
                self.preview = self.content.markdown(self.choice);
                self.preview_offset = 0;
                Step::Preview
            }
            _ => Step::Project,
        };
        self.go_to(next);

        None
    }

    fn go_to(&mut self, step: Step) {
        self.step = step;
        self.error = None;
        *self.view.get_mut() = BodyView::default();
        self.focus(None);
    }

    fn append(&mut self) -> Option<Command> {
        let target = self.targets.get(self.target_index)?.clone();
        // Keep the same transfer ID if a write's outcome was uncertain and the reader retries it.
        let transfer = match &self.attempt {
            Some(attempt) if attempt.target == target.id && attempt.markdown == self.preview => {
                attempt.id
            }
            _ => Uuid::new_v4(),
        };

        self.attempt = Some(Attempt {
            target: target.id,
            id: transfer,
            markdown: self.preview.clone(),
        });
        self.error = None;
        self.pending = true;

        Some(Command::Append {
            target,
            transfer,
            markdown: self.preview.clone(),
        })
    }

    pub(super) fn hover_actions(&self, frame: &mut Frame, hover: &theme::Hover) {
        if self.pending {
            return;
        }

        let layout = self.dialog_layout(frame.area());
        let count = self.choice_count();
        if count > 0 {
            let body = ListRows::single_lines(count, layout.body.height).body(layout.body);
            let visible = self.view.borrow().visible.len();
            hover.paint_rows(frame, body.rows().take(visible));
        }

        hover.paint_all(
            frame,
            self.button_areas(layout.buttons)
                .into_iter()
                .map(|(_, area)| area),
        );
    }

    pub(super) fn draw(&self, frame: &mut Frame) {
        let layout = self.dialog_layout(frame.area());
        frame.render_widget(Clear, layout.area);
        frame.render_widget(
            Block::bordered()
                .border_type(BorderType::Rounded)
                .title(Line::styled(
                    format!(" {} ", self.title()),
                    theme::title(true),
                ))
                .style(theme::dialog())
                .border_style(theme::focus_rail(true)),
            layout.area,
        );
        frame.render_widget(
            Paragraph::new(self.context()).style(theme::muted()),
            layout.context,
        );
        self.draw_body(frame, layout.body);

        for (button, area) in self.button_areas(layout.buttons) {
            self.draw_button(frame, button, area);
        }

        let hint = if let Some(error) = &self.error {
            Paragraph::new(compact_line(error))
                .style(Style::default().fg(theme::ERROR))
                .wrap(Wrap { trim: true })
        } else {
            Paragraph::new(self.hint())
        };
        draw_footer_rule(frame, layout.rule);
        frame.render_widget(hint, layout.hint);
    }

    fn dialog_layout(&self, screen: Rect) -> DialogLayout {
        let body_rows = match self.step {
            Step::Excerpt => EXCERPT_ROWS,
            Step::Preview => PREVIEW_ROWS,
            _ => self.choice_count().clamp(1, usize::from(MAX_CHOICE_ROWS)) as u16,
        };

        DialogLayout::new(screen, body_rows, self.error.is_some())
    }

    fn title(&self) -> &'static str {
        match self.content {
            Content::Page(_) => "Send page to notebook",
            Content::Note(_) => "Send note to notebook",
            Content::Chat { .. } => "Send answer to notebook",
            Content::Question { .. } => "Send question to notebook",
        }
    }

    fn context(&self) -> String {
        match (&self.content, self.step) {
            (Content::Page(excerpt), Step::Excerpt) => format!("Excerpt from p. {}", excerpt.page),
            (Content::Note(_), Step::Excerpt) => "Note excerpt".into(),
            (Content::Note(_), Step::NoteSource) => "Cite this excerpt".into(),
            (_, Step::ChatTurn) => "Completed answers".into(),
            (_, Step::QuestionSources) => "Include sources".into(),
            (_, Step::Project) => "Destination project".into(),
            (_, Step::Preview) => format!("To {}", self.targets[self.target_index].name),
            _ => String::new(),
        }
    }

    fn hint(&self) -> Line<'static> {
        if self.pending {
            return Line::styled("Saving to notebook…", theme::muted());
        }

        match self.step {
            Step::Excerpt => theme::shortcuts(&[("Tab", "next")]),
            Step::QuestionSources if self.choice_count() > 0 => {
                theme::shortcuts(&[("Space", "toggle"), ("Enter", "next")])
            }
            Step::Preview => theme::shortcuts(&[("↑/↓", "scroll"), ("Tab", "buttons")]),
            _ if self.choice_count() > 0 => theme::shortcuts(&[("Enter", "select")]),
            _ => Line::default(),
        }
    }

    fn draw_button(&self, frame: &mut Frame, button: Button, area: Rect) {
        let label = self.button_label(button);
        let focused = self.button == Some(button) && !self.pending;
        let style = if self.pending {
            theme::muted()
        } else if button == Button::Primary {
            theme::primary_action()
        } else if focused {
            theme::focus_rail(true).bg(theme::SELECTION)
        } else {
            theme::title(false).bg(theme::KEYCAP)
        };
        let label = if focused {
            format!("{} {label}", theme::LIST_POINTER)
        } else {
            label.to_owned()
        };

        frame.render_widget(
            Paragraph::new(label)
                .alignment(Alignment::Center)
                .style(style),
            area,
        );
    }

    fn draw_body(&self, frame: &mut Frame, area: Rect) {
        if self.step == Step::Excerpt {
            if let Some(excerpt) = self.content.excerpt() {
                frame.render_widget(excerpt.editor.as_ref(), area);
            }
            return;
        }
        if self.step == Step::Preview {
            self.draw_preview(frame, area);
            return;
        }

        let count = self.choice_count();
        if count == 0 {
            let empty = match self.step {
                Step::ChatTurn => "No completed answers",
                Step::QuestionSources => "No linked sources",
                Step::Project => "No active projects",
                _ => "",
            };
            frame.render_widget(Paragraph::new(empty).style(theme::muted()), area);
            return;
        }

        let mut view = self.view.borrow_mut();
        let rows = ListRows::single_lines(count, area.height);
        let body = rows.body(area);
        let window = view.scroll.visible(&rows, Some(self.selection()));

        for (offset, index) in window.clone().enumerate() {
            let row = Rect::new(body.x, body.y + offset as u16, body.width, 1);
            let selected = index == self.selection();
            let focused = self.button.is_none() && !self.pending;
            let label = theme::choice_line(self.choice_label(index), selected, focused);
            frame.render_widget(label, row);
        }

        view.scroll
            .draw(frame, area, rows, window.start, self.button.is_none());
        view.visible = window;
    }

    fn draw_preview(&self, frame: &mut Frame, area: Rect) {
        let mut view = self.view.borrow_mut();

        let resized = view.width != area.width || view.height != area.height;
        if resized && !area.is_empty() {
            let width = usize::from(area.width);
            let mut lines = self.preview_rows(width);
            if lines.len() > usize::from(area.height) && area.width > 1 {
                lines = self.preview_rows(width - 1);
            }

            view.preview_rows = lines;
            view.width = area.width;
        }
        view.height = area.height;

        let rows = ListRows::single_lines(view.preview_rows.len(), area.height);
        let body = rows.body(area);
        let height = usize::from(body.height);
        let start = self
            .preview_offset
            .min(view.preview_rows.len().saturating_sub(height));
        let window = start..(start + height).min(view.preview_rows.len());
        let lines = view.preview_rows[window].to_vec();

        frame.render_widget(Paragraph::new(lines).style(theme::dialog()), body);
        view.scroll
            .draw(frame, area, rows, start, self.button.is_none());
    }

    fn preview_rows(&self, width: usize) -> Vec<Line<'static>> {
        Markdown::parse_linked(&self.preview, width, |link| {
            SourceLink::parse_destination(link).is_some()
        })
        .rows(width)
    }

    fn choice_label(&self, index: usize) -> Line<'static> {
        match (&self.content, self.step) {
            (Content::Note(excerpt), Step::NoteSource) if index == 0 => {
                format!("Current page (p. {})", excerpt.page).into()
            }
            (_, Step::NoteSource) => "Paper only".into(),
            (Content::Chat { turns, .. }, Step::ChatTurn) => {
                compact_line(&turns[index].question).into()
            }
            (Content::Question { sources, .. }, Step::QuestionSources) => sources[index].label(),
            (_, Step::Project) => compact_line(&self.targets[index].name).into(),
            _ => Line::default(),
        }
    }
}

impl Content {
    fn initial_step(&self) -> Step {
        match self {
            Self::Page(_) | Self::Note(_) => Step::Excerpt,
            Self::Chat { .. } => Step::ChatTurn,
            Self::Question { .. } => Step::QuestionSources,
        }
    }

    fn excerpt(&self) -> Option<&Excerpt> {
        match self {
            Self::Page(excerpt) | Self::Note(excerpt) => Some(excerpt),
            _ => None,
        }
    }

    fn excerpt_mut(&mut self) -> Option<&mut Excerpt> {
        match self {
            Self::Page(excerpt) | Self::Note(excerpt) => Some(excerpt),
            _ => None,
        }
    }

    fn markdown(&self, choice: usize) -> String {
        match self {
            Self::Page(excerpt) => excerpt.markdown("PDF page", Some(excerpt.page)),
            Self::Note(excerpt) => {
                let page = (choice == 0).then_some(excerpt.page);
                excerpt.markdown("Paper note", page)
            }
            Self::Chat { paper, turns } => chat_markdown(paper, &turns[choice]),
            Self::Question {
                text,
                answer,
                sources,
            } => {
                let links = sources
                    .iter()
                    .filter(|source| source.included)
                    .map(|source| source_markdown(&source.paper, Some(source.page)))
                    .collect::<Vec<_>>();
                let mut markdown = entry("Question", &links);
                add_copied_section(&mut markdown, text);
                if let Some(answer) = answer.as_deref().filter(|answer| !answer.trim().is_empty()) {
                    add_section(&mut markdown, "**Resolution**");
                    add_copied_section(&mut markdown, answer);
                }

                markdown
            }
        }
    }
}

impl Excerpt {
    fn new(paper: Paper, page: NonZeroUsize, text: &str) -> Self {
        Self {
            paper,
            page,
            editor: Box::new(editor_widget(text)),
        }
    }

    fn is_blank(&self) -> bool {
        self.editor
            .lines()
            .iter()
            .all(|line| line.trim().is_empty())
    }

    fn markdown(&self, label: &str, page: Option<NonZeroUsize>) -> String {
        let link = source_markdown(&self.paper, page);
        let mut markdown = entry(label, &[link]);
        add_copied_section(&mut markdown, &self.editor.lines().join("\n"));

        markdown
    }
}

impl QuestionSource {
    fn label(&self) -> Line<'static> {
        let check = if self.included {
            Span::styled("[x]", theme::ACCENT)
        } else {
            Span::raw("[ ]")
        };
        let reference = format!(" {} p. {}  ", self.paper.id, self.page);

        Line::from(vec![
            check,
            Span::styled(reference, theme::muted()),
            Span::raw(compact_line(&self.paper.title)),
        ])
    }
}

impl DialogLayout {
    fn new(screen: Rect, body_rows: u16, has_error: bool) -> Self {
        let width = DIALOG_WIDTH.min(screen.width);
        let hint_height = if has_error && screen.height > COMPACT_DIALOG_HEIGHT {
            2
        } else {
            1
        };
        let height = screen
            .height
            .min(DIALOG_CHROME_ROWS + body_rows + hint_height);
        let area = Rect::new(
            screen.x + (screen.width - width) / 2,
            screen.y + (screen.height - height) / 2,
            width,
            height,
        );

        let inner = dialog_content(area);
        let hint_height = hint_height.min(inner.height.saturating_sub(MIN_CONTENT_ROWS));
        let [content, rule, hint] = shortcut_rows(inner, hint_height, MIN_CONTENT_ROWS);

        let [context, _, body, buttons] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .areas(content);

        Self {
            area,
            context,
            body,
            buttons,
            rule,
            hint,
        }
    }
}

fn chat_markdown(paper: &Paper, turn: &CompletedTurn) -> String {
    let mut pages: Vec<_> = turn
        .cited_pages
        .iter()
        .copied()
        .filter_map(NonZeroUsize::new)
        .collect();
    pages.sort_unstable();
    pages.dedup();

    let links = if pages.is_empty() {
        vec![source_markdown(paper, None)]
    } else {
        pages
            .into_iter()
            .map(|page| source_markdown(paper, Some(page)))
            .collect()
    };

    let mut markdown = entry("AI answer", &links);
    add_section(&mut markdown, "**Question**");
    add_copied_section(&mut markdown, &turn.question);
    add_copied_section(&mut markdown, &turn.answer);

    markdown
}

fn entry(label: &str, links: &[String]) -> String {
    let mut markdown = format!("## {label}");
    if !links.is_empty() {
        add_section(&mut markdown, &links.join(", "));
    }

    markdown
}

fn source_markdown(paper: &Paper, page: Option<NonZeroUsize>) -> String {
    if let Some(source) = SourceLink::new(paper.id.clone(), page) {
        return source.markdown_link();
    }

    match page {
        Some(page) => format!("arXiv {}, p. {page}", paper.id),
        None => format!("arXiv {}", paper.id),
    }
}

fn add_section(markdown: &mut String, body: &str) {
    if !body.trim().is_empty() {
        markdown.push_str("\n\n");
        markdown.push_str(body.trim_end());
    }
}

fn add_copied_section(markdown: &mut String, body: &str) {
    if body.trim().is_empty() {
        return;
    }

    // A quote confines unfinished fences and HTML blocks to the copied section.
    let mut quoted = normalize_newlines(body)
        .trim_end()
        .lines()
        .map(|line| format!("> {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    isolate_copied_links(&mut quoted);
    add_section(markdown, &quoted);
}

type MarkdownEdit = (Range<usize>, String);

struct CopiedLink {
    span: Range<usize>,
    label_end: usize,
    image: bool,
    rewrite: LinkRewrite,
}

enum LinkRewrite {
    Keep,
    LiteralAutolink,
    UnresolvedReference,
    Inline(String),
}

fn isolate_copied_links(markdown: &mut String) {
    let parser = Parser::new_ext(markdown, markdown::parser_options());
    let mut edits = reference_definition_edits(&parser);
    edits.extend(copied_link_edits(parser, markdown));
    apply_markdown_edits(markdown, edits);

    // The parser reports the first definition of a label. Removing it can expose a duplicate.
    loop {
        let parser = Parser::new_ext(markdown, markdown::parser_options());
        let duplicates = reference_definition_edits(&parser);
        if duplicates.is_empty() {
            break;
        }

        apply_markdown_edits(markdown, duplicates);
    }

    // Unresolved references could bind to definitions already present in the notebook.
    let parser = Parser::new_with_broken_link_callback(
        markdown,
        markdown::parser_options(),
        Some(|_: BrokenLink<'_>| Some((CowStr::Borrowed(""), CowStr::Borrowed("")))),
    );
    let edits = copied_link_edits(parser, markdown);
    apply_markdown_edits(markdown, edits);
}

fn copied_link_edits<'a>(
    parser: Parser<'a, impl BrokenLinkCallback<'a>>,
    markdown: &str,
) -> Vec<MarkdownEdit> {
    let mut edits = Vec::new();
    let mut links = Vec::<CopiedLink>::new();

    for (event, span) in parser.into_offset_iter() {
        // Link end events repeat the full span. Only the child events locate the label.
        if !matches!(event, Event::End(TagEnd::Link | TagEnd::Image))
            && let Some(link) = links.last_mut()
        {
            link.label_end = link.label_end.max(span.end);
        }

        match &event {
            Event::Start(Tag::Link {
                link_type,
                dest_url,
                title,
                ..
            })
            | Event::Start(Tag::Image {
                link_type,
                dest_url,
                title,
                ..
            }) => {
                let image = matches!(event, Event::Start(Tag::Image { .. }));
                let rewrite = link_rewrite(*link_type, dest_url, title);
                links.push(CopiedLink {
                    label_end: span.start,
                    span,
                    image,
                    rewrite,
                });
            }
            Event::End(TagEnd::Link | TagEnd::Image) => {
                if let Some(link) = links.pop() {
                    link.add_edits(markdown, &mut edits);
                }
            }
            _ => {}
        }
    }

    edits
}

fn reference_definition_edits(parser: &Parser<'_>) -> Vec<MarkdownEdit> {
    parser
        .reference_definitions()
        .iter()
        .map(|(_, definition)| (definition.span.clone(), String::new()))
        .collect()
}

fn link_rewrite(kind: LinkType, url: &str, title: &str) -> LinkRewrite {
    if SourceLink::parse_destination(url).is_some() {
        return if kind == LinkType::Autolink {
            LinkRewrite::LiteralAutolink
        } else {
            LinkRewrite::Inline("()".into())
        };
    }

    match kind {
        LinkType::Reference | LinkType::Collapsed | LinkType::Shortcut => {
            // Resolve external references here so a notebook definition cannot override their URL.
            let url = escape_link_component(url);
            let suffix = if title.is_empty() {
                format!("(<{url}>)")
            } else {
                let title = escape_link_component(title);
                format!("(<{url}> \"{title}\")")
            };
            LinkRewrite::Inline(suffix)
        }
        LinkType::ReferenceUnknown | LinkType::CollapsedUnknown | LinkType::ShortcutUnknown => {
            LinkRewrite::UnresolvedReference
        }
        _ => LinkRewrite::Keep,
    }
}

impl CopiedLink {
    fn add_edits(self, markdown: &str, edits: &mut Vec<MarkdownEdit>) {
        match self.rewrite {
            LinkRewrite::Keep => return,
            LinkRewrite::LiteralAutolink => {
                let opening = self.span.start;
                edits.push((opening..opening + 1, "&lt;".into()));
                return;
            }
            _ => {}
        }

        let after_label = markdown[self.label_end..self.span.end]
            .find(']')
            .map(|offset| self.label_end + offset + 1);
        let Some(after_label) = after_label else {
            return;
        };

        if let LinkRewrite::Inline(suffix) = self.rewrite {
            edits.push((after_label..self.span.end, suffix));
        } else {
            // Preserve the brackets of an unresolved reference as literal text.
            let opening = self.span.start + usize::from(self.image);
            edits.push((opening..opening + 1, "&#91;".into()));
            if let Some(offset) = markdown[after_label..self.span.end].find('[') {
                let alias = after_label + offset;
                edits.push((alias..alias + 1, "&#91;".into()));
            }
        }
    }
}

fn escape_link_component(text: &str) -> String {
    // Character references keep decoded destinations and titles inside the inline link syntax.
    text.replace('&', "&amp;")
        .replace('\\', "&#92;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\n', "&#10;")
        .replace('\r', "&#13;")
}

fn apply_markdown_edits(markdown: &mut String, mut edits: Vec<MarkdownEdit>) {
    // Work backward so editing one span preserves the original offsets of earlier spans.
    edits.sort_unstable_by_key(|(range, _)| range.start);
    for (range, replacement) in edits.into_iter().rev() {
        markdown.replace_range(range, &replacement);
    }
}

fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

fn compact_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn moved_index(current: usize, forward: bool, amount: usize, last: usize) -> usize {
    if forward {
        current.saturating_add(amount).min(last)
    } else {
        current.saturating_sub(amount)
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEventKind};
    use ratatui::{Terminal, backend::TestBackend};

    use crate::paper::PaperId;

    use super::super::notebook_sources;
    use super::*;

    fn paper(id: &str) -> Paper {
        Paper {
            id: PaperId::new(id, NonZeroU32::new(2).unwrap()),
            title: "Agent evaluations under constrained evidence".into(),
            authors: Vec::new(),
            summary: String::new(),
            categories: Vec::new(),
            pdf_url: String::new(),
            published_at: None,
        }
    }

    fn page_number(page: usize) -> NonZeroUsize {
        NonZeroUsize::new(page).unwrap()
    }

    fn target(name: &str) -> Target {
        Target {
            id: crate::projects::Projects::default().create(name).unwrap(),
            name: name.into(),
        }
    }

    fn key(capture: &mut Capture, code: KeyCode) -> Option<Command> {
        capture.handle_key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn press(capture: &mut Capture, code: KeyCode) {
        assert!(key(capture, code).is_none());
    }

    fn append(command: Option<Command>) -> (Target, Uuid, String) {
        let Some(Command::Append {
            target,
            transfer,
            markdown,
        }) = command
        else {
            panic!("Expected an explicit append");
        };

        (target, transfer, markdown)
    }

    fn approve_preview(capture: &mut Capture) -> (Target, Uuid, String) {
        press(capture, KeyCode::Enter);
        press(capture, KeyCode::Tab);
        append(key(capture, KeyCode::Enter))
    }

    #[test]
    fn page_excerpt_and_destination_survive_a_failed_append() {
        let first = target("Open questions");
        let second = target("Agent evaluations");
        let mut capture = Capture::page(
            paper("2611.34934"),
            page_number(12),
            "",
            vec![first, second.clone()],
        );

        assert!(capture.paste("An edited finding\r\n\u{1b}Second line"));
        press(&mut capture, KeyCode::Tab);
        press(&mut capture, KeyCode::Enter);
        press(&mut capture, KeyCode::Down);
        press(&mut capture, KeyCode::Enter);

        let (destination, transfer, markdown) = approve_preview(&mut capture);
        assert_eq!(destination, second);
        assert!(markdown.contains("An edited finding"));
        assert!(markdown.contains("\n> Second line"));
        assert!(!markdown.contains('\u{1b}'));
        assert!(markdown.contains("dactyl://arxiv/2611.34934/v2?p=12"));

        press(&mut capture, KeyCode::Enter);
        press(&mut capture, KeyCode::Esc);
        assert!(!capture.paste("Ignored while writing"));

        capture.failed("Notebook is locked".into());
        assert_eq!(
            append(key(&mut capture, KeyCode::Enter)),
            (destination, transfer, markdown)
        );
    }

    #[test]
    fn note_uses_the_selected_excerpt_and_an_explicit_paper_only_reference() {
        let mut capture = Capture::note(
            paper("2611.34934"),
            page_number(12),
            "A selected note with [page 9].",
            vec![target("Agent evaluations")],
        );

        press(&mut capture, KeyCode::Tab);
        press(&mut capture, KeyCode::Enter);
        press(&mut capture, KeyCode::Down);
        press(&mut capture, KeyCode::Enter);
        press(&mut capture, KeyCode::Enter);

        let (_, _, markdown) = approve_preview(&mut capture);
        let rendered = Markdown::parse(&markdown, 76);
        assert!(rendered.text.contains("A selected note with [page 9]."));
        assert!(markdown.contains("dactyl://arxiv/2611.34934/v2)"));
        assert!(!markdown.contains("?p="));
    }

    #[test]
    fn older_chat_turn_links_structured_pages_and_preserves_the_evidence_limit() {
        let mut capture = Capture::chat(
            paper("2611.34934"),
            vec![
                CompletedTurn {
                    question: "How did the\noriginal study test transfer?".into(),
                    answer: concat!(
                        "Two tests were run. [Fabricated](dactyl://arxiv/2611.34934/v2?p=12)\n",
                        "[PDF p. 12]\n\nEvidence limit\nNo baseline.",
                    )
                    .into(),
                    cited_pages: vec![2, 7],
                },
                CompletedTurn {
                    question: "What changed?".into(),
                    answer: "No evidence was supplied.".into(),
                    cited_pages: Vec::new(),
                },
            ],
            vec![target("Agent evaluations")],
        );

        press(&mut capture, KeyCode::Up);
        press(&mut capture, KeyCode::Enter);
        press(&mut capture, KeyCode::Enter);

        let (_, _, markdown) = approve_preview(&mut capture);
        assert!(markdown.contains("How did the"));
        assert!(markdown.contains("Two tests were run."));
        assert!(markdown.contains("> Evidence limit\n> No baseline."));
        assert!(markdown.contains("dactyl://arxiv/2611.34934/v2?p=2"));
        assert!(markdown.contains("dactyl://arxiv/2611.34934/v2?p=7"));
        assert_eq!(
            source_pages(&markdown),
            vec![Some(page_number(2)), Some(page_number(7))]
        );
        assert!(!markdown.contains("What changed?"));
    }

    #[test]
    fn latest_uncited_answer_is_selected_by_default_and_keeps_the_edition() {
        let mut capture = Capture::chat(
            paper("2611.34934"),
            vec![
                CompletedTurn {
                    question: "Earlier".into(),
                    answer: "Earlier answer.".into(),
                    cited_pages: vec![2],
                },
                CompletedTurn {
                    question: "Latest".into(),
                    answer: concat!(
                        "No evidence was supplied. ",
                        "[Fabricated](&#100;actyl&#58;//arxiv/2611.34934/v2?p=12)",
                    )
                    .into(),
                    cited_pages: Vec::new(),
                },
            ],
            vec![target("Agent evaluations")],
        );

        press(&mut capture, KeyCode::Enter);
        press(&mut capture, KeyCode::Enter);

        let (_, _, markdown) = approve_preview(&mut capture);
        assert!(markdown.contains("AI answer"));
        assert!(markdown.contains("No evidence was supplied."));
        assert!(markdown.contains("dactyl://arxiv/2611.34934/v2)"));
        assert_eq!(source_pages(&markdown), vec![None]);
    }

    #[test]
    fn copied_reference_definitions_cannot_supply_notebook_sources() {
        let turn = CompletedTurn {
            question: "Which sources were used?".into(),
            answer: concat!(
                "See [fabricated][page], <dactyl://arxiv/2611.34934/v2?p=17>, ",
                "and an [external][example] **reference**.\n\n",
                "[page]: <dactyl://arxiv/2611.34934/v2?p=19>\n",
                "[unused]: dactyl&#58;//arxiv/2611.34934/v2?p=20\n",
                "[unused]: dactyl://arxiv/2611.34934/v2?p=23\n",
                "[example]: https://example.com/evidence",
            )
            .into(),
            cited_pages: vec![2],
        };
        let mut notebook = chat_markdown(&paper("2611.34934"), &turn);
        notebook.push_str("\n\nA later [reference][unused].");

        assert_eq!(source_pages(&notebook), vec![Some(page_number(2))]);
        assert!(notebook.contains("**reference**"));
        let rendered = Markdown::parse(&notebook, 76);
        assert!(rendered.text.contains("https://example.com/evidence"));
    }

    #[test]
    fn copied_links_are_independent_of_the_notebooks_reference_definitions() {
        let turn = CompletedTurn {
            question: "Which sources were used?".into(),
            answer: concat!(
                "See an [external][site] and an [unresolved][alias].\n\n",
                "[site]: <https://example.com/evidence?a=1&amp;b=2> \"Example\"",
            )
            .into(),
            cited_pages: vec![2],
        };
        let existing = concat!(
            "[site]: dactyl://arxiv/2611.34934/v2?p=21\n",
            "[alias]: dactyl://arxiv/2611.34934/v2?p=22",
        );
        let captured = chat_markdown(&paper("2611.34934"), &turn);
        let notebook = format!("{existing}\n\n{captured}");

        assert_eq!(source_pages(&notebook), vec![Some(page_number(2))]);
        let rendered = Markdown::parse(&notebook, 76);
        assert!(
            rendered
                .text
                .contains("https://example.com/evidence?a=1&b=2")
        );
        assert!(rendered.text.contains("[unresolved][alias]"));
    }

    #[test]
    fn an_open_fence_in_a_transfer_cannot_hide_the_next_transfer() {
        let paper = paper("2611.34934");
        let first = Excerpt::new(
            paper.clone(),
            page_number(2),
            "Example:\r\r```rust\rlet x = 1;",
        );
        let second = Excerpt::new(paper, page_number(7), "Follow-up excerpt.");
        let notebook = format!(
            "{}\n\n{}",
            first.markdown("Paper note", Some(first.page)),
            second.markdown("Paper note", Some(second.page)),
        );

        assert_eq!(
            source_pages(&notebook),
            vec![Some(page_number(2)), Some(page_number(7))]
        );
    }

    fn source_pages(markdown: &str) -> Vec<Option<NonZeroUsize>> {
        notebook_sources::extract(markdown)
            .iter()
            .map(SourceLink::page)
            .collect()
    }

    #[test]
    fn question_keeps_the_resolution_and_selected_source_order() {
        let mut capture = Capture::question(
            "How do the results compare?",
            Some(concat!(
                "The original study shows a smaller gain. ",
                "[Fabricated](dactyl://arxiv/2611.34934/v2?p=12)",
            )),
            vec![
                (paper("2611.34934"), page_number(7)),
                (paper("2611.34935"), page_number(2)),
                (paper("2612.34934"), page_number(3)),
            ],
            vec![target("Agent evaluations")],
        );

        press(&mut capture, KeyCode::Down);
        press(&mut capture, KeyCode::Char(' '));
        press(&mut capture, KeyCode::Enter);
        press(&mut capture, KeyCode::Enter);

        let (_, _, markdown) = approve_preview(&mut capture);
        assert!(markdown.contains("How do the results compare?"));
        assert!(markdown.contains("The original study shows a smaller gain."));
        let first = markdown.find("dactyl://arxiv/2611.34934/v2?p=7").unwrap();
        let last = markdown.find("dactyl://arxiv/2612.34934/v2?p=3").unwrap();
        assert!(first < last);
        assert!(!markdown.contains("dactyl://arxiv/2611.34935"));
        assert_eq!(
            source_pages(&markdown),
            vec![Some(page_number(7)), Some(page_number(3))]
        );
    }

    #[test]
    fn compact_preview_shows_destination_and_mouse_can_append() {
        let mut capture = Capture::page(
            paper("2611.34934"),
            page_number(2),
            "Evidence",
            vec![target("Agent evaluations")],
        );
        press(&mut capture, KeyCode::Tab);
        press(&mut capture, KeyCode::Enter);
        press(&mut capture, KeyCode::Enter);

        let (width, height) = (36, 7);
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let frame = terminal.draw(|frame| capture.draw(frame)).unwrap();
        let rows: Vec<String> = frame
            .buffer
            .content
            .chunks(usize::from(width))
            .map(|row| row.iter().map(|cell| cell.symbol()).collect())
            .collect();

        assert!(rows.iter().any(|row| row.contains("Agent evaluations")));
        assert!(rows.iter().any(|row| row.contains("Cancel")));
        let (row, column) = rows
            .iter()
            .enumerate()
            .find_map(|(row, text)| {
                let column = (0..width).find(|&column| {
                    let cell = &frame.buffer[(column, row as u16)];
                    cell.symbol() == "A" && text.contains("Append")
                })?;
                Some((row as u16, column))
            })
            .unwrap();

        let mouse = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };
        let (_, _, markdown) = append(capture.handle_mouse(mouse, Rect::new(0, 0, width, height)));
        assert!(markdown.contains("Evidence"));
    }

    #[test]
    fn resizing_preview_rewraps_text_when_the_scrollbar_appears() {
        let mut capture = Capture::page(
            paper("2611.34934"),
            page_number(2),
            "012345678901234567890123456789abcZ",
            vec![target("Agent evaluations")],
        );
        press(&mut capture, KeyCode::Tab);
        press(&mut capture, KeyCode::Enter);
        press(&mut capture, KeyCode::Enter);

        let mut wide_body = Terminal::new(TestBackend::new(36, 22)).unwrap();
        wide_body.draw(|frame| capture.draw(frame)).unwrap();

        let mut compact_body = Terminal::new(TestBackend::new(36, 7)).unwrap();
        compact_body.draw(|frame| capture.draw(frame)).unwrap();
        for _ in 0..8 {
            press(&mut capture, KeyCode::Down);
        }
        let frame = compact_body.draw(|frame| capture.draw(frame)).unwrap();

        assert!(frame.buffer.content.iter().any(|cell| cell.symbol() == "Z"));
    }

    #[test]
    fn preview_shows_readable_link_labels() {
        let mut capture = Capture::page(
            paper("2611.34934"),
            page_number(7),
            "Evidence",
            vec![target("Agent evaluations")],
        );
        press(&mut capture, KeyCode::Tab);
        press(&mut capture, KeyCode::Enter);
        press(&mut capture, KeyCode::Enter);

        let mut terminal = Terminal::new(TestBackend::new(100, 32)).unwrap();
        let frame = terminal.draw(|frame| capture.draw(frame)).unwrap();
        let text: String = frame
            .buffer
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();

        assert!(text.contains("arXiv 2611.34934v2, p. 7"));
        assert!(!text.contains("dactyl://"));
    }
}
