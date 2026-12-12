mod queue;

use std::fs::{self, File};
use std::io::{self, BufReader};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tempfile::NamedTempFile;

use super::questions::QuestionMutation;
use crate::library::{Library, ReadingPosition, SaveOutcome, SavedPaper};
use crate::paper::{Paper, PaperId};
use crate::projects::{ProjectCommand, ProjectId, ProjectMemberships, Projects};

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

#[derive(Debug)]
pub struct ProjectUpdate {
    pub id: ProjectId,
    pub projects: Projects,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SavedMemberships {
    pub projects: ProjectMemberships,
    pub queued: bool,
    pub finished: bool,
}

impl SavedMemberships {
    pub(super) fn count(id: &PaperId, projects: &Projects, queue: &ReadingQueue) -> Self {
        let queued = queue.reading().iter().any(|entry| entry.id == *id)
            || queue.up_next().iter().any(|entry| entry.id == *id);
        Self {
            projects: projects.memberships(id),
            queued,
            finished: queue.is_finished(id),
        }
    }
}

#[derive(Default, Deserialize, Serialize)]
struct ResearchState {
    queue: ReadingQueue,
    #[serde(default)]
    projects: Projects,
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

    pub fn load_projects(&self) -> io::Result<Projects> {
        if !self.directory.try_exists()? {
            return Ok(Projects::default());
        }

        let _lock = self.library.lock_writes()?;

        Ok(self.read_and_recover()?.projects)
    }

    pub(super) fn write_for_active_project<T>(
        &self,
        project: ProjectId,
        write: impl FnOnce() -> io::Result<T>,
    ) -> io::Result<T> {
        let _lock = self.library.try_lock_writes()?;
        let state = self.read_and_recover()?;
        if !state
            .projects
            .get(project)
            .is_some_and(|record| !record.is_archived())
        {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "This project is no longer available",
            ));
        }

        write()
    }

    pub fn apply_project(&self, command: ProjectCommand) -> io::Result<ProjectUpdate> {
        let _lock = self.library.lock_writes()?;

        self.apply_project_locked(command, None, |_| {})
    }

    pub(super) fn try_apply_project_with_source(
        &self,
        command: ProjectCommand,
        source: Option<(Paper, ReadingPosition)>,
        on_saved: impl FnOnce(SaveOutcome),
    ) -> io::Result<ProjectUpdate> {
        // A busy library leaves the form available for an explicit retry.
        let _lock = self.library.try_lock_writes()?;

        self.apply_project_locked(command, source, on_saved)
    }

    fn apply_project_locked(
        &self,
        command: ProjectCommand,
        source: Option<(Paper, ReadingPosition)>,
        on_saved: impl FnOnce(SaveOutcome),
    ) -> io::Result<ProjectUpdate> {
        let mut state = self.read_and_recover()?;
        let source_id = source.as_ref().map(|(paper, _)| &paper.id);
        if source_id.is_some_and(|id| !command.saved_editions().contains(id)) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Source edition is not selected",
            ));
        }
        for id in command.saved_editions() {
            if Some(id) != source_id && !self.library.is_saved(id)? {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("{id} is no longer saved. Refresh and select an edition."),
                ));
            }
        }

        // Validate against the latest project state before saving unsaved source metadata.
        let id = state.projects.apply(command).map_err(io::Error::other)?;
        if let Some((paper, position)) = source {
            on_saved(self.library.ensure_saved_locked(paper, position)?);
        }
        self.write_state(&state)?;

        Ok(ProjectUpdate {
            id,
            projects: state.projects,
        })
    }

    pub fn apply_question(
        &self,
        mutation: QuestionMutation<ProjectId>,
    ) -> io::Result<ProjectUpdate> {
        let _lock = self.library.lock_writes()?;
        self.apply_question_locked(mutation)
    }

    pub(super) fn try_apply_question(
        &self,
        mutation: QuestionMutation<ProjectId>,
    ) -> io::Result<ProjectUpdate> {
        let _lock = self.library.try_lock_writes()?;

        self.apply_question_locked(mutation)
    }

    fn apply_question_locked(
        &self,
        mutation: QuestionMutation<ProjectId>,
    ) -> io::Result<ProjectUpdate> {
        let mut state = self.read_and_recover()?;
        let (id, changed) = state.projects.apply_question(&mutation)?;

        if changed {
            self.write_state(&state)?;
        }

        Ok(ProjectUpdate {
            id,
            projects: state.projects,
        })
    }

    pub fn unlink_saved(&self, id: &PaperId) -> io::Result<ReadingQueue> {
        self.unlink_saved_with_counts(id, None)
    }

    pub fn unlink_saved_if_current(
        &self,
        id: &PaperId,
        expected: SavedMemberships,
    ) -> io::Result<ReadingQueue> {
        self.unlink_saved_with_counts(id, Some(expected))
    }

    fn unlink_saved_with_counts(
        &self,
        id: &PaperId,
        expected: Option<SavedMemberships>,
    ) -> io::Result<ReadingQueue> {
        let _lock = self.library.lock_writes()?;
        let mut state = self.read_and_recover()?;
        if let Some(expected) = expected
            && expected != SavedMemberships::count(id, &state.projects, &state.queue)
        {
            return Err(io::Error::other(
                "Memberships changed. Review removal again.",
            ));
        }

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
            format!("Bookmark {id} before adding it to the reading queue"),
        ))
    }

    // Hold the library lock through recovery, membership checks and replacement.
    fn read_and_recover(&self) -> io::Result<ResearchState> {
        let mut state: ResearchState =
            read_optional_json(&self.directory.join(STATE_FILE))?.unwrap_or_default();
        state
            .projects
            .validate()
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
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
        let queue_changed = state.queue.unlink(id, library_record_removed);
        let projects_changed = state.projects.remove_saved_edition(id);
        if queue_changed || projects_changed {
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
