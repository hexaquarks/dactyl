use std::cell::RefCell;

use crossterm::event::{KeyCode, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{Block, BorderType, Borders},
};
use uuid::Uuid;

use crate::workspace::view::{draw_footer_rule, shortcut_rows};
use crate::{
    paper_source::PaperSource,
    project_questions::{ProjectQuestion, QuestionState},
    scrollbar::{ListRows, ListScroll, Scroll, clamp_selection},
    theme,
    workspace::{keybindings::ACTIONS_HINT, sidebar::project_heading, text},
};

use super::{
    QuestionAction, QuestionEffect, QuestionProject, find_project, question_label, source_label,
};

const SIDE_BY_SIDE_WIDTH: u16 = 72;
const SIDE_BY_SIDE_HEIGHT: u16 = 20;
const COLUMN_GAP: u16 = 2;
const LIST_WIDTH_PERCENT: u16 = 45;
const SHORT_FOOTER_WIDTH: u16 = 48;

pub(super) struct Panel<K> {
    project: Option<K>,
    filter: QuestionState,
    selected: Option<Uuid>,
    detail: bool,
    source: Option<usize>,
    detail_row: Option<usize>,
    list_scroll: RefCell<ListScroll>,
    detail_scroll: RefCell<ListScroll>,
    hits: RefCell<Hits>,
}

impl<K> Default for Panel<K> {
    fn default() -> Self {
        Self {
            project: None,
            filter: QuestionState::Open,
            selected: None,
            detail: false,
            source: None,
            detail_row: None,
            list_scroll: RefCell::default(),
            detail_scroll: RefCell::default(),
            hits: RefCell::default(),
        }
    }
}

#[derive(Default)]
struct Hits {
    controls: Vec<(Rect, Click)>,
}

#[derive(Clone, Copy)]
enum Click {
    Filter(QuestionState),
    Question(Uuid),
    Source {
        question: Uuid,
        index: usize,
    },
    Back,
    Details(Uuid),
    New,
    QuestionAction {
        question: Uuid,
        action: QuestionAction,
    },
    Actions(Option<Uuid>),
}

pub(super) enum ClickResult {
    Action(QuestionAction),
    Source(PaperSource),
    OpenActions,
}

struct DetailLine {
    label: String,
    style: Style,
    source: Option<usize>,
}

impl<K: Copy + Eq> Panel<K> {
    pub(super) fn show_project(&mut self, id: K) {
        if self.project == Some(id) {
            return;
        }

        *self = Self {
            project: Some(id),
            ..Self::default()
        };
    }

    pub(super) fn project<'a>(
        &self,
        projects: &[QuestionProject<'a, K>],
    ) -> Option<QuestionProject<'a, K>> {
        find_project(projects, self.project?)
    }

    pub(super) fn selected_question<'a>(
        &self,
        projects: &[QuestionProject<'a, K>],
    ) -> Option<&'a ProjectQuestion> {
        let project = self.project(projects)?;
        let mut questions = project
            .questions
            .iter()
            .filter(|question| question.state() == self.filter);

        if let Some(id) = self.selected
            && let Some(question) = questions.clone().find(|question| question.id() == id)
        {
            return Some(question);
        }

        if self.detail {
            return None;
        }

        questions.next()
    }

    pub(super) fn in_detail(&self) -> bool {
        self.detail
    }

    pub(super) fn actions(&self, projects: &[QuestionProject<'_, K>]) -> Vec<QuestionAction> {
        let mut actions = vec![QuestionAction::New];
        if let Some(action) = self.resolution_action(projects) {
            actions.extend([
                action,
                QuestionAction::EditQuestion,
                QuestionAction::EditAnswer,
                QuestionAction::AddEvidence,
            ]);
        }

        actions
    }

    pub(super) fn resolution_action(
        &self,
        projects: &[QuestionProject<'_, K>],
    ) -> Option<QuestionAction> {
        let question = self.selected_question(projects)?;
        Some(match question.state() {
            QuestionState::Open => QuestionAction::Resolve,
            QuestionState::Resolved => QuestionAction::Reopen,
        })
    }

    fn set_filter(&mut self, filter: QuestionState) {
        if self.filter == filter {
            return;
        }

        self.filter = filter;
        self.selected = None;
        self.list_scroll = RefCell::default();
        self.leave_detail();
    }

    fn select(&mut self, id: Uuid) {
        self.list_scroll.get_mut().reveal_selection();
        if self.selected != Some(id) {
            self.selected = Some(id);
            self.source = None;
            self.detail_row = None;
            self.detail_scroll = RefCell::default();
        }
    }

    pub(super) fn leave_detail(&mut self) {
        self.detail = false;
        self.source = None;
        self.detail_row = None;
        self.detail_scroll = RefCell::default();
    }

    fn visible_questions<'a>(&self, project: QuestionProject<'a, K>) -> Vec<&'a ProjectQuestion> {
        project
            .questions
            .iter()
            .filter(|question| question.state() == self.filter)
            .collect()
    }

    pub(super) fn key(
        &mut self,
        code: KeyCode,
        projects: &[QuestionProject<'_, K>],
    ) -> Option<QuestionEffect<K>> {
        let project = self.project(projects)?;
        if code == KeyCode::Char('f') {
            let filter = if self.filter == QuestionState::Open {
                QuestionState::Resolved
            } else {
                QuestionState::Open
            };
            self.set_filter(filter);
            return None;
        }
        if code == KeyCode::Esc && self.detail {
            self.leave_detail();
            return None;
        }

        let selected = self.selected_question(projects)?;
        if self.detail {
            return self.detail_key(code, selected);
        }
        if code == KeyCode::Enter {
            self.select(selected.id());
            self.detail = true;
            return None;
        }

        self.move_question(code, project, selected);
        None
    }

    fn move_question(
        &mut self,
        code: KeyCode,
        project: QuestionProject<'_, K>,
        selected: &ProjectQuestion,
    ) {
        let questions = self.visible_questions(project);
        if let Some(current) = question_index(&questions, selected.id())
            && let Some(index) =
                list_key(code, current, questions.len(), self.list_scroll.get_mut())
        {
            self.select(questions[index].id());
        }
    }

    fn detail_key(
        &mut self,
        code: KeyCode,
        selected: &ProjectQuestion,
    ) -> Option<QuestionEffect<K>> {
        let count = source_count(selected);
        match code {
            KeyCode::Enter => {
                let current = self.source.or_else(|| {
                    self.hits.get_mut().controls.iter().find_map(|(_, click)| {
                        if let Click::Source { question, index } = click
                            && *question == selected.id()
                        {
                            Some(*index)
                        } else {
                            None
                        }
                    })
                });
                return source_at(selected, current?)
                    .cloned()
                    .map(QuestionEffect::OpenSource);
            }
            KeyCode::Tab | KeyCode::Down | KeyCode::Char('j') if count > 0 => {
                self.detail_scroll.get_mut().reveal_selection();
                self.source = Some(self.source.map_or(0, |active| (active + 1).min(count - 1)));
                self.detail_row = None;
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.detail_scroll.get_mut().reveal_selection();
                self.source = self.source.and_then(|active| active.checked_sub(1));
                self.detail_row = None;
            }
            KeyCode::Home => {
                self.detail_scroll.get_mut().reveal_selection();
                self.source = None;
                self.detail_row = Some(0);
            }
            KeyCode::PageUp | KeyCode::PageDown => {
                let current = self.detail_row.unwrap_or(0);
                self.detail_row = self
                    .detail_scroll
                    .get_mut()
                    .page(current, code == KeyCode::PageDown);
                self.source = None;
            }
            _ => {}
        }

        None
    }

    pub(super) fn mouse(
        &mut self,
        mouse: MouseEvent,
        projects: &[QuestionProject<'_, K>],
    ) -> Option<ClickResult> {
        let project = self.project(projects)?;
        let selected = self.selected_question(projects);
        let point = Position::new(mouse.column, mouse.row);

        if self.list_scroll.get_mut().wheel(mouse) || self.detail_scroll.get_mut().wheel(mouse) {
            return None;
        }
        if let Some(scroll) = self.list_scroll.get_mut().mouse(mouse) {
            if let Scroll::To(window) = scroll {
                let questions = self.visible_questions(project);
                let index = selected
                    .and_then(|question| question_index(&questions, question.id()))
                    .unwrap_or(0);
                if let Some(question) = questions.get(clamp_selection(index, &window)) {
                    self.select(question.id());
                }
            }
            return None;
        }
        if let Some(scroll) = self.detail_scroll.get_mut().mouse(mouse) {
            if let Scroll::To(window) = scroll {
                self.source = None;
                self.detail_row = Some(window.start);
            }
            return None;
        }

        if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
            return None;
        }
        let hit = self
            .hits
            .get_mut()
            .controls
            .iter()
            .find(|(area, _)| area.contains(point))?
            .1;
        self.click(hit, selected)
    }

    pub(super) fn hover_actions(&self, frame: &mut Frame, hover: &theme::Hover) {
        let hits = self.hits.borrow();
        for &(area, target) in &hits.controls {
            match target {
                Click::Question(_) | Click::Source { .. } => hover.paint_row(frame, area),
                _ => hover.paint(frame, area),
            }
        }
    }

    fn click(&mut self, hit: Click, selected: Option<&ProjectQuestion>) -> Option<ClickResult> {
        let selected_id = selected.map(ProjectQuestion::id);
        match hit {
            Click::Question(id) => {
                let already_selected = selected.is_some_and(|question| question.id() == id);
                self.select(id);
                self.detail = already_selected;
            }
            Click::Source { question, index } => {
                let selected = selected.filter(|selected| selected.id() == question)?;
                let source = source_at(selected, index)?.clone();
                self.select(question);
                self.detail = true;
                self.source = Some(index);
                return Some(ClickResult::Source(source));
            }
            Click::Filter(filter) => self.set_filter(filter),
            Click::Back => self.leave_detail(),
            Click::New => return Some(ClickResult::Action(QuestionAction::New)),
            Click::Details(question) if selected_id == Some(question) => {
                self.select(question);
                self.detail = true;
            }
            Click::QuestionAction { question, action } if selected_id == Some(question) => {
                return Some(ClickResult::Action(action));
            }
            Click::Actions(question) if selected_id == question => {
                return Some(ClickResult::OpenActions);
            }
            Click::Details(_) | Click::QuestionAction { .. } | Click::Actions(_) => {}
        }

        None
    }

    pub(super) fn draw(
        &self,
        frame: &mut Frame,
        area: Rect,
        projects: &[QuestionProject<'_, K>],
        focused: bool,
    ) {
        let mut hits = self.hits.borrow_mut();
        *hits = Hits::default();
        self.list_scroll.borrow_mut().clear_geometry();
        self.detail_scroll.borrow_mut().clear_geometry();

        let Some(project) = self.project(projects) else {
            label(frame, area, "Project unavailable", theme::muted());
            return;
        };
        if area.is_empty() {
            return;
        }

        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(if focused {
                theme::focus_rail(true)
            } else {
                Style::new().fg(theme::DIVIDER)
            });
        let inner = block.inner(area);
        let mut content = crate::workspace::view::pane_with_shortcuts(inner);
        frame.render_widget(block, area);
        if content.is_empty() {
            return;
        }

        let wide = content.width >= SIDE_BY_SIDE_WIDTH && area.height >= SIDE_BY_SIDE_HEIGHT;
        let title = if self.detail {
            "Question"
        } else {
            "Open questions"
        };
        let heading = take_row(&mut content);
        let title = project_heading(
            project.name,
            " / ",
            title,
            heading.width,
            theme::page_title(focused),
        );
        frame.render_widget(title, heading);

        if content.height >= 4 {
            take_row(&mut content);
        }

        // Leave room for the filter and first question before drawing the rule.
        const FILTER_AND_QUESTION_ROWS: u16 = 2;
        let [content, rule, footer] = shortcut_rows(content, 1, FILTER_AND_QUESTION_ROWS);
        draw_footer_rule(frame, rule);

        let selected = self.selected_question(projects);

        if wide {
            let list_width =
                (u32::from(content.width) * u32::from(LIST_WIDTH_PERCENT) / 100) as u16;
            let detail = Rect::new(
                content.x + list_width + COLUMN_GAP,
                content.y,
                content.width.saturating_sub(list_width + COLUMN_GAP),
                content.height,
            );
            let list = Rect {
                width: list_width,
                ..content
            };
            self.draw_list(
                frame,
                list,
                project,
                selected,
                focused && !self.detail,
                &mut hits,
            );

            let divider = Rect::new(detail.x - 1, detail.y, 1, detail.height);
            frame.render_widget(
                Block::new()
                    .borders(Borders::LEFT)
                    .border_style(Style::new().fg(theme::DIVIDER)),
                divider,
            );
            if let Some(question) = selected {
                self.draw_detail(frame, detail, question, focused && self.detail, &mut hits);
            }
        } else if self.detail {
            if let Some(question) = selected {
                self.draw_detail(frame, content, question, focused, &mut hits);
            } else {
                label(
                    frame,
                    content,
                    "This question is unavailable.",
                    theme::muted(),
                );
            }
        } else {
            self.draw_list(frame, content, project, selected, focused, &mut hits);
        }

        self.draw_footer(frame, footer, selected, &mut hits);
    }

    fn draw_list(
        &self,
        frame: &mut Frame,
        mut area: Rect,
        project: QuestionProject<'_, K>,
        selected: Option<&ProjectQuestion>,
        focused: bool,
        hits: &mut Hits,
    ) {
        let filter_actions = [
            (None, "Open", Click::Filter(QuestionState::Open)),
            (None, "Resolved", Click::Filter(QuestionState::Resolved)),
        ];
        let filter_row = take_row(&mut area);
        draw_controls(
            frame,
            filter_row,
            &filter_actions,
            hits,
            |action| matches!(action, Click::Filter(filter) if filter == self.filter),
        );
        if area.height > 2 {
            take_row(&mut area);
        }
        let questions = self.visible_questions(project);
        if questions.is_empty() {
            let message = if self.filter == QuestionState::Open {
                "No open questions."
            } else {
                "No resolved questions."
            };
            label(frame, area, message, theme::muted());
            return;
        }

        let selected = selected.and_then(|question| question_index(&questions, question.id()));
        let rows = ListRows::single_lines(questions.len(), area.height);
        let body = rows.body(area);
        let mut scroll = self.list_scroll.borrow_mut();
        let visible = scroll.visible(&rows, selected);

        for (row, index) in visible.clone().enumerate() {
            let question = questions[index];
            let row = Rect::new(body.x, body.y + row as u16, body.width, 1);
            draw_question(frame, row, question, selected == Some(index), focused);
            hits.controls.push((row, Click::Question(question.id())));
        }

        scroll.draw(frame, area, rows, visible.start, focused);
    }

    fn draw_detail(
        &self,
        frame: &mut Frame,
        area: Rect,
        question: &ProjectQuestion,
        focused: bool,
        hits: &mut Hits,
    ) {
        if area.is_empty() {
            return;
        }

        // Reserve the scrollbar column before wrapping so pointer geometry matches the visible rows.
        let mut lines = detail_lines(question, area.width);
        if lines.len() > usize::from(area.height) && area.width > 1 {
            lines = detail_lines(question, area.width - 1);
        }
        let rows = ListRows::single_lines(lines.len(), area.height);
        let body = rows.body(area);
        let source_row = self
            .source
            .and_then(|index| lines.iter().position(|line| line.source == Some(index)));
        let selected_row = source_row.or(self.detail_row);
        let mut scroll = self.detail_scroll.borrow_mut();
        let visible = scroll.visible(&rows, selected_row);

        for (row, index) in visible.clone().enumerate() {
            let line = &lines[index];
            let position = Rect::new(body.x, body.y + row as u16, body.width, 1);

            if let Some(source) = line.source {
                let selected = self.source == Some(source);
                let line = selection_line(&line.label, position.width, selected, focused);
                frame.render_widget(line, position);
                hits.controls.push((
                    position,
                    Click::Source {
                        question: question.id(),
                        index: source,
                    },
                ));
            } else {
                label(frame, position, &line.label, line.style);
            }
        }
        scroll.draw(frame, area, rows, visible.start, focused);
    }

    fn draw_footer(
        &self,
        frame: &mut Frame,
        area: Rect,
        selected: Option<&ProjectQuestion>,
        hits: &mut Hits,
    ) {
        let mut controls = Vec::new();
        if self.detail {
            controls.push((Some("Esc"), "Back", Click::Back));
        } else {
            controls.push((Some("n"), "New", Click::New));
            if let Some(question) = selected {
                let key = (area.width >= SHORT_FOOTER_WIDTH).then_some("Enter");
                controls.push((key, "Details", Click::Details(question.id())));
            }
        }

        if area.width >= SHORT_FOOTER_WIDTH
            && let Some(question) = selected
        {
            let (label, action) = if question.state() == QuestionState::Open {
                ("Resolve", QuestionAction::Resolve)
            } else {
                ("Reopen", QuestionAction::Reopen)
            };
            controls.push((
                Some("r"),
                label,
                Click::QuestionAction {
                    question: question.id(),
                    action,
                },
            ));
        }
        controls.push((
            Some(ACTIONS_HINT),
            "Actions",
            Click::Actions(selected.map(ProjectQuestion::id)),
        ));

        draw_controls(frame, area, &controls, hits, |_| false);
    }
}

fn draw_controls(
    frame: &mut Frame,
    mut area: Rect,
    controls: &[(Option<&str>, &str, Click)],
    hits: &mut Hits,
    active: impl Fn(Click) -> bool,
) {
    for &(key, label, click) in controls {
        let line = if let Some(key) = key {
            theme::shortcuts(&[(key, label)])
        } else {
            let style = if matches!(click, Click::Filter(_)) {
                theme::active_tab(active(click))
            } else {
                theme::title(false)
            };
            Line::styled(format!(" {label} "), style)
        };
        let width = line.width() as u16;
        if width > area.width || area.height == 0 {
            break;
        }

        let button = Rect { width, ..area };
        frame.render_widget(line, button);
        hits.controls.push((button, click));

        let used = width.saturating_add(1).min(area.width);
        area.x += used;
        area.width -= used;
    }
}

fn draw_question(
    frame: &mut Frame,
    area: Rect,
    question: &ProjectQuestion,
    selected: bool,
    focused: bool,
) {
    let count = source_count(question);
    let count_label = if count == 1 {
        "1 source".to_owned()
    } else {
        format!("{count} sources")
    };
    let title_width = area.width.saturating_sub(count_label.len() as u16 + 1);
    let show_count = title_width > 5;
    let width = if show_count { title_width } else { area.width };
    let title = selection_line(&question_label(question), width, selected, focused);

    frame.render_widget(title, area);
    if show_count {
        frame.render_widget(
            Line::from(Span::styled(count_label, Style::new().fg(theme::METADATA))).right_aligned(),
            area,
        );
    }
}

fn detail_lines(question: &ProjectQuestion, width: u16) -> Vec<DetailLine> {
    let width = usize::from(width).max(1);
    let mut lines = Vec::new();
    push_text(&mut lines, question.text(), width, theme::text().bold());

    if let Some(answer) = question.answer() {
        push_line(&mut lines, "", theme::text(), None);
        push_line(&mut lines, "Answer", theme::muted(), None);
        push_text(&mut lines, answer, width, theme::text());
    }

    push_line(&mut lines, "", theme::text(), None);
    push_line(&mut lines, "Origin", theme::muted(), None);
    if let Some(origin) = question.origin() {
        push_line(&mut lines, source_label(origin), theme::text(), Some(0));
    } else {
        push_line(&mut lines, "No origin attached.", theme::muted(), None);
    }

    push_line(&mut lines, "", theme::text(), None);
    push_line(&mut lines, "Evidence", theme::muted(), None);
    if question.evidence().is_empty() {
        push_line(&mut lines, "No evidence attached.", theme::muted(), None);
    }
    let start = usize::from(question.origin().is_some());
    for (index, source) in question.evidence().iter().enumerate() {
        push_line(
            &mut lines,
            source_label(source),
            theme::text(),
            Some(start + index),
        );
    }

    lines
}

fn push_text(lines: &mut Vec<DetailLine>, text: &str, width: usize, style: Style) {
    for paragraph in text.split('\n') {
        if paragraph.is_empty() {
            push_line(lines, "", style, None);
        } else {
            for wrapped in textwrap::wrap(paragraph, width) {
                push_line(lines, wrapped.into_owned(), style, None);
            }
        }
    }
}

fn push_line(
    lines: &mut Vec<DetailLine>,
    label: impl Into<String>,
    style: Style,
    source: Option<usize>,
) {
    lines.push(DetailLine {
        label: label.into(),
        style,
        source,
    });
}

fn question_index(questions: &[&ProjectQuestion], id: Uuid) -> Option<usize> {
    questions.iter().position(|question| question.id() == id)
}

fn source_at(question: &ProjectQuestion, index: usize) -> Option<&PaperSource> {
    if let Some(origin) = question.origin() {
        if index == 0 {
            return Some(origin);
        }

        return question.evidence().get(index - 1);
    }

    question.evidence().get(index)
}

fn source_count(question: &ProjectQuestion) -> usize {
    usize::from(question.origin().is_some()) + question.evidence().len()
}

fn list_key(code: KeyCode, current: usize, count: usize, scroll: &mut ListScroll) -> Option<usize> {
    let tail = count.saturating_sub(1);
    match code {
        KeyCode::Up | KeyCode::Char('k') => Some(current.saturating_sub(1)),
        KeyCode::Down | KeyCode::Char('j') => Some((current + 1).min(tail)),
        KeyCode::Home => Some(0),
        KeyCode::End => Some(tail),
        KeyCode::PageUp | KeyCode::PageDown => scroll.page(current, code == KeyCode::PageDown),
        _ => None,
    }
}

fn selection_line(text: &str, width: u16, selected: bool, focused: bool) -> Line<'static> {
    let row_focused = selected && focused;
    let mut style = theme::title(row_focused);
    if selected {
        style = style.bg(theme::SELECTION);
    }

    let marker = if selected { theme::LIST_POINTER } else { " " };
    let text = text::truncate(text, usize::from(width.saturating_sub(2)));
    Line::from(vec![
        Span::styled(marker, theme::focus_rail(row_focused)),
        Span::raw(format!(" {text}")),
    ])
    .style(style)
}

fn label(frame: &mut Frame, area: Rect, value: impl AsRef<str>, style: Style) {
    if !area.is_empty() {
        let text = text::truncate(value.as_ref(), usize::from(area.width));
        let line = Line::styled(text, style);
        frame.render_widget(line, Rect { height: 1, ..area });
    }
}

fn take_row(area: &mut Rect) -> Rect {
    let row = Rect {
        height: area.height.min(1),
        ..*area
    };
    area.y = area.y.saturating_add(row.height);
    area.height -= row.height;
    row
}
