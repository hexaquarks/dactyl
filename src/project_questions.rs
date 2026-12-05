use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::paper_source::PaperSource;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionState {
    Open,
    Resolved,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BlankQuestion;

impl std::fmt::Display for BlankQuestion {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Enter a question.")
    }
}

impl std::error::Error for BlankQuestion {}

/// The enclosing project record supplies the question's immutable project identity.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProjectQuestion {
    id: Uuid,
    text: String,
    state: QuestionState,
    answer: Option<String>,
    origin: Option<PaperSource>,
    evidence: Vec<PaperSource>,
    created_at: OffsetDateTime,
    updated_at: OffsetDateTime,
}

impl ProjectQuestion {
    pub fn new(
        text: &str,
        origin: Option<PaperSource>,
        now: OffsetDateTime,
    ) -> Result<Self, BlankQuestion> {
        validate_question(text)?;

        Ok(Self {
            id: Uuid::new_v4(),
            text: text.to_owned(),
            state: QuestionState::Open,
            answer: None,
            origin,
            evidence: Vec::new(),
            created_at: now,
            updated_at: now,
        })
    }

    pub fn id(&self) -> Uuid {
        self.id
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn state(&self) -> QuestionState {
        self.state
    }

    pub fn answer(&self) -> Option<&str> {
        self.answer.as_deref()
    }

    pub fn origin(&self) -> Option<&PaperSource> {
        self.origin.as_ref()
    }

    pub fn evidence(&self) -> &[PaperSource] {
        &self.evidence
    }

    pub fn created_at(&self) -> OffsetDateTime {
        self.created_at
    }

    pub fn updated_at(&self) -> OffsetDateTime {
        self.updated_at
    }

    pub fn edit_question(
        &mut self,
        text: &str,
        now: OffsetDateTime,
    ) -> Result<bool, BlankQuestion> {
        validate_question(text)?;
        if self.text == text {
            return Ok(false);
        }

        self.text = text.to_owned();
        self.updated_at = now;
        Ok(true)
    }

    pub fn edit_answer(&mut self, answer: &str, now: OffsetDateTime) -> bool {
        let answer = answer_text(answer);
        if self.answer.as_deref() == answer {
            return false;
        }

        self.answer = answer.map(str::to_owned);
        self.updated_at = now;
        true
    }

    pub fn resolve(&mut self, answer: &str, now: OffsetDateTime) -> bool {
        if self.state == QuestionState::Resolved {
            return false;
        }

        self.state = QuestionState::Resolved;
        self.answer = answer_text(answer).map(str::to_owned);
        self.updated_at = now;
        true
    }

    pub fn reopen(&mut self, now: OffsetDateTime) -> bool {
        if self.state == QuestionState::Open {
            return false;
        }

        self.state = QuestionState::Open;
        self.updated_at = now;
        true
    }

    /// Repeated evidence is a no-op even if the same edition's metadata has since changed.
    pub fn attach_evidence(&mut self, source: PaperSource, now: OffsetDateTime) -> bool {
        let location = source.location();
        if self
            .evidence
            .iter()
            .any(|existing| existing.location() == location)
        {
            return false;
        }

        self.evidence.push(source);
        self.updated_at = now;
        true
    }
}

fn validate_question(text: &str) -> Result<(), BlankQuestion> {
    if text.trim().is_empty() {
        return Err(BlankQuestion);
    }

    Ok(())
}

fn answer_text(answer: &str) -> Option<&str> {
    if answer.trim().is_empty() {
        return None;
    }

    Some(answer)
}
