use std::{
    collections::{HashMap, HashSet},
    io::{self, Write},
    num::NonZeroU32,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use image::DynamicImage;
use lru::LruCache;
use ratatui::{
    Frame,
    layout::{Position, Rect, Size},
};

use crate::{library::ReadingPosition, pdf::PdfDocument};

mod herdr;
mod layout;
mod raster;
mod terminal;
mod thumbnail;
mod worker;

use herdr::HerdrPlacement;
use layout::{DocumentLayout, PageDrag, PageHit, PageKey, Viewport, Zoom};
use terminal::{GraphicsBackend, PreparedPage, TmuxPassthrough, UploadCheck};
pub(crate) use terminal::{KITTY_PLACEHOLDER, sync_frame};
pub(crate) use thumbnail::{PdfRevision, Thumbnail, ThumbnailRenderer};
use worker::RasterJob;

// Retain a few recent prepared pages in addition to the pinned viewport and neighbors.
const PREPARED_HISTORY_PAGES: usize = 2;
// One visible render can start while a cancelled worker finishes and reaps its child.
const MAX_RASTER_JOBS: usize = 2;
// Give tmux time to verify the next upload while the last few rows scroll by.
const SEAM_UPLOAD_LEAD_ROWS: u16 = 6;
const SEAM_PREFETCH_DELAY: Duration = Duration::from_millis(40);
const PAN_STEP_COLUMNS: i32 = 4;

// Uploading an intermediate page can block later placements in Herdr for
// over a second. Allow another key repeat while the sharp raster is prepared.
const ZOOM_UPLOAD_DELAY: Duration = Duration::from_millis(120);

#[derive(Debug, PartialEq, Eq)]
pub enum GraphicsStatus {
    Loading,
    Failed,
    Pdf,
}

/// Document geometry to resume after a detour. Raster jobs and terminal images stay with the renderer.
pub(crate) struct PdfViewport {
    path: PathBuf,
    layout: DocumentLayout,
}

struct StagedUpload {
    key: PageKey,
    required: bool,
    start_at: Instant,
}

pub struct PageGraphics {
    backend: GraphicsBackend,
    occluded: bool,
    path: Option<PathBuf>,
    layout: Option<DocumentLayout>,
    displayed: Option<Viewport>,
    zoom_preview_until: Option<Instant>,
    displayed_area: Rect,
    painted_area: Rect,
    drag: Option<PageDrag>,
    wheel_anchor: Option<(Position, PageHit)>,
    rasters: HashMap<usize, Arc<DynamicImage>>,
    prepared: LruCache<PageKey, PreparedPage>,
    failed: HashSet<PageKey>,
    can_retry: bool,
    jobs: Vec<RasterJob>,
    last_requested: ReadingPosition,
    prefetch_previous: bool,
    staged_upload: Option<StagedUpload>,
    retired: Vec<NonZeroU32>,
    herdr_screen: Size,
    herdr_placements: Vec<HerdrPlacement>,
    _tmux_passthrough: Option<TmuxPassthrough>,
}

impl Default for PageGraphics {
    fn default() -> Self {
        Self::with_backend(GraphicsBackend::fallback())
    }
}

impl PageGraphics {
    /// Probe before the event loop starts reading terminal input.
    pub fn detect() -> Self {
        let (backend, tmux_passthrough) = GraphicsBackend::detect();

        Self {
            _tmux_passthrough: tmux_passthrough,
            ..Self::with_backend(backend)
        }
    }

    fn with_backend(backend: GraphicsBackend) -> Self {
        Self {
            backend,
            occluded: false,
            path: None,
            layout: None,
            displayed: None,
            zoom_preview_until: None,
            displayed_area: Rect::ZERO,
            painted_area: Rect::ZERO,
            drag: None,
            wheel_anchor: None,
            rasters: HashMap::new(),
            prepared: LruCache::unbounded(),
            failed: HashSet::new(),
            can_retry: false,
            jobs: Vec::new(),
            last_requested: ReadingPosition::default(),
            prefetch_previous: false,
            staged_upload: None,
            retired: Vec::new(),
            herdr_screen: Size::ZERO,
            herdr_placements: Vec::new(),
            _tmux_passthrough: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test() -> Self {
        Self::with_backend(GraphicsBackend::Kitty(terminal::KittyTerminal {
            cell: ratatui_image::FontSize::new(10, 20),
            tmux: false,
            compress: false,
            recovery_client: None,
        }))
    }

    pub(crate) fn thumbnail_renderer(&self) -> ThumbnailRenderer {
        ThumbnailRenderer::new(&self.backend)
    }

    pub(crate) fn uses_ghostty_tmux(&self) -> bool {
        matches!(&self.backend, GraphicsBackend::Kitty(terminal) if terminal.recovery_client.is_some())
    }

    pub fn can_retry(&self) -> bool {
        self.can_retry
    }

    pub fn retry(&mut self) {
        self.failed.clear();
        self.can_retry = false;
    }

    pub(crate) fn scroll(&mut self, position: ReadingPosition, rows: i32) -> ReadingPosition {
        self.layout
            .as_mut()
            .map_or(position, |layout| layout.scroll(position, rows))
    }

    pub(crate) fn displayed_position(&self) -> Option<ReadingPosition> {
        self.displayed.as_ref().map(|view| view.position)
    }

    /// A cold turn can leave the previous page visible until its replacement is ready.
    pub(crate) fn visible_page_for(&self, requested: ReadingPosition) -> Option<usize> {
        if self.occluded || self.displayed_area.is_empty() {
            return None;
        }

        self.displayed
            .as_ref()
            .filter(|view| view.requested_position == requested)
            .and_then(|view| view.slices.iter().max_by_key(|slice| slice.rows))
            .map(|slice| slice.key.page)
    }

    pub(crate) fn displayed_resume_position(&self) -> Option<ReadingPosition> {
        self.displayed.as_ref().map(Viewport::resume_position)
    }

    pub(crate) fn displayed_resume_position_for(
        &self,
        requested: ReadingPosition,
    ) -> Option<ReadingPosition> {
        self.displayed
            .as_ref()
            .filter(|view| view.requested_position == requested)
            .map(Viewport::resume_position)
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
            layout.position(position)
        } else {
            position
        };

        let zoom = layout.step_zoom(anchor.page, increase);
        self.reflow(document, layout.area, anchor.page, zoom);
        anchor
    }

    pub(crate) fn zoom_at(
        &mut self,
        document: &PdfDocument,
        point: Position,
        increase: bool,
    ) -> Option<ReadingPosition> {
        let hit = self.displayed.as_ref()?.hit(self.painted_area, point)?;
        let layout = self.layout.as_ref()?;
        let zoom = layout.step_zoom(hit.key.page, increase);
        if zoom == layout.zoom {
            return None;
        }

        // Repeated ticks should keep the same source point, even when each
        // individual step rounds to a terminal cell. A clamped edge can expose a new point.
        let anchor = match self.wheel_anchor {
            Some((previous, anchor)) if previous == point && anchor.still_under(hit) => anchor,
            _ => hit,
        };
        self.wheel_anchor = Some((point, anchor));

        self.reflow(document, layout.area, hit.key.page, zoom);
        let pointer = Position::new(point.x - self.painted_area.x, point.y - self.painted_area.y);
        Some(self.layout.as_mut()?.anchor_at(anchor, pointer))
    }

    pub(crate) fn begin_drag(&mut self, point: Position) {
        let (Some(view), Some(layout)) = (&self.displayed, &self.layout) else {
            return;
        };

        // Capture the painted slice even while a new scale is preparing. A click
        // only takes ownership. The reading position changes on the first motion.
        self.drag = view
            .hit(self.painted_area, point)
            .and_then(|hit| layout.begin_drag(hit, self.painted_area, point));
    }

    pub(crate) fn drag_to(&mut self, point: Position) -> Option<ReadingPosition> {
        let layout = self.layout.as_mut()?;
        let position = layout.drag_to(self.drag.as_mut()?, point)?;

        // A horizontal drag should keep the same source row as keyboard pan,
        // even when the displayed frame was rounded to a different grid.
        if let Some(view) = &self.displayed
            && layout.position(view.resume_position()) == position
        {
            return Some(view.resume_position());
        }

        Some(position)
    }

    pub(crate) fn end_drag(&mut self) {
        self.drag = None;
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
        !self.jobs.is_empty()
            || self.zoom_preview_until.is_some()
            || (self.staged_upload.is_some() && !self.occluded && !self.displayed_area.is_empty())
    }

    pub(crate) fn take_viewport(&mut self) -> Option<PdfViewport> {
        let path = self.path.take()?;
        let layout = self.layout.take()?;

        Some(PdfViewport { path, layout })
    }

    pub(crate) fn restore_viewport(&mut self, viewport: PdfViewport) {
        self.path = Some(viewport.path);
        self.layout = Some(viewport.layout);
    }

    pub fn clear(&mut self) {
        self.path = None;
        self.layout = None;
        self.displayed = None;
        self.zoom_preview_until = None;
        self.wheel_anchor = None;
        self.painted_area = Rect::ZERO;
        self.displayed_area = Rect::ZERO;
        self.staged_upload = None;
        self.end_drag();
        self.retry();
        self.rasters.clear();

        self.last_requested = ReadingPosition::default();
        self.prefetch_previous = false;

        for job in &self.jobs {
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
        if occluded {
            self.painted_area = Rect::ZERO;
            self.end_drag();
        }
    }

    pub(crate) fn begin_frame(&mut self, screen: Size) {
        self.displayed_area = Rect::ZERO;
        if !matches!(self.backend, GraphicsBackend::Herdr(_)) || self.herdr_screen == screen {
            return;
        }

        // Ratatui clears the terminal on resize. Herdr can reclaim regular images at that point.
        self.herdr_screen = screen;
        self.herdr_placements.clear();
        for (_, page) in self.prepared.iter_mut() {
            if let PreparedPage::Herdr { image, .. } = page {
                image.invalidate_upload();
            }
        }
    }

    pub(crate) fn is_occluded(&self) -> bool {
        self.occluded
    }

    /// A citation must never show the previous page under a new reference.
    pub(crate) fn draw_citation(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        document: &PdfDocument,
        page: usize,
    ) -> GraphicsStatus {
        if area.is_empty() {
            return GraphicsStatus::Pdf;
        }

        if self
            .displayed_position()
            .is_some_and(|position| position.page != page)
        {
            self.displayed = None;
        }
        self.set_document(document);
        if self.occluded {
            return self.paint_displayed(frame, area);
        }

        self.reflow(document, area.as_size(), page, Zoom::FitPage);
        self.poll();

        let position = ReadingPosition {
            page,
            ..ReadingPosition::default()
        };
        let layout = self.layout.as_ref().expect("layout for the citation");
        let mut desired = layout.viewport(position);
        // The continuous reader can fit part of the next page below a short page.
        desired.slices.truncate(1);
        let candidates = [desired.slices[0].key];
        self.draw_viewport(frame, area, document, desired, &candidates)
    }

    /// Draw all visible page slices together. A cold page never partially replaces a frame.
    pub(crate) fn draw(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        document: &PdfDocument,
        position: ReadingPosition,
    ) -> GraphicsStatus {
        if area != self.painted_area {
            self.end_drag();
        }
        self.painted_area = Rect::ZERO;

        if area.is_empty() {
            return GraphicsStatus::Pdf;
        }

        // Keep the last displayed pages ready underneath the dialog. The cell
        // raster can be dimmed without changing Kitty's image-addressing colors.
        if self.occluded {
            return self.paint_displayed(frame, area);
        }

        self.update_layout(area, document, position.page);
        self.poll();

        let layout = self.layout.as_ref().expect("layout for the visible pane");
        let desired = layout.viewport(position);
        let candidates = self.candidate_pages(&desired);
        self.draw_viewport(frame, area, document, desired, &candidates)
    }

    fn draw_viewport(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        document: &PdfDocument,
        desired: Viewport,
        candidates: &[PageKey],
    ) -> GraphicsStatus {
        self.start_job(document, &desired, candidates);

        self.can_retry = desired
            .slices
            .iter()
            .any(|slice| self.failed.contains(&slice.key));

        let ready = self.can_present(&desired);
        if let Some(preview) = self.zoom_preview(&desired, ready) {
            self.displayed = Some(preview);
        } else {
            self.zoom_preview_until = None;
            if ready {
                self.stage_approaching_page(&desired);
                self.displayed = Some(desired);
            }
        }

        self.keep_pages(candidates);

        let status = self.paint_displayed(frame, area);
        if self.can_retry {
            self.painted_area = Rect::ZERO;
            self.end_drag();
            return GraphicsStatus::Failed;
        }

        status
    }

    // Herdr can crop an existing upload while the worker prepares sharp pixels.
    // Delay only the new transfer, even if a reversal already warmed the raster.
    fn zoom_preview(&mut self, desired: &Viewport, ready: bool) -> Option<Viewport> {
        let displayed = self.displayed.as_ref()?;
        if !matches!(self.backend, GraphicsBackend::Herdr(_))
            || self.can_retry
            || displayed.size != desired.size
        {
            return None;
        }

        let zoom_changed = displayed.percent != desired.percent;
        if !zoom_changed && self.zoom_preview_until.is_none() {
            // Continue panning a slow preview after the upload delay expires.
            let previewing = displayed
                .slices
                .iter()
                .any(|slice| slice.prepared_key != slice.key);
            if ready || !previewing {
                return None;
            }
        }

        let mut preview = desired.clone();
        let mut reused = false;
        for slice in &mut preview.slices {
            if self
                .prepared
                .peek(&slice.key)
                .and_then(PreparedPage::uploaded_id)
                .is_some()
            {
                continue;
            }

            // Zooming out can bring a previously visited neighbor back into view.
            let (key, _) = self
                .prepared
                .iter()
                .filter(|(key, page)| key.page == slice.key.page && page.uploaded_id().is_some())
                .max_by_key(|(key, _)| key.cells.width)?;

            slice.prepared_key = *key;
            reused = true;
        }

        if !reused {
            return None;
        }

        if zoom_changed {
            self.zoom_preview_until = Some(Instant::now() + ZOOM_UPLOAD_DELAY);
        }

        Some(preview)
    }

    fn stage_approaching_page(&mut self, desired: &Viewport) {
        if !self.uses_ghostty_tmux() || self.staged_upload.is_some() {
            return;
        }

        let Some(displayed) = &self.displayed else {
            return;
        };

        let ([previous], [current]) = (displayed.slices.as_slice(), desired.slices.as_slice())
        else {
            return;
        };

        if previous.key != current.key || displayed.size != desired.size {
            return;
        }

        let remaining = current.key.cells.height - current.skip - current.rows;
        let neighbor = if current.skip > previous.skip && remaining <= SEAM_UPLOAD_LEAD_ROWS {
            current.key.page + 1
        } else if current.skip < previous.skip && current.skip <= SEAM_UPLOAD_LEAD_ROWS {
            current.key.page - 1
        } else {
            return;
        };

        if let Some(key) = self.layout.as_ref().and_then(|layout| layout.key(neighbor))
            && self
                .prepared
                .peek(&key)
                .is_some_and(PreparedPage::needs_staged_upload)
        {
            // Give queued input and the visible frame priority over a speculative transfer.
            self.staged_upload = Some(StagedUpload {
                key,
                required: false,
                start_at: Instant::now() + SEAM_PREFETCH_DELAY,
            });
        }
    }

    fn can_present(&mut self, desired: &Viewport) -> bool {
        if let Some(upload) = &mut self.staged_upload {
            let key = upload.key;
            let visible = desired.slices.iter().any(|slice| slice.key == key);

            if visible && desired.slices.len() > 1 {
                upload.required = true;
                return false;
            }

            if visible {
                // A full-page turn uses normal visible-page recovery, even mid-upload.
                self.staged_upload = None;
            } else if desired.slices.len() > 1 {
                // A reversal needs the staging slot for the opposite seam. Never
                // reuse a transfer that did not finish its discard check.
                self.staged_upload = None;
                self.retire_page(key);
            } else {
                upload.required = false;
            }
        }

        if desired
            .slices
            .iter()
            .any(|slice| !self.prepared.contains(&slice.key))
        {
            return false;
        }

        // During a seam scroll, keep the already visible pages in place while
        // tmux forwards the new bitmap and checks for discarded output.
        let same_size = self
            .displayed
            .as_ref()
            .is_some_and(|displayed| displayed.size == desired.size);
        if same_size
            && desired.slices.len() > 1
            && let Some(incoming) = desired.slices.iter().find(|slice| {
                self.prepared
                    .peek(&slice.key)
                    .is_some_and(PreparedPage::needs_staged_upload)
            })
        {
            self.staged_upload = Some(StagedUpload {
                key: incoming.key,
                required: true,
                start_at: Instant::now(),
            });
            return false;
        }

        true
    }

    fn paint_displayed(&mut self, frame: &mut Frame, area: Rect) -> GraphicsStatus {
        let Some(displayed) = &self.displayed else {
            return GraphicsStatus::Loading;
        };

        for slice in &displayed.slices {
            let slice_area = slice.area(area);
            let image = self
                .prepared
                .get_mut(&slice.prepared_key)
                .expect("displayed page retained");

            if slice.prepared_key != slice.key {
                image.draw_zoom_preview(frame, slice_area, *slice);
            } else if self.occluded {
                image.draw_cell_raster(frame, slice_area, slice.skip, slice.left);
            } else {
                image.draw(frame, slice_area, slice.skip, slice.left);
            }
        }

        if !self.occluded {
            self.painted_area = area;
        }
        self.displayed_area = area;
        GraphicsStatus::Pdf
    }

    fn set_document(&mut self, document: &PdfDocument) {
        if self.path.as_deref() != Some(document.path()) {
            self.clear();
            self.path = Some(document.path().to_owned());
        }
    }

    fn update_layout(&mut self, area: Rect, document: &PdfDocument, page: usize) {
        self.set_document(document);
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

    fn candidate_pages(&mut self, desired: &Viewport) -> Vec<PageKey> {
        // A fast swipe can return to the displayed frame without ever painting
        // the far page. Remember the last motion across worker completion redraws.
        let last = self.last_requested;
        let previous_position = (last.page, last.pdf_scroll_row);
        let requested_position = (desired.position.page, desired.position.pdf_scroll_row);

        if requested_position != previous_position {
            self.prefetch_previous = requested_position < previous_position;
            self.last_requested = desired.position;
        }

        let layout = self.layout.as_ref().expect("layout for the visible pane");
        let mut keys: Vec<_> = desired.slices.iter().map(|slice| slice.key).collect();
        let previous = layout.key(desired.position.page - 1);
        let next = keys.last().and_then(|last| layout.key(last.page + 1));
        let neighbors = if self.prefetch_previous {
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
            keep.extend(displayed.slices.iter().map(|slice| slice.prepared_key));
        }

        let mut history: Vec<_> = self
            .prepared
            .iter()
            .filter(|(key, _)| !keep.contains(key))
            .map(|(key, page)| (*key, page.uploaded_id().is_some()))
            .collect();

        // Neighbor prefetch finishes after the visible page. Keep recently used
        // tmux uploads ahead of those speculative pages when reversing zoom.
        if let GraphicsBackend::Kitty(terminal) = &self.backend
            && terminal.tmux
        {
            history.sort_by_key(|(_, uploaded)| !uploaded);
        }

        for (key, _) in history.into_iter().skip(PREPARED_HISTORY_PAGES) {
            if self
                .staged_upload
                .as_ref()
                .is_some_and(|upload| upload.key == key)
            {
                self.staged_upload = None;
            }

            self.retire_page(key);
        }

        // Keep one source per physical page across widths. A speculative completion
        // must not evict pixels needed by either viewport or the retained history.
        let mut source_pages: HashSet<_> = keep.iter().map(|key| key.page).collect();
        source_pages.extend(self.prepared.iter().map(|(key, _)| key.page));
        self.rasters.retain(|page, _| source_pages.contains(page));

        self.failed.retain(|key| keep.contains(key));
    }

    fn retire_page(&mut self, key: PageKey) {
        if let Some(id) = self.prepared.pop(&key).and_then(|page| page.uploaded_id()) {
            self.retired.push(id);
        }
    }

    pub fn poll(&mut self) -> bool {
        // A completed raster may be waiting only for the last key repeat.
        let upload_due = self
            .zoom_preview_until
            .take_if(|deadline| Instant::now() >= *deadline)
            .is_some();
        let outstanding = self.jobs.len();

        self.jobs.retain(|job| {
            let Some(output) = job.try_finish() else {
                return true;
            };

            if job.is_cancelled() {
                return false;
            }

            match output {
                Ok((raster, prepared)) => {
                    self.rasters.insert(job.key.page, raster);
                    self.prepared.put(job.key, prepared);
                }
                Err(_) => {
                    self.failed.insert(job.key);
                }
            }

            false
        });

        upload_due || self.jobs.len() != outstanding
    }

    fn start_job(&mut self, document: &PdfDocument, desired: &Viewport, candidates: &[PageKey]) {
        let needs_page = |key: &PageKey| !self.prepared.contains(key) && !self.failed.contains(key);
        let Some(&key) = candidates.iter().find(|key| needs_page(key)) else {
            // A brief return to fully cached pages should not restart prefetch
            // when the reader crosses the same seam again.
            return;
        };

        let waiting_for_pixels = desired.slices.iter().any(|slice| needs_page(&slice.key));
        if let Some(job) = self.jobs.iter().find(|job| !job.is_cancelled()) {
            // Across widths, only wait for a source raster we still need.
            let missing_source = !self.rasters.contains_key(&job.key.page);
            let helps_viewport = desired.slices.iter().any(|slice| {
                slice.key == job.key
                    || (missing_source && slice.key.page == job.key.page && needs_page(&slice.key))
            });

            // When both neighbors are cold, a reversal changes which one comes first.
            if helps_viewport || job.key == key {
                return;
            }

            job.cancel();
        }

        // Only visible work can overlap cancellation. When both slots are busy,
        // poll triggers a redraw for the latest request as soon as either is free.
        if self.jobs.len() >= MAX_RASTER_JOBS || (!waiting_for_pixels && !self.jobs.is_empty()) {
            return;
        }

        let raster = self.rasters.get(&key.page).cloned();
        match RasterJob::start(document, key, self.backend.clone(), raster) {
            Ok(job) => self.jobs.push(job),
            Err(_) => {
                self.failed.insert(key);
            }
        }
    }

    /// Called in the synchronized frame after Ratatui publishes the terminal buffer.
    pub fn flush(&mut self, writer: &mut impl Write) -> io::Result<()> {
        if matches!(self.backend, GraphicsBackend::Herdr(_)) {
            self.flush_herdr_placements(writer)?;
        }

        if let GraphicsBackend::Kitty(terminal) | GraphicsBackend::Herdr(terminal) = &self.backend {
            for id in self.retired.drain(..) {
                terminal.delete(writer, id)?;
            }
        }

        writer.flush()
    }

    fn flush_herdr_placements(&mut self, writer: &mut impl Write) -> io::Result<()> {
        let mut next = Vec::new();
        // A dialog paints over the cell raster. Hide the native layer until
        // the dialog closes so it cannot cover the dialog.
        if !self.occluded
            && !self.displayed_area.is_empty()
            && let Some(displayed) = &self.displayed
        {
            for slice in &displayed.slices {
                let area = slice.area(self.displayed_area);
                if area.is_empty() {
                    continue;
                }

                let Some(PreparedPage::Herdr { image, .. }) =
                    self.prepared.peek_mut(&slice.prepared_key)
                else {
                    unreachable!("displayed Herdr page retained");
                };
                let placement = image.placement(area, *slice);
                if !self.herdr_placements.contains(&placement) {
                    image.upload(writer)?;
                    placement.show(writer)?;
                }
                next.push(placement);
            }
        }

        for previous in &self.herdr_placements {
            if !next.iter().any(|current| current.id == previous.id) {
                previous.hide(writer)?;
            }
        }
        self.herdr_placements = next;

        Ok(())
    }

    pub(crate) fn recover_uploads(&mut self, writer: &mut impl Write) -> io::Result<bool> {
        // A failed turn disables pointer hits while the previous PDF stays visible.
        if self.occluded || self.displayed_area.is_empty() {
            return Ok(false);
        }

        let GraphicsBackend::Kitty(terminal) = &self.backend else {
            return Ok(false);
        };
        if terminal.recovery_client.is_none() {
            return Ok(false);
        }

        let Some(displayed) = &self.displayed else {
            return Ok(false);
        };
        let now = Instant::now();
        let mut replayed = false;
        let mut staging_finished = false;

        for slice in &displayed.slices {
            if slice.area(self.displayed_area).is_empty() {
                continue;
            }

            if let Some(page) = self.prepared.peek_mut(&slice.key) {
                replayed |= page.check_upload(writer, now)? == UploadCheck::Replayed;
            }
        }

        // Send off-screen pixels after the synchronized frame. A large transfer
        // must not hold the visible scroll behind it or lose the frame terminator.
        if let Some(upload) = &self.staged_upload
            && (upload.required || now >= upload.start_at)
        {
            let key = upload.key;
            let required = upload.required;
            let page = self.prepared.peek_mut(&key).expect("staged page retained");

            if page.needs_staged_upload() {
                page.stage_upload(writer)?;
                writer.flush()?;
            }

            match page.check_upload(writer, now)? {
                UploadCheck::Waiting => {}
                UploadCheck::Replayed => replayed = true,
                UploadCheck::Settled => {
                    self.staged_upload = None;
                    staging_finished = true;
                }
                UploadCheck::Failed => {
                    self.staged_upload = None;
                    self.retire_page(key);
                    if required {
                        self.failed.insert(key);
                    }
                    staging_finished = true;
                }
            }
        }

        if replayed {
            writer.flush()?;
        }

        Ok(staging_finished)
    }

    pub fn shutdown(&mut self, writer: &mut impl Write) -> io::Result<()> {
        self.clear();
        self.jobs.clear();
        self.flush(writer)
    }
}

#[cfg(test)]
mod tests;
