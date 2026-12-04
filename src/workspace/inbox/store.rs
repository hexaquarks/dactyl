use std::{
    collections::BTreeSet,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

use tempfile::NamedTempFile;

use crate::workspace::discovery::favorites::{FAVORITES_FILE, read_codes};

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

    pub(super) fn followed_subjects(&self) -> io::Result<BTreeSet<String>> {
        read_codes(&self.workspace.join(FAVORITES_FILE))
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
