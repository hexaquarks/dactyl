use std::{
    collections::HashSet,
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

const LOOKAHEAD: usize = 2;
const LOOKBEHIND: usize = 1;
const SPECULATIVE_JOBS: usize = 2;
const MAX_JOBS: usize = SPECULATIVE_JOBS + 1;
const CACHED_PREVIEWS: NonZeroUsize = NonZeroUsize::new(8).unwrap();
const RECENT_FAILURES: NonZeroUsize = NonZeroUsize::new(32).unwrap();
// Probe disk immediately. Wait for navigation to settle before starting network work.
const REMOTE_DEMAND_DELAY: Duration = Duration::from_millis(65);
const REMOTE_PRELOAD_DELAY: Duration = Duration::from_millis(220);
const PRELOAD_RETRY_DELAY: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::workspace) enum ResultList {
    Browse(u64),
    Inbox(u64),
}

struct Position {
    list: ResultList,
    row: usize,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    paper: PaperId,
    bounds: Size,
}

struct Request {
    key: Key,
    url: String,
}

struct Selection {
    key: Key,
    since: Instant,
}

#[derive(Clone, Copy)]
enum Access {
    LocalOnly,
    Download,
}

enum Outcome {
    Ready(Vec<Thumbnail>),
    NeedsDownload,
}

struct Job {
    key: Key,
    result: Receiver<io::Result<Outcome>>,
    cancelled: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

pub(in crate::workspace) enum Status {
    Loading,
    Ready,
    Unavailable,
}

pub(in crate::workspace) struct Preview {
    pdfs: Option<PdfCache>,
    renderer: ThumbnailRenderer,
    selected: Option<Selection>,
    requests: Vec<Request>,
    position: Option<Position>,
    moving_down: bool,
    jobs: Vec<Job>,
    failed: HashSet<Key>,
    recent_failures: LruCache<PaperId, Instant>,
    needs_download: HashSet<PaperId>,
    next_download: Option<Instant>,
    cached: LruCache<Key, Vec<Thumbnail>>,
    retired: Vec<NonZeroU32>,
}

impl Default for Preview {
    fn default() -> Self {
        Self {
            pdfs: None,
            renderer: ThumbnailRenderer::default(),
            selected: None,
            requests: Vec::new(),
            position: None,
            moving_down: true,
            jobs: Vec::new(),
            failed: HashSet::new(),
            recent_failures: LruCache::new(RECENT_FAILURES),
            needs_download: HashSet::new(),
            next_download: None,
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

    pub(in crate::workspace) fn begin_frame(&mut self) {
        self.requests.clear();
        self.poll(Instant::now());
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

        let key = self.select(paper, bounds.as_size(), Instant::now());
        if let Some(cached) = self.cached_key(&key).cloned() {
            let thumbnail = self
                .cached
                .get_mut(&cached)
                .unwrap()
                .iter_mut()
                .find(|page| page.matches_bounds(key.bounds))
                .expect("cached thumbnail matches the drawn bounds");
            thumbnail.draw(frame, bounds);

            return Status::Ready;
        }

        if self.failed.contains(&key) {
            return Status::Unavailable;
        }

        Status::Loading
    }

    fn select(&mut self, paper: &Paper, bounds: Size, now: Instant) -> Key {
        let request = Request::new(paper, bounds);
        let key = request.key.clone();

        if self
            .selected
            .as_ref()
            .is_none_or(|selection| selection.key != key)
        {
            // A speculative failure or an earlier visit may have been temporary.
            self.failed.remove(&key);
            self.selected = Some(Selection {
                key: key.clone(),
                since: now,
            });
        }

        self.requests.push(request);
        key
    }

    pub(in crate::workspace) fn preload<'a>(
        &mut self,
        list: ResultList,
        row: usize,
        before: impl Iterator<Item = &'a Paper>,
        after: impl Iterator<Item = &'a Paper>,
    ) {
        self.plan_neighbors(list, row, before, after, LOOKAHEAD);
    }

    fn plan_neighbors<'a>(
        &mut self,
        list: ResultList,
        row: usize,
        before: impl Iterator<Item = &'a Paper>,
        after: impl Iterator<Item = &'a Paper>,
        ahead: usize,
    ) {
        let Some(demand) = self.requests.first() else {
            return;
        };

        if matches!(demand.key.paper, PaperId::OpenAlex { .. }) {
            return;
        }

        let bounds = demand.key.bounds;
        match &self.position {
            Some(previous) if previous.list == list => {
                if row != previous.row {
                    self.moving_down = row > previous.row;
                }
            }
            _ => self.moving_down = true,
        }
        self.position = Some(Position { list, row });

        if self.moving_down {
            self.add_neighbors(after.take(ahead).chain(before.take(LOOKBEHIND)), bounds);
        } else {
            self.add_neighbors(before.take(ahead).chain(after.take(LOOKBEHIND)), bounds);
        }
    }

    fn add_neighbors<'a>(&mut self, papers: impl Iterator<Item = &'a Paper>, bounds: Size) {
        for paper in papers {
            if self
                .requests
                .iter()
                .all(|request| request.key.paper != paper.id)
            {
                self.requests.push(Request::new(paper, bounds));
            }
        }
    }

    pub(in crate::workspace) fn end_frame(&mut self) {
        let Some(cache) = &self.pdfs else {
            return;
        };

        // The rendered slot determines which requests still belong to the visible view.
        let cache = cache.clone();
        let renderer = self.renderer.clone();
        self.schedule(Instant::now(), |request, access| {
            Job::spawn(cache.clone(), renderer.clone(), request, access)
        });
    }

    pub(in crate::workspace) fn hide(&mut self) {
        self.requests.clear();
        self.selected = None;
        self.next_download = None;
        self.failed.clear();
        self.needs_download.clear();

        for job in &self.jobs {
            job.cancel();
        }
    }

    fn schedule(
        &mut self,
        now: Instant,
        mut spawn: impl FnMut(&Request, Access) -> io::Result<Job>,
    ) {
        self.next_download = None;
        if self.requests.is_empty() {
            self.hide();
            return;
        }

        self.failed
            .retain(|key| self.requests.iter().any(|request| request.key == *key));
        self.needs_download.retain(|paper| {
            self.requests
                .iter()
                .any(|request| request.key.paper == *paper)
        });

        let demand = self.requests.first();
        let wanted = demand
            .filter(|request| self.needs_job(request))
            .into_iter()
            .chain(
                self.requests
                    .iter()
                    .skip(1)
                    .filter(|request| self.can_preload(request, now))
                    .take(SPECULATIVE_JOBS),
            )
            .collect::<Vec<_>>();

        for job in &self.jobs {
            if wanted
                .iter()
                .all(|request| request.key.paper != job.key.paper)
            {
                job.cancel();
            }
        }

        // Keep cancelled jobs in the limit until they exit. This bounds CPU and network
        // use even when selections change faster than a worker can notice cancellation.
        for request in wanted {
            if self.jobs.len() == MAX_JOBS {
                break;
            }
            if self
                .jobs
                .iter()
                .any(|job| job.key.paper == request.key.paper)
            {
                continue;
            }

            let access = if !self.needs_download.contains(&request.key.paper) {
                Access::LocalOnly
            } else {
                let selection = self
                    .selected
                    .as_ref()
                    .expect("requested preview has a selection");
                let delay = if selection.key == request.key {
                    REMOTE_DEMAND_DELAY
                } else {
                    REMOTE_PRELOAD_DELAY
                };
                let start = selection.since + delay;
                if now < start {
                    self.next_download =
                        Some(self.next_download.map_or(start, |next| next.min(start)));
                    continue;
                }

                Access::Download
            };

            match spawn(request, access) {
                Ok(job) => self.jobs.push(job),
                Err(_) => {
                    self.failed.insert(request.key.clone());
                    self.recent_failures.put(request.key.paper.clone(), now);
                }
            }
        }
    }

    fn needs_job(&self, request: &Request) -> bool {
        !self.failed.contains(&request.key) && self.cached_key(&request.key).is_none()
    }

    fn can_preload(&self, request: &Request, now: Instant) -> bool {
        let outside_retry_delay = self
            .recent_failures
            .peek(&request.key.paper)
            .is_none_or(|failed| now.saturating_duration_since(*failed) >= PRELOAD_RETRY_DELAY);

        outside_retry_delay && self.needs_job(request)
    }

    fn cached_key(&self, requested: &Key) -> Option<&Key> {
        // The same prepared size can fit more than one layout with different margins.
        self.cached.iter().find_map(|(key, thumbnails)| {
            (key.paper == requested.paper
                && thumbnails
                    .iter()
                    .any(|page| page.matches_bounds(requested.bounds)))
            .then_some(key)
        })
    }

    pub(in crate::workspace) fn poll(&mut self, now: Instant) -> bool {
        let mut finished = false;
        let mut index = 0;
        while index < self.jobs.len() {
            let output = match self.jobs[index].result.try_recv() {
                Ok(output) => output.ok(),
                Err(TryRecvError::Disconnected) => None,
                Err(TryRecvError::Empty) => {
                    index += 1;
                    continue;
                }
            };

            let job = self.jobs.swap_remove(index);
            finished = true;
            if job.is_cancelled() {
                continue;
            }

            match output {
                Some(Outcome::Ready(thumbnails)) => {
                    self.needs_download.remove(&job.key.paper);
                    self.recent_failures.pop(&job.key.paper);
                    self.cache(job.key.clone(), thumbnails);
                }
                Some(Outcome::NeedsDownload) => {
                    self.needs_download.insert(job.key.paper.clone());
                }
                None => {
                    self.failed.insert(job.key.clone());
                    self.recent_failures.put(job.key.paper.clone(), now);
                }
            }
        }

        // A completion can free a slot for the next visible request, even if it was cancelled.
        (finished && self.selected.is_some())
            || self.next_download.is_some_and(|start| now >= start)
            || !self.retired.is_empty()
    }

    pub(in crate::workspace) fn is_pending(&self) -> bool {
        !self.jobs.is_empty() && self.selected.is_some()
    }

    fn cache(&mut self, key: Key, thumbnails: Vec<Thumbnail>) {
        if let Some((_, evicted)) = self.cached.push(key, thumbnails) {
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
        // Join only at teardown so cancelled downloads and raster processes can clean up.
        for job in &mut self.jobs {
            job.wait();
        }
        self.jobs.clear();

        self.retired.extend(
            self.cached
                .iter()
                .flat_map(|(_, thumbnails)| thumbnails)
                .filter_map(Thumbnail::uploaded_id),
        );
        self.cached.clear();

        self.flush_retired(writer)
    }
}

impl Request {
    fn new(paper: &Paper, bounds: Size) -> Self {
        Self {
            key: Key {
                paper: paper.id.clone(),
                bounds,
            },
            url: paper.pdf_url.clone(),
        }
    }
}

impl Job {
    fn spawn(
        cache: PdfCache,
        renderer: ThumbnailRenderer,
        request: &Request,
        access: Access,
    ) -> io::Result<Self> {
        let key = request.key.clone();
        let url = request.url.clone();
        let (sender, result) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let source = key.clone();

        let worker = thread::Builder::new()
            .name("paper-preview".into())
            .spawn(move || {
                let output =
                    load_thumbnail(&cache, &renderer, source, &url, access, &worker_cancelled);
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

    fn wait(&mut self) {
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel();
    }
}

fn load_thumbnail(
    cache: &PdfCache,
    renderer: &ThumbnailRenderer,
    key: Key,
    url: &str,
    access: Access,
    cancelled: &AtomicBool,
) -> io::Result<Outcome> {
    let _transfer = cache.reserve_pdf(&key.paper, Some(cancelled))?;
    let pdf = match cache.local_preview_pdf(&key.paper)? {
        Some(pdf) => pdf,
        None if matches!(access, Access::LocalOnly) => return Ok(Outcome::NeedsDownload),
        None => cache.download_preview_pdf(&key.paper, url, cancelled)?,
    };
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
        cache.keep_preview(key.paper.clone(), pdf);
    }

    Ok(Outcome::Ready(thumbnails))
}

#[cfg(test)]
mod tests;
