use std::num::NonZeroUsize;

use crossterm::event::{KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Position, Rect},
};
use uuid::Uuid;

use crate::{
    library::SavedPapers,
    paper::{Paper, PaperId},
    paper_source::PaperSource,
    projects::{Project, ProjectId, Projects},
    workspace::{
        Focus, Workspace,
        navigation::ReaderOrigin,
        questions::{QuestionAction, QuestionEffect, QuestionProject},
        reader::{EvidenceTarget, Reader},
        sidebar::Destination,
    },
};

pub(super) fn visible_open_question_count(project: &Project) -> usize {
    if super::PROJECT_QUESTIONS_ENABLED {
        project.open_question_count()
    } else {
        0
    }
}

struct Roster<'a> {
    projects: Vec<(&'a Project, Vec<&'a Paper>)>,
}

impl<'a> Roster<'a> {
    fn new(records: &'a Projects, saved: &'a SavedPapers) -> Self {
        let projects = records
            .records()
            .iter()
            .filter(|project| !project.is_archived())
            .map(|project| {
                let papers = saved
                    .entries()
                    .iter()
                    .filter(|record| project.papers().contains(&record.paper.id))
                    .map(|record| &record.paper)
                    .collect();
                (project, papers)
            })
            .collect();

        Self { projects }
    }

    fn views(&self) -> Vec<QuestionProject<'_, ProjectId>> {
        self.projects
            .iter()
            .map(|(project, papers)| QuestionProject {
                id: project.id(),
                name: project.name(),
                questions: project.questions(),
                papers,
            })
            .collect()
    }
}

impl Workspace {
    /// Snapshot the displayed page before a form moves focus away from a ready reader.
    pub fn current_paper_source(&self) -> Option<PaperSource> {
        let (paper, document, requested) = self.active_document()?;
        let position = self
            .graphics
            .borrow()
            .displayed_position()
            .unwrap_or(requested);
        let page = NonZeroUsize::new(position.page)?;
        if page.get() > document.page_count() {
            return None;
        }

        Some(PaperSource::new(paper.clone(), page))
    }

    pub(super) fn open_paper_source(&mut self, source: PaperSource, origin: ReaderOrigin) -> bool {
        self.open_paper_source_from(source, |_| origin)
    }

    pub(super) fn open_paper_source_from(
        &mut self,
        source: PaperSource,
        return_address: impl FnOnce(&mut Self) -> ReaderOrigin,
    ) -> bool {
        if !self.prepare_paper_change() {
            return false;
        }

        let origin = return_address(self);
        self.start_reader_instance(Reader::for_source(source), origin);
        true
    }

    pub(super) fn question_screen(&self) -> bool {
        self.reader.is_none()
            && self.browse.is_none()
            && matches!(self.destination, Destination::ProjectQuestions(_))
    }

    pub(super) fn show_question_project(&mut self, id: ProjectId) {
        self.show_project_destination(Destination::ProjectQuestions(id));
        if self.destination == Destination::ProjectQuestions(id) {
            self.questions.show_project(id);
        }
    }

    pub(super) fn open_question_capture(&mut self, paper: &PaperId, evidence: bool) {
        let Some(source) = self
            .current_paper_source()
            .filter(|source| source.paper().id == *paper)
        else {
            return;
        };
        let project = match self.destination {
            Destination::ProjectPapers(id) | Destination::ProjectQuestions(id) => Some(id),
            _ => None,
        };
        let roster = Roster::new(self.project_ui.projects(), self.dashboard.saved());
        let projects = roster.views();

        if evidence {
            self.questions.begin_attachment(source, project, &projects);
        } else {
            self.questions.begin_capture(source, project, &projects);
        }
    }

    pub(super) fn question_actions(&self) -> (Option<Uuid>, Vec<QuestionAction>) {
        let roster = Roster::new(self.project_ui.projects(), self.dashboard.saved());
        let projects = roster.views();
        let selected = self
            .questions
            .selected_question(&projects)
            .map(|question| question.id());

        let mut actions = self.questions.actions(&projects);
        if selected.is_some() {
            actions.push(QuestionAction::SendToNotebook);
        }

        (selected, actions)
    }

    pub(super) fn run_question_action(&mut self, action: QuestionAction, expected: Option<Uuid>) {
        let roster = Roster::new(self.project_ui.projects(), self.dashboard.saved());
        let projects = roster.views();
        if action != QuestionAction::New
            && self
                .questions
                .selected_question(&projects)
                .map(|question| question.id())
                != expected
        {
            return;
        }

        let effect = self.questions.activate(action, &projects);
        self.apply_question_effect(effect);
    }

    pub(super) fn handle_question_key(&mut self, key: KeyEvent) -> bool {
        if !self.questions.overlay_open() && !self.question_screen() {
            return false;
        }

        let roster = Roster::new(self.project_ui.projects(), self.dashboard.saved());
        let effect = self.questions.key(key, &roster.views());
        self.apply_question_effect(effect);
        true
    }

    pub(super) fn handle_question_mouse(&mut self, mouse: MouseEvent, area: Rect) -> bool {
        if !self.questions.overlay_open() {
            let point = Position::new(mouse.column, mouse.row);
            let drag = matches!(
                mouse.kind,
                MouseEventKind::Drag(MouseButton::Left) | MouseEventKind::Up(MouseButton::Left)
            );
            if !self.question_screen() || (!area.contains(point) && !drag) {
                return false;
            }

            if matches!(mouse.kind, MouseEventKind::Moved) {
                return false;
            }
            if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
                self.focus_pane(Focus::Content);
            }
        }

        let roster = Roster::new(self.project_ui.projects(), self.dashboard.saved());
        let effect = self.questions.mouse(mouse, &roster.views());
        self.apply_question_effect(effect);
        true
    }

    pub(super) fn draw_question_screen(&self, frame: &mut Frame, area: Rect, focused: bool) {
        let roster = Roster::new(self.project_ui.projects(), self.dashboard.saved());
        self.questions.draw(frame, area, &roster.views(), focused);
    }

    pub(super) fn question_write_succeeded(&mut self) {
        let effect = self.questions.write_succeeded();
        self.apply_question_effect(effect);
    }

    pub(super) fn evidence_target(&self) -> Option<EvidenceTarget> {
        if !super::PROJECT_QUESTIONS_ENABLED || self.browse.is_some() {
            return None;
        }

        self.reader.as_ref().and_then(Reader::evidence_target)
    }

    pub(super) fn finish_evidence_page_choice(&mut self) {
        if let Some(target) = self.evidence_target() {
            self.show_question_project(target.project);
        }
    }

    pub(super) fn begin_evidence_attachment(&mut self) {
        let Some(target) = self.evidence_target() else {
            return;
        };
        let Some(source) = self.current_paper_source() else {
            return;
        };

        let roster = Roster::new(self.project_ui.projects(), self.dashboard.saved());
        self.questions.begin_evidence_confirmation(
            source,
            target.project,
            target.question,
            &roster.views(),
        );
    }

    fn apply_question_effect(&mut self, effect: Option<QuestionEffect<ProjectId>>) {
        match effect {
            Some(QuestionEffect::Write(mutation)) => {
                if !self.dashboard.write_question(mutation) {
                    self.questions
                        .write_failed("Question worker is unavailable.");
                }
            }
            Some(QuestionEffect::OpenSource(source)) => {
                if let Destination::ProjectQuestions(project) = self.destination {
                    self.open_paper_source(source, ReaderOrigin::ProjectQuestions(project));
                }
            }
            Some(QuestionEffect::ChooseEvidencePage {
                paper,
                project,
                question,
            }) => {
                if self.prepare_paper_change() {
                    let target = EvidenceTarget { project, question };
                    self.start_reader_instance(
                        Reader::for_evidence(paper, target),
                        ReaderOrigin::ProjectQuestions(project),
                    );
                }
            }
            Some(QuestionEffect::SendToNotebook { project, question }) => {
                self.capture_question_to_notebook(project, &question);
            }
            Some(QuestionEffect::OpenActions) => self.open_actions(),
            Some(QuestionEffect::BackFromEvidence) => self.finish_evidence_page_choice(),
            None => {}
        }
    }
}
