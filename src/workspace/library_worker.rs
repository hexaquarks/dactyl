use std::io;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};

use super::questions::{QuestionMutation, QuestionWriteError};
use super::research::ProjectUpdate;
use crate::conversation_storage::{CompletedTurn, ConversationStorage};
use crate::library::{
    Library, ReadingPosition, ReadingProgress, SaveOutcome, SavedPaper, SavedPapers,
};
use crate::paper::{Paper, PaperId};
use crate::paper_notes::NoteSummary;
use crate::pdf::PdfCache;
use crate::projects::{ProjectCommand, ProjectId, Projects};
use uuid::Uuid;

use super::library::browser::Bookmark;
use super::projects::ProjectWrite;
use super::queue_worker::{QueueJob, QueuePdfChecks, QueueReply};
use super::research::{ResearchStore, SavedMemberships};
use super::workspace_state::{self, PaneSizes, WorkspaceSave};

pub(super) struct LibraryWorker {
    pub(super) pane_save: WorkspaceSave<PaneSizes>,
    pub(super) saved_list: WorkspaceSave<Option<Bookmark>>,
    pub requests: Sender<Request>,
    pub replies: Receiver<Reply>,
    thread: Option<JoinHandle<()>>,
}

pub(super) enum Request {
    Load,
    NoteSummaries,
    Notes(Sender<super::all_notes::Catalog>),
    LoadProjects,
    WriteProject(ProjectWrite),
    WriteQuestion(QuestionMutation<ProjectId>),
    Save {
        paper: Paper,
        /// None creates membership while preserving an existing position.
        position: Option<ReadingPosition>,
    },
    EnsureSavedAt(Paper, ReadingPosition),
    Remove(PaperId, SavedMemberships),
    CheckCachedPdf(PaperId, PathBuf),
    RecordPage {
        id: PaperId,
        page: usize,
        page_count: usize,
    },
    UpdatePosition(PaperId, ReadingPosition),
    AdvancePosition(SavedPaper, ReadingPosition),
    LoadChat(PaperId, usize),
    CheckpointChat(PaperId, Vec<CompletedTurn>),
    SavePaneSizes(PaneSizes),
    SaveSavedList(Option<Bookmark>),
    Queue(QueueJob),
    Stop,
}

pub(super) enum Reply {
    NoteSummaries(io::Result<std::collections::HashMap<PaperId, NoteSummary>>),
    Loaded(io::Result<SavedPapers>),
    Project(ProjectReply),
    PaneSizesSaved(io::Result<()>),
    SavedListWritten,
    Saved(PaperId, io::Result<SaveOutcome>),
    CachedPdfChecked(PaperId, bool),
    Queue(Box<QueueReply>),
    Removed(PaperId),
    RemovalFailed(PaperId, io::Error, io::Result<SavedPapers>),
    Missing(PaperId),
    ProgressUpdated(PaperId, io::Result<Option<ReadingProgress>>),
    PositionUpdated(PaperId, io::Result<()>),
    PositionAdvanced(PaperId, SavedPaper),
    ChatLoaded(PaperId, io::Result<Vec<CompletedTurn>>),
    ChatCheckpointed(PaperId, io::Result<usize>),
}

pub(super) enum ProjectReply {
    Loaded(io::Result<Projects>),
    Written(Result<(Projects, String), ProjectWriteFailure>),
    QuestionWritten(io::Result<ProjectUpdate>),
    QuestionConflict { question: Uuid, projects: Projects },
}

pub(super) struct ProjectWriteFailure {
    pub(super) error: io::Error,
    pub(super) saved_source: bool,
}

impl LibraryWorker {
    pub(super) fn start(
        library: Library,
        chats: ConversationStorage,
        sizes_path: PathBuf,
        sizes: PaneSizes,
        cache: PdfCache,
    ) -> io::Result<Self> {
        let list_path = library
            .directory()
            .join("workspace")
            .join("saved-list.json");
        let saved_list = WorkspaceSave::new(workspace_state::load(&list_path));
        let (requests, work) = mpsc::channel();
        let (results, replies) = mpsc::channel();
        let files = WorkerFiles {
            sizes_path,
            list_path,
        };
        let thread = thread::Builder::new()
            .name("saved-paper-library".into())
            .spawn(move || run(library, chats, files, cache, work, results))?;

        Ok(Self {
            pane_save: WorkspaceSave::new(sizes),
            saved_list,
            requests,
            replies,
            thread: Some(thread),
        })
    }

    pub(super) fn submit_pane_sizes(&mut self) {
        if let Some(sizes) = self.pane_save.take() {
            let _ = self.requests.send(Request::SavePaneSizes(sizes));
        }
    }

    pub(super) fn submit_saved_list(&mut self) {
        if let Some(bookmark) = self.saved_list.take() {
            let _ = self.requests.send(Request::SaveSavedList(bookmark));
        }
    }
}

impl Drop for LibraryWorker {
    fn drop(&mut self) {
        // Finish the last resize even when the user quits before the save delay expires.
        self.submit_pane_sizes();
        self.submit_saved_list();

        let _ = self.requests.send(Request::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct WorkerFiles {
    sizes_path: PathBuf,
    list_path: PathBuf,
}

fn run(
    library: Library,
    chats: ConversationStorage,
    files: WorkerFiles,
    cache: PdfCache,
    requests: Receiver<Request>,
    replies: Sender<Reply>,
) {
    let research = ResearchStore::new(library.directory().to_path_buf());
    let notes =
        crate::paper_notes::PaperNotes::with_profile(library.directory(), cache.directory());
    let mut queue_pdf_checks = QueuePdfChecks::default();
    let mut unsaved_sizes = None;
    let mut unsaved_list = None;

    for request in requests {
        let reply = match request {
            Request::Load => Reply::Loaded(library.load()),
            Request::NoteSummaries => Reply::NoteSummaries(notes.summaries()),
            Request::Notes(results) => {
                let catalog =
                    super::all_notes::Catalog::load(library.directory(), &notes, &research);
                let _ = results.send(catalog);
                continue;
            }
            Request::LoadProjects => Reply::Project(ProjectReply::Loaded(research.load_projects())),
            Request::WriteQuestion(mutation) => Reply::Project(write_question(&research, mutation)),
            Request::WriteProject(write) => {
                let result = apply_project(write, &research, &replies);
                Reply::Project(ProjectReply::Written(result))
            }
            Request::Save { paper, position } => {
                let id = paper.id.clone();
                let result = match position {
                    Some(position) => library.save_with_status(paper, position),
                    None => library.ensure_saved_at(paper, ReadingPosition::default()),
                };

                Reply::Saved(id, result)
            }
            Request::EnsureSavedAt(paper, initial_position) => {
                let id = paper.id.clone();
                Reply::Saved(id, library.ensure_saved_at(paper, initial_position))
            }
            Request::Remove(id, expected) => {
                let reply = match research.unlink_saved_if_current(&id, expected) {
                    Ok(_) => Reply::Removed(id),
                    Err(error) => Reply::RemovalFailed(id, error, library.load()),
                };
                let _ = replies.send(reply);
                let _ = replies.send(queue_reply(
                    QueueJob::Refresh,
                    &library,
                    &research,
                    &cache,
                    &mut queue_pdf_checks,
                ));
                Reply::Project(ProjectReply::Loaded(research.load_projects()))
            }
            Request::Queue(job) => {
                queue_reply(job, &library, &research, &cache, &mut queue_pdf_checks)
            }
            Request::CheckCachedPdf(id, path) => Reply::CachedPdfChecked(id, path.is_file()),
            Request::RecordPage {
                id,
                page,
                page_count,
            } => {
                let result = library.record_page(&id, page, page_count);
                Reply::ProgressUpdated(id, result)
            }
            Request::UpdatePosition(id, position) => {
                match library.update_position_if_saved(&id, position) {
                    Ok(false) => Reply::Missing(id),
                    result => Reply::PositionUpdated(id, result.map(|_| ())),
                }
            }
            Request::AdvancePosition(expected, position) => {
                let id = expected.paper.id.clone();
                match library.advance_position_from(&expected, position) {
                    Ok(Some(record)) => Reply::PositionAdvanced(id, record),
                    Ok(None) => Reply::Missing(id),
                    Err(error) => Reply::PositionUpdated(id, Err(error)),
                }
            }
            Request::LoadChat(id, page_count) => {
                let result = chats.load_for_pdf(&id, page_count);
                Reply::ChatLoaded(id, result)
            }
            Request::CheckpointChat(id, turns) => {
                let result = checkpoint_chat(&library, &chats, &id, &turns);
                Reply::ChatCheckpointed(id, result)
            }
            Request::SavePaneSizes(sizes) => {
                let result = workspace_state::save(&files.sizes_path, &sizes);
                unsaved_sizes = result.is_err().then_some(sizes);

                Reply::PaneSizesSaved(result)
            }
            Request::SaveSavedList(bookmark) => {
                let result = workspace_state::save(&files.list_path, &bookmark);
                unsaved_list = result.is_err().then_some(bookmark);

                Reply::SavedListWritten
            }
            Request::Stop => break,
        };

        let _ = replies.send(reply);
    }

    // Retry a temporary file error once on exit, after the final queued change.
    if let Some(sizes) = unsaved_sizes {
        let _ = workspace_state::save(&files.sizes_path, &sizes);
    }
    if let Some(bookmark) = unsaved_list {
        let _ = workspace_state::save(&files.list_path, &bookmark);
    }
}

fn queue_reply(
    job: QueueJob,
    library: &Library,
    research: &ResearchStore,
    cache: &PdfCache,
    checks: &mut QueuePdfChecks,
) -> Reply {
    Reply::Queue(Box::new(job.run(library, research, cache, checks)))
}

fn write_question(research: &ResearchStore, mutation: QuestionMutation<ProjectId>) -> ProjectReply {
    let question = mutation.question_id();
    let result = research.try_apply_question(mutation);
    let changed = result
        .as_ref()
        .err()
        .and_then(io::Error::get_ref)
        .and_then(|error| error.downcast_ref::<QuestionWriteError>())
        .is_some_and(|error| *error == QuestionWriteError::Changed);

    if changed && let Ok(projects) = research.load_projects() {
        return ProjectReply::QuestionConflict { question, projects };
    }

    ProjectReply::QuestionWritten(result)
}

fn apply_project(
    write: ProjectWrite,
    research: &ResearchStore,
    replies: &Sender<Reply>,
) -> Result<(Projects, String), ProjectWriteFailure> {
    let action = match &write.command {
        ProjectCommand::Create { papers, .. } if papers.is_empty() => "Created",
        ProjectCommand::Create { .. } | ProjectCommand::Add { .. } => "Added to",
        ProjectCommand::Rename { .. } => "Renamed to",
        ProjectCommand::Archive(_) => "Archived",
        ProjectCommand::Restore(_) => "Restored",
        ProjectCommand::Remove { .. } => "Removed from",
    };
    let source = write
        .ensure_saved
        .map(|source| (source.paper, source.position));
    let mut source_outcome = None;
    let result = research.try_apply_project_with_source(write.command, source, |saved| {
        source_outcome = Some(saved);
    });

    // A successful library save survives a failed project write.
    let saved_source = source_outcome.is_some();
    if let Some(saved) = source_outcome {
        let _ = replies.send(Reply::Saved(saved.record.paper.id.clone(), Ok(saved)));
    }

    let update = result.map_err(|error| ProjectWriteFailure {
        error,
        saved_source,
    })?;
    let name = update
        .projects
        .get(update.id)
        .expect("updated project")
        .name();
    let message = format!("{action} {name}");

    Ok((update.projects, message))
}

fn checkpoint_chat(
    library: &Library,
    chats: &ConversationStorage,
    id: &PaperId,
    turns: &[CompletedTurn],
) -> io::Result<usize> {
    // A save may still be queued when chat requests are sent. Verify its result here.
    if !library.is_saved(id)? {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "Bookmark the paper first",
        ));
    }

    chats.try_checkpoint(id, turns)?;

    Ok(turns.len())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::time::Duration;

    use crate::arxiv::parse_feed;
    use crate::pdf::PdfCache;
    use crate::workspace::notes::Notes;

    use super::*;

    const REPLY_TIMEOUT: Duration = Duration::from_secs(5);

    #[test]
    fn worker_saves_result_metadata_without_opening_the_pdf() {
        let profile = tempfile::tempdir().unwrap();
        let library_path = profile.path().join("library");
        let cache = PdfCache::new(profile.path().join("pdfs"));
        let worker = start_worker(&library_path);
        let paper = fixture_paper();
        let pdf_path = cache.cached_path(&paper.id).unwrap();

        let record = save_metadata(&worker, paper.clone()).unwrap();
        assert_eq!(record.paper, paper);
        assert_eq!(record.position, ReadingPosition::default());
        assert!(!pdf_path.parent().unwrap().exists());
        drop(worker);

        let restarted = Library::new(library_path).load().unwrap();
        assert_eq!(restarted.entries(), &[record]);
    }

    #[test]
    fn retry_after_a_persisted_note_and_failed_membership_keeps_the_note_and_resume() {
        let profile = tempfile::tempdir().unwrap();
        let library_path = profile.path().join("library");
        let pdf_directory = profile.path().join("pdfs");
        let worker = start_worker(&library_path);
        let paper = fixture_paper();
        let note_path = crate::paper_notes::PaperNotes::new(&library_path)
            .path(&paper.id)
            .unwrap();

        let text = "The first fixture note.";
        let mut notes = Notes::in_profile(&library_path);
        notes.visible = true;
        notes.attach(&paper, None);
        assert!(notes.handle_paste(text, crate::workspace::EditorInputMode::Standard));
        notes.flush().unwrap();
        assert_eq!(fs::read_to_string(&note_path).unwrap(), text);

        assert!(!pdf_directory.exists());
        assert_eq!(notes.take_nonempty_write(), Some(paper.clone()));

        // Break only bookmark writes. The Markdown file stays writable.
        let lock = library_path.join(".lock");
        fs::create_dir_all(&lock).unwrap();
        assert!(save_metadata(&worker, paper.clone()).is_err());

        let other_client = Library::new(library_path);
        assert!(other_client.load().unwrap().entries().is_empty());
        let persisted_note = fs::read(&note_path).unwrap();
        assert_eq!(persisted_note, text.as_bytes());

        fs::remove_dir(lock).unwrap();
        let resume = ReadingPosition {
            page: 2,
            pdf_scroll_row: 3,
            pdf_scroll_page_rows: 35,
        };
        other_client.save(paper.clone(), resume).unwrap();

        let retried = save_metadata(&worker, paper).unwrap();
        assert_eq!(retried.position, resume);
        assert_eq!(other_client.load().unwrap().entries(), &[retried]);
        assert_eq!(fs::read(note_path).unwrap(), persisted_note);
    }

    #[test]
    fn stale_unsaved_create_failure_does_not_save_the_source_edition() {
        let profile = tempfile::tempdir().unwrap();
        let library_path = profile.path().join("library");
        let store = ResearchStore::new(library_path.clone());
        let paper = fixture_paper();
        let id = paper.id.clone();
        store
            .apply_project(ProjectCommand::Create {
                name: "Agent evaluations".into(),
                papers: Vec::new(),
            })
            .unwrap();

        let worker = start_worker(&library_path);
        worker
            .requests
            .send(Request::WriteProject(ProjectWrite {
                command: ProjectCommand::Create {
                    name: "Agent evaluations".into(),
                    papers: vec![id.clone()],
                },
                ensure_saved: Some(Box::new(super::super::projects::ProjectSourceSave {
                    paper,
                    position: ReadingPosition::default(),
                })),
            }))
            .unwrap();

        let reply = worker.replies.recv_timeout(REPLY_TIMEOUT).unwrap();
        assert!(matches!(
            reply,
            Reply::Project(ProjectReply::Written(Err(_)))
        ));
        assert!(!Library::new(library_path).is_saved(&id).unwrap());
    }

    fn start_worker(path: &Path) -> LibraryWorker {
        LibraryWorker::start(
            Library::new(path.to_owned()),
            ConversationStorage::new(path),
            PaneSizes::path(path),
            PaneSizes::default(),
            PdfCache::new(path.join("pdf")),
        )
        .unwrap()
    }

    fn fixture_paper() -> Paper {
        parse_feed(include_str!("../../tests/fixtures/arxiv/papers.xml"))
            .unwrap()
            .remove(0)
    }

    fn save_metadata(worker: &LibraryWorker, paper: Paper) -> io::Result<SavedPaper> {
        let expected_id = paper.id.clone();
        worker
            .requests
            .send(Request::Save {
                paper,
                position: None,
            })
            .unwrap();

        match worker.replies.recv_timeout(REPLY_TIMEOUT).unwrap() {
            Reply::Saved(id, result) => {
                assert_eq!(id, expected_id);
                result.map(|outcome| outcome.record)
            }
            _ => panic!("Expected a save reply"),
        }
    }
}
