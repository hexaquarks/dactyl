use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::Arc;

use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use uuid::Uuid;

use super::provider::{AssistantError, DEFAULT_CODEX_MODEL};

const MAX_PROFILE_BYTES: u64 = 16 * 1024;
const MAX_MODEL_BYTES: usize = 100;
pub(super) const MAX_API_KEY_BYTES: usize = 4096;
const KEYCHAIN_SERVICE: &str = "dactyl.llm";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Provider {
    Codex,
    OpenAi,
    Anthropic,
    Disconnected,
}

impl Provider {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Codex => "ChatGPT / Codex",
            Self::OpenAi => "OpenAI API",
            Self::Anthropic => "Anthropic API",
            Self::Disconnected => "Not connected",
        }
    }

    pub(super) fn key_variable(self) -> Option<&'static str> {
        match self {
            Self::OpenAi => Some("OPENAI_API_KEY"),
            Self::Anthropic => Some("ANTHROPIC_API_KEY"),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum KeySource {
    Saved,
    Environment,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Profile {
    pub(super) provider: Provider,
    pub(super) model: String,
    pub(super) key_source: KeySource,
    // Reconnecting a saved key invalidates the preferences snapshot held by another window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) credential_revision: Option<Uuid>,
}

impl Default for Profile {
    fn default() -> Self {
        Self::new(Provider::Codex, DEFAULT_CODEX_MODEL)
    }
}

impl Profile {
    pub(super) fn new(provider: Provider, model: &str) -> Self {
        Self {
            provider,
            model: model.into(),
            key_source: KeySource::Saved,
            credential_revision: None,
        }
    }

    pub(super) fn load(path: &Path) -> Result<Self, AssistantError> {
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(_) => return Err(AssistantError::ProviderPreferences),
        };
        let mut bytes = Vec::new();
        file.take(MAX_PROFILE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| AssistantError::ProviderPreferences)?;

        if bytes.len() as u64 > MAX_PROFILE_BYTES {
            return Err(AssistantError::ProviderPreferences);
        }
        let profile: Self =
            serde_json::from_slice(&bytes).map_err(|_| AssistantError::ProviderPreferences)?;
        if !profile.valid() {
            return Err(AssistantError::ProviderPreferences);
        }

        Ok(profile)
    }

    pub(super) fn stage(&self, path: &Path) -> Result<NamedTempFile, AssistantError> {
        if !self.valid() {
            return Err(AssistantError::ProviderPreferences);
        }

        let directory = path.parent().ok_or(AssistantError::ProviderPreferences)?;
        fs::create_dir_all(directory).map_err(|_| AssistantError::ProviderPreferences)?;
        let mut staging =
            NamedTempFile::new_in(directory).map_err(|_| AssistantError::ProviderPreferences)?;

        serde_json::to_writer(&mut staging, self)
            .map_err(|_| AssistantError::ProviderPreferences)?;
        staging
            .flush()
            .map_err(|_| AssistantError::ProviderPreferences)?;
        staging
            .as_file()
            .sync_all()
            .map_err(|_| AssistantError::ProviderPreferences)?;

        Ok(staging)
    }

    fn valid(&self) -> bool {
        if self.provider == Provider::Disconnected {
            return self.model.is_empty();
        }

        !self.model.is_empty()
            && self.model.len() <= MAX_MODEL_BYTES
            && self
                .model
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-._".contains(&byte))
    }
}

pub(super) trait SecretStore: Send + Sync {
    fn get(&self, provider: Provider) -> Result<Option<SecretString>, AssistantError>;
    fn set(&self, provider: Provider, key: &SecretString) -> Result<(), AssistantError>;
    fn delete(&self, provider: Provider) -> Result<(), AssistantError>;
}

pub(super) struct Keychain {
    namespace: String,
}

impl Keychain {
    pub(super) fn new(profile_path: Option<&Path>) -> Self {
        let namespace = profile_path.map_or_else(
            || "default".into(),
            |path| {
                blake3::hash(path.as_os_str().as_encoded_bytes())
                    .to_hex()
                    .to_string()
            },
        );

        Self { namespace }
    }

    fn entry(&self, provider: Provider) -> Result<keyring::Entry, AssistantError> {
        let variable = provider
            .key_variable()
            .ok_or(AssistantError::ProviderCredentials)?;
        let account = format!("{variable}:{}", self.namespace);

        keyring::Entry::new(KEYCHAIN_SERVICE, &account).map_err(|_| AssistantError::CredentialStore)
    }
}

impl SecretStore for Keychain {
    fn get(&self, provider: Provider) -> Result<Option<SecretString>, AssistantError> {
        without_keychain_dialogs(|| match self.entry(provider)?.get_password() {
            Ok(key) => Ok(Some(key.into())),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(_) => Err(AssistantError::CredentialStore),
        })
    }

    fn set(&self, provider: Provider, key: &SecretString) -> Result<(), AssistantError> {
        validate_key(key)?;
        without_keychain_dialogs(|| {
            self.entry(provider)?
                .set_password(key.expose_secret())
                .map_err(|_| AssistantError::CredentialStore)
        })
    }

    fn delete(&self, provider: Provider) -> Result<(), AssistantError> {
        without_keychain_dialogs(|| match self.entry(provider)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(_) => Err(AssistantError::CredentialStore),
        })
    }
}

fn without_keychain_dialogs<T>(
    operation: impl FnOnce() -> Result<T, AssistantError>,
) -> Result<T, AssistantError> {
    #[cfg(target_os = "macos")]
    let (_access, _interaction) = {
        use security_framework::os::macos::keychain::SecKeychain;

        // macOS's interaction setting is shared. Restore it before another operation starts.
        static ACCESS: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let access = ACCESS.lock().map_err(|_| AssistantError::CredentialStore)?;
        let allowed =
            SecKeychain::user_interaction_allowed().map_err(|_| AssistantError::CredentialStore)?;
        let interaction = if allowed {
            Some(
                SecKeychain::disable_user_interaction()
                    .map_err(|_| AssistantError::CredentialStore)?,
            )
        } else {
            None
        };

        (access, interaction)
    };

    operation()
}

pub(super) fn validate_key(key: &SecretString) -> Result<(), AssistantError> {
    let key = key.expose_secret();
    if key.is_empty()
        || key.len() > MAX_API_KEY_BYTES
        || !key.bytes().all(|byte| byte.is_ascii_graphic())
    {
        return Err(AssistantError::ProviderCredentials);
    }

    Ok(())
}

pub(super) async fn resolve_key(
    provider: Provider,
    source: KeySource,
    store: Arc<dyn SecretStore>,
    read_environment: fn(&str) -> Option<String>,
) -> Result<SecretString, AssistantError> {
    let variable = provider
        .key_variable()
        .ok_or(AssistantError::ProviderCredentials)?;
    let key = match source {
        KeySource::Environment => read_environment(variable).map(SecretString::from),
        KeySource::Saved => tokio::task::spawn_blocking(move || store.get(provider))
            .await
            .map_err(|_| AssistantError::CredentialStore)??,
    }
    .ok_or(AssistantError::MissingApiKey)?;
    validate_key(&key)?;

    Ok(key)
}
