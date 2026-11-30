use std::{
    collections::{HashMap, HashSet},
    io::{self, Write},
    num::NonZeroU32,
    path::PathBuf,
    sync::Arc,
};

use image::DynamicImage;
use lru::LruCache;
use ratatui::{
    Frame,
    layout::{Rect, Size},
};

use crate::{library::ReadingPosition, pdf::PdfDocument};

mod layout;
mod raster;
mod terminal;
mod thumbnail;
mod worker;

use layout::{DocumentLayout, PageKey, Viewport, Zoom};
use terminal::{GraphicsBackend, PreparedPage};
pub(crate) use thumbnail::{Thumbnail, ThumbnailRenderer};
use worker::RasterJob;

// Retain a few recent prepared pages in addition to the pinned viewport and neighbors.
const PREPARED_HISTORY_PAGES: usize = 2;
const PAN_STEP_COLUMNS: i16 = 4;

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
    rasters: HashMap<usize, Arc<DynamicImage>>,
    prepared: LruCache<PageKey, PreparedPage>,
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
            rasters: HashMap::new(),
            prepared: LruCache::unbounded(),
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

    pub(crate) fn thumbnail_renderer(&self) -> ThumbnailRenderer {
        ThumbnailRenderer::new(&self.backend)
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

    pub(crate) fn displayed_percent(&self) -> Option<u16> {
        self.displayed.as_ref().map(|view| view.percent)
    }

    pub(crate) fn zoom(
        &mut self,
        document: &PdfDocument,
        position: ReadingPosition,
        increase: bool,
    ) -> ReadingPosition {
        let Some(layout) = &self.layout else {
            return position;
        };

        // Older positions contain only a row. Give it a reference height
        // before changing scale so it continues to point at the same content.
        let anchor = if position.pdf_scroll_page_rows == 0 {
            layout.scroll(position, 0)
        } else {
            position
        };

        let zoom = layout.step_zoom(anchor.page, increase);
        self.reflow(document, layout.area, anchor.page, zoom);
        anchor
    }

    pub(crate) fn fit_page(&mut self, document: &PdfDocument, page: usize) {
        if let Some(layout) = &self.layout {
            self.reflow(document, layout.area, page, Zoom::FitPage);
            self.reset_pan();
        }
    }

    pub(crate) fn pan(&mut self, page: usize, right: bool) {
        if let Some(layout) = &mut self.layout {
            let columns = if right {
                PAN_STEP_COLUMNS
            } else {
                -PAN_STEP_COLUMNS
            };
            layout.pan(page, columns);
        }
    }

    pub(crate) fn reset_pan(&mut self) {
        if let Some(layout) = &mut self.layout {
            layout.reset_pan();
        }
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

        self.retired.extend(
            self.prepared
                .iter()
                .filter_map(|(_, page)| page.uploaded_id()),
        );
        self.prepared.clear();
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

        self.update_layout(area, document, position.page);
        self.poll();

        let layout = self.layout.as_ref().expect("layout for the visible pane");
        let desired = layout.viewport(position);
        let candidates = self.candidate_pages(layout, &desired);
        self.start_job(document, &desired, &candidates);

        self.can_retry = desired
            .slices
            .iter()
            .any(|slice| self.failed.contains(&slice.key));

        if desired
            .slices
            .iter()
            .all(|slice| self.prepared.contains(&slice.key))
        {
            self.displayed = Some(desired);
        }

        self.keep_pages(&candidates);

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
                image.draw(frame, slice.area(area), slice.skip, slice.left);
            }
        }

        GraphicsStatus::Pdf
    }

    fn update_layout(&mut self, area: Rect, document: &PdfDocument, page: usize) {
        if self.path.as_deref() != Some(document.path()) {
            self.clear();
            self.path = Some(document.path().to_owned());
        }

        let zoom = self
            .layout
            .as_ref()
            .map_or(Zoom::default(), |layout| layout.zoom);
        self.reflow(document, area.as_size(), page, zoom);
    }

    fn reflow(&mut self, document: &PdfDocument, area: Size, page: usize, zoom: Zoom) {
        if self
            .layout
            .as_ref()
            .is_some_and(|layout| layout.area == area && layout.zoom == zoom)
        {
            return;
        }

        let crop_in_worker = matches!(self.backend, GraphicsBackend::Fixed(_));
        let mut layout = DocumentLayout::new(
            area,
            self.backend.cell(),
            document.dimensions(),
            zoom,
            crop_in_worker,
        );

        if let Some(previous) = &self.layout {
            layout.restore_pan(previous, page);
        }

        self.layout = Some(layout);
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

        let evicted: Vec<_> = self
            .prepared
            .iter()
            .map(|(key, _)| *key)
            .filter(|key| !keep.contains(key))
            .skip(PREPARED_HISTORY_PAGES)
            .collect();

        for key in evicted {
            if let Some(id) = self.prepared.pop(&key).and_then(|page| page.uploaded_id()) {
                self.retired.push(id);
            }
        }

        // Keep one source per physical page across widths. A speculative completion
        // must not evict pixels needed by either viewport or the retained history.
        let mut source_pages: HashSet<_> = keep.iter().map(|key| key.page).collect();
        source_pages.extend(self.prepared.iter().map(|(key, _)| key.page));
        self.rasters.retain(|page, _| source_pages.contains(page));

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
                    self.rasters.insert(job.key.page, raster);
                    self.prepared.put(job.key, prepared);
                }
                Err(_) => {
                    self.failed.insert(job.key);
                }
            }
        }

        true
    }

    fn start_job(&mut self, document: &PdfDocument, desired: &Viewport, candidates: &[PageKey]) {
        let needs_page = |key: &PageKey| !self.prepared.contains(key) && !self.failed.contains(key);

        if let Some(job) = &self.job {
            let mut visible = desired.slices.iter().map(|slice| &slice.key);
            let waiting_for_pixels = visible.clone().any(needs_page);
            let job_is_visible = visible.any(|key| key.page == job.key.page);

            // Let speculative work finish while the requested viewport is warm.
            // A cold viewport takes precedence over a job for an off-screen page.
            if waiting_for_pixels && !job_is_visible {
                job.cancel();
            }

            return;
        }

        if let Some(&key) = candidates.iter().find(|key| needs_page(key)) {
            let raster = self.rasters.get(&key.page).cloned();
            match RasterJob::start(document, key, self.backend.clone(), raster) {
                Ok(job) => self.job = Some(job),
                Err(_) => {
                    self.failed.insert(key);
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
