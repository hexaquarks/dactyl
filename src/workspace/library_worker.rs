use std::io;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};

use crate::conversation_storage::{CompletedTurn, ConversationStorage};
use crate::library::{Library, ReadingPosition, SavedPaper, SavedPapers};
use crate::paper::{Paper, PaperId};

pub(super) struct LibraryWorker {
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
    Stop,
}

pub(super) enum Reply {
    Loaded(io::Result<SavedPapers>),
    Saved(PaperId, io::Result<SavedPaper>),
    Removed(PaperId),
    RemovalFailed(PaperId, io::Error, io::Result<SavedPapers>),
    PositionUpdated(PaperId, io::Result<()>),
    ChatLoaded(PaperId, io::Result<Vec<CompletedTurn>>),
    ChatCheckpointed(PaperId, io::Result<usize>),
}

impl LibraryWorker {
    pub(super) fn start(library: Library, chats: ConversationStorage) -> io::Result<Self> {
        let (requests, work) = mpsc::channel();
        let (results, replies) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("saved-paper-library".into())
            .spawn(move || run(library, chats, work, results))?;

        Ok(Self {
            requests,
            replies,
            thread: Some(thread),
        })
    }
}

impl Drop for LibraryWorker {
    fn drop(&mut self) {
        // The stop request follows any pending library and chat writes.
        let _ = self.requests.send(Request::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run(
    library: Library,
    chats: ConversationStorage,
    requests: Receiver<Request>,
    replies: Sender<Reply>,
) {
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
                let result = library.update_position(&id, position);
                Reply::PositionUpdated(id, result)
            }
            Request::LoadChat(id, page_count) => {
                let result = chats.load_for_pdf(&id, page_count);
                Reply::ChatLoaded(id, result)
            }
            Request::CheckpointChat(id, turns) => {
                let result = checkpoint_chat(&library, &chats, &id, &turns);
                Reply::ChatCheckpointed(id, result)
            }
            Request::Stop => break,
        };

        let _ = replies.send(reply);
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
