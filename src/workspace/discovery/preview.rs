use std::{
    io,
    num::{NonZeroU32, NonZeroUsize},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use lru::LruCache;
use ratatui::{
    Frame,
    layout::{Rect, Size},
};

use crate::{
    page_graphics::{PdfRevision, Thumbnail, ThumbnailRenderer},
    paper::{Paper, PaperId},
    pdf::{PdfCache, PreviewPdf},
};

use super::view::{COMPACT_THUMBNAIL_BOUNDS, DETAILS_THUMBNAIL_BOUNDS};

const SELECTION_SETTLE_TIME: Duration = Duration::from_millis(220);
const CACHED_PREVIEWS: NonZeroUsize = NonZeroUsize::new(8).unwrap();

#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    paper: PaperId,
    bounds: Size,
}

struct Request {
    key: Key,
    url: String,
    selected_at: Instant,
}

struct Job {
    key: Key,
    result: Receiver<io::Result<Vec<Thumbnail>>>,
    cancelled: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

pub(in crate::workspace) enum Status {
    Loading { active: bool },
    Ready,
    Unavailable,
}

pub(in crate::workspace) struct Preview {
    pdfs: Option<PdfCache>,
    renderer: ThumbnailRenderer,
    desired: Option<Request>,
    job: Option<Job>,
    cached: LruCache<Key, Option<Vec<Thumbnail>>>,
    retired: Vec<NonZeroU32>,
}

impl Default for Preview {
    fn default() -> Self {
        Self {
            pdfs: None,
            renderer: ThumbnailRenderer::default(),
            desired: None,
            job: None,
            cached: LruCache::new(CACHED_PREVIEWS),
            retired: Vec::new(),
        }
    }
}

impl Preview {
    pub(in crate::workspace) fn with_cache(cache: PdfCache) -> Self {
        Self {
            pdfs: Some(cache),
            ..Self::default()
        }
    }

    pub(in crate::workspace) fn set_renderer(&mut self, renderer: ThumbnailRenderer) {
        self.renderer = renderer;
    }

    pub(in crate::workspace) fn draw(
        &mut self,
        frame: &mut Frame,
        bounds: Rect,
        paper: &Paper,
    ) -> Status {
        if self.pdfs.is_none() {
            return Status::Unavailable;
        }

        let key = self.thumbnail_key(&paper.id, bounds.as_size());
        if self
            .desired
            .as_ref()
            .is_none_or(|request| request.key != key)
        {
            if let Some(job) = &self.job
                && job.key != key
            {
                job.cancel();
            }

            // A later selection can retry after a temporary error or after the reader cached the PDF.
            if self.cached.peek(&key).is_some_and(Option::is_none) {
                self.cached.pop(&key);
            }
            self.desired = Some(Request {
                key: key.clone(),
                url: paper.pdf_url.clone(),
                selected_at: Instant::now(),
            });
        }

        match self.cached.get_mut(&key) {
            Some(Some(thumbnails)) => {
                let thumbnail = thumbnails
                    .iter_mut()
                    .find(|page| page.matches_bounds(bounds.as_size()))
                    .expect("thumbnail key matches the drawn bounds");
                thumbnail.draw(frame, bounds);
                Status::Ready
            }
            Some(None) => Status::Unavailable,
            None => {
                let active = self
                    .job
                    .as_ref()
                    .is_some_and(|job| job.key == key && !job.is_cancelled());
                Status::Loading { active }
            }
        }
    }

    fn thumbnail_key(&self, paper: &PaperId, bounds: Size) -> Key {
        // Resizing can change only the margins around an already uploaded page.
        for (key, thumbnails) in &self.cached {
            if key.paper == *paper
                && let Some(thumbnails) = thumbnails
                && thumbnails.iter().any(|page| page.matches_bounds(bounds))
            {
                return key.clone();
            }
        }

        Key {
            paper: paper.clone(),
            bounds,
        }
    }

    pub(in crate::workspace) fn hide(&mut self) {
        self.desired = None;
        if let Some(job) = &self.job {
            job.cancel();
        }
    }

    pub(in crate::workspace) fn poll(&mut self, now: Instant) -> bool {
        let refreshed = self.finish_job();
        if self.job.is_none()
            && let Some(request) = &self.desired
            && now.saturating_duration_since(request.selected_at) >= SELECTION_SETTLE_TIME
            && !self.cached.contains(&request.key)
            && let Some(cache) = &self.pdfs
        {
            let key = request.key.clone();
            match Job::spawn(cache.clone(), self.renderer.clone(), request) {
                Ok(job) => self.job = Some(job),
                Err(_) => self.cache(key, None),
            }

            return true;
        }

        refreshed
    }

    fn finish_job(&mut self) -> bool {
        let Some(job) = &self.job else {
            return false;
        };

        let thumbnail = match job.result.try_recv() {
            Ok(result) => result.ok(),
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => None,
        };
        let key = job.key.clone();
        let interrupted = job.is_cancelled();
        self.job = None;
        if interrupted {
            return false;
        }

        let selected = self
            .desired
            .as_ref()
            .is_some_and(|request| request.key == key);
        self.cache(key, thumbnail);

        selected || !self.retired.is_empty()
    }

    fn cache(&mut self, key: Key, thumbnails: Option<Vec<Thumbnail>>) {
        if let Some((_, Some(evicted))) = self.cached.push(key, thumbnails) {
            self.retired
                .extend(evicted.iter().filter_map(Thumbnail::uploaded_id));
        }
    }

    pub(in crate::workspace) fn flush_retired(
        &mut self,
        writer: &mut impl io::Write,
    ) -> io::Result<()> {
        for id in self.retired.drain(..) {
            self.renderer.delete(writer, id)?;
        }

        Ok(())
    }

    pub(in crate::workspace) fn shutdown(&mut self, writer: &mut impl io::Write) -> io::Result<()> {
        self.hide();
        self.job = None;
        self.retired.extend(
            self.cached
                .iter()
                .filter_map(|(_, cached)| cached.as_ref())
                .flatten()
                .filter_map(Thumbnail::uploaded_id),
        );
        self.cached.clear();

        self.flush_retired(writer)
    }
}

impl Job {
    fn spawn(cache: PdfCache, renderer: ThumbnailRenderer, request: &Request) -> io::Result<Self> {
        let key = request.key.clone();
        let url = request.url.clone();
        let (sender, result) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let source = key.clone();
        let worker = thread::Builder::new()
            .name("discover-preview".into())
            .spawn(move || {
                let output = load_thumbnail(&cache, &renderer, source, &url, &worker_cancelled);
                let _ = sender.send(output);
            })?;

        Ok(Self {
            key,
            result,
            cancelled,
            worker: Some(worker),
        })
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn load_thumbnail(
    cache: &PdfCache,
    renderer: &ThumbnailRenderer,
    key: Key,
    url: &str,
    cancelled: &AtomicBool,
) -> io::Result<Vec<Thumbnail>> {
    let pdf = cache.preview_pdf(&key.paper, url, cancelled)?;
    let cached_image = if matches!(&pdf, PreviewPdf::Cached(_)) {
        let revision = PdfRevision::read(pdf.path())?;
        let image = cache.thumbnail_path(&key.paper, revision.bytes)?;
        Some((image, revision))
    } else {
        None
    };
    let cached_image = cached_image
        .as_ref()
        .map(|(image, revision)| (image.as_path(), *revision));

    // Prepare both common sizes from one raster so resizing can keep the page visible.
    let sizes = [
        key.bounds,
        COMPACT_THUMBNAIL_BOUNDS,
        DETAILS_THUMBNAIL_BOUNDS,
    ];
    let thumbnails = renderer.render_sizes(pdf.path(), cached_image, sizes, cancelled)?;

    if !cancelled.load(Ordering::Relaxed) {
        cache.keep_preview(key.paper, pdf);
    }

    Ok(thumbnails)
}
