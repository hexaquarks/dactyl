use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fmt;
use std::future::{Future, ready};
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent};
use lru::LruCache;
use ratatui::{Frame, layout::Rect};
use tokio::runtime::{Builder, Runtime};
use tokio::sync::oneshot::{self, Receiver, error::TryRecvError};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use unicode_segmentation::GraphemeCursor;

use crate::paper::PaperId;

use super::AnswerProgress;
use super::answer_progress::preview_markdown;
use super::commands::{Command, Suggestions};
use super::panel::partial_reply_has_body;
use super::prompt::{
    Action, AssistantPrompt, ExplanationLevel, MAX_QUESTION_BYTES, PaperEvidence, Turn,
    build_prompt,
};
use super::provider::{AssistantError, AssistantTransport, render_answer};
use super::provider_login::{LoginPoll, ProviderDialog};
use super::provider_profile::Provider;
use super::provider_settings::{ProviderSettings, check_profile};

const MAX_CACHED_FINDINGS: NonZeroUsize = NonZeroUsize::new(16).unwrap();
const MAX_IDLE_COMMAND_BYTES: usize = 32;
const THINKING_FRAME_INTERVAL: Duration = Duration::from_millis(150);

/// Updates produced by a paper's request. Only a finalized turn belongs in saved conversation history.
#[derive(Debug, PartialEq, Eq)]
pub enum ReplyUpdate {
    /// Replaces the current in-progress Markdown for this paper.
    Partial {
        paper_id: PaperId,
        markdown: String,
    },
    Finalized {
        paper_id: PaperId,
        provider: Provider,
        turn: crate::conversation_storage::CompletedTurn,
    },
    Cancelled {
        paper_id: PaperId,
    },
    Failed {
        paper_id: PaperId,
        error: AssistantError,
    },
}

// The serialized Findings input includes the edition, title and exact evidence sent.
// Replacing an abstract with PDF excerpts must always trigger a fresh answer.
type FindingsCache = Arc<Mutex<LruCache<String, RenderedAnswer>>>;

#[derive(Default)]
pub struct Assistant {
    findings_cache: Option<FindingsCache>,
    active_paper: Option<PaperId>,
    pub(super) citations: RefCell<super::citations::Citations>,
    conversations: HashMap<PaperId, Conversation>,
    pending: Option<PendingReply>,
    reply_updates: Vec<ReplyUpdate>,
    runtime: Option<Runtime>,
    transport: Option<Arc<dyn AssistantTransport>>,
    providers: ProviderSettings,
    pub(super) suggestions: Suggestions,
    idle_command: String,
    provider_dialog: Option<ProviderDialog>,
}

impl Assistant {
    pub fn new(transport: impl AssistantTransport) -> Self {
        Self {
            transport: Some(Arc::new(transport)),
            ..Self::default()
        }
    }

    pub(crate) fn with_profile(path: PathBuf) -> Self {
        Self {
            providers: ProviderSettings::load(path),
            ..Self::default()
        }
    }

    pub(crate) fn set_transport(&mut self, transport: impl AssistantTransport) {
        self.findings_cache = None;
        self.transport = Some(Arc::new(transport));
    }

    pub fn model_label(&self) -> &str {
        match &self.providers.profile {
            Ok(profile) if profile.provider == Provider::Disconnected => "Not connected",
            Ok(profile) => super::provider_api::model_label(&profile.model),
            Err(_) => "Provider preferences unavailable",
        }
    }

    pub fn select_paper(&mut self, paper: Option<&PaperId>) {
        if self.active_paper.as_ref() == paper {
            return;
        }

        self.cancel();
        self.active_paper = paper.cloned();
        self.citations.take();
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
            (arrow @ (KeyCode::Left | KeyCode::Right), KeyModifiers::SHIFT) => {
                self.edit(|conversation| conversation.cycle_level(arrow == KeyCode::Right));
            }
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
            (KeyCode::Up, KeyModifiers::NONE) => self.scroll_chat(false),
            (KeyCode::Down, KeyModifiers::NONE) => self.scroll_chat(true),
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

    pub(crate) fn paste_into_draft(&mut self, text: &str) {
        self.clear_citation_focus();
        self.edit(|conversation| conversation.insert_paste(text));
    }

    pub(crate) fn provider_dialog_open(&self) -> bool {
        self.provider_dialog.is_some()
    }

    pub(crate) fn model_picker_open(&self) -> bool {
        self.provider_dialog
            .as_ref()
            .is_some_and(ProviderDialog::picking_model)
    }

    pub(crate) fn saving_model(&self) -> bool {
        self.provider_dialog
            .as_ref()
            .is_some_and(ProviderDialog::saving_model)
    }

    pub(crate) fn accepts_provider_paste(&self) -> bool {
        self.provider_dialog
            .as_ref()
            .is_some_and(ProviderDialog::accepts_key_paste)
    }

    pub(crate) fn handle_provider_dialog(&mut self, event: Event) -> bool {
        let Some(dialog) = self.provider_dialog.as_mut() else {
            return false;
        };
        let Some(runtime) = &self.runtime else {
            self.provider_dialog = None;
            return true;
        };
        if dialog.handle(event, &self.providers, runtime) {
            self.provider_dialog = None;
        }

        true
    }

    pub(crate) fn hover_provider_actions(&self, frame: &mut Frame, hover: &crate::theme::Hover) {
        if let Some(dialog) = &self.provider_dialog {
            dialog.hover_actions(frame, hover);
        }
    }

    pub(crate) fn draw_provider_dialog(&self, frame: &mut Frame, chat: Rect) {
        if let Some(dialog) = &self.provider_dialog {
            let level = self.conversation().and_then(|chat| chat.selected_level);
            dialog.draw(frame, chat, self.model_label(), level);
        }
    }

    pub(crate) fn draw_command_suggestions(&self, frame: &mut Frame, chat: Rect) {
        if chat.is_empty() || self.idle_command.is_empty() || self.is_pending() {
            return;
        }

        let mut menu = chat;
        menu.height -= 1;
        let input = Rect::new(chat.x, menu.bottom(), chat.width, 1);
        let draft = format!(" › {}", self.idle_command);
        frame.render_widget(
            ratatui::text::Line::styled(draft, crate::theme::text()),
            input,
        );

        self.suggestions.draw(frame, menu, &self.idle_command, 1);
    }

    pub(crate) fn handle_command_mouse(&mut self, mouse: MouseEvent) -> bool {
        if !self.command_suggestions_open() {
            return false;
        }

        let draft = self.command_draft().to_owned();
        self.suggestions.mouse(mouse, &draft)
    }

    pub(crate) fn cancel_list_drag(&mut self) {
        self.suggestions.cancel_drag();
        if let Some(dialog) = &mut self.provider_dialog {
            dialog.cancel_drag();
        }
    }

    pub(crate) fn command_suggestions_open(&self) -> bool {
        !self.is_pending() && self.suggestions.open(self.command_draft())
    }

    fn command_draft(&self) -> &str {
        self.conversation()
            .map_or(self.idle_command.as_str(), |conversation| {
                conversation.draft.as_str()
            })
    }

    fn handle_command(&mut self, key: KeyEvent) -> bool {
        let code = match (key.code, key.modifiers) {
            (KeyCode::Char('n'), KeyModifiers::CONTROL) => KeyCode::Down,
            (KeyCode::Char('p'), KeyModifiers::CONTROL) => KeyCode::Up,
            (code, KeyModifiers::NONE) => code,
            _ => return false,
        };

        let draft = self.command_draft();
        let is_command = !draft.contains('\n') && draft.trim_start().starts_with('/');
        let menu_open = self.suggestions.open(draft);

        match code {
            KeyCode::Up | KeyCode::Down if menu_open => {
                let draft = draft.to_owned();
                self.suggestions.advance(&draft, code == KeyCode::Down);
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
                let dialog = self.open_provider_dialog(command);
                self.provider_dialog = Some(dialog);
            }
            _ => return false,
        }

        true
    }

    fn open_provider_dialog(&mut self, command: Option<Command>) -> ProviderDialog {
        let Some(command) = command else {
            return ProviderDialog::message("Unknown command. Use /login, /logout, or /model.");
        };
        if let Err(error) = self.ensure_runtime() {
            return ProviderDialog::message(error.to_string());
        }
        if command == Command::Login {
            if self.providers.refresh() {
                self.reset_provider_history();
            }
        } else if !self.providers.is_current() {
            return ProviderDialog::message(AssistantError::ProviderPreferencesChanged.to_string());
        }

        let runtime = self
            .runtime
            .as_ref()
            .expect("provider runtime was initialized");
        ProviderDialog::open(command, &self.providers, runtime)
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

    pub(super) fn pending_answer(&self) -> Option<&str> {
        self.pending.as_ref()?.reply.preview()
    }

    pub(super) fn pending_reply(&self) -> Option<&PendingReply> {
        self.pending.as_ref()
    }

    pub(crate) fn advance_progress(&mut self, now: Instant) -> bool {
        self.pending
            .as_mut()
            .is_some_and(|pending| pending.reply.advance_progress(now))
    }

    pub(super) fn is_question_pending(&self) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|pending| pending.kind == RequestKind::Question)
    }

    /// Advance provider tasks and report whether the assistant needs to redraw.
    pub fn poll(&mut self) -> bool {
        self.poll_with_reply_updates(|_| {})
    }

    /// Advance provider tasks and deliver reply updates in order.
    pub fn poll_with_reply_updates(&mut self, mut on_update: impl FnMut(ReplyUpdate)) -> bool {
        let profile_changed = self.poll_provider_dialog();
        self.poll_reply();

        let reply_changed = !self.reply_updates.is_empty();
        for update in self.reply_updates.drain(..) {
            on_update(update);
        }

        profile_changed || reply_changed
    }

    fn poll_provider_dialog(&mut self) -> bool {
        let (Some(dialog), Some(runtime)) = (self.provider_dialog.as_mut(), self.runtime.as_ref())
        else {
            return false;
        };
        match dialog.poll(&mut self.providers, runtime) {
            LoginPoll::Idle => false,
            LoginPoll::Redraw => true,
            LoginPoll::ModelSelected => {
                self.findings_cache = None;
                self.provider_dialog = None;
                true
            }
            LoginPoll::ConnectionChanged => {
                self.reset_provider_history();
                true
            }
        }
    }

    fn reset_provider_history(&mut self) {
        self.findings_cache = None;

        // Keep completed turns readable while excluding them from a new account's requests.
        for conversation in self.conversations.values_mut() {
            conversation.history_start = conversation.turns.len();
        }
    }

    fn poll_reply(&mut self) {
        let Some(pending) = &mut self.pending else {
            return;
        };
        let Some(outcome) = pending.reply.poll_result() else {
            if let Some(markdown) = pending.reply.poll_preview() {
                self.reply_updates.push(ReplyUpdate::Partial {
                    paper_id: pending.paper_id.clone(),
                    markdown: markdown.to_owned(),
                });
            }
            return;
        };
        let pending = self
            .pending
            .take()
            .expect("the active request just completed");
        let conversation = self
            .conversations
            .get_mut(&pending.paper_id)
            .expect("request has a conversation");

        let paper_id = pending.paper_id.clone();
        let update = match outcome {
            Ok((answer, cited_pages)) => {
                let turn = Turn {
                    question: pending.question.clone(),
                    answer,
                    cited_pages,
                };
                conversation.turns.push(turn.clone());
                if !pending.scrolled {
                    conversation.scroll.set(None);
                }

                if pending.kind == RequestKind::Question {
                    conversation.draft.clear();
                    conversation.caret = 0;
                }

                ReplyUpdate::Finalized {
                    paper_id,
                    provider: pending.provider,
                    turn,
                }
            }
            Err(error) => {
                conversation.notice = Some(Notice::Failed(error));
                ReplyUpdate::Failed { paper_id, error }
            }
        };
        self.reply_updates.push(update);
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
            self.reply_updates.push(ReplyUpdate::Cancelled {
                paper_id: pending.paper_id.clone(),
            });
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

    pub(crate) fn citation_paper(&self) -> Option<&PaperId> {
        self.active_paper.as_ref()
    }

    pub(super) fn set_chat_scroll(&mut self, offset: u16) {
        if let Some(pending) = &mut self.pending {
            pending.scrolled = true;
        }

        if let Some(conversation) = self.conversation() {
            conversation.scroll.set(Some(offset));
        }
    }

    pub(crate) fn scroll_chat(&mut self, down: bool) {
        self.clear_citation_focus();
        if let Some(conversation) = self.conversation() {
            let offset = conversation.scroll.get().unwrap_or_default();
            let offset = if down {
                offset
                    .saturating_add(1)
                    .min(conversation.scroll_limit.get())
            } else {
                offset.saturating_sub(1)
            };

            self.set_chat_scroll(offset);
        }
    }

    fn request(&mut self, paper: PaperEvidence<'_>, kind: RequestKind) {
        if self.is_pending() {
            return;
        }

        let allows_history = match &self.transport {
            Some(transport) => transport.allows_history(),
            None => match &self.providers.profile {
                Ok(profile) if profile.provider == Provider::Codex => {
                    self.providers.backends.codex.allows_history()
                }
                _ => true,
            },
        };
        let Some(conversation) = self.conversation_mut() else {
            return;
        };
        let draft = &conversation.draft;
        let action = match kind {
            RequestKind::Explain => Action::Explain,
            RequestKind::Question if draft.trim().is_empty() => return,
            RequestKind::Question => Action::Question(draft),
        };
        let level = conversation.selected_level.unwrap_or_default();

        conversation.notice = None;
        let history = if allows_history {
            &conversation.turns[conversation.history_start..]
        } else {
            &[]
        };
        let Some(prompt) = build_prompt(paper, level, action, history) else {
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
            Err(error) => {
                conversation.notice = Some(Notice::Failed(error));
                self.reply_updates.push(ReplyUpdate::Failed {
                    paper_id: paper.id.clone(),
                    error,
                });
            }
        }
    }

    fn start(
        &mut self,
        paper_id: &PaperId,
        kind: RequestKind,
        question: String,
        prompt: AssistantPrompt,
    ) -> Result<(), AssistantError> {
        let provider = self
            .providers
            .profile
            .as_ref()
            .map_or(Provider::Codex, |profile| profile.provider);
        let supplied_page_count = prompt.supplied_pages.len();
        let reply = self.start_answer(ready(Ok(prompt)), None)?;

        self.pending = Some(PendingReply {
            paper_id: paper_id.clone(),
            provider,
            kind,
            question,
            supplied_page_count,
            reply,
            scrolled: false,
        });

        Ok(())
    }

    pub(super) fn start_findings(
        &mut self,
        prepare: impl Future<Output = Result<AssistantPrompt, AssistantError>> + Send + 'static,
    ) -> Result<AnswerJob, AssistantError> {
        let cache = self
            .findings_cache
            .get_or_insert_with(|| Arc::new(Mutex::new(LruCache::new(MAX_CACHED_FINDINGS))));
        let cache = Arc::clone(cache);

        self.start_answer(prepare, Some(cache))
    }

    fn start_answer(
        &mut self,
        prepare: impl Future<Output = Result<AssistantPrompt, AssistantError>> + Send + 'static,
        findings_cache: Option<FindingsCache>,
    ) -> Result<AnswerJob, AssistantError> {
        let started_at = Instant::now();
        self.ensure_runtime()?;

        let runtime = self
            .runtime
            .as_ref()
            .expect("request runtime was initialized");
        let transport = self.transport.clone();
        let backends = self.providers.backends.clone();
        let profile = self.providers.profile.clone();
        let path = self.providers.path.clone();
        let (sender, result) = oneshot::channel();
        let (progress, streaming) = AnswerProgress::channel();

        let job = runtime.spawn(async move {
            let reply = async {
                let prompt = prepare.await?;

                if let Some(cache) = &findings_cache
                    && let Some(reply) = cache.lock().unwrap().get(&prompt.input).cloned()
                {
                    check_profile(path.as_deref(), &profile?)?;
                    return Ok(CompletedAnswer {
                        rendered: reply,
                        cache_entry: None,
                    });
                }

                let answer = match transport {
                    Some(transport) => transport.answer_streaming(&prompt, progress).await,
                    None => backends.answer(profile?, &prompt, path, progress).await,
                }?;

                let rendered = render_answer(answer, &prompt.supplied_pages, prompt.kind)?;

                Ok(CompletedAnswer {
                    rendered,
                    cache_entry: findings_cache.map(|cache| (cache, prompt.input)),
                })
            }
            .await;
            let _ = sender.send(reply);
        });

        Ok(AnswerJob {
            job,
            result,
            streaming: Some(streaming),
            markdown: String::new(),
            started_at,
            elapsed: Duration::ZERO,
            thinking: true,
        })
    }

    fn ensure_runtime(&mut self) -> Result<(), AssistantError> {
        if self.runtime.is_none() {
            self.runtime = Some(
                Builder::new_multi_thread()
                    .worker_threads(1)
                    .enable_all()
                    .build()
                    .map_err(|_| AssistantError::Unavailable)?,
            );
        }

        Ok(())
    }

    pub(super) fn conversation_mut(&mut self) -> Option<&mut Conversation> {
        let id = self.active_paper.as_ref()?;

        self.conversations.get_mut(id)
    }
}

#[derive(Default)]
pub(super) struct Conversation {
    pub selected_level: Option<ExplanationLevel>,
    pub draft: String,
    pub caret: usize,
    pub draft_top_row: Cell<usize>,
    pub scroll: Cell<Option<u16>>,
    pub scroll_limit: Cell<u16>,
    turns: Vec<Turn>,
    history_start: usize,
    notice: Option<Notice>,
}

impl Conversation {
    fn insert_paste(&mut self, text: &str) {
        let available_bytes = MAX_QUESTION_BYTES - self.draft.len();
        let mut insertion = String::new();
        let mut characters = text.chars().peekable();

        while let Some(character) = characters.next() {
            let character = match character {
                // Terminals can send pasted line breaks as CR, LF, or CRLF.
                '\r' => {
                    characters.next_if_eq(&'\n');
                    '\n'
                }
                '\n' | '\t' => character,
                character if character.is_control() => continue,
                character => character,
            };

            if insertion.len() + character.len_utf8() > available_bytes {
                return;
            }

            insertion.push(character);
        }

        self.draft.insert_str(self.caret, &insertion);
        self.caret += insertion.len();
    }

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
        let current_level = self.selected_level.unwrap_or_default();
        let current = levels
            .iter()
            .position(|level| *level == current_level)
            .expect("known explanation level");
        let step = if next { 1 } else { levels.len() - 1 };

        self.selected_level = Some(levels[(current + step) % levels.len()]);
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

pub(super) struct PendingReply {
    paper_id: PaperId,
    provider: Provider,
    kind: RequestKind,
    question: String,
    pub(super) supplied_page_count: usize,
    pub(super) reply: AnswerJob,
    scrolled: bool,
}

type RenderedAnswer = (String, Vec<usize>);

struct CompletedAnswer {
    rendered: RenderedAnswer,
    cache_entry: Option<(FindingsCache, String)>,
}

pub(super) struct AnswerJob {
    job: JoinHandle<()>,
    result: Receiver<Result<CompletedAnswer, AssistantError>>,
    streaming: Option<watch::Receiver<String>>,
    markdown: String,
    started_at: Instant,
    elapsed: Duration,
    thinking: bool,
}

impl AnswerJob {
    pub(super) fn preview(&self) -> Option<&str> {
        (!self.markdown.is_empty()).then_some(self.markdown.as_str())
    }

    pub(super) fn thinking_step(&self) -> Option<u128> {
        self.thinking
            .then(|| self.elapsed.as_millis() / THINKING_FRAME_INTERVAL.as_millis())
    }

    pub(super) fn elapsed_seconds(&self) -> u64 {
        self.elapsed.as_secs()
    }

    pub(super) fn advance_progress(&mut self, now: Instant) -> bool {
        let previous_step = self.thinking_step();
        let previous_seconds = self.elapsed_seconds();

        self.elapsed = now.saturating_duration_since(self.started_at);

        previous_step != self.thinking_step() || previous_seconds != self.elapsed_seconds()
    }

    pub(super) fn poll_result(&mut self) -> Option<Result<RenderedAnswer, AssistantError>> {
        let completed = match self.result.try_recv() {
            Ok(Ok(completed)) => completed,
            Ok(Err(error)) => return Some(Err(error)),
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Closed) => return Some(Err(AssistantError::Unavailable)),
        };

        // Stop or a selection change can discard a finished job before the UI polls it.
        if let Some((cache, input)) = completed.cache_entry {
            cache.lock().unwrap().put(input, completed.rendered.clone());
        }

        Some(Ok(completed.rendered))
    }

    pub(super) fn poll_preview(&mut self) -> Option<&str> {
        let streaming = self.streaming.as_mut()?;
        let changed = streaming.has_changed();
        if matches!(changed, Ok(false)) {
            return None;
        }

        let markdown = preview_markdown(&streaming.borrow_and_update());
        if changed.is_err() {
            // A closed watch channel can still contain one unread snapshot.
            self.streaming = None;
        }

        if markdown == self.markdown {
            return None;
        }

        // A provider can replace its preview. Once readable text appeared, keep streaming.
        if self.thinking && partial_reply_has_body(&markdown) {
            self.thinking = false;
        }
        self.markdown = markdown;
        Some(&self.markdown)
    }
}

impl Drop for AnswerJob {
    fn drop(&mut self) {
        // Each request owns its receiver. Cancelled work can never deliver to its replacement.
        self.job.abort();
    }
}

#[cfg(test)]
#[path = "provider_login_tests.rs"]
mod provider_login_tests;

mod saved_chat;
