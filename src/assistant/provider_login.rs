use std::cell::{Cell, RefCell};
use std::future::Future;
use std::sync::Arc;

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Position, Rect};
use secrecy::SecretString;
use tokio::runtime::Runtime;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

use crate::scrollbar::{ListScroll, Scroll, clamp_selection};

use super::commands::Command;
use super::provider::AssistantError;
use super::provider_api::{codex_models, model_label};
use super::provider_profile::{
    KeySource, MAX_API_KEY_BYTES, Profile, Provider, resolve_key, validate_key,
};
use super::provider_settings::{ProviderSettings, save_connection};

#[path = "provider_login_view.rs"]
mod view;

const PROVIDERS: &[&str] = &["OpenAI / ChatGPT", "Anthropic / Claude"];

#[derive(Clone, Copy, Eq, PartialEq)]
enum Method {
    CodexBrowser,
    CodexExisting,
    NewKey,
    SavedKey,
    Environment,
}

const OPENAI_METHODS: &[Method] = &[
    Method::CodexBrowser,
    Method::NewKey,
    Method::SavedKey,
    Method::Environment,
    Method::CodexExisting,
];
const ANTHROPIC_METHODS: &[Method] = &[Method::NewKey, Method::SavedKey, Method::Environment];

impl Method {
    fn label(self, provider: Provider) -> &'static str {
        match self {
            Self::CodexBrowser => "Sign in with ChatGPT (opens browser via Codex)",
            Self::CodexExisting => "Use the existing Codex login",
            Self::NewKey => "Sign in with a new API key",
            Self::SavedKey => "Use the saved API key",
            Self::Environment if provider == Provider::OpenAi => {
                "Use OPENAI_API_KEY from the environment"
            }
            Self::Environment => "Use ANTHROPIC_API_KEY from the environment",
        }
    }

    fn source(self) -> KeySource {
        match self {
            Self::Environment => KeySource::Environment,
            _ => KeySource::Saved,
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Step {
    ChooseProvider,
    ChooseMethod,
    EnterKey,
    ConnectingCodex,
    LoadingModels,
    ChooseModel,
    Saving,
    Message,
}

pub(super) struct ProviderDialog {
    command: Command,
    step: Step,
    provider: Provider,
    method: Method,
    key: Zeroizing<String>,
    key_rejected: bool,
    models: Vec<String>,
    selected: usize,
    body: Cell<Rect>,
    scroll: RefCell<ListScroll>,
    message: String,
    job: Option<LoginJob>,
}

impl ProviderDialog {
    pub(super) fn open(command: Command, settings: &ProviderSettings, runtime: &Runtime) -> Self {
        let mut dialog = Self {
            command,
            ..Self::new()
        };
        match command {
            Command::Login => {}
            Command::Model => dialog.open_models(settings, runtime),
            Command::Logout => {
                let profile = Profile::new(Provider::Disconnected, "");
                dialog.save(profile, settings, runtime);
            }
        }

        dialog
    }

    fn new() -> Self {
        Self {
            command: Command::Login,
            step: Step::ChooseProvider,
            provider: Provider::OpenAi,
            method: Method::SavedKey,
            key: Zeroizing::new(String::new()),
            key_rejected: false,
            models: Vec::new(),
            selected: 0,
            body: Cell::default(),
            scroll: RefCell::default(),
            message: String::new(),
            job: None,
        }
    }

    pub(super) fn message(message: impl Into<String>) -> Self {
        Self {
            step: Step::Message,
            message: message.into(),
            ..Self::new()
        }
    }

    pub(super) fn cancel_drag(&mut self) {
        self.scroll.get_mut().cancel_drag();
    }

    pub(super) fn accepts_key_paste(&self) -> bool {
        self.step == Step::EnterKey
    }

    pub(super) fn picking_model(&self) -> bool {
        matches!(self.step, Step::ChooseModel | Step::LoadingModels) || self.saving_model()
    }

    pub(super) fn saving_model(&self) -> bool {
        self.command == Command::Model && self.step == Step::Saving
    }

    fn open_models(&mut self, settings: &ProviderSettings, runtime: &Runtime) {
        let profile = match &settings.profile {
            Ok(profile) if profile.provider != Provider::Disconnected => profile,
            Ok(_) => {
                *self = Self::message(AssistantError::ProviderDisconnected.to_string());
                return;
            }
            Err(error) => {
                *self = Self::message(error.to_string());
                return;
            }
        };
        self.provider = profile.provider;
        self.method = match profile.key_source {
            KeySource::Saved => Method::SavedKey,
            KeySource::Environment => Method::Environment,
        };

        if self.provider == Provider::Codex {
            self.choose_models(codex_models(), settings);
        } else {
            self.start_models(settings, runtime);
        }
    }

    /// Return true when the dialog should close.
    pub(super) fn handle(
        &mut self,
        event: Event,
        settings: &ProviderSettings,
        runtime: &Runtime,
    ) -> bool {
        // A confirmed save can update disk and the credential store together. Let it finish.
        if self.step == Step::Saving {
            return false;
        }

        match event {
            Event::Paste(text) => {
                let text = Zeroizing::new(text);
                if self.accepts_key_paste() {
                    self.paste_key(text.trim());
                }

                false
            }
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                self.handle_key(key, settings, runtime)
            }
            Event::Mouse(mouse) => self.handle_mouse(mouse, settings, runtime),
            _ => false,
        }
    }

    fn handle_mouse(
        &mut self,
        mouse: MouseEvent,
        settings: &ProviderSettings,
        runtime: &Runtime,
    ) -> bool {
        if self.scroll.get_mut().wheel(mouse) {
            let list = self.choice_area(self.body.get());
            let window = self.choice_window(list, self.choices().len());
            self.selected = clamp_selection(self.selected, &window);
            return false;
        }
        if let Some(update) = self.scroll.get_mut().mouse(mouse) {
            if let Scroll::To(window) = update {
                self.selected = clamp_selection(self.selected, &window);
            }
            return false;
        }

        if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
            return false;
        }

        let body = self.body.get();
        let position = Position::new(mouse.column, mouse.row);
        if self.step == Step::Message {
            return self.close_button(body).contains(position);
        }

        let area = self.choice_area(body);
        if !area.contains(position) {
            return false;
        }

        let window = self.choice_window(area, self.choices().len());
        let selection = window.start + usize::from(mouse.row - area.y);
        if !window.contains(&selection) {
            return false;
        }

        self.selected = selection;
        self.activate(settings, runtime)
    }

    fn handle_key(
        &mut self,
        key: KeyEvent,
        settings: &ProviderSettings,
        runtime: &Runtime,
    ) -> bool {
        self.scroll.get_mut().cancel_drag();
        if key.code == KeyCode::Esc
            || (key.code == KeyCode::Char('c') && key.modifiers == KeyModifiers::CONTROL)
        {
            return true;
        }
        if key.code == KeyCode::Enter && key.kind == KeyEventKind::Press {
            return self.activate(settings, runtime);
        }

        if self.step == Step::EnterKey {
            self.edit_key(key);
        } else {
            let choosing = matches!(
                self.step,
                Step::ChooseProvider | Step::ChooseMethod | Step::ChooseModel
            );

            match (key.code, key.modifiers) {
                (KeyCode::Up | KeyCode::Char('k') | KeyCode::BackTab, _) => self.advance(false),
                (KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab, _) => self.advance(true),
                (KeyCode::Char('p'), KeyModifiers::CONTROL) if choosing => self.advance(false),
                (KeyCode::Char('n'), KeyModifiers::CONTROL) if choosing => self.advance(true),
                _ => {}
            }
        }

        false
    }

    fn edit_key(&mut self, key: KeyEvent) {
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return;
        }

        match key.code {
            KeyCode::Backspace => {
                self.key.pop();
                self.key_rejected = false;
            }
            KeyCode::Char(character) if !self.key_rejected => {
                if self.key.len() == MAX_API_KEY_BYTES {
                    self.reject_key("The API key is too long. Press Backspace to start again.");
                    return;
                }
                if !character.is_ascii_graphic() {
                    self.reject_key("Enter an API key without spaces or line breaks.");
                    return;
                }
                self.key.push(character);
            }
            _ => return,
        }
        self.message.clear();
    }

    fn paste_key(&mut self, key: &str) {
        if key.len() > MAX_API_KEY_BYTES {
            self.reject_key("The API key is too long.");
            return;
        }
        if key.is_empty() || !key.bytes().all(|byte| byte.is_ascii_graphic()) {
            self.reject_key("Enter an API key without spaces or line breaks.");
            return;
        }

        self.key.zeroize();
        self.key.push_str(key);
        self.key_rejected = false;
        self.message.clear();
    }

    fn reject_key(&mut self, message: &str) {
        self.key.zeroize();
        self.key_rejected = true;
        self.message = message.into();
    }

    fn methods(&self) -> &[Method] {
        if self.provider == Provider::Anthropic {
            ANTHROPIC_METHODS
        } else {
            OPENAI_METHODS
        }
    }

    fn choices(&self) -> Vec<&str> {
        match self.step {
            Step::ChooseProvider => PROVIDERS.to_vec(),
            Step::ChooseMethod => self
                .methods()
                .iter()
                .map(|method| method.label(self.provider))
                .collect(),
            Step::ChooseModel => self.models.iter().map(|id| model_label(id)).collect(),
            _ => Vec::new(),
        }
    }

    fn advance(&mut self, down: bool) {
        self.scroll.get_mut().reveal_selection();
        self.selected = if down {
            (self.selected + 1).min(self.choices().len().saturating_sub(1))
        } else {
            self.selected.saturating_sub(1)
        };
    }

    fn activate(&mut self, settings: &ProviderSettings, runtime: &Runtime) -> bool {
        *self.scroll.get_mut() = ListScroll::default();

        match self.step {
            Step::ChooseProvider => {
                self.provider = if self.selected == 0 {
                    Provider::OpenAi
                } else {
                    Provider::Anthropic
                };
                self.selected = 0;
                self.step = Step::ChooseMethod;
            }
            Step::ChooseMethod => self.activate_method(settings, runtime),
            Step::EnterKey if !self.key_rejected => self.start_models(settings, runtime),
            Step::ChooseModel => self.select_model(settings, runtime),
            Step::Message => return true,
            _ => {}
        }

        false
    }

    fn activate_method(&mut self, settings: &ProviderSettings, runtime: &Runtime) {
        self.method = self.methods()[self.selected];
        self.message.clear();

        match self.method {
            Method::CodexBrowser | Method::CodexExisting => {
                let codex = settings.backends.codex.clone();
                let browser = self.method == Method::CodexBrowser;
                self.job = Some(LoginJob::spawn(runtime, async move {
                    codex.connect(browser).await?;
                    Ok(Outcome::CodexVerified)
                }));
                self.step = Step::ConnectingCodex;
            }
            Method::NewKey => self.step = Step::EnterKey,
            Method::SavedKey | Method::Environment => self.start_models(settings, runtime),
        }
    }

    fn start_models(&mut self, settings: &ProviderSettings, runtime: &Runtime) {
        self.message.clear();
        self.step = Step::LoadingModels;
        let backends = settings.backends.clone();

        if self.command == Command::Model {
            let profile = settings.profile.clone();
            let path = settings.path.clone();
            self.job = Some(LoginJob::spawn(runtime, async move {
                let models = backends.active_models(profile?, path).await?;
                Ok(Outcome::Models(models))
            }));
            return;
        }

        let provider = self.provider;
        let source = self.method.source();
        let entered =
            (self.method == Method::NewKey).then(|| SecretString::from(self.key.to_string()));

        self.job = Some(LoginJob::spawn(runtime, async move {
            let key = match entered {
                Some(key) => {
                    validate_key(&key)?;
                    key
                }
                None => resolve_key(provider, source, backends.store, backends.environment).await?,
            };
            let models = backends.api.models(provider, &key, || Ok(None)).await?;

            Ok(Outcome::Models(models))
        }));
    }

    fn choose_models(&mut self, models: Vec<String>, settings: &ProviderSettings) {
        self.selected = settings
            .profile
            .as_ref()
            .ok()
            .filter(|profile| profile.provider == self.provider)
            .and_then(|profile| models.iter().position(|model| *model == profile.model))
            .unwrap_or(0);
        self.models = models;
        self.step = Step::ChooseModel;
    }

    fn select_model(&mut self, settings: &ProviderSettings, runtime: &Runtime) {
        let Some(model) = self.models.get(self.selected) else {
            self.start_models(settings, runtime);
            return;
        };
        let mut profile = Profile::new(self.provider, model);
        profile.key_source = self.method.source();

        self.save(profile, settings, runtime);
    }

    fn save(&mut self, mut profile: Profile, settings: &ProviderSettings, runtime: &Runtime) {
        let previous = settings.profile.clone();
        profile.credential_revision = match self.command {
            Command::Login => Some(Uuid::new_v4()),
            Command::Model => previous
                .as_ref()
                .ok()
                .and_then(|active| active.credential_revision),
            Command::Logout => None,
        };

        let path = settings.path.clone();
        let store = Arc::clone(&settings.backends.store);
        let command = self.command;
        let entered =
            (self.method == Method::NewKey).then(|| SecretString::from(self.key.to_string()));

        self.job = Some(LoginJob::spawn(runtime, async move {
            tokio::task::spawn_blocking(move || {
                let warning = save_connection(
                    path.as_deref(),
                    previous,
                    &profile,
                    entered.as_ref(),
                    command,
                    store.as_ref(),
                )?;

                Ok(Outcome::ProfileSaved(profile, warning))
            })
            .await
            .map_err(|_| AssistantError::ProviderPreferences)?
        }));
        self.step = Step::Saving;
    }

    pub(super) fn poll(&mut self, settings: &mut ProviderSettings, runtime: &Runtime) -> LoginPoll {
        let Some(job) = &mut self.job else {
            return LoginPoll::Idle;
        };
        let result = match job.receiver.try_recv() {
            Ok(result) => result,
            Err(oneshot::error::TryRecvError::Empty) => return LoginPoll::Idle,
            Err(oneshot::error::TryRecvError::Closed) => Err(AssistantError::Unavailable),
        };
        self.job = None;

        match result {
            Ok(Outcome::Models(models)) => self.choose_models(models, settings),
            Ok(Outcome::CodexVerified) => {
                let profile = match &settings.profile {
                    Ok(active) if active.provider == Provider::Codex => active.clone(),
                    _ => Profile::default(),
                };

                self.save(profile, settings, runtime);
            }
            Ok(Outcome::ProfileSaved(profile, warning)) => {
                self.key.zeroize();
                if self.command == Command::Model {
                    settings.profile = Ok(profile);
                    return LoginPoll::ModelSelected;
                }

                self.message = connection_message(&profile, warning);
                settings.profile = Ok(profile);
                self.step = Step::Message;
                return LoginPoll::ConnectionChanged;
            }
            Err(error) => self.recover(error),
        }

        LoginPoll::Redraw
    }

    fn recover(&mut self, error: AssistantError) {
        self.message = error.to_string();
        self.step = match self.step {
            Step::ConnectingCodex => Step::ChooseMethod,
            Step::LoadingModels if self.method == Method::NewKey => Step::EnterKey,
            Step::LoadingModels
                if self.method == Method::SavedKey
                    && self.command == Command::Login
                    && error == AssistantError::MissingApiKey =>
            {
                self.method = Method::NewKey;
                self.message = "No API key is saved. Enter a key to load models.".into();
                Step::EnterKey
            }
            Step::LoadingModels => {
                self.models.clear();
                Step::ChooseModel
            }
            Step::Saving if !self.models.is_empty() => Step::ChooseModel,
            _ => Step::Message,
        };
    }
}

fn connection_message(profile: &Profile, warning: Option<AssistantError>) -> String {
    if let Some(error) = warning {
        return format!("Provider preferences saved. {error}");
    }
    if profile.provider == Provider::Disconnected {
        return "Disconnected from the provider.".into();
    }

    format!(
        "Connected to {} with {}.",
        profile.provider.label(),
        model_label(&profile.model)
    )
}

enum Outcome {
    CodexVerified,
    Models(Vec<String>),
    ProfileSaved(Profile, Option<AssistantError>),
}

pub(super) enum LoginPoll {
    Idle,
    Redraw,
    ModelSelected,
    ConnectionChanged,
}

struct LoginJob {
    task: JoinHandle<()>,
    receiver: oneshot::Receiver<Result<Outcome, AssistantError>>,
}

impl LoginJob {
    fn spawn(
        runtime: &Runtime,
        request: impl Future<Output = Result<Outcome, AssistantError>> + Send + 'static,
    ) -> Self {
        let (sender, receiver) = oneshot::channel();
        let task = runtime.spawn(async move {
            let outcome = request.await;
            let _ = sender.send(outcome);
        });

        Self { task, receiver }
    }
}

impl Drop for LoginJob {
    fn drop(&mut self) {
        self.task.abort();
    }
}
