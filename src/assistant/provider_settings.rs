use std::fs::{self, File, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use secrecy::SecretString;

use super::AnswerProgress;
use super::commands::Command;
use super::prompt::AssistantPrompt;
use super::provider::{Answer, AssistantError, Codex};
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
        progress: AnswerProgress,
    ) -> Result<Answer, AssistantError> {
        let path = path.as_deref();
        check_profile(path, &profile)?;
        let admit_request = || lock_current_profile(path, &profile);

        match profile.provider {
            Provider::Codex => {
                self.codex
                    .clone()
                    .with_model(profile.model.clone())
                    .request(prompt, Some(&progress), admit_request)
                    .await
            }
            Provider::OpenAi | Provider::Anthropic => {
                let key = self.request_key(&profile, path).await?;

                self.api
                    .answer(&profile, &key, prompt, progress, admit_request)
                    .await
            }
            Provider::Disconnected => Err(AssistantError::ProviderDisconnected),
        }
    }

    pub(super) async fn active_models(
        &self,
        profile: Profile,
        path: Option<PathBuf>,
    ) -> Result<Vec<String>, AssistantError> {
        let path = path.as_deref();
        check_profile(path, &profile)?;
        let key = self.request_key(&profile, path).await?;

        self.api
            .models(profile.provider, &key, || {
                lock_current_profile(path, &profile)
            })
            .await
    }

    async fn request_key(
        &self,
        profile: &Profile,
        path: Option<&Path>,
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
        let path = path.to_owned();

        tokio::task::spawn_blocking(move || {
            // Read preferences and the associated key together. Another window can replace both.
            let _lock = lock_profile(&path)?;
            if key_update_pending(&path)? {
                return Err(AssistantError::InterruptedKeyUpdate);
            }
            check_profile(Some(&path), &expected)?;

            let key = store
                .get(expected.provider)?
                .ok_or(AssistantError::MissingApiKey)?;
            validate_key(&key)?;

            Ok(key)
        })
        .await
        .map_err(|_| AssistantError::CredentialStore)?
    }
}

fn lock_current_profile(
    path: Option<&Path>,
    expected: &Profile,
) -> Result<Option<File>, AssistantError> {
    let lock = path.map(lock_profile).transpose()?;
    check_profile(path, expected)?;

    Ok(lock)
}

pub(super) fn check_profile(path: Option<&Path>, expected: &Profile) -> Result<(), AssistantError> {
    if let Some(path) = path
        && Profile::load(path).as_ref() != Ok(expected)
    {
        return Err(AssistantError::ProviderPreferencesChanged);
    }

    Ok(())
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
    match lock.try_lock() {
        Ok(()) => Ok(lock),
        Err(TryLockError::WouldBlock) => Err(AssistantError::ProviderPreferencesBusy),
        Err(TryLockError::Error(_)) => Err(AssistantError::ProviderPreferences),
    }
}
