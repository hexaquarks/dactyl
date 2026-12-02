use std::io;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, TryRecvError},
};
use std::thread;

use crate::paper::{Paper, PaperId};
use crate::pdf::{PdfCache, PdfDocument};

const MAX_DOWNLOAD_JOBS: usize = 2;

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

#[derive(Clone)]
struct LoadRequest {
    id: PaperId,
    url: String,
    mode: LoadMode,
    cache_checked: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LoadScope {
    DownloadAllowed,
    CacheOnly,
}

struct LoadJob {
    request: LoadRequest,
    scope: LoadScope,
    downloading: Arc<AtomicBool>,
    // A cache-only job returns None when opening the PDF needs a download.
    results: Receiver<io::Result<Option<PdfDocument>>>,
}

impl PdfLoads {
    pub(super) fn new(cache: PdfCache) -> Self {
        Self {
            cache,
            active: Vec::new(),
            queued: None,
        }
    }

    pub(super) fn cache(&self) -> &PdfCache {
        &self.cache
    }

    pub(super) fn request(&mut self, paper: &Paper, mode: LoadMode) {
        self.queued = None;
        if self.active.iter().any(|job| job.request.id == paper.id) {
            return;
        }

        self.queued = Some(LoadRequest {
            id: paper.id.clone(),
            url: paper.pdf_url.clone(),
            mode,
            cache_checked: false,
        });
        self.start_queued();
    }

    pub(super) fn cancel_queued(&mut self) {
        self.queued = None;
    }

    pub(super) fn poll(&mut self, selected: Option<&PaperId>) -> Option<io::Result<PdfDocument>> {
        let mut selected_result = None;
        let mut needs_download = None;

        self.active.retain(|job| {
            let outcome = match job.results.try_recv() {
                Ok(outcome) => outcome,
                Err(TryRecvError::Empty) => return true,
                Err(TryRecvError::Disconnected) => Err(io::Error::other(
                    "PDF reader stopped before opening the paper.",
                )),
            };

            if selected == Some(&job.request.id) {
                match outcome {
                    Ok(Some(document)) => selected_result = Some(Ok(document)),
                    Ok(None) => {
                        let mut request = job.request.clone();
                        request.cache_checked = true;
                        needs_download = Some(request);
                    }
                    Err(error) => selected_result = Some(Err(error)),
                }
            }
            false
        });

        if let Some(request) = needs_download {
            self.queued = Some(request);
        }
        self.start_queued();

        selected_result
    }

    pub(super) fn is_downloading(&self, paper: &PaperId) -> bool {
        self.active
            .iter()
            .any(|job| &job.request.id == paper && job.downloading.load(Ordering::Relaxed))
    }

    fn start_queued(&mut self) {
        let Some(request) = &self.queued else {
            return;
        };
        let download_jobs = self
            .active
            .iter()
            .filter(|job| job.scope == LoadScope::DownloadAllowed)
            .count();
        let cache_job_running = self
            .active
            .iter()
            .any(|job| job.scope == LoadScope::CacheOnly);

        let scope = if download_jobs < MAX_DOWNLOAD_JOBS {
            LoadScope::DownloadAllowed
        } else if !request.cache_checked && !cache_job_running {
            // Reserve one local worker when downloads have filled the other slots.
            LoadScope::CacheOnly
        } else {
            return;
        };

        if let Some(request) = self.queued.take() {
            self.start(request, scope);
        }
    }

    fn start(&mut self, request: LoadRequest, scope: LoadScope) {
        let (finished, results) = mpsc::channel();
        let worker = finished.clone();
        let cache = self.cache.clone();
        let job_request = request.clone();
        let downloading = Arc::new(AtomicBool::new(false));
        let worker_downloading = Arc::clone(&downloading);

        let spawn = thread::Builder::new()
            .name("paper-pdf".into())
            .spawn(move || {
                let repair = matches!(request.mode, LoadMode::Retry);
                let outcome = match scope {
                    LoadScope::CacheOnly => cache.open_cached(&request.id, repair),
                    LoadScope::DownloadAllowed => {
                        let download_started = || worker_downloading.store(true, Ordering::Relaxed);
                        cache
                            .open_for_reader(&request.id, &request.url, repair, download_started)
                            .map(Some)
                    }
                };

                // The reader can rasterize as soon as the original PDF is open.
                let evidence = outcome.as_ref().ok().and_then(Option::as_ref).cloned();
                if worker.send(outcome).is_ok()
                    && let Some(document) = evidence
                {
                    document.pages();
                }
            });
        if let Err(error) = spawn {
            let message = format!("Could not start the PDF reader: {error}");
            let _ = finished.send(Err(io::Error::other(message)));
        }

        self.active.push(LoadJob {
            request: job_request,
            scope,
            downloading,
            results,
        });
    }
}
