mod queue;

use std::fs::{self, File};
use std::io::{self, BufReader};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tempfile::NamedTempFile;

use crate::library::{Library, SavedPaper};
use crate::paper::PaperId;

pub use queue::{
    MoveDirection, QueueCommand, QueueOutcome, QueueUndo, QueuedPaper, ReadingQueue, StartedPaper,
};

const STATE_FILE: &str = "research.json";
const UNLINK_JOURNAL: &str = "pending-library-unlink.json";

pub struct ResearchStore {
    library: Library,
    directory: PathBuf,
}

#[derive(Debug)]
pub struct QueueUpdate {
    pub queue: ReadingQueue,
    pub outcome: QueueOutcome,
}

#[derive(Default, Deserialize, Serialize)]
struct ResearchState {
    queue: ReadingQueue,
}

impl ResearchStore {
    pub fn new(library_directory: PathBuf) -> Self {
        let directory = library_directory.join("workspace");

        Self {
            library: Library::new(library_directory),
            directory,
        }
    }

    pub fn load_queue(&self) -> io::Result<ReadingQueue> {
        // An untouched profile has no state to recover and needs no lock file.
        if !self.directory.try_exists()? {
            return Ok(ReadingQueue::default());
        }

        let _lock = self.library.lock_writes()?;

        Ok(self.read_and_recover()?.queue)
    }

    pub fn apply_queue(&self, command: QueueCommand) -> io::Result<QueueUpdate> {
        if matches!(command, QueueCommand::Opened { .. }) && !self.directory.try_exists()? {
            return Ok(QueueUpdate {
                queue: ReadingQueue::default(),
                outcome: QueueOutcome::Unchanged,
            });
        }

        self.apply_queue_with(|| command)
    }

    pub(super) fn apply_queue_with(
        &self,
        make_command: impl FnOnce() -> QueueCommand,
    ) -> io::Result<QueueUpdate> {
        let _lock = self.library.lock_writes()?;
        let mut state = self.read_and_recover()?;
        let command = make_command();

        if let QueueCommand::Add { id, .. } = &command {
            self.require_saved(id)?;
        }

        let outcome = state.queue.apply(command);
        if matches!(
            outcome,
            QueueOutcome::Changed | QueueOutcome::UndoAvailable(_)
        ) {
            self.write_state(&state)?;
        }

        Ok(QueueUpdate {
            queue: state.queue,
            outcome,
        })
    }

    pub fn unlink_saved(&self, id: &PaperId) -> io::Result<ReadingQueue> {
        let _lock = self.library.lock_writes()?;
        let mut state = self.read_and_recover()?;

        fs::create_dir_all(&self.directory)?;
        let journal = self.directory.join(UNLINK_JOURNAL);
        let removed = self.library.stage_unlink(id, &journal)?;
        self.finish_unlink(&mut state, id, removed)?;

        Ok(state.queue)
    }

    fn require_saved(&self, id: &PaperId) -> io::Result<()> {
        if self.library.is_saved(id)? {
            return Ok(());
        }

        Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("Save {id} before adding it to the reading queue"),
        ))
    }

    // Hold the library lock through recovery, membership checks and replacement.
    fn read_and_recover(&self) -> io::Result<ResearchState> {
        let mut state = read_optional_json(&self.directory.join(STATE_FILE))?.unwrap_or_default();
        let pending: Option<SavedPaper> = read_optional_json(&self.directory.join(UNLINK_JOURNAL))?;

        if let Some(record) = pending {
            // The moved record proves the unlink happened. A later save may have
            // created a new library record, which must survive this cleanup.
            self.finish_unlink(&mut state, &record.paper.id, true)?;
        }

        Ok(state)
    }

    fn finish_unlink(
        &self,
        state: &mut ResearchState,
        id: &PaperId,
        library_record_removed: bool,
    ) -> io::Result<()> {
        if state.queue.unlink(id, library_record_removed) {
            self.write_state(state)?;
        }

        if library_record_removed {
            fs::remove_file(self.directory.join(UNLINK_JOURNAL))?;
        }

        Ok(())
    }

    fn write_state(&self, state: &ResearchState) -> io::Result<()> {
        fs::create_dir_all(&self.directory)?;
        let mut staged = NamedTempFile::new_in(&self.directory)?;

        serde_json::to_writer(staged.as_file_mut(), state)?;
        staged.as_file().sync_all()?;
        staged.persist(self.directory.join(STATE_FILE))?;

        Ok(())
    }
}

fn read_optional_json<T: DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    match File::open(path) {
        Ok(file) => Ok(Some(serde_json::from_reader(BufReader::new(file))?)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}
