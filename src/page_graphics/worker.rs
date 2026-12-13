use std::{
    io,
    num::NonZeroUsize,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    thread::{self, JoinHandle},
};

use image::DynamicImage;

use crate::pdf::PdfDocument;

use super::{
    layout::PageKey,
    raster,
    terminal::{GraphicsBackend, PreparedPage},
};

const RESIZE_HEADROOM_PERCENT: u32 = 10;

pub(super) struct PageSource {
    pub(super) pdf_path: PathBuf,
    pub(super) page: NonZeroUsize,
}

type PreparedRaster = io::Result<(Arc<DynamicImage>, PreparedPage)>;

pub(super) struct RasterJob {
    pub(super) key: PageKey,
    cancelled: Arc<AtomicBool>,
    result: Receiver<PreparedRaster>,
    worker: Option<JoinHandle<()>>,
}

impl RasterJob {
    pub(super) fn start(
        document: &PdfDocument,
        key: PageKey,
        backend: GraphicsBackend,
        cached: Option<Arc<DynamicImage>>,
    ) -> io::Result<Self> {
        let source = PageSource {
            pdf_path: document.path().to_owned(),
            page: NonZeroUsize::new(key.page).expect("physical PDF page"),
        };
        let (send, result) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancellation = Arc::clone(&cancelled);
        let worker = thread::Builder::new()
            .name("pdf-graphics".into())
            .spawn(move || {
                let output = prepare_page(&source, key, &backend, cached, &cancellation);
                let _ = send.send(output);
            })?;

        Ok(Self {
            key,
            cancelled,
            result,
            worker: Some(worker),
        })
    }

    pub(super) fn try_finish(&self) -> Option<PreparedRaster> {
        match self.result.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                Some(Err(io::Error::other("PDF graphics worker stopped")))
            }
        }
    }

    pub(super) fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    pub(super) fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }
}

impl Drop for RasterJob {
    fn drop(&mut self) {
        self.cancel();

        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn prepare_page(
    source: &PageSource,
    key: PageKey,
    backend: &GraphicsBackend,
    cached: Option<Arc<DynamicImage>>,
    cancelled: &AtomicBool,
) -> PreparedRaster {
    let bounds = backend.reader_bounds(key.cells);
    let raster = page_raster(source, bounds, cached, cancelled)?;

    raster::check_cancelled(cancelled)?;

    let page = backend.prepare_region(&raster, key.cells, key.crop, bounds)?;

    // A resize can invalidate a page while the terminal upload is being encoded.
    // Drop those buffers here instead of queuing them for the next UI poll.
    raster::check_cancelled(cancelled)?;

    Ok((raster, page))
}

fn page_raster(
    source: &PageSource,
    (width, height): (u32, u32),
    cached: Option<Arc<DynamicImage>>,
    cancelled: &AtomicBool,
) -> io::Result<Arc<DynamicImage>> {
    // MuPDF fits the page into the requested rectangle, so only one edge
    // needs to reach its target. Keep one source per page across smaller views.
    if let Some(image) = cached {
        if image.width() >= width || image.height() >= height {
            return Ok(image);
        }

        // Leave some room during a gradual resize. Open and larger zoom steps
        // render at exactly the output width to avoid a second sampling pass.
        let extra_width = width * RESIZE_HEADROOM_PERCENT / 100;
        if width - image.width() <= extra_width {
            let wider = (width + extra_width).min(raster::MAX_READER_EDGE_PIXELS);
            let bounds = (wider, raster::MAX_READER_EDGE_PIXELS);
            return raster::render(source, cancelled, bounds).map(Arc::new);
        }
    }

    raster::render(source, cancelled, (width, height)).map(Arc::new)
}
