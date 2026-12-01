use std::{io, num::NonZeroU32, num::NonZeroUsize, path::Path, sync::atomic::AtomicBool};

use ratatui::{
    Frame,
    layout::{Rect, Size},
};

use super::{
    raster,
    terminal::{GraphicsBackend, PreparedPage},
    worker::PageSource,
};

const THUMBNAIL_EDGE_PIXELS: u32 = 480;

#[derive(Clone)]
pub(crate) struct ThumbnailRenderer(GraphicsBackend);

impl Default for ThumbnailRenderer {
    fn default() -> Self {
        Self(GraphicsBackend::fallback())
    }
}

impl ThumbnailRenderer {
    pub(super) fn new(backend: &GraphicsBackend) -> Self {
        // Kitty's placeholders and half blocks stay inside the dialog's cells.
        match backend {
            GraphicsBackend::Kitty(_) => Self(backend.clone()),
            _ => Self(GraphicsBackend::Halfblocks(backend.cell())),
        }
    }

    pub(crate) fn render(
        &self,
        path: &Path,
        bounds: Size,
        cancelled: &AtomicBool,
    ) -> io::Result<Thumbnail> {
        let source = PageSource {
            pdf_path: path.to_owned(),
            page: NonZeroUsize::MIN,
        };
        let raster = raster::render_at_scale(&source, cancelled, THUMBNAIL_EDGE_PIXELS)?;
        raster::check_cancelled(cancelled)?;

        let cell = self.0.cell();
        let rows_per_column = f64::from(raster.height()) * f64::from(cell.width)
            / (f64::from(raster.width()) * f64::from(cell.height));
        let size = fitted_size(bounds, rows_per_column);
        let page = self.0.prepare_page(&raster, size)?;

        Ok(Thumbnail {
            page,
            size,
            rows_per_column,
        })
    }

    pub(crate) fn delete(&self, writer: &mut impl io::Write, id: NonZeroU32) -> io::Result<()> {
        if let GraphicsBackend::Kitty(terminal) = self.0 {
            terminal.delete(writer, id)?;
        }

        Ok(())
    }
}

fn fitted_size(bounds: Size, rows_per_column: f64) -> Size {
    let columns_at_full_height = (f64::from(bounds.height) / rows_per_column).floor() as u16;
    let width = bounds.width.min(columns_at_full_height.max(1));
    let height = ((f64::from(width) * rows_per_column).ceil() as u16).clamp(1, bounds.height);

    Size::new(width, height)
}

pub(crate) struct Thumbnail {
    page: PreparedPage,
    size: Size,
    rows_per_column: f64,
}

impl Thumbnail {
    pub(crate) fn matches_bounds(&self, bounds: Size) -> bool {
        fitted_size(bounds, self.rows_per_column) == self.size
    }

    pub(crate) fn draw(&mut self, frame: &mut Frame, bounds: Rect) {
        let x = bounds.x + (bounds.width - self.size.width) / 2;
        let y = bounds.y + (bounds.height - self.size.height) / 2;
        let area = Rect::new(x, y, self.size.width, self.size.height);
        self.page.draw(frame, area, 0, 0);
    }

    pub(crate) fn uploaded_id(&self) -> Option<NonZeroU32> {
        self.page.uploaded_id()
    }
}
