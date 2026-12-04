use std::cell::RefCell;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Frame, layout::Rect, style::Style};
use ratatui_textarea::{TextArea, WrapMode};
use time::OffsetDateTime;
use uuid::Uuid;

use super::super::{QuestionMutation, QuestionTarget};
use super::{DialogHits, Overlay, OverlayResult, line, take_row};
use crate::{paper_source::PaperSource, project_questions::ProjectQuestion, theme};

pub(super) struct Form<K> {
    pub(super) title: &'static str,
    submit_label: &'static str,
    context: Vec<String>,
    form: FormKind<K>,
    editor: Option<RefCell<TextArea<'static>>>,
    focus: Field,
}

pub(super) enum FormKind<K> {
    ProjectName(PaperSource),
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
        original: Option<String>,
        purpose: AnswerPurpose,
    },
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
            form,
            editor: initial.map(create_editor),
            focus: if initial.is_some() {
                Field::Text
            } else {
                Field::Submit
            },
        }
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

    pub(super) fn paste(&mut self, text: &str) -> bool {
        let Some(editor) = self.editor.as_mut().filter(|_| self.focus == Field::Text) else {
            return false;
        };

        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        let multiline = !matches!(&self.form, FormKind::ProjectName(_));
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
                if self.focus != Field::Text || matches!(self.form, FormKind::ProjectName(_)) =>
            {
                if self.focus == Field::Text {
                    self.focus = Field::Submit;
                }
                return true;
            }
            _ if self.focus == Field::Text => {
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
            FormKind::ProjectName(source) => {
                let name = text.trim();
                if name.is_empty() {
                    return Err("Enter a project name.");
                }

                let target = QuestionTarget::New(name.to_owned());
                return Ok(OverlayResult::Replace(Overlay::capture_form(
                    target,
                    name,
                    Some(source.clone()),
                )));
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
                project,
                question,
                original,
                purpose,
            } => match purpose {
                AnswerPurpose::Edit => QuestionMutation::EditAnswer {
                    project: *project,
                    question: *question,
                    original: original.clone(),
                    answer: text,
                },
                AnswerPurpose::Resolve => QuestionMutation::Resolve {
                    project: *project,
                    question: *question,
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
        for label in self.context.iter().take(usize::from(context_limit)) {
            line(frame, take_row(&mut body), label.as_str(), theme::dialog());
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
                theme::dialog().bg(theme::ACCENT).fg(theme::BACKGROUND)
            } else {
                theme::dialog()
            };
            widget.set_cursor_style(cursor);
            frame.render_widget(&*widget, body);
        }

        let submit_label = if writing {
            "Saving…"
        } else if error.is_some() && self.focus == Field::Submit {
            "Retry"
        } else {
            self.submit_label
        };
        let submit = button_rect(footer, 0, submit_label);
        let cancel = button_rect(footer, submit.width.saturating_add(2), "Cancel");
        button(frame, submit, submit_label, self.focus == Field::Submit);
        button(frame, cancel, "Cancel", self.focus == Field::Cancel);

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

fn button(frame: &mut Frame, area: Rect, label: &str, selected: bool) {
    let style = if selected {
        theme::dialog().bg(theme::ACCENT).fg(theme::BACKGROUND)
    } else {
        theme::dialog().bg(theme::BUTTON)
    };
    line(frame, area, format!(" {label} "), style);
}
