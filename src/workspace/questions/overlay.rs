mod form;
mod picker;

use std::cell::Cell;

use crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Margin, Position, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{Block, BorderType, Clear},
};
use uuid::Uuid;

use super::{
    QuestionMutation, QuestionProject, QuestionTarget, find_project, question_label, source_label,
};
use crate::{paper::Paper, paper_source::PaperSource, project_questions::ProjectQuestion, theme};
use form::{AnswerPurpose, Form, FormKind};
use picker::{Choice, Picker, PickerPurpose, project_choices};

const DIALOG_WIDTH: u16 = 72;
const DIALOG_HEIGHT: u16 = 16;
const HORIZONTAL_PADDING: u16 = 1;

pub(super) struct Overlay<K> {
    content: Content<K>,
    error: Option<String>,
    writing: bool,
    hits: Cell<DialogHits>,
}

enum Content<K> {
    Picker(Box<Picker<K>>),
    Form(Box<Form<K>>),
}

pub(super) enum OverlayResult<K> {
    Keep,
    Close,
    Replace(Overlay<K>),
    ReviewedQuestion(Box<ProjectQuestion>),
    Write(QuestionMutation<K>),
    ChooseEvidencePage {
        project: K,
        question: Uuid,
        paper: Paper,
    },
}

#[derive(Clone, Copy, Default)]
struct DialogHits {
    body: Rect,
    editor: Rect,
    submit: Rect,
    cancel: Rect,
    visible_choice_start: usize,
    visible_choice_count: usize,
}

impl<K: Copy + Eq> Overlay<K> {
    pub(super) fn capture(
        source: PaperSource,
        preferred: Option<K>,
        projects: &[QuestionProject<'_, K>],
    ) -> Self {
        if let Some(project) = preferred.and_then(|id| find_project(projects, id)) {
            return Self::capture_form(
                QuestionTarget::Existing(project.id),
                project.name,
                Some(source),
            );
        }

        let mut entries = project_choices(projects);
        entries.push(Choice::NewProject);

        Self::picker(PickerPurpose::Capture(source), entries)
    }

    pub(super) fn attachment(
        source: PaperSource,
        preferred: Option<K>,
        projects: &[QuestionProject<'_, K>],
    ) -> Self {
        let mut eligible: Vec<_> = projects
            .iter()
            .filter(|project| !project.questions.is_empty())
            .collect();
        eligible.sort_by_key(|project| Some(project.id) != preferred);

        let entries = eligible
            .into_iter()
            .map(|project| Choice::Project(project.id, project.name.to_owned()))
            .collect();

        Self::picker(PickerPurpose::AttachmentProject(source), entries)
    }

    fn choose_question(source: PaperSource, project: QuestionProject<'_, K>) -> Self {
        let entries = project
            .questions
            .iter()
            .map(|question| Choice::Question(question.id(), question_label(question)))
            .collect();

        Self::picker(
            PickerPurpose::AttachmentQuestion {
                source,
                project: project.id,
                name: project.name.to_owned(),
            },
            entries,
        )
    }

    pub(super) fn confirm_attachment(
        source: PaperSource,
        project: QuestionProject<'_, K>,
        question: &ProjectQuestion,
        return_from_evidence: bool,
    ) -> Self {
        let context = vec![
            project.name.to_owned(),
            question_label(question),
            source_label(&source),
        ];
        let mutation = QuestionMutation::Attach {
            project: project.id,
            question: question.id(),
            source,
        };

        Self::confirmation(
            "Add this page to a question",
            "Attach",
            context,
            mutation,
            return_from_evidence,
        )
    }

    pub(super) fn evidence_paper(
        project: QuestionProject<'_, K>,
        question: &ProjectQuestion,
    ) -> Self {
        let entries = project
            .papers
            .iter()
            .map(|paper| Choice::Paper((*paper).clone()))
            .collect();
        Self::picker(
            PickerPurpose::EvidencePaper {
                project: project.id,
                question: question.id(),
                name: project.name.to_owned(),
            },
            entries,
        )
    }

    pub(super) fn new_question(project: QuestionProject<'_, K>) -> Self {
        Self::capture_form(QuestionTarget::Existing(project.id), project.name, None)
    }

    fn capture_form(project: QuestionTarget<K>, name: &str, origin: Option<PaperSource>) -> Self {
        let mut context = vec![name.to_owned()];
        if let Some(source) = &origin {
            context.push(source_label(source));
        }

        Self::form(
            "Capture project question",
            "Save question",
            context,
            FormKind::Create {
                project,
                origin,
                prepared: None,
            },
            Some(""),
        )
    }

    pub(super) fn edit_question(
        project: QuestionProject<'_, K>,
        question: &ProjectQuestion,
    ) -> Self {
        Self::form(
            "Edit question",
            "Save",
            vec![project.name.to_owned()],
            FormKind::EditQuestion {
                project: project.id,
                question: question.id(),
                original: question.text().to_owned(),
            },
            Some(question.text()),
        )
    }

    pub(super) fn edit_answer(project: QuestionProject<'_, K>, question: &ProjectQuestion) -> Self {
        Self::answer(project, question, AnswerPurpose::Edit)
    }

    pub(super) fn resolve(project: QuestionProject<'_, K>, question: &ProjectQuestion) -> Self {
        Self::answer(project, question, AnswerPurpose::Resolve)
    }

    fn answer(
        project: QuestionProject<'_, K>,
        question: &ProjectQuestion,
        purpose: AnswerPurpose,
    ) -> Self {
        let (title, submit) = match purpose {
            AnswerPurpose::Edit => ("Edit answer", "Save"),
            AnswerPurpose::Resolve => ("Resolve question", "Resolve"),
        };

        Self::form(
            title,
            submit,
            vec![project.name.to_owned(), question_label(question)],
            FormKind::Answer {
                project: project.id,
                question: question.id(),
                question_text: question.text().to_owned(),
                original: question.answer().map(str::to_owned),
                purpose,
                revised: None,
            },
            Some(question.answer().unwrap_or_default()),
        )
    }

    fn review_question(latest: &ProjectQuestion) -> Self {
        Self::form(
            "Revised question",
            "Use draft",
            Vec::new(),
            FormKind::ReviewQuestion(Box::new(latest.clone())),
            Some(latest.text()),
        )
    }

    pub(super) fn resume_answer(&mut self, latest: &ProjectQuestion) {
        if let Content::Form(form) = &mut self.content {
            self.error = None;
            form.resume_answer(latest);
        }
    }

    pub(super) fn reopen(project: QuestionProject<'_, K>, question: &ProjectQuestion) -> Self {
        let context = vec![project.name.to_owned(), question_label(question)];
        let mutation = QuestionMutation::Reopen {
            project: project.id,
            question: question.id(),
            original: question.answer().map(str::to_owned),
        };

        Self::confirmation("Reopen question", "Reopen", context, mutation, false)
    }

    fn new_project(source: PaperSource) -> Self {
        Self::form(
            "New project",
            "Continue",
            vec![source_label(&source)],
            FormKind::ProjectName {
                source,
                draft: None,
            },
            Some(""),
        )
    }

    pub(super) fn remember_capture(&mut self, closed: Self) {
        if let (Content::Form(previous), Content::Form(closed)) =
            (&mut self.content, closed.content)
        {
            previous.remember_capture(*closed);
        }
    }

    fn picker(purpose: PickerPurpose<K>, entries: Vec<Choice<K>>) -> Self {
        Self {
            content: Content::Picker(Box::new(Picker::new(purpose, entries))),
            error: None,
            writing: false,
            hits: Cell::default(),
        }
    }

    fn confirmation(
        title: &'static str,
        submit: &'static str,
        context: Vec<String>,
        mutation: QuestionMutation<K>,
        return_from_evidence: bool,
    ) -> Self {
        Self::form(
            title,
            submit,
            context,
            FormKind::Confirm {
                mutation,
                return_from_evidence,
            },
            None,
        )
    }

    fn form(
        title: &'static str,
        submit_label: &'static str,
        context: Vec<String>,
        form: FormKind<K>,
        initial: Option<&str>,
    ) -> Self {
        Self {
            content: Content::Form(Box::new(Form::new(
                title,
                submit_label,
                context,
                form,
                initial,
            ))),
            error: None,
            writing: false,
            hits: Cell::default(),
        }
    }

    pub(super) fn returns_from_evidence(&self) -> bool {
        matches!(&self.content, Content::Form(form) if form.returns_from_evidence())
    }

    pub(super) fn changes_filter_membership(&self) -> bool {
        matches!(&self.content, Content::Form(form) if form.changes_filter_membership())
    }

    pub(super) fn write_failed(&mut self, error: String) {
        self.writing = false;
        self.error = Some(error);
    }

    pub(super) fn write_conflicted(&mut self, latest: &ProjectQuestion) {
        self.write_failed("Changed in another session.".to_owned());
        if let Content::Form(form) = &mut self.content {
            form.review_conflict(latest);
        }
    }

    pub(super) fn paste(&mut self, text: &str) -> bool {
        if self.writing {
            return false;
        }
        let Content::Form(form) = &mut self.content else {
            return false;
        };
        form.paste(text)
    }

    pub(super) fn key(
        &mut self,
        key: KeyEvent,
        projects: &[QuestionProject<'_, K>],
    ) -> OverlayResult<K> {
        if self.writing {
            return OverlayResult::Keep;
        }
        if key.code == KeyCode::Esc {
            return OverlayResult::Close;
        }

        match &mut self.content {
            Content::Picker(picker) => picker.key(key, projects),
            Content::Form(form) => {
                if form.key(key) {
                    self.submit()
                } else {
                    OverlayResult::Keep
                }
            }
        }
    }

    pub(super) fn mouse(
        &mut self,
        mouse: MouseEvent,
        projects: &[QuestionProject<'_, K>],
    ) -> OverlayResult<K> {
        if self.writing {
            return OverlayResult::Keep;
        }

        let hits = self.hits.get();
        match &mut self.content {
            Content::Picker(picker) => picker.mouse(mouse, hits, projects),
            Content::Form(form) => {
                let point = Position::new(mouse.column, mouse.row);
                if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
                    return OverlayResult::Keep;
                }
                if hits.cancel.contains(point) {
                    return OverlayResult::Close;
                }
                if hits.submit.contains(point) {
                    form.focus_submit();
                    return self.submit();
                }
                if hits.editor.contains(point) {
                    form.focus_text();
                }

                OverlayResult::Keep
            }
        }
    }

    pub(super) fn submit(&mut self) -> OverlayResult<K> {
        let Content::Form(form) = &mut self.content else {
            return OverlayResult::Keep;
        };
        if form.cancel_focused() {
            return OverlayResult::Close;
        }

        let result = form.submit();
        match result {
            Ok(OverlayResult::Write(mutation)) => {
                self.writing = true;
                self.error = None;
                OverlayResult::Write(mutation)
            }
            Ok(result) => result,
            Err(error) => {
                self.error = Some(error.to_owned());
                form.focus_text();
                OverlayResult::Keep
            }
        }
    }

    pub(super) fn hover_actions(&self, frame: &mut Frame, hover: &theme::Hover) {
        if self.writing {
            return;
        }

        let hits = self.hits.get();
        hover.paint_all(frame, [hits.cancel, hits.submit]);
        hover.paint_rows(frame, hits.body.rows().take(hits.visible_choice_count));
    }

    pub(super) fn draw(&self, frame: &mut Frame, screen: Rect) {
        if screen.width < 2 || screen.height < 2 {
            self.hits.set(DialogHits::default());
            return;
        }

        let width = screen.width.min(DIALOG_WIDTH);
        let preferred_height = match &self.content {
            Content::Picker(picker) => picker.preferred_height().min(DIALOG_HEIGHT),
            Content::Form(form) => form.confirmation_height().unwrap_or(DIALOG_HEIGHT),
        };
        let height = screen.height.min(preferred_height);
        let dock = Rect::new(
            screen.x + (screen.width - width) / 2,
            screen.y + (screen.height - height) / 2,
            width,
            height,
        );
        let title = match &self.content {
            Content::Picker(picker) => picker.title(),
            Content::Form(form) => form.title,
        };
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(theme::focus_rail(true))
            .title(Line::styled(format!(" {title} "), theme::title(true)))
            .style(theme::dialog());
        let padded = block.inner(dock).inner(Margin::new(HORIZONTAL_PADDING, 0));

        frame.render_widget(Clear, dock);
        frame.render_widget(block, dock);

        let hits = match &self.content {
            Content::Picker(picker) => {
                picker.draw(frame, crate::workspace::view::dialog_content(dock))
            }
            Content::Form(form) => form.draw(frame, padded, self.error.as_deref(), self.writing),
        };
        self.hits.set(hits);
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

fn line<'a>(frame: &mut Frame, area: Rect, text: impl Into<Span<'a>>, style: Style) {
    if !area.is_empty() {
        frame.render_widget(Line::from(text.into()).style(style), area);
    }
}
