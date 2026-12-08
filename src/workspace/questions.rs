mod mutation;
mod overlay;
mod panel;

pub use mutation::{QuestionMutation, QuestionTarget, QuestionWriteError};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent};
use ratatui::{Frame, layout::Rect};
use uuid::Uuid;

use crate::{paper::Paper, paper_source::PaperSource, project_questions::ProjectQuestion};

use overlay::{Overlay, OverlayResult};
use panel::Panel;

#[derive(Clone, Copy)]
pub struct QuestionProject<'a, K> {
    pub id: K,
    pub name: &'a str,
    pub questions: &'a [ProjectQuestion],
    pub papers: &'a [&'a Paper],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QuestionAction {
    New,
    EditQuestion,
    EditAnswer,
    Resolve,
    Reopen,
    AddEvidence,
    SendToNotebook,
}

impl QuestionAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::New => "New question",
            Self::EditQuestion => "Edit question",
            Self::EditAnswer => "Edit answer",
            Self::Resolve => "Resolve…",
            Self::Reopen => "Reopen",
            Self::AddEvidence => "Add evidence",
            Self::SendToNotebook => "Send to notebook…",
        }
    }
}

pub enum QuestionEffect<K> {
    Write(QuestionMutation<K>),
    OpenSource(PaperSource),
    ChooseEvidencePage {
        project: K,
        question: Uuid,
        paper: Paper,
    },
    SendToNotebook {
        project: K,
        question: ProjectQuestion,
    },
    OpenActions,
    BackFromEvidence,
}

/// Owns transient question input and navigation. Its caller owns the project records and writes.
pub struct QuestionWorkspace<K> {
    panel: Panel<K>,
    overlay: Option<Overlay<K>>,
    previous_overlays: Vec<Overlay<K>>,
}

impl<K> Default for QuestionWorkspace<K> {
    fn default() -> Self {
        Self {
            panel: Panel::default(),
            overlay: None,
            previous_overlays: Vec::new(),
        }
    }
}

impl<K: Copy + Eq> QuestionWorkspace<K> {
    pub fn show_project(&mut self, project: K) {
        self.panel.show_project(project);
    }

    pub fn selected_question<'a>(
        &self,
        projects: &[QuestionProject<'a, K>],
    ) -> Option<&'a ProjectQuestion> {
        self.panel.selected_question(projects)
    }

    pub fn overlay_open(&self) -> bool {
        self.overlay.is_some()
    }

    pub fn begin_capture(
        &mut self,
        source: PaperSource,
        preferred: Option<K>,
        projects: &[QuestionProject<'_, K>],
    ) {
        self.show_overlay(Overlay::capture(source, preferred, projects));
    }

    pub fn begin_attachment(
        &mut self,
        source: PaperSource,
        preferred: Option<K>,
        projects: &[QuestionProject<'_, K>],
    ) {
        self.show_overlay(Overlay::attachment(source, preferred, projects));
    }

    pub fn begin_evidence_confirmation(
        &mut self,
        source: PaperSource,
        project: K,
        question: Uuid,
        projects: &[QuestionProject<'_, K>],
    ) -> bool {
        let Some(project) = find_project(projects, project) else {
            return false;
        };
        let Some(question) = project.questions.iter().find(|item| item.id() == question) else {
            return false;
        };

        self.show_overlay(Overlay::confirm_attachment(source, project, question, true));
        true
    }

    pub fn actions(&self, projects: &[QuestionProject<'_, K>]) -> Vec<QuestionAction> {
        self.panel.actions(projects)
    }

    pub fn activate(
        &mut self,
        action: QuestionAction,
        projects: &[QuestionProject<'_, K>],
    ) -> Option<QuestionEffect<K>> {
        let project = self.panel.project(projects)?;
        let selected = self.panel.selected_question(projects);
        let overlay = match action {
            QuestionAction::New => Overlay::new_question(project),
            QuestionAction::EditQuestion => Overlay::edit_question(project, selected?),
            QuestionAction::EditAnswer => Overlay::edit_answer(project, selected?),
            QuestionAction::Resolve => Overlay::resolve(project, selected?),
            QuestionAction::Reopen => Overlay::reopen(project, selected?),
            QuestionAction::AddEvidence => Overlay::evidence_paper(project, selected?),
            QuestionAction::SendToNotebook => {
                return Some(QuestionEffect::SendToNotebook {
                    project: project.id,
                    question: selected?.clone(),
                });
            }
        };

        self.show_overlay(overlay);
        if action == QuestionAction::Reopen {
            let result = self.overlay.as_mut()?.submit();
            return self.finish_overlay_result(result);
        }

        None
    }

    pub fn paste(&mut self, text: &str) -> bool {
        self.overlay
            .as_mut()
            .is_some_and(|overlay| overlay.paste(text))
    }

    pub fn key(
        &mut self,
        key: KeyEvent,
        projects: &[QuestionProject<'_, K>],
    ) -> Option<QuestionEffect<K>> {
        if key.kind == KeyEventKind::Release {
            return None;
        }
        if let Some(overlay) = &mut self.overlay {
            let result = overlay.key(key, projects);
            return self.finish_overlay_result(result);
        }
        if key.modifiers != KeyModifiers::NONE {
            return None;
        }

        let action = match key.code {
            KeyCode::Char('n') if !self.panel.in_detail() => QuestionAction::New,
            KeyCode::Char('r') => self.panel.resolution_action(projects)?,
            _ => return self.panel.key(key.code, projects),
        };

        self.activate(action, projects)
    }

    pub fn mouse(
        &mut self,
        mouse: MouseEvent,
        projects: &[QuestionProject<'_, K>],
    ) -> Option<QuestionEffect<K>> {
        if let Some(overlay) = &mut self.overlay {
            let result = overlay.mouse(mouse, projects);
            return self.finish_overlay_result(result);
        }

        match self.panel.mouse(mouse, projects)? {
            panel::ClickResult::Action(action) => self.activate(action, projects),
            panel::ClickResult::Source(source) => Some(QuestionEffect::OpenSource(source)),
            panel::ClickResult::OpenActions => Some(QuestionEffect::OpenActions),
        }
    }

    pub fn write_failed(&mut self, error: impl Into<String>) {
        if let Some(overlay) = &mut self.overlay {
            overlay.write_failed(error.into());
        }
    }

    pub fn write_conflicted(&mut self, latest: &ProjectQuestion) {
        if let Some(overlay) = &mut self.overlay {
            overlay.write_conflicted(latest);
        }
    }

    pub fn write_succeeded(&mut self) -> Option<QuestionEffect<K>> {
        let overlay = self.overlay.take()?;
        self.previous_overlays.clear();
        if overlay.changes_filter_membership() {
            self.panel.leave_detail();
        }

        overlay
            .returns_from_evidence()
            .then_some(QuestionEffect::BackFromEvidence)
    }

    pub fn draw(
        &self,
        frame: &mut Frame,
        area: Rect,
        projects: &[QuestionProject<'_, K>],
        focused: bool,
    ) {
        self.panel.draw(frame, area, projects, focused);
    }

    pub(super) fn hover_actions(&self, frame: &mut Frame, hover: &crate::theme::Hover) {
        self.panel.hover_actions(frame, hover);
    }

    pub(super) fn hover_overlay_actions(&self, frame: &mut Frame, hover: &crate::theme::Hover) {
        if let Some(overlay) = &self.overlay {
            overlay.hover_actions(frame, hover);
        }
    }

    pub fn draw_overlay(&self, frame: &mut Frame, area: Rect) {
        if let Some(overlay) = &self.overlay {
            overlay.draw(frame, area);
        }
    }

    fn show_overlay(&mut self, overlay: Overlay<K>) {
        self.previous_overlays.clear();
        self.overlay = Some(overlay);
    }

    fn finish_overlay_result(&mut self, result: OverlayResult<K>) -> Option<QuestionEffect<K>> {
        match result {
            OverlayResult::Keep => None,
            OverlayResult::Close => {
                let overlay = self.overlay.take()?;
                let returns_from_evidence = overlay.returns_from_evidence();
                self.overlay = self.previous_overlays.pop();
                if let Some(previous) = &mut self.overlay {
                    previous.remember_capture(overlay);
                }

                returns_from_evidence.then_some(QuestionEffect::BackFromEvidence)
            }
            OverlayResult::Replace(overlay) => {
                if let Some(previous) = self.overlay.replace(overlay) {
                    self.previous_overlays.push(previous);
                }
                None
            }
            OverlayResult::ReviewedQuestion(latest) => {
                self.overlay = self.previous_overlays.pop();
                if let Some(previous) = &mut self.overlay {
                    previous.resume_answer(&latest);
                }
                None
            }
            OverlayResult::Write(mutation) => Some(QuestionEffect::Write(mutation)),
            OverlayResult::ChooseEvidencePage {
                project,
                question,
                paper,
            } => {
                self.overlay = None;
                self.previous_overlays.clear();
                Some(QuestionEffect::ChooseEvidencePage {
                    project,
                    question,
                    paper,
                })
            }
        }
    }
}

fn find_project<'a, K: Copy + Eq>(
    projects: &[QuestionProject<'a, K>],
    id: K,
) -> Option<QuestionProject<'a, K>> {
    projects.iter().find(|project| project.id == id).copied()
}

fn question_label(question: &ProjectQuestion) -> String {
    question
        .text()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn source_label(source: &PaperSource) -> String {
    format!(
        "{}  p.{}  {}",
        source.paper().id,
        source.page(),
        source.paper().title
    )
}
