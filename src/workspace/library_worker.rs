use std::io;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};

use crate::conversation_storage::{CompletedTurn, ConversationStorage};
use crate::library::{Library, ReadingPosition, SavedPaper, SavedPapers};
use crate::paper::{Paper, PaperId};

use super::pane_sizes::{PaneSizeSave, PaneSizes};

pub(super) struct LibraryWorker {
    pub(super) pane_save: PaneSizeSave,
    pub requests: Sender<Request>,
    pub replies: Receiver<Reply>,
    thread: Option<JoinHandle<()>>,
}

pub(super) enum Request {
    Load,
    Save(Paper, ReadingPosition),
    Remove(PaperId),
    UpdatePosition(PaperId, ReadingPosition),
    LoadChat(PaperId, usize),
    CheckpointChat(PaperId, Vec<CompletedTurn>),
    SavePaneSizes(PaneSizes),
    Stop,
}

pub(super) enum Reply {
    Loaded(io::Result<SavedPapers>),
    PaneSizesSaved(io::Result<()>),
    Saved(PaperId, io::Result<SavedPaper>),
    Removed(PaperId),
    RemovalFailed(PaperId, io::Error, io::Result<SavedPapers>),
    Missing(PaperId),
    PositionUpdated(PaperId, io::Result<()>),
    ChatLoaded(PaperId, io::Result<Vec<CompletedTurn>>),
    ChatCheckpointed(PaperId, io::Result<usize>),
}

impl LibraryWorker {
    pub(super) fn start(
        library: Library,
        chats: ConversationStorage,
        sizes_path: PathBuf,
        sizes: PaneSizes,
    ) -> io::Result<Self> {
        let (requests, work) = mpsc::channel();
        let (results, replies) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("saved-paper-library".into())
            .spawn(move || run(library, chats, sizes_path, work, results))?;

        Ok(Self {
            pane_save: PaneSizeSave::new(sizes),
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
}

impl Drop for LibraryWorker {
    fn drop(&mut self) {
        // Finish the last resize even when the user quits before the save delay expires.
        self.submit_pane_sizes();

        let _ = self.requests.send(Request::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run(
    library: Library,
    chats: ConversationStorage,
    sizes_path: PathBuf,
    requests: Receiver<Request>,
    replies: Sender<Reply>,
) {
    let mut unsaved_sizes = None;

    for request in requests {
        let reply = match request {
            Request::Load => Reply::Loaded(library.load()),
            Request::Save(paper, position) => {
                let id = paper.id.clone();
                Reply::Saved(id, library.save(paper, position))
            }
            Request::Remove(id) => match library.remove(&id) {
                Ok(()) => Reply::Removed(id),
                Err(error) => Reply::RemovalFailed(id, error, library.load()),
            },
            Request::UpdatePosition(id, position) => {
                match library.update_position_if_saved(&id, position) {
                    Ok(false) => Reply::Missing(id),
                    result => Reply::PositionUpdated(id, result.map(|_| ())),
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
                let result = sizes.save(&sizes_path);
                unsaved_sizes = result.is_err().then_some(sizes);

                Reply::PaneSizesSaved(result)
            }
            Request::Stop => break,
        };

        let _ = replies.send(reply);
    }

    // Retry a temporary file error once on exit, after the final queued change.
    if let Some(sizes) = unsaved_sizes {
        let _ = sizes.save(&sizes_path);
    }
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
            "Save the paper first",
        ));
    }

    chats.try_checkpoint(id, turns)?;

    Ok(turns.len())
}
