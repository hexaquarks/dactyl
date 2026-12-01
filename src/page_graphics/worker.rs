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
    let raster = match cached {
        Some(image) => image,
        None => Arc::new(raster::render(source, cancelled)?),
    };

    raster::check_cancelled(cancelled)?;

    let page = backend.prepare_region(&raster, key.cells, key.crop)?;

    Ok((raster, page))
}
