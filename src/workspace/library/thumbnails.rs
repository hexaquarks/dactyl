use std::{
    collections::HashSet,
    io,
    num::{NonZeroU32, NonZeroUsize},
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    thread::{self, JoinHandle},
};

use lru::LruCache;
use ratatui::{
    Frame,
    layout::{Alignment, Rect, Size},
    text::Line,
};

use crate::{
    page_graphics::{PdfRevision, Thumbnail, ThumbnailRenderer},
    paper::PaperId,
    pdf::PdfCache,
    theme,
    workspace::pdf_loading::{PdfLoading, Surface},
};

pub(in crate::workspace) const WIDTH: u16 = 12;
pub(in crate::workspace) const HEIGHT: u16 = 5;

const RETAINED_THUMBNAILS: NonZeroUsize = NonZeroUsize::new(32).unwrap();

pub(in crate::workspace) fn draw_thumbnail(
    frame: &mut Frame,
    area: Rect,
    rows: Range<u16>,
    id: &PaperId,
    thumbnails: Option<&mut Thumbnails>,
    loading: &PdfLoading,
) {
    let Some(thumbnails) = thumbnails else {
        return;
    };

    let bounds = Rect {
        height: HEIGHT,
        ..area
    };
    let status = thumbnails.draw(frame, bounds, rows.clone(), id);
    let center = HEIGHT / 2;
    if !rows.contains(&center) {
        return;
    }
    let middle = Rect::new(area.x, area.y + center - rows.start, area.width, 1);
    let label = match status {
        Status::Ready => return,
        Status::Loading { active: true } => {
            loading.draw(frame, middle, Surface::Library, id, None);
            return;
        }
        Status::Loading { active: false } => return,
        Status::Unavailable => "No preview",
    };

    frame.render_widget(
        Line::styled(label, theme::muted()).alignment(Alignment::Center),
        middle,
    );
}

#[derive(Clone, Eq, Hash, PartialEq)]
struct Key {
    id: PaperId,
    revision: PdfRevision,
    bounds: Size,
}

enum Status {
    Ready,
    Loading { active: bool },
    Unavailable,
}

pub(in crate::workspace) struct Thumbnails {
    pdfs: Option<PdfCache>,
    renderer: ThumbnailRenderer,
    visible: Vec<Key>,
    cache: LruCache<Key, Thumbnail>,
    unavailable: HashSet<Key>,
    active: Option<Job>,
    retired: Vec<NonZeroU32>,
}

impl Default for Thumbnails {
    fn default() -> Self {
        Self {
            pdfs: None,
            renderer: ThumbnailRenderer::default(),
            visible: Vec::new(),
            cache: LruCache::new(RETAINED_THUMBNAILS),
            unavailable: HashSet::new(),
            active: None,
            retired: Vec::new(),
        }
    }
}

impl Thumbnails {
    pub(super) fn with_cache(pdfs: PdfCache) -> Self {
        Self {
            pdfs: Some(pdfs),
            ..Self::default()
        }
    }

    pub(in crate::workspace) fn set_renderer(&mut self, renderer: ThumbnailRenderer) {
        self.renderer = renderer;
    }

    pub(super) fn begin_frame(&mut self) {
        self.visible.clear();
    }

    fn draw(&mut self, frame: &mut Frame, bounds: Rect, rows: Range<u16>, id: &PaperId) -> Status {
        let Some(pdfs) = &self.pdfs else {
            return Status::Unavailable;
        };
        let revision = pdfs
            .cached_path(id)
            .and_then(|path| PdfRevision::read(&path));
        let Ok(revision) = revision else {
            return Status::Unavailable;
        };

        // Reuse the prepared page when resizing changes only the margins.
        let key = self
            .cache
            .iter()
            .find(|(key, thumbnail)| {
                key.id == *id
                    && key.revision == revision
                    && thumbnail.matches_bounds(bounds.as_size())
            })
            .map(|(key, _)| key.clone())
            .unwrap_or_else(|| Key {
                id: id.clone(),
                revision,
                bounds: bounds.as_size(),
            });
        self.visible.push(key.clone());

        if let Some(thumbnail) = self.cache.get_mut(&key) {
            thumbnail.draw_rows(frame, bounds, rows);
            Status::Ready
        } else if self.unavailable.contains(&key) {
            Status::Unavailable
        } else {
            let active = self
                .active
                .as_ref()
                .is_some_and(|job| job.key == key && !job.is_cancelled());
            Status::Loading { active }
        }
    }

    pub(in crate::workspace) fn is_pending(&self) -> bool {
        self.active.is_some() || self.next_key().is_some()
    }

    fn next_key(&self) -> Option<&Key> {
        self.visible
            .iter()
            .find(|key| !self.cache.contains(key) && !self.unavailable.contains(key))
    }

    pub(in crate::workspace) fn poll(&mut self) -> bool {
        self.unavailable.retain(|key| self.visible.contains(key));

        if let Some(job) = &self.active
            && !self.visible.contains(&job.key)
        {
            job.cancel();
        }

        let changed = self.finish_job();
        if self.active.is_none()
            && let Some(key) = self.next_key().cloned()
            && let Some(pdfs) = &self.pdfs
        {
            match Job::start(key.clone(), pdfs.clone(), self.renderer.clone()) {
                Ok(job) => self.active = Some(job),
                Err(_) => {
                    self.unavailable.insert(key);
                }
            }

            return true;
        }

        changed
    }

    fn finish_job(&mut self) -> bool {
        let Some(job) = &self.active else {
            return false;
        };

        let result = match job.result.try_recv() {
            Ok(result) => result.ok(),
            Err(TryRecvError::Disconnected) => None,
            Err(TryRecvError::Empty) => return false,
        };

        let job = self.active.take().unwrap();
        if job.is_cancelled() {
            return false;
        }

        let key = job.key.clone();
        if let Some(thumbnail) = result {
            self.keep(key, thumbnail);
        } else {
            self.unavailable.insert(key);
        }

        true
    }

    fn keep(&mut self, key: Key, thumbnail: Thumbnail) {
        // Keep all thumbnails that fit on screen, even in an unusually tall terminal.
        let capacity = RETAINED_THUMBNAILS.get().max(self.visible.len());
        while self.cache.len() >= capacity {
            if let Some((_, thumbnail)) = self.cache.pop_lru()
                && let Some(id) = thumbnail.uploaded_id()
            {
                self.retired.push(id);
            }
        }
        self.cache.resize(NonZeroUsize::new(capacity).unwrap());
        self.cache.put(key, thumbnail);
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
        self.active = None;
        self.retired.extend(
            self.cache
                .iter()
                .filter_map(|(_, thumbnail)| thumbnail.uploaded_id()),
        );
        self.cache.clear();

        self.flush_retired(writer)
    }
}

struct Job {
    key: Key,
    cancelled: Arc<AtomicBool>,
    result: Receiver<io::Result<Thumbnail>>,
    worker: Option<JoinHandle<()>>,
}

impl Job {
    fn start(key: Key, pdfs: PdfCache, renderer: ThumbnailRenderer) -> io::Result<Self> {
        let (sender, result) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let source = key.clone();
        let worker = thread::Builder::new()
            .name("saved-thumbnail".into())
            .spawn(move || {
                let result = load_thumbnail(&source, &pdfs, &renderer, &worker_cancelled);
                let _ = sender.send(result);
            })?;

        Ok(Self {
            key,
            cancelled,
            result,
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
    key: &Key,
    pdfs: &PdfCache,
    renderer: &ThumbnailRenderer,
    cancelled: &AtomicBool,
) -> io::Result<Thumbnail> {
    // Saved covers only use local files. Opening a paper owns any network request.
    let pdf = pdfs.cached_path(&key.id)?;
    let image = pdfs.thumbnail_path(&key.id, key.revision.bytes)?;

    renderer.render_cached(&pdf, &image, key.revision, key.bounds, cancelled)
}
