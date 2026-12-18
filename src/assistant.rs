mod answer_progress;
mod citations;
mod commands;
mod findings;
mod prompt;

pub(crate) use citations::CitationKey;
pub(crate) use findings::Findings;

#[cfg(test)]
mod prompt_tests;

mod provider;
mod provider_api;
mod provider_login;
mod provider_profile;
mod provider_settings;
pub use answer_progress::AnswerProgress;
pub use prompt::{AssistantPrompt, ExplanationLevel, PaperEvidence};
pub use provider::{Answer, AnswerFuture, AssistantError, AssistantTransport, Codex, Passage};
pub use provider_profile::Provider;

#[cfg(all(test, unix))]
mod provider_tests;

mod session;
pub use session::{Assistant, ReplyUpdate};

#[cfg(test)]
mod session_tests;

mod panel;
