use std::{borrow::Cow, cell::RefCell};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    text::{Line, Span},
};
use uuid::Uuid;

use super::super::{QuestionProject, QuestionTarget, find_project, source_label};
use super::{DialogHits, Overlay, OverlayResult, line, take_row};
use crate::workspace::view::{draw_footer_rule, shortcut_rows};
use crate::{
    paper::Paper,
    paper_source::PaperSource,
    scrollbar::{ListRows, ListScroll, Scroll, clamp_selection},
    theme,
};

pub(super) struct Picker<K> {
    purpose: PickerPurpose<K>,
    entries: Vec<Choice<K>>,
    selected: usize,
    scroll: RefCell<ListScroll>,
}

pub(super) enum PickerPurpose<K> {
    Capture(PaperSource),
    AttachmentProject(PaperSource),
    AttachmentQuestion {
        source: PaperSource,
        project: K,
        name: String,
    },
    EvidencePaper {
        project: K,
        question: Uuid,
        name: String,
    },
}

pub(super) enum Choice<K> {
    NewProject,
    Project(K, String),
    Question(Uuid, String),
    Paper(Paper),
}

impl<K> Choice<K> {
    fn label(&self) -> Cow<'_, str> {
        match self {
            Self::NewProject => "New project…".into(),
            Self::Project(_, name) | Self::Question(_, name) => name.as_str().into(),
            Self::Paper(paper) => format!("{}  {}", paper.id, paper.title).into(),
        }
    }
}

impl<K: Copy + Eq> Picker<K> {
    pub(super) fn new(purpose: PickerPurpose<K>, entries: Vec<Choice<K>>) -> Self {
        Self {
            purpose,
            entries,
            selected: 0,
            scroll: RefCell::default(),
        }
    }

    pub(super) fn preferred_height(&self) -> u16 {
        const CHROME_ROWS: u16 = 6;
        let entries = u16::try_from(self.entries.len().max(1)).unwrap_or(u16::MAX);

        entries.saturating_add(CHROME_ROWS)
    }

    pub(super) fn title(&self) -> &'static str {
        match self.purpose {
            PickerPurpose::Capture(_) => "Choose project",
            PickerPurpose::AttachmentProject(_) => "Choose project with questions",
            PickerPurpose::AttachmentQuestion { .. } => "Choose question",
            PickerPurpose::EvidencePaper { .. } => "Choose evidence paper",
        }
    }

    fn context(&self) -> String {
        match &self.purpose {
            PickerPurpose::Capture(source) | PickerPurpose::AttachmentProject(source) => {
                source_label(source)
            }
            PickerPurpose::AttachmentQuestion { name, .. }
            | PickerPurpose::EvidencePaper { name, .. } => name.clone(),
        }
    }

    fn empty_message(&self) -> &'static str {
        match self.purpose {
            PickerPurpose::EvidencePaper { .. } => "This project has no saved papers.",
            _ => "No questions available.",
        }
    }

    fn pick(&self, projects: &[QuestionProject<'_, K>]) -> OverlayResult<K> {
        let Some(choice) = self.entries.get(self.selected) else {
            return OverlayResult::Keep;
        };

        match (&self.purpose, choice) {
            (PickerPurpose::Capture(source), Choice::NewProject) => {
                OverlayResult::Replace(Overlay::new_project(source.clone()))
            }
            (PickerPurpose::Capture(source), Choice::Project(id, name)) => {
                let target = QuestionTarget::Existing(*id);
                OverlayResult::Replace(Overlay::capture_form(target, name, Some(source.clone())))
            }
            (PickerPurpose::AttachmentProject(source), Choice::Project(id, _)) => {
                let Some(project) = find_project(projects, *id) else {
                    return OverlayResult::Keep;
                };
                OverlayResult::Replace(Overlay::choose_question(source.clone(), project))
            }
            (
                PickerPurpose::AttachmentQuestion {
                    source, project, ..
                },
                Choice::Question(id, _),
            ) => {
                let Some(project) = find_project(projects, *project) else {
                    return OverlayResult::Keep;
                };
                let Some(question) = project
                    .questions
                    .iter()
                    .find(|question| question.id() == *id)
                else {
                    return OverlayResult::Keep;
                };
                OverlayResult::Replace(Overlay::confirm_attachment(
                    source.clone(),
                    project,
                    question,
                    false,
                ))
            }
            (
                PickerPurpose::EvidencePaper {
                    project, question, ..
                },
                Choice::Paper(paper),
            ) => OverlayResult::ChooseEvidencePage {
                project: *project,
                question: *question,
                paper: paper.clone(),
            },
            _ => OverlayResult::Keep,
        }
    }

    pub(super) fn key(
        &mut self,
        key: KeyEvent,
        projects: &[QuestionProject<'_, K>],
    ) -> OverlayResult<K> {
        if key.modifiers != KeyModifiers::NONE {
            return OverlayResult::Keep;
        }

        match key.code {
            KeyCode::Enter => return self.pick(projects),
            KeyCode::Up | KeyCode::Char('k') => self.move_selection(false),
            KeyCode::Down | KeyCode::Char('j') => self.move_selection(true),
            KeyCode::Home | KeyCode::End => {
                self.scroll.get_mut().reveal_selection();
                self.selected = if key.code == KeyCode::Home {
                    0
                } else {
                    self.entries.len().saturating_sub(1)
                };
            }
            KeyCode::PageDown | KeyCode::PageUp => {
                if let Some(index) = self
                    .scroll
                    .get_mut()
                    .page(self.selected, key.code == KeyCode::PageDown)
                {
                    self.selected = index;
                }
            }
            _ => {}
        }

        OverlayResult::Keep
    }

    fn move_selection(&mut self, forward: bool) {
        self.scroll.get_mut().reveal_selection();
        self.selected = if forward {
            (self.selected + 1).min(self.entries.len().saturating_sub(1))
        } else {
            self.selected.saturating_sub(1)
        };
    }

    pub(super) fn mouse(
        &mut self,
        mouse: MouseEvent,
        hits: DialogHits,
        projects: &[QuestionProject<'_, K>],
    ) -> OverlayResult<K> {
        if self.scroll.get_mut().wheel(mouse) {
            return OverlayResult::Keep;
        }
        if let Some(scroll) = self.scroll.get_mut().mouse(mouse) {
            if let Scroll::To(window) = scroll {
                self.selected = clamp_selection(self.selected, &window);
            }
            return OverlayResult::Keep;
        }

        let point = Position::new(mouse.column, mouse.row);
        if mouse.kind == MouseEventKind::Down(MouseButton::Left) && hits.cancel.contains(point) {
            return OverlayResult::Close;
        }
        if !hits.body.contains(point) {
            return OverlayResult::Keep;
        }

        if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
            let clicked = usize::from(point.y - hits.body.y);
            if clicked < hits.visible_choice_count {
                self.selected = hits.visible_choice_start + clicked;
                self.scroll.get_mut().reveal_selection();
                return self.pick(projects);
            }
        }

        OverlayResult::Keep
    }

    pub(super) fn draw(&self, frame: &mut Frame, area: Rect) -> DialogHits {
        if area.is_empty() {
            return DialogHits::default();
        }

        let mut body = area;
        if body.height >= 4 {
            line(frame, take_row(&mut body), self.context(), theme::muted());
            take_row(&mut body);
        }

        let mut cancel = Rect::default();
        if body.height > 1 {
            // Keep two editions visible together when the reader needs to compare them.
            const COMPARISON_ROWS: usize = 2;
            let visible_choices = self.entries.len().clamp(1, COMPARISON_ROWS) as u16;
            let [list, rule, footer] = shortcut_rows(body, 1, visible_choices);
            body = list;
            draw_footer_rule(frame, rule);

            let shortcut = theme::shortcuts(&[("Esc", "Cancel")]);
            cancel = Rect {
                width: footer.width.min(shortcut.width() as u16),
                ..footer
            };
            frame.render_widget(shortcut, cancel);
        }

        let rows = ListRows::single_lines(self.entries.len(), body.height);
        let mut scroll = self.scroll.borrow_mut();
        let visible = scroll.visible(&rows, Some(self.selected));
        let visible_body = rows.body(body);
        if self.entries.is_empty() {
            line(frame, visible_body, self.empty_message(), theme::muted());
        }
        for (row, index) in visible.clone().enumerate() {
            let selected = index == self.selected;
            let style = if selected {
                theme::title(true).bg(theme::SELECTION)
            } else {
                theme::title(false)
            };
            let marker = if selected { theme::LIST_POINTER } else { " " };
            let choice = Line::from(vec![
                Span::styled(marker, theme::focus_rail(selected)),
                Span::raw(format!(" {}", self.entries[index].label())),
            ])
            .style(style);
            frame.render_widget(choice, cell_row(visible_body, row));
        }
        scroll.draw(frame, body, rows, visible.start, true);

        DialogHits {
            body: visible_body,
            cancel,
            visible_choice_start: visible.start,
            visible_choice_count: visible.len(),
            ..DialogHits::default()
        }
    }
}

pub(super) fn project_choices<K: Copy>(projects: &[QuestionProject<'_, K>]) -> Vec<Choice<K>> {
    projects
        .iter()
        .map(|project| Choice::Project(project.id, project.name.to_owned()))
        .collect()
}

fn cell_row(area: Rect, offset: usize) -> Rect {
    Rect::new(area.x, area.y.saturating_add(offset as u16), area.width, 1)
}
