use std::{
    env,
    io::{self, Write},
    num::{NonZeroU32, NonZeroUsize},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    thread::{self, JoinHandle},
};

use image::DynamicImage;
use lru::LruCache;
use ratatui::{
    Frame,
    layout::{Rect, Size},
};
use ratatui_image::{Image, protocol::Protocol};

#[path = "page_graphics/raster.rs"]
mod raster;
#[path = "page_graphics/terminal.rs"]
mod terminal;

use terminal::KittyTerminal;

// Keep the active page and two neighbors without caching viewport-specific uploads.
const RASTER_CACHE_PAGES: NonZeroUsize = NonZeroUsize::new(3).unwrap();

#[derive(Debug, PartialEq, Eq)]
pub enum GraphicsStatus<'a> {
    Text,
    Loading,
    Failed(&'a str),
    Pdf,
}

pub struct PageGraphics {
    backend: GraphicsBackend,
    show_text: bool,
    occluded: bool,
    viewport: Option<PageViewport>,
    rasters: LruCache<NonZeroUsize, Arc<DynamicImage>>,
    job: Option<RenderJob>,
    prepared: Option<(PageViewport, PreparedPage)>,
    failure: Option<String>,
    presented: Option<NonZeroU32>,
    retired: Vec<NonZeroU32>,
}

#[derive(Clone, Copy)]
enum GraphicsBackend {
    Unavailable,
    DeferredHerdr,
    HerdrProbeFailed,
    Kitty(KittyTerminal),
}

impl Default for PageGraphics {
    fn default() -> Self {
        Self::with_terminal(None)
    }
}

impl PageGraphics {
    /// Probe before the event loop starts reading terminal input.
    pub fn detect() -> Self {
        // Herdr can answer a Kitty probe even when its outer client cannot display images.
        if env::var_os("HERDR_PANE_ID").is_some() {
            return Self {
                backend: GraphicsBackend::DeferredHerdr,
                ..Self::default()
            };
        }

        Self::with_terminal(KittyTerminal::detect())
    }

    fn with_terminal(terminal: Option<KittyTerminal>) -> Self {
        Self {
            backend: terminal.map_or(GraphicsBackend::Unavailable, GraphicsBackend::Kitty),
            show_text: false,
            occluded: false,
            viewport: None,
            rasters: LruCache::new(RASTER_CACHE_PAGES),
            job: None,
            prepared: None,
            failure: None,
            presented: None,
            retired: Vec::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test() -> Self {
        Self::with_terminal(Some(KittyTerminal {
            cell: ratatui_image::FontSize::new(10, 20),
            tmux: false,
            compress: false,
        }))
    }

    pub fn toggle(&mut self) -> bool {
        match self.backend {
            GraphicsBackend::Unavailable => return false,
            GraphicsBackend::Kitty(_) => self.show_text = !self.show_text,
            GraphicsBackend::DeferredHerdr | GraphicsBackend::HerdrProbeFailed => {
                // The key event has been read. Probe before the event loop reads input again.
                self.backend = KittyTerminal::detect()
                    .map_or(GraphicsBackend::HerdrProbeFailed, GraphicsBackend::Kitty);
            }
        }

        self.clear();

        true
    }

    pub fn can_retry(&self) -> bool {
        self.failure.is_some()
    }

    pub fn retry(&mut self) {
        self.failure = None;
    }

    /// Return the next graphic offset, or let the reader scroll its text.
    pub fn scroll(&self, page: usize, scroll_row: u32, rows: i32) -> Option<u32> {
        if self.failure.is_some() {
            return None;
        }

        let viewport = self.viewport.as_ref()?;
        if viewport.source.page.get() != page {
            return None;
        }

        // The first image establishes how far the page can scroll at this size.
        let Some((_, image)) = self.prepared.as_ref() else {
            return Some(scroll_row);
        };

        let visible_row = scroll_row.min(image.max_scroll_row);
        let requested_row = visible_row.saturating_add_signed(rows);

        Some(requested_row.min(image.max_scroll_row))
    }

    pub fn is_pending(&self) -> bool {
        self.job.is_some()
    }

    pub fn can_toggle(&self) -> bool {
        !matches!(self.backend, GraphicsBackend::Unavailable)
    }

    pub fn clear(&mut self) {
        self.set_viewport(None);
        self.set_presented(None);
    }

    pub(crate) fn set_occluded(&mut self, occluded: bool) {
        self.occluded = occluded;
        if occluded {
            self.suspend();
        }
    }

    fn suspend(&mut self) {
        // The terminal deletes the upload while a modal is visible. Keep the
        // viewport and raster cache so revealing the reader only needs a new upload.
        if self.presented.is_some() {
            self.prepared = None;
            self.set_presented(None);
        }
    }

    /// Call with the center content rectangle, or clear when leaving the reader.
    pub fn draw(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        page: Option<(&Path, NonZeroUsize)>,
        scroll_row: u32,
    ) -> GraphicsStatus<'_> {
        if self.occluded {
            return GraphicsStatus::Text;
        }

        let viewport = self.viewport_for(area, page, scroll_row);
        self.set_viewport(viewport);
        self.poll();

        if self.viewport.is_none() {
            self.set_presented(None);
            if matches!(self.backend, GraphicsBackend::HerdrProbeFailed) {
                return GraphicsStatus::Failed("Kitty graphics are unavailable in this pane.");
            }

            return GraphicsStatus::Text;
        }

        self.start_job();

        // Keep the current slice visible while scrolling within the same page and pane size.
        // Changing the physical page or resizing clears it in set_viewport.
        if let Some((_, prepared)) = self.prepared.as_ref() {
            let cells = prepared.protocol.size();
            let x = area.x + area.width.saturating_sub(cells.width) / 2;
            let target = Rect::new(x, area.y, cells.width, cells.height);
            let image_id = prepared.id;

            frame.render_widget(Image::new(&prepared.protocol), target);
            self.set_presented(Some(image_id));

            return GraphicsStatus::Pdf;
        }

        self.set_presented(None);

        if let Some(error) = self.failure.as_deref() {
            return GraphicsStatus::Failed(error);
        }

        GraphicsStatus::Loading
    }

    /// Flush after drawing a replacement and once more before leaving the alternate screen.
    pub fn flush_retired(&mut self, writer: &mut impl Write) -> io::Result<()> {
        let GraphicsBackend::Kitty(terminal) = self.backend else {
            return Ok(());
        };

        if self.retired.is_empty() {
            return Ok(());
        }

        for id in self.retired.drain(..) {
            terminal.delete(writer, id)?;
        }

        writer.flush()
    }

    pub fn shutdown(&mut self, writer: &mut impl Write) -> io::Result<()> {
        self.clear();
        self.job = None;
        self.flush_retired(writer)
    }

    fn viewport_for(
        &self,
        area: Rect,
        page: Option<(&Path, NonZeroUsize)>,
        scroll_row: u32,
    ) -> Option<PageViewport> {
        if !matches!(self.backend, GraphicsBackend::Kitty(_)) || self.show_text || area.is_empty() {
            return None;
        }

        let (path, page) = page?;
        let source = PageSource::new(path, page);

        Some(PageViewport {
            source,
            area: area.as_size(),
            scroll_row,
        })
    }

    fn set_viewport(&mut self, viewport: Option<PageViewport>) {
        if self.viewport == viewport {
            return;
        }

        let previous_source = self.viewport.as_ref().map(|view| &view.source);
        let next_source = viewport.as_ref().map(|view| &view.source);
        if previous_source != next_source
            && let Some(job) = self.job.as_ref()
        {
            job.cancel();
        }

        let previous_pdf = previous_source.map(|source| &source.pdf_path);
        let next_pdf = next_source.map(|source| &source.pdf_path);
        if previous_pdf != next_pdf {
            self.rasters.clear();
        }

        if let Some((prepared_view, _)) = self.prepared.as_ref()
            && !viewport
                .as_ref()
                .is_some_and(|next| prepared_view.same_geometry(next))
        {
            self.prepared = None;
        }

        self.failure = None;
        self.viewport = viewport;
    }

    fn set_presented(&mut self, image: Option<NonZeroU32>) {
        if self.presented == image {
            return;
        }

        if let Some(previous) = self.presented {
            self.retired.push(previous);
        }

        self.presented = image;
    }

    pub fn poll(&mut self) -> bool {
        let Some(job) = self.job.as_ref() else {
            return false;
        };

        let output = match job.receive.try_recv() {
            Ok(output) => output,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Err("PDF graphics worker stopped".into()),
        };

        let job = self.job.take().expect("the completed job is still active");
        if job.cancelled.load(Ordering::Relaxed) {
            return true;
        }

        let Some(viewport) = self.viewport.as_ref() else {
            return true;
        };

        match output {
            Ok(output) if viewport.source == job.viewport.source => {
                self.rasters.put(viewport.source.page, output.raster);

                if *viewport == job.viewport {
                    self.prepared = Some((viewport.clone(), output.prepared));
                }
            }
            Err(error) if *viewport == job.viewport => {
                self.prepared = None;
                self.failure = Some(error);
            }
            _ => {}
        }

        true
    }

    fn start_job(&mut self) {
        let (GraphicsBackend::Kitty(terminal), Some(viewport)) =
            (self.backend, self.viewport.as_ref())
        else {
            return;
        };

        if self.job.is_some() || self.failure.is_some() {
            return;
        }

        if self
            .prepared
            .as_ref()
            .is_some_and(|(prepared_view, _)| prepared_view == viewport)
        {
            return;
        }

        let cached_raster = self.rasters.get(&viewport.source.page).cloned();
        match RenderJob::start(terminal, viewport.clone(), cached_raster) {
            Ok(job) => self.job = Some(job),
            Err(error) => {
                self.prepared = None;
                self.failure = Some(format!("Could not start the PDF graphics worker: {error}"));
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PageSource {
    pdf_path: PathBuf,
    page: NonZeroUsize,
}

impl PageSource {
    fn new(pdf_path: &Path, page: NonZeroUsize) -> Self {
        Self {
            pdf_path: pdf_path.to_owned(),
            page,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PageViewport {
    source: PageSource,
    area: Size,
    scroll_row: u32,
}

impl PageViewport {
    fn same_geometry(&self, next: &Self) -> bool {
        self.source == next.source && self.area == next.area
    }
}

struct PreparedPage {
    id: NonZeroU32,
    protocol: Protocol,
    max_scroll_row: u32,
}

struct RenderOutput {
    raster: Arc<DynamicImage>,
    prepared: PreparedPage,
}

struct RenderJob {
    viewport: PageViewport,
    cancelled: Arc<AtomicBool>,
    receive: Receiver<Result<RenderOutput, String>>,
    worker: Option<JoinHandle<()>>,
}

impl RenderJob {
    fn start(
        terminal: KittyTerminal,
        viewport: PageViewport,
        raster: Option<Arc<DynamicImage>>,
    ) -> io::Result<Self> {
        let (send, receive) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let worker_view = viewport.clone();

        let worker = thread::Builder::new()
            .name("pdf-graphics".into())
            .spawn(move || {
                let result = render_view(terminal, worker_view, raster, &worker_cancelled);
                let _ = send.send(result.map_err(|error| error.to_string()));
            })?;

        Ok(Self {
            viewport,
            cancelled,
            receive,
            worker: Some(worker),
        })
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

impl Drop for RenderJob {
    fn drop(&mut self) {
        self.cancel();

        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn render_view(
    terminal: KittyTerminal,
    viewport: PageViewport,
    cached_raster: Option<Arc<DynamicImage>>,
    cancelled: &AtomicBool,
) -> io::Result<RenderOutput> {
    let raster = match cached_raster {
        Some(raster) => raster,
        None => Arc::new(raster::render(&viewport.source, cancelled)?),
    };

    raster::check_cancelled(cancelled)?;

    let slice = terminal.slice(&raster, viewport.area, viewport.scroll_row)?;
    let id = rand::random::<NonZeroU32>();
    let protocol = terminal.encode(&raster, &slice, id)?;

    let prepared = PreparedPage {
        id,
        protocol,
        max_scroll_row: slice.max_scroll_row,
    };

    Ok(RenderOutput { raster, prepared })
}

#[cfg(test)]
#[path = "page_graphics/tests.rs"]
mod tests;
