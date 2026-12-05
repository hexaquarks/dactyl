use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

use tempfile::NamedTempFile;

use crate::workspace::discovery::favorites::{Membership, read_membership, with_membership};

use super::InboxState;

pub struct InboxStore {
    workspace: PathBuf,
}

impl InboxStore {
    pub fn new(library: &Path) -> Self {
        Self {
            workspace: library.join("workspace"),
        }
    }

    pub fn load(&self) -> io::Result<InboxState> {
        match File::open(self.workspace.join("inbox.json")) {
            Ok(file) => Ok(serde_json::from_reader(file)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(InboxState::default()),
            Err(error) => Err(error),
        }
    }

    pub(super) fn load_with_following(
        &self,
        sync: impl FnOnce(&mut InboxState, &Membership),
    ) -> io::Result<InboxState> {
        let mut state = self.load()?;

        // The Favorites writer can finish after the last inbox poll on quit. Reconcile
        // its snapshot with the cached inbox, and validate it again under lock on commit.
        if let Ok(membership) = read_membership(&self.workspace) {
            sync(&mut state, &membership);
        }

        Ok(state)
    }

    pub(super) fn update_with_following<T>(
        &self,
        apply: impl FnOnce(&mut InboxState, &Membership) -> T,
    ) -> io::Result<(InboxState, T)> {
        // Keep the membership stable until rows and coverage have committed.
        with_membership(&self.workspace, |membership| {
            self.update(|state| apply(state, &membership))
        })
    }

    pub fn update<T>(
        &self,
        apply: impl FnOnce(&mut InboxState) -> T,
    ) -> io::Result<(InboxState, T)> {
        fs::create_dir_all(&self.workspace)?;
        let lock = File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.workspace.join("inbox.lock"))?;
        lock.try_lock()?;

        let result = self.write_locked(apply);
        // Release the lock explicitly if a child inherited the descriptor before exec.
        let _ = lock.unlock();
        result
    }

    fn write_locked<T>(
        &self,
        apply: impl FnOnce(&mut InboxState) -> T,
    ) -> io::Result<(InboxState, T)> {
        // Each operation starts with the latest disk state so independent updates can merge.
        let mut state = self.load()?;
        let result = apply(&mut state);

        let mut staged = NamedTempFile::new_in(&self.workspace)?;
        serde_json::to_writer(staged.as_file_mut(), &state)?;
        staged.as_file().sync_all()?;
        staged.persist(self.workspace.join("inbox.json"))?;

        Ok((state, result))
    }
}
