use std::{
    collections::{HashMap, HashSet},
    io::{self, Write},
    num::{NonZeroU32, NonZeroUsize},
    path::PathBuf,
    sync::Arc,
};

use image::DynamicImage;
use lru::LruCache;
use ratatui::{Frame, layout::Rect};

use crate::{library::ReadingPosition, pdf::PdfDocument};

mod layout;
mod raster;
mod terminal;
mod worker;

use layout::{DocumentLayout, PageKey, Viewport};
use terminal::{GraphicsBackend, PreparedPage};
use worker::RasterJob;

const RASTER_CACHE_PAGES: NonZeroUsize = NonZeroUsize::new(3).unwrap();

#[derive(Debug, PartialEq, Eq)]
pub enum GraphicsStatus {
    Loading,
    Failed,
    Pdf,
}

pub struct PageGraphics {
    backend: GraphicsBackend,
    occluded: bool,
    path: Option<PathBuf>,
    layout: Option<DocumentLayout>,
    displayed: Option<Viewport>,
    rasters: LruCache<usize, Arc<DynamicImage>>,
    prepared: HashMap<PageKey, PreparedPage>,
    failed: HashSet<PageKey>,
    can_retry: bool,
    job: Option<RasterJob>,
    retired: Vec<NonZeroU32>,
}

impl Default for PageGraphics {
    fn default() -> Self {
        Self::with_backend(GraphicsBackend::fallback())
    }
}

impl PageGraphics {
    /// Probe before the event loop starts reading terminal input.
    pub fn detect() -> Self {
        Self::with_backend(GraphicsBackend::detect())
    }

    fn with_backend(backend: GraphicsBackend) -> Self {
        Self {
            backend,
            occluded: false,
            path: None,
            layout: None,
            displayed: None,
            rasters: LruCache::new(RASTER_CACHE_PAGES),
            prepared: HashMap::new(),
            failed: HashSet::new(),
            can_retry: false,
            job: None,
            retired: Vec::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test() -> Self {
        Self::with_backend(GraphicsBackend::Kitty(terminal::KittyTerminal {
            cell: ratatui_image::FontSize::new(10, 20),
            tmux: false,
            compress: false,
        }))
    }

    pub fn can_retry(&self) -> bool {
        self.can_retry
    }

    pub fn retry(&mut self) {
        self.failed.clear();
        self.can_retry = false;
    }

    pub(crate) fn scroll(&self, position: ReadingPosition, rows: i32) -> ReadingPosition {
        self.layout
            .as_ref()
            .map_or(position, |layout| layout.scroll(position, rows))
    }

    pub(crate) fn displayed_position(&self) -> Option<ReadingPosition> {
        self.displayed.as_ref().map(|view| view.position)
    }

    pub fn is_pending(&self) -> bool {
        self.job.is_some()
    }

    pub fn clear(&mut self) {
        self.path = None;
        self.layout = None;
        self.displayed = None;
        self.retry();
        self.rasters.clear();

        if let Some(job) = &self.job {
            job.cancel();
        }

        for (_, page) in self.prepared.drain() {
            if let Some(id) = page.uploaded_id() {
                self.retired.push(id);
            }
        }
    }

    pub(crate) fn set_occluded(&mut self, occluded: bool) {
        self.occluded = occluded;
    }

    /// Draw all visible page slices together. A cold page never partially replaces a frame.
    pub(crate) fn draw(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        document: &PdfDocument,
        position: ReadingPosition,
    ) -> GraphicsStatus {
        if area.is_empty() {
            return GraphicsStatus::Pdf;
        }

        // The workspace paints dialogs after the reader. Draw only already displayed
        // pages while an overlay is open so it cannot eat a pending Kitty upload.
        if self.occluded {
            return self.paint_displayed(frame, area);
        }

        self.update_layout(area, document);
        self.poll();

        let layout = self.layout.as_ref().expect("layout for the visible pane");
        let desired = layout.viewport(position);
        let candidates = self.candidate_pages(layout, &desired);
        self.can_retry = desired
            .slices
            .iter()
            .any(|slice| self.failed.contains(&slice.key));

        if desired
            .slices
            .iter()
            .all(|slice| self.prepared.contains_key(&slice.key))
        {
            self.displayed = Some(desired);
        }

        self.keep_pages(&candidates);
        self.start_job(document, &candidates);

        if self.can_retry {
            return GraphicsStatus::Failed;
        }

        self.paint_displayed(frame, area)
    }

    fn paint_displayed(&mut self, frame: &mut Frame, area: Rect) -> GraphicsStatus {
        let Some(displayed) = &self.displayed else {
            return GraphicsStatus::Loading;
        };

        for slice in &displayed.slices {
            let image = self
                .prepared
                .get_mut(&slice.key)
                .expect("displayed page retained");
            if !self.occluded || image.can_paint_behind_dialog() {
                image.draw(frame, slice.area(area), slice.skip);
            }
        }

        GraphicsStatus::Pdf
    }

    fn update_layout(&mut self, area: Rect, document: &PdfDocument) {
        if self.path.as_deref() != Some(document.path()) {
            self.clear();
            self.path = Some(document.path().to_owned());
        }

        if self
            .layout
            .as_ref()
            .is_none_or(|layout| layout.area != area.as_size())
        {
            self.layout = Some(DocumentLayout::new(
                area.as_size(),
                self.backend.cell(),
                document.dimensions(),
            ));
        }
    }

    fn candidate_pages(&self, layout: &DocumentLayout, desired: &Viewport) -> Vec<PageKey> {
        let mut keys: Vec<_> = desired.slices.iter().map(|slice| slice.key).collect();

        let previous = layout.key(desired.position.page - 1);
        let next = keys.last().and_then(|last| layout.key(last.page + 1));
        let moving_back = self.displayed_position().is_some_and(|displayed| {
            (displayed.page, displayed.pdf_scroll_row)
                > (desired.position.page, desired.position.pdf_scroll_row)
        });
        let neighbors = if moving_back {
            [previous, next]
        } else {
            [next, previous]
        };
        keys.extend(neighbors.into_iter().flatten());

        keys
    }

    fn keep_pages(&mut self, candidates: &[PageKey]) {
        let mut keep: HashSet<_> = candidates.iter().copied().collect();
        if let Some(displayed) = &self.displayed {
            keep.extend(displayed.slices.iter().map(|slice| slice.key));
        }

        self.prepared.retain(|key, page| {
            if keep.contains(key) {
                return true;
            }

            if let Some(id) = page.uploaded_id() {
                self.retired.push(id);
            }

            false
        });
        self.failed.retain(|key| keep.contains(key));
    }

    pub fn poll(&mut self) -> bool {
        let Some(job) = self.job.as_ref() else {
            return false;
        };
        let Some(output) = job.try_finish() else {
            return false;
        };
        let job = self.job.take().expect("completed raster job");

        if !job.is_cancelled() {
            match output {
                Ok((raster, prepared)) => {
                    self.rasters.put(job.key.page, raster);
                    self.prepared.insert(job.key, prepared);
                }
                Err(_) => {
                    self.failed.insert(job.key);
                }
            }
        }

        true
    }

    fn start_job(&mut self, document: &PdfDocument, candidates: &[PageKey]) {
        let needed = candidates
            .iter()
            .find(|key| !self.prepared.contains_key(*key) && !self.failed.contains(*key))
            .copied();

        if let Some(job) = &self.job {
            if !candidates.iter().any(|key| key.page == job.key.page) {
                job.cancel();
            }

            return;
        }

        if let Some(key) = needed {
            let raster = self.rasters.get(&key.page).cloned();
            match RasterJob::start(document, key, self.backend.clone(), raster) {
                Ok(job) => self.job = Some(job),
                Err(_) => {
                    self.failed.insert(key);
                    self.can_retry = true;
                }
            }
        }
    }

    /// Called in the synchronized frame after Ratatui publishes the new placeholders.
    pub fn flush_retired(&mut self, writer: &mut impl Write) -> io::Result<()> {
        if let GraphicsBackend::Kitty(terminal) = self.backend
            && !self.retired.is_empty()
        {
            for id in self.retired.drain(..) {
                terminal.delete(writer, id)?;
            }

            writer.flush()?;
        }

        Ok(())
    }

    pub fn shutdown(&mut self, writer: &mut impl Write) -> io::Result<()> {
        self.clear();
        self.job = None;
        self.flush_retired(writer)
    }
}

#[cfg(test)]
mod tests;
