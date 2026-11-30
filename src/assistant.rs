mod commands;
mod prompt;

#[cfg(test)]
mod prompt_tests;

mod provider;
mod provider_api;
mod provider_login;
mod provider_profile;
mod provider_settings;
pub use prompt::{AssistantPrompt, ExplanationLevel, PaperEvidence};
pub use provider::{Answer, AnswerFuture, AssistantError, AssistantTransport, Codex, Passage};

#[cfg(all(test, unix))]
mod provider_tests;

mod session;
pub use session::Assistant;

#[cfg(test)]
mod session_tests;

mod panel;
