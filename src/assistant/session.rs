use std::cell::Cell;
use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{Frame, layout::Rect};
use tokio::runtime::{Builder, Runtime};
use tokio::sync::oneshot::{self, Receiver, error::TryRecvError};
use tokio::task::JoinHandle;
use unicode_segmentation::GraphemeCursor;

use crate::paper::PaperId;

use super::commands::Suggestions;
use super::prompt::{
    Action, AssistantPrompt, ExplanationLevel, MAX_QUESTION_BYTES, PaperEvidence, Turn,
    build_prompt,
};
use super::provider::{Answer, AssistantError, AssistantTransport, Codex, render_answer};
use super::provider_login::ProviderDialog;

const MAX_IDLE_COMMAND_BYTES: usize = 32;

pub struct Assistant {
    active_paper: Option<PaperId>,
    conversations: HashMap<PaperId, Conversation>,
    pending: Option<PendingReply>,
    runtime: Option<Runtime>,
    transport: Arc<dyn AssistantTransport>,
    suggestions: Suggestions,
    idle_command: String,
    provider_dialog: Option<ProviderDialog>,
}

impl Default for Assistant {
    fn default() -> Self {
        Self::new(Codex::default())
    }
}

impl Assistant {
    pub fn new(transport: impl AssistantTransport) -> Self {
        Self {
            active_paper: None,
            conversations: HashMap::new(),
            pending: None,
            runtime: None,
            transport: Arc::new(transport),
            suggestions: Suggestions::default(),
            idle_command: String::new(),
            provider_dialog: None,
        }
    }

    pub fn select_paper(&mut self, paper: Option<&PaperId>) {
        if self.active_paper.as_ref() == paper {
            return;
        }

        self.cancel();
        self.active_paper = paper.cloned();
        self.suggestions = Suggestions::default();

        if let Some(id) = paper {
            self.conversations.entry(id.clone()).or_default();
        }
    }

    /// Returns true when the assistant owns the key, including ordinary characters in its composer.
    pub fn handle_key(&mut self, key: KeyEvent, paper: Option<PaperEvidence<'_>>) -> bool {
        if key.kind == KeyEventKind::Release {
            return false;
        }
        self.select_paper(paper.map(|paper| paper.id));
        if !self.is_pending() && self.handle_command(key) {
            return true;
        }

        let Some(paper) = paper else {
            return self.edit_idle_command(key);
        };

        match (key.code, key.modifiers) {
            (KeyCode::Esc, KeyModifiers::NONE) if self.is_pending() => self.cancel(),
            (KeyCode::Char('e'), KeyModifiers::CONTROL) => {
                if key.kind == KeyEventKind::Press {
                    self.request(paper, RequestKind::Explain);
                }
            }
            (KeyCode::Enter, KeyModifiers::NONE) => {
                if key.kind == KeyEventKind::Press {
                    self.request(paper, RequestKind::Question);
                }
            }
            (KeyCode::Left, KeyModifiers::NONE) => {
                self.edit(|conversation| conversation.edit_or_cycle_level(false))
            }
            (KeyCode::Right, KeyModifiers::NONE) => {
                self.edit(|conversation| conversation.edit_or_cycle_level(true))
            }
            (KeyCode::Left | KeyCode::Right, KeyModifiers::ALT) => {
                self.edit(|conversation| conversation.cycle_level(key.code == KeyCode::Right))
            }
            (KeyCode::Up, KeyModifiers::NONE) => self.scroll(false),
            (KeyCode::Down, KeyModifiers::NONE) => self.scroll(true),
            (KeyCode::Backspace, KeyModifiers::NONE) => self.edit(|conversation| {
                conversation.delete_grapheme(false);
            }),
            (KeyCode::Delete, KeyModifiers::NONE) => self.edit(|conversation| {
                conversation.delete_grapheme(true);
            }),
            (KeyCode::Home, KeyModifiers::NONE) => self.edit(|conversation| {
                conversation.caret = 0;
            }),
            (KeyCode::End, KeyModifiers::NONE) => self.edit(|conversation| {
                conversation.caret = conversation.draft.len();
            }),
            (KeyCode::Char(character), KeyModifiers::NONE | KeyModifiers::SHIFT) => {
                self.edit(|conversation| conversation.push_character(character));
            }
            _ => return false,
        }

        true
    }

    pub(crate) fn provider_dialog_open(&self) -> bool {
        self.provider_dialog.is_some()
    }

    pub(crate) fn handle_provider_dialog(&mut self, event: Event, screen: Rect) -> bool {
        let Some(dialog) = self.provider_dialog.as_mut() else {
            return false;
        };
        if dialog.handle(event, screen) {
            self.provider_dialog = None;
        }

        true
    }

    pub(crate) fn draw_provider_dialog(&self, frame: &mut Frame) {
        if let Some(dialog) = &self.provider_dialog {
            dialog.draw(frame);
        }
    }

    pub(crate) fn draw_command_suggestions(&self, frame: &mut Frame, chat: Rect) {
        if !self.is_pending() {
            self.suggestions.draw(
                frame,
                chat,
                self.command_draft(),
                self.active_paper.is_none(),
            );
        }
    }

    fn command_draft(&self) -> &str {
        self.conversation()
            .map_or(self.idle_command.as_str(), |conversation| {
                conversation.draft.as_str()
            })
    }

    fn handle_command(&mut self, key: KeyEvent) -> bool {
        if key.modifiers != KeyModifiers::NONE {
            return false;
        }

        let draft = self.command_draft();
        let is_command = draft.trim_start().starts_with('/');
        let menu_open = self.suggestions.open(draft);
        match key.code {
            KeyCode::Up | KeyCode::Down if menu_open => {
                let draft = draft.to_owned();
                self.suggestions.advance(&draft, key.code == KeyCode::Down);
            }
            KeyCode::Esc if menu_open => self.suggestions.dismiss(),
            KeyCode::Tab if menu_open => {
                if let Some(command) = self.suggestions.selected(draft) {
                    self.set_command_draft(command.name());
                }
            }
            KeyCode::Enter if is_command && key.kind == KeyEventKind::Press => {
                let command = self.suggestions.selected(draft);
                self.set_command_draft("");
                let dialog = match command {
                    Some(command) => ProviderDialog::open(command),
                    None => {
                        ProviderDialog::message("Unknown command. Use /login, /logout, or /model.")
                    }
                };
                self.provider_dialog = Some(dialog);
            }
            _ => return false,
        }

        true
    }

    fn set_command_draft(&mut self, draft: &str) {
        if let Some(conversation) = self.conversation_mut() {
            draft.clone_into(&mut conversation.draft);
            conversation.caret = draft.len();
        } else {
            draft.clone_into(&mut self.idle_command);
        }
        self.suggestions = Suggestions::default();
    }

    fn edit_idle_command(&mut self, key: KeyEvent) -> bool {
        match (key.code, key.modifiers) {
            (KeyCode::Char(character), KeyModifiers::NONE | KeyModifiers::SHIFT)
                if (character == '/' || !self.idle_command.is_empty())
                    && self.idle_command.len() + character.len_utf8() <= MAX_IDLE_COMMAND_BYTES =>
            {
                self.idle_command.push(character);
            }
            (KeyCode::Backspace, KeyModifiers::NONE) if !self.idle_command.is_empty() => {
                self.idle_command.pop();
            }
            _ => return false,
        }
        self.suggestions = Suggestions::default();

        true
    }

    pub fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn pending_question(&self) -> Option<&str> {
        self.pending
            .as_ref()
            .map(|pending| pending.question.as_str())
    }

    pub(super) fn is_question_pending(&self) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|pending| pending.kind == RequestKind::Question)
    }

    pub(crate) fn has_unsaved_conversations(&self) -> bool {
        self.is_pending()
            || self.conversations.values().any(|conversation| {
                !conversation.draft.is_empty() || !conversation.turns.is_empty()
            })
    }

    /// Apply a completed request and report whether the assistant needs to redraw.
    pub fn poll(&mut self) -> bool {
        let Some(pending) = &mut self.pending else {
            return false;
        };
        let outcome = match pending.result.try_recv() {
            Ok(result) => result.and_then(|answer| render_answer(answer, &pending.supplied_pages)),
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Closed) => Err(AssistantError::Unavailable),
        };
        let pending = self
            .pending
            .take()
            .expect("the active request just completed");
        let conversation = self
            .conversations
            .get_mut(&pending.paper_id)
            .expect("request has a conversation");

        match outcome {
            Ok((answer, cited_pages)) => {
                conversation.turns.push(Turn {
                    question: pending.question.clone(),
                    answer,
                    cited_pages,
                });
                conversation.scroll.set(None);

                if pending.kind == RequestKind::Question {
                    conversation.draft.clear();
                    conversation.caret = 0;
                }
            }
            Err(error) => conversation.notice = Some(Notice::Failed(error)),
        }

        true
    }

    pub(super) fn conversation(&self) -> Option<&Conversation> {
        self.active_paper
            .as_ref()
            .and_then(|id| self.conversations.get(id))
    }

    pub(super) fn turns(&self) -> &[Turn] {
        self.conversation()
            .map(|conversation| conversation.turns.as_slice())
            .unwrap_or(&[])
    }

    pub(super) fn notice(&self) -> Option<Notice> {
        self.conversation()
            .and_then(|conversation| conversation.notice)
    }

    fn cancel(&mut self) {
        if let Some(pending) = self.pending.take() {
            let conversation = self
                .conversations
                .get_mut(&pending.paper_id)
                .expect("request has a conversation");
            conversation.notice = Some(Notice::Cancelled);
        }
    }

    fn edit(&mut self, edit: impl FnOnce(&mut Conversation)) {
        if self.is_pending() {
            return;
        }
        if let Some(conversation) = self.conversation_mut() {
            edit(conversation);
        }
        self.suggestions = Suggestions::default();
    }

    fn scroll(&mut self, down: bool) {
        if let Some(conversation) = self.conversation_mut() {
            let offset = conversation.scroll.get().unwrap_or_default();
            let offset = if down {
                offset.saturating_add(1)
            } else {
                offset.saturating_sub(1)
            };

            conversation.scroll.set(Some(offset));
        }
    }

    fn request(&mut self, paper: PaperEvidence<'_>, kind: RequestKind) {
        if self.is_pending() {
            return;
        }

        let Some(conversation) = self.conversation_mut() else {
            return;
        };
        let draft = conversation.draft.trim();
        let action = match kind {
            RequestKind::Explain => Action::Explain,
            RequestKind::Question if draft.is_empty() => return,
            RequestKind::Question => Action::Question(draft),
        };
        let level = conversation.level;

        conversation.notice = None;
        let Some(prompt) = build_prompt(paper, level, action, &conversation.turns) else {
            conversation.notice = Some(Notice::NoEvidence);
            return;
        };
        let question = match action {
            Action::Question(question) => question.to_owned(),
            Action::Explain => format!("Explain PDF p. {} ({})", paper.current_page, level.label()),
        };

        let result = self.start(paper.id, kind, question, prompt);
        let conversation = self.conversation_mut().expect("request has a conversation");

        match result {
            Ok(()) => conversation.scroll.set(None),
            Err(error) => conversation.notice = Some(Notice::Failed(error)),
        }
    }

    fn start(
        &mut self,
        paper_id: &PaperId,
        kind: RequestKind,
        question: String,
        prompt: AssistantPrompt,
    ) -> Result<(), AssistantError> {
        if self.runtime.is_none() {
            let runtime = Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .map_err(|_| AssistantError::Unavailable)?;

            self.runtime = Some(runtime);
        }

        let runtime = self
            .runtime
            .as_ref()
            .expect("request runtime was initialized");
        let transport = Arc::clone(&self.transport);
        let supplied_pages = prompt.supplied_pages.clone();
        let (sender, result) = oneshot::channel();

        let job = runtime.spawn(async move {
            let reply = transport.answer(&prompt).await;
            let _ = sender.send(reply);
        });

        self.pending = Some(PendingReply {
            paper_id: paper_id.clone(),
            kind,
            question,
            supplied_pages,
            job,
            result,
        });

        Ok(())
    }

    fn conversation_mut(&mut self) -> Option<&mut Conversation> {
        let id = self.active_paper.as_ref()?;

        self.conversations.get_mut(id)
    }
}

#[derive(Default)]
pub(super) struct Conversation {
    pub level: ExplanationLevel,
    pub draft: String,
    pub caret: usize,
    pub scroll: Cell<Option<u16>>,
    turns: Vec<Turn>,
    notice: Option<Notice>,
}

impl Conversation {
    fn push_character(&mut self, character: char) {
        if self.draft.len() + character.len_utf8() <= MAX_QUESTION_BYTES && !character.is_control()
        {
            self.draft.insert(self.caret, character);
            self.caret += character.len_utf8();
        }
    }

    fn edit_or_cycle_level(&mut self, forward: bool) {
        if self.draft.is_empty() {
            self.cycle_level(forward);
        } else {
            self.caret = self.adjacent_grapheme(forward);
        }
    }

    fn delete_grapheme(&mut self, forward: bool) {
        let adjacent = self.adjacent_grapheme(forward);
        let start = self.caret.min(adjacent);
        let end = self.caret.max(adjacent);

        self.draft.replace_range(start..end, "");
        self.caret = start;
    }

    fn adjacent_grapheme(&self, forward: bool) -> usize {
        let mut cursor = GraphemeCursor::new(self.caret, self.draft.len(), true);
        let adjacent = if forward {
            cursor.next_boundary(&self.draft, 0)
        } else {
            cursor.prev_boundary(&self.draft, 0)
        };

        adjacent
            .expect("the full draft is available")
            .unwrap_or(self.caret)
    }

    fn cycle_level(&mut self, next: bool) {
        let levels = ExplanationLevel::ALL;
        let current = levels
            .iter()
            .position(|level| *level == self.level)
            .expect("known explanation level");
        let step = if next { 1 } else { levels.len() - 1 };

        self.level = levels[(current + step) % levels.len()];
    }
}

#[derive(Clone, Copy)]
pub(super) enum Notice {
    Cancelled,
    Failed(AssistantError),
    NoEvidence,
}

impl fmt::Display for Notice {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => formatter.write_str("Request cancelled."),
            Self::Failed(error) => error.fmt(formatter),
            Self::NoEvidence => {
                formatter.write_str("Evidence limit. This PDF has no extractable text.")
            }
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum RequestKind {
    Explain,
    Question,
}

struct PendingReply {
    paper_id: PaperId,
    kind: RequestKind,
    question: String,
    supplied_pages: Vec<usize>,
    job: JoinHandle<()>,
    result: Receiver<Result<Answer, AssistantError>>,
}

impl Drop for PendingReply {
    fn drop(&mut self) {
        // Each request owns its receiver. Cancelled work can never deliver to its replacement.
        self.job.abort();
    }
}
