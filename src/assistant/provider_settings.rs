use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use secrecy::SecretString;

use super::commands::Command;
use super::prompt::AssistantPrompt;
use super::provider::{Answer, AssistantError, AssistantTransport, Codex};
use super::provider_api::ApiProviders;
use super::provider_profile::{
    KeySource, Keychain, Profile, Provider, SecretStore, resolve_key, validate_key,
};

#[derive(Clone)]
pub(super) struct ProviderBackends {
    pub(super) codex: Codex,
    pub(super) api: ApiProviders,
    pub(super) store: Arc<dyn SecretStore>,
    pub(super) environment: fn(&str) -> Option<String>,
}

impl Default for ProviderBackends {
    fn default() -> Self {
        Self {
            codex: Codex::default(),
            api: ApiProviders::default(),
            store: Arc::new(Keychain::new(None)),
            environment: |name| std::env::var(name).ok(),
        }
    }
}

impl ProviderBackends {
    pub(super) async fn answer(
        &self,
        profile: Profile,
        prompt: &AssistantPrompt,
        path: Option<PathBuf>,
    ) -> Result<Answer, AssistantError> {
        match profile.provider {
            Provider::Codex => {
                self.codex
                    .clone()
                    .with_model(profile.model)
                    .answer(prompt)
                    .await
            }
            Provider::OpenAi | Provider::Anthropic => {
                let key = self.request_key(&profile, path).await?;
                self.api.answer(&profile, &key, prompt).await
            }
            Provider::Disconnected => Err(AssistantError::ProviderDisconnected),
        }
    }

    async fn request_key(
        &self,
        profile: &Profile,
        path: Option<PathBuf>,
    ) -> Result<SecretString, AssistantError> {
        let store = Arc::clone(&self.store);
        let Some(path) = path.filter(|_| profile.key_source == KeySource::Saved) else {
            return resolve_key(
                profile.provider,
                profile.key_source,
                store,
                self.environment,
            )
            .await;
        };
        let expected = profile.clone();

        tokio::task::spawn_blocking(move || {
            // Read preferences and the associated key together. Another window can replace both.
            let _lock = lock_profile(&path)?;
            if key_update_pending(&path)? {
                return Err(AssistantError::InterruptedKeyUpdate);
            }
            let provider = expected.provider;
            if Profile::load(&path) != Ok(expected) {
                return Err(AssistantError::ProviderPreferencesChanged);
            }

            let key = store.get(provider)?.ok_or(AssistantError::MissingApiKey)?;
            validate_key(&key)?;

            Ok(key)
        })
        .await
        .map_err(|_| AssistantError::CredentialStore)?
    }
}

pub(super) struct ProviderSettings {
    pub(super) profile: Result<Profile, AssistantError>,
    pub(super) path: Option<PathBuf>,
    pub(super) backends: ProviderBackends,
}

impl Default for ProviderSettings {
    fn default() -> Self {
        Self {
            profile: Ok(Profile::default()),
            path: None,
            backends: ProviderBackends::default(),
        }
    }
}

impl ProviderSettings {
    pub(super) fn load(path: PathBuf) -> Self {
        let backends = ProviderBackends {
            store: Arc::new(Keychain::new(Some(&path))),
            ..ProviderBackends::default()
        };

        Self {
            profile: Profile::load(&path),
            path: Some(path),
            backends,
        }
    }

    pub(super) fn refresh(&mut self) -> bool {
        let Some(path) = &self.path else {
            return false;
        };
        let latest = Profile::load(path);
        let changed = latest != self.profile;
        self.profile = latest;

        changed
    }

    pub(super) fn is_current(&self) -> bool {
        self.path
            .as_ref()
            .is_none_or(|path| Profile::load(path) == self.profile)
    }
}

pub(super) fn save_connection(
    path: Option<&Path>,
    previous: Result<Profile, AssistantError>,
    profile: &Profile,
    new_key: Option<&SecretString>,
    command: Command,
    store: &dyn SecretStore,
) -> Result<Option<AssistantError>, AssistantError> {
    let _lock = path.map(lock_profile).transpose()?;
    if let Some(path) = path
        && Profile::load(path) != previous
    {
        return Err(AssistantError::ProviderPreferencesChanged);
    }
    let interrupted = path.map(key_update_pending).transpose()?.unwrap_or(false);
    if command == Command::Model && interrupted {
        return Err(AssistantError::InterruptedKeyUpdate);
    }

    let staged = path.map(|path| profile.stage(path)).transpose()?;
    let mut previous_key = None;
    if let Some(key) = new_key {
        previous_key = store.get(profile.provider)?;
        // The keychain and preferences are separate stores. A crash between their writes
        // must not let a window submit its existing chat with the replacement key.
        if let Some(path) = path {
            File::create(key_update_path(path))
                .and_then(|marker| marker.sync_all())
                .map_err(|_| AssistantError::ProviderPreferences)?;
        }
        store.set(profile.provider, key)?;
    }

    if let Some((file, path)) = staged.zip(path)
        && file.persist(path).is_err()
    {
        // Restore the key if the preferences cannot be replaced.
        if new_key.is_some() {
            match previous_key {
                Some(key) => store.set(profile.provider, &key)?,
                None => store.delete(profile.provider)?,
            }
            if !interrupted {
                clear_key_update(path)?;
            }
        }

        return Err(AssistantError::ProviderPreferences);
    }

    let cleanup_error = match command {
        Command::Login => path.and_then(|path| clear_key_update(path).err()),
        Command::Logout => previous
            .ok()
            .and_then(|old| delete_saved_key(&old, store).err()),
        Command::Model => None,
    };

    Ok(cleanup_error)
}

fn key_update_path(profile: &Path) -> PathBuf {
    profile.with_file_name("provider-key-update")
}

fn key_update_pending(profile: &Path) -> Result<bool, AssistantError> {
    key_update_path(profile)
        .try_exists()
        .map_err(|_| AssistantError::ProviderPreferences)
}

fn clear_key_update(profile: &Path) -> Result<(), AssistantError> {
    match fs::remove_file(key_update_path(profile)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(AssistantError::InterruptedKeyUpdate),
    }
}

fn delete_saved_key(profile: &Profile, store: &dyn SecretStore) -> Result<(), AssistantError> {
    if profile.provider.key_variable().is_some() && profile.key_source == KeySource::Saved {
        store.delete(profile.provider)?;
    }

    Ok(())
}

fn lock_profile(path: &Path) -> Result<File, AssistantError> {
    let directory = path.parent().ok_or(AssistantError::ProviderPreferences)?;
    fs::create_dir_all(directory).map_err(|_| AssistantError::ProviderPreferences)?;
    let lock = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.join("provider.lock"))
        .map_err(|_| AssistantError::ProviderPreferences)?;
    lock.lock()
        .map_err(|_| AssistantError::ProviderPreferences)?;

    Ok(lock)
}
