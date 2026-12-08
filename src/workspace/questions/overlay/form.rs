use std::cell::RefCell;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Frame, layout::Rect, style::Style};
use ratatui_textarea::{TextArea, WrapMode};
use time::OffsetDateTime;
use uuid::Uuid;

use super::super::{QuestionMutation, QuestionTarget, question_label};
use super::{DialogHits, Overlay, OverlayResult, line, take_row};
use crate::{
    paper_source::PaperSource,
    project_questions::{ProjectQuestion, QuestionState},
    theme,
};

pub(super) struct Form<K> {
    pub(super) title: &'static str,
    submit_label: &'static str,
    context: Vec<String>,
    form: FormKind<K>,
    editor: Option<RefCell<TextArea<'static>>>,
    focus: Field,
    current_value: Option<String>,
}

pub(super) struct CaptureDraft {
    editor: Option<RefCell<TextArea<'static>>>,
    prepared: Option<ProjectQuestion>,
}

pub(super) enum FormKind<K> {
    ProjectName {
        source: PaperSource,
        draft: Option<Box<CaptureDraft>>,
    },
    Create {
        project: QuestionTarget<K>,
        origin: Option<PaperSource>,
        prepared: Option<ProjectQuestion>,
    },
    EditQuestion {
        project: K,
        question: Uuid,
        original: String,
    },
    Answer {
        project: K,
        question: Uuid,
        question_text: String,
        original: Option<String>,
        purpose: AnswerPurpose,
        revised: Option<Box<ProjectQuestion>>,
    },
    ReviewQuestion(Box<ProjectQuestion>),
    Confirm {
        mutation: QuestionMutation<K>,
        return_from_evidence: bool,
    },
}

#[derive(Clone, Copy)]
pub(super) enum AnswerPurpose {
    Edit,
    Resolve,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Text,
    Submit,
    Cancel,
}

impl<K: Copy + Eq> Form<K> {
    pub(super) fn new(
        title: &'static str,
        submit_label: &'static str,
        context: Vec<String>,
        form: FormKind<K>,
        initial: Option<&str>,
    ) -> Self {
        Self {
            title,
            submit_label,
            context,
            current_value: None,
            form,
            editor: initial.map(create_editor),
            focus: if initial.is_some() {
                Field::Text
            } else {
                Field::Submit
            },
        }
    }

    pub(super) fn review_conflict(&mut self, latest: &ProjectQuestion) {
        let current = match &mut self.form {
            FormKind::EditQuestion {
                question, original, ..
            } if *question == latest.id() => {
                *original = latest.text().to_owned();
                self.submit_label = "Replace question";
                original.as_str()
            }
            FormKind::Answer {
                question,
                question_text,
                original,
                purpose,
                revised,
                ..
            } if *question == latest.id() => {
                if question_text != latest.text() {
                    *revised = Some(Box::new(latest.clone()));
                    self.submit_label = "Review question";
                    self.context.truncate(1);
                    latest.text()
                } else {
                    *original = latest.answer().map(str::to_owned);
                    if latest.state() == QuestionState::Resolved {
                        *purpose = AnswerPurpose::Edit;
                        self.submit_label = "Replace answer";
                    }
                    original.as_deref().unwrap_or("No answer")
                }
            }
            FormKind::Confirm {
                mutation:
                    QuestionMutation::Reopen {
                        question, original, ..
                    },
                ..
            } if *question == latest.id() => {
                *original = latest.answer().map(str::to_owned);
                original.as_deref().unwrap_or("No answer")
            }
            _ => return,
        };
        let excerpt = current.split_whitespace().collect::<Vec<_>>().join(" ");
        self.current_value = Some(format!("Current: {excerpt}"));
        self.focus = if self.editor.is_some() {
            Field::Text
        } else {
            Field::Cancel
        };
    }

    pub(super) fn resume_answer(&mut self, latest: &ProjectQuestion) {
        let FormKind::Answer {
            question,
            question_text,
            original,
            purpose,
            revised,
            ..
        } = &mut self.form
        else {
            return;
        };
        if *question != latest.id() {
            return;
        }

        // The snapshot becomes the write precondition only after the user reviews it.
        *revised = None;
        *question_text = latest.text().to_owned();
        *original = latest.answer().map(str::to_owned);
        if latest.state() == QuestionState::Resolved {
            *purpose = AnswerPurpose::Edit;
        }

        self.context.truncate(1);
        self.context.push(question_label(latest));
        self.current_value = None;
        self.submit_label = match purpose {
            AnswerPurpose::Edit => "Replace answer",
            AnswerPurpose::Resolve => "Resolve revised",
        };
        self.focus_text();
    }

    pub(super) fn confirmation_height(&self) -> Option<u16> {
        const BORDER_AND_CONTROLS: u16 = 6;
        if self.editor.is_some() {
            return None;
        }

        let context = u16::try_from(self.context.len()).unwrap_or(u16::MAX);
        Some(context.saturating_add(BORDER_AND_CONTROLS))
    }

    pub(super) fn cancel_focused(&self) -> bool {
        self.focus == Field::Cancel
    }

    pub(super) fn focus_text(&mut self) {
        self.focus = Field::Text;
    }

    pub(super) fn focus_submit(&mut self) {
        self.focus = Field::Submit;
    }

    pub(super) fn returns_from_evidence(&self) -> bool {
        matches!(
            &self.form,
            FormKind::Confirm {
                return_from_evidence: true,
                ..
            }
        )
    }

    pub(super) fn changes_filter_membership(&self) -> bool {
        matches!(
            &self.form,
            FormKind::Answer {
                purpose: AnswerPurpose::Resolve,
                ..
            } | FormKind::Confirm {
                mutation: QuestionMutation::Reopen { .. },
                ..
            }
        )
    }

    pub(super) fn remember_capture(&mut self, closed: Self) {
        let FormKind::ProjectName { draft, .. } = &mut self.form else {
            return;
        };
        let FormKind::Create {
            project: QuestionTarget::New(_),
            prepared,
            ..
        } = closed.form
        else {
            return;
        };

        // A staged name may conflict at Save. Changing it keeps the original draft and write ID.
        *draft = Some(Box::new(CaptureDraft {
            editor: closed.editor,
            prepared,
        }));
        self.focus_text();
    }

    pub(super) fn restore_capture(&mut self, draft: CaptureDraft) {
        if let FormKind::Create { prepared, .. } = &mut self.form {
            self.editor = draft.editor;
            *prepared = draft.prepared;
        }
    }

    pub(super) fn paste(&mut self, text: &str) -> bool {
        if matches!(self.form, FormKind::ReviewQuestion(_)) {
            return false;
        }
        let Some(editor) = self.editor.as_mut().filter(|_| self.focus == Field::Text) else {
            return false;
        };

        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        let multiline = !matches!(&self.form, FormKind::ProjectName { .. });
        let input: String = normalized
            .chars()
            .filter(|character| {
                !character.is_control() || (*character == '\n' && multiline) || *character == '\t'
            })
            .collect();

        editor.get_mut().insert_str(input)
    }

    pub(super) fn key(&mut self, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::Tab | KeyCode::BackTab => {
                let backwards =
                    key.code == KeyCode::BackTab || key.modifiers.contains(KeyModifiers::SHIFT);
                self.advance_focus(backwards);
            }
            KeyCode::Enter
                if self.focus != Field::Text
                    || matches!(self.form, FormKind::ProjectName { .. }) =>
            {
                if self.focus == Field::Text {
                    self.focus = Field::Submit;
                }
                return true;
            }
            _ if self.focus == Field::Text => {
                if matches!(self.form, FormKind::ReviewQuestion(_))
                    && !matches!(
                        key.code,
                        KeyCode::Up
                            | KeyCode::Down
                            | KeyCode::Left
                            | KeyCode::Right
                            | KeyCode::Home
                            | KeyCode::End
                            | KeyCode::PageUp
                            | KeyCode::PageDown
                    )
                {
                    return false;
                }
                if let Some(editor) = &mut self.editor {
                    editor.get_mut().input(key);
                }
            }
            _ => {}
        }

        false
    }

    fn advance_focus(&mut self, backwards: bool) {
        self.focus = match (self.focus, backwards, self.editor.is_some()) {
            (Field::Text, false, _) | (Field::Cancel, true, _) | (Field::Cancel, false, false) => {
                Field::Submit
            }
            (Field::Cancel, false, true) | (Field::Submit, true, true) => Field::Text,
            _ => Field::Cancel,
        };
    }

    pub(super) fn submit(&mut self) -> Result<OverlayResult<K>, &'static str> {
        let text = self
            .editor
            .as_mut()
            .map_or_else(String::new, |editor| editor.get_mut().lines().join("\n"));
        let mutation = match &mut self.form {
            FormKind::ProjectName { source, draft } => {
                let name = text.trim();
                if name.is_empty() {
                    return Err("Enter a project name.");
                }

                let target = QuestionTarget::New(name.to_owned());
                let mut capture = Overlay::capture_form(target, name, Some(source.clone()));
                if let (Some(draft), super::Content::Form(form)) =
                    (draft.take(), &mut capture.content)
                {
                    form.restore_capture(*draft);
                }

                return Ok(OverlayResult::Replace(capture));
            }
            FormKind::Create {
                project,
                origin,
                prepared,
            } => {
                let now = OffsetDateTime::now_utc();
                if let Some(question) = prepared {
                    question
                        .edit_question(&text, now)
                        .map_err(|_| "Enter a question.")?;
                } else {
                    *prepared = Some(
                        ProjectQuestion::new(&text, origin.clone(), now)
                            .map_err(|_| "Enter a question.")?,
                    );
                }

                let question = prepared.as_ref().expect("a validated draft").clone();
                QuestionMutation::Create {
                    project: project.clone(),
                    question,
                }
            }
            FormKind::EditQuestion {
                project,
                question,
                original,
            } => {
                if text.trim().is_empty() {
                    return Err("Enter a question.");
                }

                QuestionMutation::EditQuestion {
                    project: *project,
                    question: *question,
                    original: original.clone(),
                    text,
                }
            }
            FormKind::Answer {
                revised: Some(latest),
                ..
            } => {
                return Ok(OverlayResult::Replace(Overlay::review_question(latest)));
            }
            FormKind::ReviewQuestion(latest) => {
                return Ok(OverlayResult::ReviewedQuestion(latest.clone()));
            }
            FormKind::Answer {
                project,
                question,
                question_text,
                original,
                purpose,
                ..
            } => match purpose {
                AnswerPurpose::Edit => QuestionMutation::EditAnswer {
                    project: *project,
                    question: *question,
                    question_text: question_text.clone(),
                    original: original.clone(),
                    answer: text,
                },
                AnswerPurpose::Resolve => QuestionMutation::Resolve {
                    project: *project,
                    question: *question,
                    question_text: question_text.clone(),
                    original: original.clone(),
                    answer: text,
                },
            },
            FormKind::Confirm { mutation, .. } => mutation.clone(),
        };

        Ok(OverlayResult::Write(mutation))
    }

    pub(super) fn draw(
        &self,
        frame: &mut Frame,
        area: Rect,
        error: Option<&str>,
        writing: bool,
    ) -> DialogHits {
        if area.is_empty() {
            return DialogHits::default();
        }

        let mut body = area;
        body.height -= 1;
        let footer = Rect::new(area.x, body.bottom(), area.width, 1);
        let context_limit = if self.editor.is_some() {
            body.height.saturating_sub(1 + u16::from(error.is_some()))
        } else {
            body.height.saturating_sub(u16::from(error.is_some()))
        };
        for label in self.context.iter().take(
            usize::from(context_limit).saturating_sub(usize::from(self.current_value.is_some())),
        ) {
            line(frame, take_row(&mut body), label.as_str(), theme::muted());
        }
        if let Some(current) = self.current_value.as_ref().filter(|_| context_limit > 0) {
            line(
                frame,
                take_row(&mut body),
                current.as_str(),
                theme::dialog(),
            );
        }
        if body.height >= 3 {
            take_row(&mut body);
        }
        if let Some(error) = error.filter(|_| !body.is_empty()) {
            body.height -= 1;
            line(
                frame,
                Rect::new(body.x, body.bottom(), body.width, 1),
                error,
                theme::dialog().fg(theme::ERROR),
            );
        }

        if let Some(editor) = &self.editor {
            let mut widget = editor.borrow_mut();
            let cursor = if self.focus == Field::Text && !writing {
                Style::new().bg(theme::FOCUS).fg(theme::CANVAS)
            } else {
                Style::new()
            };
            widget.set_cursor_style(cursor);
            frame.render_widget(&*widget, body);
        }

        let submit_label = if writing {
            "Saving…"
        } else if error.is_some() && self.focus == Field::Submit && self.current_value.is_none() {
            "Retry"
        } else {
            self.submit_label
        };
        let submit = button_rect(footer, 0, submit_label);
        let cancel = button_rect(footer, submit.width.saturating_add(2), "Cancel");
        let submit_style = if writing {
            theme::muted()
        } else {
            theme::primary_action()
        };
        button(
            frame,
            submit,
            submit_label,
            submit_style,
            self.focus == Field::Submit && !writing,
        );

        let cancel_focused = self.focus == Field::Cancel;
        let cancel_style = if cancel_focused {
            theme::focus_rail(true).bg(theme::SELECTION)
        } else {
            theme::title(false).bg(theme::KEYCAP)
        };
        button(frame, cancel, "Cancel", cancel_style, cancel_focused);

        DialogHits {
            editor: body,
            submit,
            cancel,
            ..DialogHits::default()
        }
    }
}

fn create_editor(initial: &str) -> RefCell<TextArea<'static>> {
    let mut widget = TextArea::new(initial.split('\n').map(str::to_owned).collect());
    widget.set_style(theme::dialog().bg(theme::BACKGROUND));
    widget.set_cursor_line_style(Style::default());
    widget.set_wrap_mode(WrapMode::WordOrGlyph);

    RefCell::new(widget)
}

fn button_rect(footer: Rect, offset: u16, label: &str) -> Rect {
    let offset = offset.min(footer.width);
    let width = ((label.chars().count() + 2) as u16).min(footer.width - offset);

    Rect::new(footer.x + offset, footer.y, width, footer.height)
}

fn button(frame: &mut Frame, area: Rect, label: &str, style: Style, focused: bool) {
    let style = if focused { style.underlined() } else { style };
    line(frame, area, format!(" {label} "), style);
}
