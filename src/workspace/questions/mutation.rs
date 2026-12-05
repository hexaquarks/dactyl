use std::fmt;

use time::OffsetDateTime;
use uuid::Uuid;

use crate::{
    paper_source::PaperSource,
    project_questions::{ProjectQuestion, QuestionState},
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum QuestionTarget<K> {
    Existing(K),
    New(String),
}

/// A confirmed operation applied to the owning project's latest questions under the profile lock.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum QuestionMutation<K> {
    Create {
        project: QuestionTarget<K>,
        question: ProjectQuestion,
    },
    Attach {
        project: K,
        question: Uuid,
        source: PaperSource,
    },
    EditQuestion {
        project: K,
        question: Uuid,
        original: String,
        text: String,
    },
    EditAnswer {
        project: K,
        question: Uuid,
        question_text: String,
        original: Option<String>,
        answer: String,
    },
    Resolve {
        project: K,
        question: Uuid,
        question_text: String,
        original: Option<String>,
        answer: String,
    },
    Reopen {
        project: K,
        question: Uuid,
        original: Option<String>,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QuestionWriteError {
    Missing,
    Changed,
    BlankQuestion,
}

impl fmt::Display for QuestionWriteError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Missing => "This question is unavailable.",
            Self::Changed => "This question changed in another session.",
            Self::BlankQuestion => "Enter a question.",
        })
    }
}

impl std::error::Error for QuestionWriteError {}

impl<K: Copy> QuestionMutation<K> {
    pub fn target(&self) -> QuestionTarget<K> {
        match self {
            Self::Create { project, .. } => project.clone(),
            Self::Attach { project, .. }
            | Self::EditQuestion { project, .. }
            | Self::EditAnswer { project, .. }
            | Self::Resolve { project, .. }
            | Self::Reopen { project, .. } => QuestionTarget::Existing(*project),
        }
    }

    pub fn question_id(&self) -> Uuid {
        match self {
            Self::Create { question, .. } => question.id(),
            Self::Attach { question, .. }
            | Self::EditQuestion { question, .. }
            | Self::EditAnswer { question, .. }
            | Self::Resolve { question, .. }
            | Self::Reopen { question, .. } => *question,
        }
    }

    pub fn apply(
        &self,
        questions: &mut Vec<ProjectQuestion>,
        now: OffsetDateTime,
    ) -> Result<bool, QuestionWriteError> {
        let id = self.question_id();
        let current = questions.iter_mut().find(|question| question.id() == id);

        if let Self::Create { question, .. } = self {
            if current.is_some() {
                return Ok(false);
            }

            questions.push(question.clone());
            return Ok(true);
        }

        let current = current.ok_or(QuestionWriteError::Missing)?;
        self.update_existing(current, now)
    }

    fn update_existing(
        &self,
        current: &mut ProjectQuestion,
        now: OffsetDateTime,
    ) -> Result<bool, QuestionWriteError> {
        match self {
            Self::Create { .. } => unreachable!("Creation has no existing question"),
            Self::Attach { source, .. } => Ok(current.attach_evidence(source.clone(), now)),
            Self::EditQuestion { original, text, .. } => {
                if current.text() == text {
                    return Ok(false);
                }
                if current.text() != original {
                    return Err(QuestionWriteError::Changed);
                }

                current
                    .edit_question(text, now)
                    .map_err(|_| QuestionWriteError::BlankQuestion)
            }
            Self::EditAnswer {
                question_text,
                original,
                answer,
                ..
            } => {
                if current.text() != question_text {
                    return Err(QuestionWriteError::Changed);
                }
                check_answer(current, original, answer)?;
                Ok(current.edit_answer(answer, now))
            }
            Self::Resolve {
                question_text,
                original,
                answer,
                ..
            } => {
                if current.text() != question_text {
                    return Err(QuestionWriteError::Changed);
                }
                if current.state() == QuestionState::Resolved {
                    return if current.answer() == nonblank(answer) {
                        Ok(false)
                    } else {
                        Err(QuestionWriteError::Changed)
                    };
                }

                if current.answer() != original.as_deref() {
                    return Err(QuestionWriteError::Changed);
                }

                Ok(current.resolve(answer, now))
            }
            Self::Reopen { original, .. } => {
                if current.state() == QuestionState::Open {
                    return Ok(false);
                }
                if current.answer() != original.as_deref() {
                    return Err(QuestionWriteError::Changed);
                }

                Ok(current.reopen(now))
            }
        }
    }
}

fn check_answer(
    current: &ProjectQuestion,
    original: &Option<String>,
    replacement: &str,
) -> Result<(), QuestionWriteError> {
    if current.answer() == original.as_deref() || current.answer() == nonblank(replacement) {
        return Ok(());
    }

    Err(QuestionWriteError::Changed)
}

fn nonblank(text: &str) -> Option<&str> {
    (!text.trim().is_empty()).then_some(text)
}
