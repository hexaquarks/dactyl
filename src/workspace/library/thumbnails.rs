use std::{
    collections::HashMap,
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
    paper::{Paper, PaperId},
    pdf::{PdfCache, PreviewPdf},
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
    paper: &Paper,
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
    let status = thumbnails.draw(frame, bounds, rows.clone(), paper);
    let center = HEIGHT / 2;
    if !rows.contains(&center) {
        return;
    }
    let middle = Rect::new(area.x, area.y + center - rows.start, area.width, 1);
    let label = match status {
        Status::Ready => return,
        Status::Loading { active: true } => {
            loading.draw(frame, middle, Surface::Library, &paper.id, None);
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
    source: Source,
    bounds: Size,
}

#[derive(Clone, Eq, Hash, PartialEq)]
struct Source {
    url: String,
    revision: Revision,
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
enum Revision {
    Missing,
    Staged(PdfRevision),
    Cached(PdfRevision),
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
    unavailable: HashMap<PaperId, Source>,
    active: Option<Job>,
    retired: Vec<NonZeroU32>,
    pub(super) behind_settings: bool,
    uploads: Vec<String>,
}

impl Default for Thumbnails {
    fn default() -> Self {
        Self {
            pdfs: None,
            renderer: ThumbnailRenderer::default(),
            visible: Vec::new(),
            cache: LruCache::new(RETAINED_THUMBNAILS),
            unavailable: HashMap::new(),
            active: None,
            retired: Vec::new(),
            behind_settings: false,
            uploads: Vec::new(),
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

    pub(super) fn begin_frame(&mut self, behind_settings: bool) {
        self.behind_settings = behind_settings;
        self.visible.clear();
    }

    fn draw(&mut self, frame: &mut Frame, bounds: Rect, rows: Range<u16>, paper: &Paper) -> Status {
        let Some(pdfs) = &self.pdfs else {
            return Status::Unavailable;
        };
        let Ok(revision) = Revision::probe(pdfs, &paper.id) else {
            return Status::Unavailable;
        };

        let ready = self
            .cache
            .iter()
            .find(|(key, thumbnail)| {
                key.id == paper.id
                    && key.source.matches(paper, revision)
                    && thumbnail.matches_bounds(bounds.as_size())
            })
            .map(|(key, _)| key.clone());
        if let Some(key) = ready {
            let thumbnail = self.cache.get_mut(&key).unwrap();
            if let Some(upload) = thumbnail.draw_rows(frame, bounds, rows, self.behind_settings) {
                self.uploads.push(upload);
            }

            self.visible.push(key);

            return Status::Ready;
        }

        let key = Key {
            id: paper.id.clone(),
            source: Source {
                url: paper.pdf_url.clone(),
                revision,
            },
            bounds: bounds.as_size(),
        };
        let failed = self.failed(&key);
        self.visible.push(key.clone());

        if failed {
            return Status::Unavailable;
        }

        let active = self.active.as_ref().is_some_and(|job| job.key.id == key.id);
        Status::Loading { active }
    }

    pub(in crate::workspace) fn is_pending(&self) -> bool {
        self.active.is_some() || self.next_key().is_some()
    }

    fn next_key(&self) -> Option<&Key> {
        self.visible
            .iter()
            .find(|key| !self.cache.contains(key) && !self.failed(key))
    }

    fn failed(&self, key: &Key) -> bool {
        self.unavailable.get(&key.id) == Some(&key.source)
    }

    pub(in crate::workspace) fn poll(&mut self) -> bool {
        if self.finish_job() {
            // Draw again using the resolved source before picking more work from the frame.
            return true;
        }

        if self.active.is_none()
            && let Some(key) = self.next_key().cloned()
            && let Some(pdfs) = &self.pdfs
        {
            match Job::start(key.clone(), pdfs.clone(), self.renderer.clone()) {
                Ok(job) => self.active = Some(job),
                Err(_) => {
                    self.unavailable.insert(key.id, key.source);
                }
            }

            return true;
        }

        false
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
        let mut key = job.key.clone();
        if let Some((revision, thumbnail)) = result {
            self.unavailable.remove(&key.id);
            key.source.revision = revision;
            self.keep(key, thumbnail);
        } else {
            // A failed source stays failed across scrolls and resizes for this session.
            self.unavailable.insert(key.id, key.source);
        }

        true
    }

    fn keep(&mut self, key: Key, thumbnail: Thumbnail) {
        // Keep all thumbnails that fit on screen, even in an unusually tall terminal.
        let capacity = RETAINED_THUMBNAILS.get().max(self.visible.len());
        while self.cache.len() >= capacity {
            if let Some((_, thumbnail)) = self.cache.pop_lru() {
                self.retired.extend(thumbnail.uploaded_ids());
            }
        }
        self.cache.resize(NonZeroUsize::new(capacity).unwrap());
        self.cache.put(key, thumbnail);
    }

    pub(in crate::workspace) fn flush(&mut self, writer: &mut impl io::Write) -> io::Result<()> {
        for upload in self.uploads.drain(..) {
            writer.write_all(upload.as_bytes())?;
        }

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
                .flat_map(|(_, thumbnail)| thumbnail.uploaded_ids()),
        );
        self.cache.clear();

        self.flush(writer)
    }
}

impl Source {
    fn matches(&self, paper: &Paper, revision: Revision) -> bool {
        if let Revision::Cached(_) = revision {
            return self.revision == revision;
        }

        // A prepared cover can outlive its temporary PDF in the preview LRU.
        self.url == paper.pdf_url
            && (self.revision == revision
                || matches!(self.revision, Revision::Staged(_)) && revision == Revision::Missing)
    }
}

impl Revision {
    fn probe(pdfs: &PdfCache, id: &PaperId) -> io::Result<Self> {
        match pdfs.local_preview_pdf(id)? {
            Some(pdf) => Self::read(&pdf),
            None => Ok(Self::Missing),
        }
    }

    fn read(pdf: &PreviewPdf) -> io::Result<Self> {
        let revision = PdfRevision::read(pdf.path())?;

        Ok(match pdf {
            PreviewPdf::Cached(_) => Self::Cached(revision),
            PreviewPdf::Staged(_) => Self::Staged(revision),
        })
    }
}

struct Job {
    key: Key,
    cancelled: Arc<AtomicBool>,
    result: Receiver<io::Result<(Revision, Thumbnail)>>,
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
) -> io::Result<(Revision, Thumbnail)> {
    let _transfer = pdfs.reserve_pdf(&key.id, Some(cancelled))?;
    let pdf = match pdfs.local_preview_pdf(&key.id)? {
        Some(pdf) => pdf,
        None => pdfs.download_preview_pdf(&key.id, &key.source.url, cancelled)?,
    };
    let revision = Revision::read(&pdf)?;

    let thumbnail = match revision {
        Revision::Cached(revision) => {
            let image = pdfs.thumbnail_path(&key.id, revision.bytes)?;
            renderer.render_cached(pdf.path(), &image, revision, key.bounds, cancelled)?
        }
        _ => renderer.render(pdf.path(), key.bounds, cancelled)?,
    };
    pdfs.keep_preview(key.id.clone(), pdf);

    Ok((revision, thumbnail))
}
