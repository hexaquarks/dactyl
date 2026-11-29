use std::io;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};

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
    UpdatePosition(PaperId, ReadingPosition),
    Stop,
}

pub(super) enum Reply {
    Loaded(io::Result<SavedPapers>),
    Saved(PaperId, io::Result<SavedPaper>),
    PositionUpdated(PaperId, io::Result<()>),
}

impl LibraryWorker {
    pub(super) fn start(library: Library) -> io::Result<Self> {
        let (requests, work) = mpsc::channel();
        let (results, replies) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("saved-paper-library".into())
            .spawn(move || run(library, work, results))?;

        Ok(Self {
            requests,
            replies,
            thread: Some(thread),
        })
    }
}

impl Drop for LibraryWorker {
    fn drop(&mut self) {
        // The stop request follows any pending saves and position updates.
        let _ = self.requests.send(Request::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run(library: Library, requests: Receiver<Request>, replies: Sender<Reply>) {
    for request in requests {
        let reply = match request {
            Request::Load => Reply::Loaded(library.load()),
            Request::Save(paper, position) => {
                let id = paper.id.clone();
                Reply::Saved(id, library.save(paper, position))
            }
            Request::UpdatePosition(id, position) => {
                let result = library.update_position(&id, position);
                Reply::PositionUpdated(id, result)
            }
            Request::Stop => break,
        };

        let _ = replies.send(reply);
    }
}
