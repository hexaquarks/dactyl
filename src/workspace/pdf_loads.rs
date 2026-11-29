use std::io;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;

use crate::paper::{Paper, PaperId};
use crate::pdf::{PdfCache, PdfDocument};

// A newer selection can open while one slow PDF is still downloading.
const MAX_ACTIVE_LOADS: usize = 2;

pub(super) struct PdfLoads {
    cache: PdfCache,
    active: Vec<LoadJob>,
    queued: Option<LoadRequest>,
}

#[derive(Clone, Copy)]
pub(super) enum LoadMode {
    Open,
    Retry,
}

struct LoadRequest {
    id: PaperId,
    url: String,
    mode: LoadMode,
}

struct LoadJob {
    id: PaperId,
    results: Receiver<io::Result<PdfDocument>>,
}

impl PdfLoads {
    pub(super) fn new(cache: PdfCache) -> Self {
        Self {
            cache,
            active: Vec::new(),
            queued: None,
        }
    }

    pub(super) fn request(&mut self, paper: &Paper, mode: LoadMode) {
        self.queued = None;
        if self.active.iter().any(|job| job.id == paper.id) {
            return;
        }

        let request = LoadRequest {
            id: paper.id.clone(),
            url: paper.pdf_url.clone(),
            mode,
        };
        if self.active.len() < MAX_ACTIVE_LOADS {
            self.start(request);
        } else {
            // Only the most recent selection waits for an available slot.
            self.queued = Some(request);
        }
    }

    pub(super) fn cancel_queued(&mut self) {
        self.queued = None;
    }

    pub(super) fn poll(&mut self, selected: Option<&PaperId>) -> Option<io::Result<PdfDocument>> {
        let mut selected_result = None;
        self.active.retain(|job| {
            let outcome = match job.results.try_recv() {
                Ok(outcome) => outcome,
                Err(TryRecvError::Empty) => return true,
                Err(TryRecvError::Disconnected) => Err(io::Error::other(
                    "PDF reader stopped before opening the paper.",
                )),
            };

            if selected == Some(&job.id) {
                selected_result = Some(outcome);
            }
            false
        });

        if self.active.len() < MAX_ACTIVE_LOADS
            && let Some(request) = self.queued.take()
        {
            self.start(request);
        }

        selected_result
    }

    fn start(&mut self, request: LoadRequest) {
        let (finished, results) = mpsc::channel();
        let worker = finished.clone();
        let cache = self.cache.clone();
        let id = request.id.clone();

        let spawn = thread::Builder::new()
            .name("paper-pdf".into())
            .spawn(move || {
                let outcome = match request.mode {
                    LoadMode::Open => cache.open(&request.id, &request.url),
                    LoadMode::Retry => cache.retry(&request.id, &request.url),
                };
                let _ = worker.send(outcome);
            });
        if let Err(error) = spawn {
            let message = format!("Could not start the PDF reader: {error}");
            let _ = finished.send(Err(io::Error::other(message)));
        }

        self.active.push(LoadJob { id, results });
    }
}
