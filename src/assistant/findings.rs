use std::{thread, time::Instant};

use ratatui::text::Line;
use tokio::sync::oneshot::{self, Receiver};

use crate::{
    paper::{Paper, PaperId},
    pdf::{PdfCache, PdfDocument},
};

use super::{
    Assistant, AssistantError,
    panel::{findings_rows, thinking_frame},
    prompt::{FindingsPrompt, SourceQuote, build_findings_prompt},
    session::AnswerJob,
};

#[derive(Clone, Copy)]
enum Source {
    Pdf,
    Abstract,
}

pub(crate) struct Findings {
    pub(crate) paper_id: PaperId,
    source: Option<Source>,
    quote: Option<SourceQuote>,
    state: State,
}

enum State {
    Pending {
        reply: AnswerJob,
        source: Receiver<(Source, Option<SourceQuote>)>,
    },
    Complete {
        answer: String,
        cited_pages: Vec<usize>,
    },
    Failed(AssistantError),
    ChatBusy,
    Cancelled,
}

impl Findings {
    pub(crate) fn request(
        assistant: &mut Assistant,
        paper: Paper,
        document: Option<PdfDocument>,
        cache: Option<PdfCache>,
    ) -> Self {
        let paper_id = paper.id.clone();
        let state = if assistant.is_pending() {
            State::ChatBusy
        } else {
            Self::start(assistant, paper, document, cache)
        };

        Self {
            paper_id,
            source: None,
            quote: None,
            state,
        }
    }

    fn start(
        assistant: &mut Assistant,
        paper: Paper,
        document: Option<PdfDocument>,
        cache: Option<PdfCache>,
    ) -> State {
        let (send_source, source) = oneshot::channel();
        let request = assistant.start_findings(async move {
            let FindingsPrompt { prompt, quote } = prepare_prompt(paper, document, cache).await?;

            let source = if prompt.supplied_pages.is_empty() {
                Source::Abstract
            } else {
                Source::Pdf
            };
            send_source
                .send((source, quote))
                .map_err(|_| AssistantError::Unavailable)?;

            Ok(prompt)
        });

        match request {
            Ok(reply) => State::Pending { reply, source },
            Err(error) => State::Failed(error),
        }
    }

    pub(crate) fn poll(&mut self, now: Instant) -> bool {
        let State::Pending { reply, source } = &mut self.state else {
            return false;
        };

        let result = reply.poll_result();
        let source_changed = if let Ok((source, quote)) = source.try_recv() {
            self.quote = quote;
            self.source = Some(source);
            true
        } else {
            false
        };
        if let Some(result) = result {
            self.state = match result {
                Ok((answer, cited_pages)) => State::Complete {
                    answer,
                    cited_pages,
                },
                Err(error) => State::Failed(error),
            };
            return true;
        }

        let preview_changed = reply.poll_preview().is_some();
        reply.advance_thinking(now) || preview_changed || source_changed
    }

    pub(crate) fn cancel(&mut self) -> bool {
        if !self.is_pending() {
            return false;
        }

        self.state = State::Cancelled;
        true
    }

    pub(crate) fn is_pending(&self) -> bool {
        matches!(self.state, State::Pending { .. })
    }

    pub(crate) fn source_label(&self) -> Option<&'static str> {
        match self.source? {
            Source::Pdf => Some("PDF excerpts"),
            Source::Abstract => Some("Abstract only"),
        }
    }

    pub(crate) fn feedback(&self) -> Option<String> {
        match &self.state {
            State::Pending { reply, .. } => Some(match reply.thinking_step() {
                Some(step) => format!("{} Thinking", thinking_frame(step)),
                None => "Streaming".to_owned(),
            }),
            State::Failed(error) => Some(error_feedback(*error)),
            State::ChatBusy => Some("Finish or cancel the paper chat, then retry.".to_owned()),
            State::Cancelled => Some("Request cancelled.".to_owned()),
            State::Complete { .. } => None,
        }
    }

    pub(crate) fn rows(&self, width: usize) -> Vec<Line<'static>> {
        match &self.state {
            State::Pending { reply, .. }
                if self.quote.is_none() && reply.thinking_step().is_none() =>
            {
                findings_rows(reply.preview().unwrap_or_default(), None, width)
            }
            State::Pending { .. } | State::Failed(_) => self
                .quote
                .as_ref()
                .map_or_else(Vec::new, |quote| quote.rows(width)),
            State::Complete {
                answer,
                cited_pages,
            } => findings_rows(answer, Some(cited_pages), width),
            _ => Vec::new(),
        }
    }
}

impl SourceQuote {
    fn rows(&self, width: usize) -> Vec<Line<'static>> {
        let mut text = format!("“{}”", self.text);
        if let Some(page) = self.page {
            text.push_str(&format!(" [PDF p. {page}]"));
        }

        textwrap::wrap(&text, width)
            .into_iter()
            .map(|row| Line::styled(row.into_owned(), crate::theme::text()))
            .collect()
    }
}

async fn prepare_prompt(
    paper: Paper,
    document: Option<PdfDocument>,
    cache: Option<PdfCache>,
) -> Result<FindingsPrompt, AssistantError> {
    if document.is_none() && cache.is_none() {
        return build_findings_prompt(&paper, &[]).ok_or(AssistantError::NoPaperEvidence);
    }

    let (send_prompt, prepared) = oneshot::channel();
    // Like reader PDF loads, local Poppler work must not keep the app open on exit.
    // The detached worker only prepares evidence. Dropping the receiver stops provider dispatch.
    thread::Builder::new()
        .name("findings-evidence".to_owned())
        .spawn(move || {
            let document = document.or_else(|| available_document(cache?, &paper));
            let pages = document.as_ref().map_or(&[][..], PdfDocument::pages);
            let _ = send_prompt.send(build_findings_prompt(&paper, pages));
        })
        .map_err(|_| AssistantError::Unavailable)?;

    prepared
        .await
        .map_err(|_| AssistantError::Unavailable)?
        .ok_or(AssistantError::NoPaperEvidence)
}

fn available_document(cache: PdfCache, paper: &Paper) -> Option<PdfDocument> {
    // A thumbnail download can hold the transfer lock for several seconds.
    // Use the abstract immediately when the PDF has not arrived yet.
    if !paper.summary.trim().is_empty() && cache.local_preview_pdf(&paper.id).ok()?.is_none() {
        return None;
    }

    cache.open_cached(&paper.id, false).ok()?
}

fn error_feedback(error: AssistantError) -> String {
    match error {
        AssistantError::ProviderDisconnected => "Open a paper, then use /login in Chat.".to_owned(),
        AssistantError::CodexSessionRejected
        | AssistantError::ProviderPreferences
        | AssistantError::ProviderPreferencesChanged
        | AssistantError::InterruptedKeyUpdate
        | AssistantError::MissingApiKey
        | AssistantError::CredentialStore
        | AssistantError::ProviderModel => format!("{error} Open a paper to access Chat."),
        _ => error.to_string(),
    }
}
