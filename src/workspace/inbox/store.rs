use std::{
    fs::{self, File, TryLockError},
    io::{self, BufWriter, Write},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use tempfile::NamedTempFile;

use crate::workspace::discovery::favorites::{Membership, read_membership};

use super::InboxState;

const INBOX_LOCK_WAIT: Duration = Duration::from_millis(250);
const INBOX_LOCK_RETRY_INTERVAL: Duration = Duration::from_millis(10);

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
        match fs::read(self.workspace.join("inbox.json")) {
            Ok(json) => Ok(serde_json::from_slice(&json)?),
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
        self.update_locked(|state| {
            let membership = read_membership(&self.workspace)?;
            Ok(apply(state, &membership))
        })
    }

    pub fn update<T>(
        &self,
        apply: impl FnOnce(&mut InboxState) -> T,
    ) -> io::Result<(InboxState, T)> {
        self.update_locked(|state| Ok(apply(state)))
    }

    fn update_locked<T>(
        &self,
        apply: impl FnOnce(&mut InboxState) -> io::Result<T>,
    ) -> io::Result<(InboxState, T)> {
        with_inbox_write_lock(&self.workspace, || {
            // Read the latest state so independent updates can merge.
            let mut state = self.load()?;
            let result = apply(&mut state)?;

            let staged = NamedTempFile::new_in(&self.workspace)?;
            // Flush the JSON buffer before syncing and replacing the on-disk snapshot.
            let mut writer = BufWriter::new(staged.as_file());
            serde_json::to_writer(&mut writer, &state)?;
            writer.flush()?;
            drop(writer);

            staged.as_file().sync_all()?;
            staged.persist(self.workspace.join("inbox.json"))?;

            Ok((state, result))
        })
    }
}

// Favorites writes take this lock too, so membership stays stable through a coverage commit.
pub(in crate::workspace) fn with_inbox_write_lock<T>(
    workspace: &Path,
    write: impl FnOnce() -> io::Result<T>,
) -> io::Result<T> {
    fs::create_dir_all(workspace)?;
    let lock = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(workspace.join("inbox.lock"))?;
    acquire_inbox_write_lock(&lock)?;

    let result = write();
    // A child can briefly hold the descriptor after this operation finishes.
    let _ = lock.unlock();
    result
}

fn acquire_inbox_write_lock(lock: &File) -> io::Result<()> {
    // Workers can wait for a normal commit, but shutdown also joins these workers.
    let deadline = Instant::now() + INBOX_LOCK_WAIT;
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(()),
            Err(TryLockError::WouldBlock) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "Inbox is busy. Try again.",
                    ));
                }

                thread::sleep(remaining.min(INBOX_LOCK_RETRY_INTERVAL));
            }
            Err(TryLockError::Error(error)) => return Err(error),
        }
    }
}
