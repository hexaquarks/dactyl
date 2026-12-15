use std::{
    fs::{self, File},
    io::{self, BufReader},
    num::{NonZeroU32, NonZeroUsize},
    ops::Range,
    path::Path,
    sync::atomic::AtomicBool,
    time::SystemTime,
};

use image::{DynamicImage, ImageFormat, ImageReader, Limits};
use tempfile::NamedTempFile;

use ratatui::{
    Frame,
    buffer::Cell,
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

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
pub(crate) struct PdfRevision {
    modified: SystemTime,
    pub(crate) bytes: u64,
}

impl PdfRevision {
    pub(crate) fn read(path: &Path) -> io::Result<Self> {
        let metadata = fs::metadata(path)?;

        Ok(Self {
            modified: metadata.modified()?,
            bytes: metadata.len(),
        })
    }

    fn check(self, pdf: &Path) -> io::Result<()> {
        if Self::read(pdf)? != self {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "PDF changed during thumbnail rendering",
            ));
        }

        Ok(())
    }
}

impl Default for ThumbnailRenderer {
    fn default() -> Self {
        Self(GraphicsBackend::fallback())
    }
}

impl ThumbnailRenderer {
    pub(super) fn new(backend: &GraphicsBackend) -> Self {
        // Kitty's placeholders and half blocks stay inside the dialog's cells.
        match backend {
            GraphicsBackend::Kitty(terminal) | GraphicsBackend::Herdr(terminal) => {
                let mut terminal = terminal.clone();
                terminal.recovery_client = None;
                Self(GraphicsBackend::Kitty(terminal))
            }
            _ => Self(GraphicsBackend::Halfblocks(backend.cell())),
        }
    }

    pub(crate) fn render_sizes(
        &self,
        pdf: &Path,
        cached: Option<(&Path, PdfRevision)>,
        sizes: impl IntoIterator<Item = Size>,
        cancelled: &AtomicBool,
    ) -> io::Result<Vec<Thumbnail>> {
        let raster = match cached {
            Some((image, revision)) => cached_raster(pdf, image, revision, cancelled)?,
            None => first_page(pdf, cancelled)?,
        };

        let mut thumbnails: Vec<Thumbnail> = Vec::new();
        for bounds in sizes {
            raster::check_cancelled(cancelled)?;
            if !thumbnails.iter().any(|page| page.matches_bounds(bounds)) {
                thumbnails.push(self.prepare(&raster, bounds, false)?);
            }
        }

        Ok(thumbnails)
    }

    pub(crate) fn render_cached(
        &self,
        pdf: &Path,
        cached_image: &Path,
        revision: PdfRevision,
        bounds: Size,
        cancelled: &AtomicBool,
    ) -> io::Result<Thumbnail> {
        let raster = cached_raster(pdf, cached_image, revision, cancelled)?;
        self.prepare(&raster, bounds, true)
    }

    pub(crate) fn render(
        &self,
        pdf: &Path,
        bounds: Size,
        cancelled: &AtomicBool,
    ) -> io::Result<Thumbnail> {
        let raster = first_page(pdf, cancelled)?;
        self.prepare(&raster, bounds, true)
    }

    fn prepare(
        &self,
        raster: &DynamicImage,
        bounds: Size,
        prepare_backdrop: bool,
    ) -> io::Result<Thumbnail> {
        let cell = self.0.cell();
        let rows_per_column = f64::from(raster.height()) * f64::from(cell.width)
            / (f64::from(raster.width()) * f64::from(cell.height));
        let size = fitted_size(bounds, rows_per_column);
        let (page, backdrop) = self.0.prepare_thumbnail(raster, size, prepare_backdrop)?;

        Ok(Thumbnail {
            page,
            backdrop,
            size,
            rows_per_column,
        })
    }

    pub(crate) fn delete(&self, writer: &mut impl io::Write, id: NonZeroU32) -> io::Result<()> {
        if let GraphicsBackend::Kitty(terminal) = &self.0 {
            terminal.delete(writer, id)?;
        }

        Ok(())
    }
}

fn cached_raster(
    pdf: &Path,
    image: &Path,
    revision: PdfRevision,
    cancelled: &AtomicBool,
) -> io::Result<DynamicImage> {
    raster::check_cancelled(cancelled)?;
    revision.check(pdf)?;
    let raster = match read_cached_image(image, revision) {
        Some(raster) => raster,
        None => {
            let raster = first_page(pdf, cancelled)?;
            let _ = write_cached_image(image, &raster, pdf, revision);
            raster
        }
    };

    raster::check_cancelled(cancelled)?;
    revision.check(pdf)?;

    Ok(raster)
}

pub(super) fn first_page(path: &Path, cancelled: &AtomicBool) -> io::Result<DynamicImage> {
    let source = PageSource {
        pdf_path: path.to_owned(),
        page: NonZeroUsize::MIN,
    };
    let bounds = (THUMBNAIL_EDGE_PIXELS, THUMBNAIL_EDGE_PIXELS);
    let raster = raster::render(&source, cancelled, bounds)?;
    raster::check_cancelled(cancelled)?;

    Ok(raster)
}

fn read_cached_image(path: &Path, revision: PdfRevision) -> Option<DynamicImage> {
    let file = File::open(path).ok()?;
    if file.metadata().ok()?.modified().ok()? != revision.modified {
        return None;
    }

    // Allow one pixel for rounding when scaling the page.
    let max_edge = THUMBNAIL_EDGE_PIXELS + raster::RASTER_ROUNDING_PIXELS;
    let mut limits = Limits::default();
    limits.max_image_width = Some(max_edge);
    limits.max_image_height = Some(max_edge);

    let mut image = ImageReader::with_format(BufReader::new(file), ImageFormat::Png);
    image.limits(limits);
    image.decode().ok()
}

fn write_cached_image(
    path: &Path,
    image: &DynamicImage,
    pdf: &Path,
    revision: PdfRevision,
) -> io::Result<()> {
    let directory = path
        .parent()
        .ok_or_else(|| io::Error::other("Missing thumbnail directory"))?;
    fs::create_dir_all(directory)?;
    let mut staged = NamedTempFile::new_in(directory)?;

    image
        .write_to(staged.as_file_mut(), ImageFormat::Png)
        .map_err(io::Error::other)?;

    // Stamp the source revision, so a repair racing publication cannot give an old image a fresh timestamp.
    staged.as_file().set_modified(revision.modified)?;
    if PdfRevision::read(pdf)? == revision {
        staged.persist(path)?;
    }

    Ok(())
}

fn fitted_size(bounds: Size, rows_per_column: f64) -> Size {
    let columns_at_full_height = (f64::from(bounds.height) / rows_per_column).floor() as u16;
    let width = bounds.width.min(columns_at_full_height.max(1));
    let height = ((f64::from(width) * rows_per_column).ceil() as u16).clamp(1, bounds.height);

    Size::new(width, height)
}

pub(crate) struct Thumbnail {
    page: PreparedPage,
    backdrop: Option<PreparedPage>,
    size: Size,
    rows_per_column: f64,
}

impl Thumbnail {
    pub(crate) fn matches_bounds(&self, bounds: Size) -> bool {
        fitted_size(bounds, self.rows_per_column) == self.size
    }

    pub(crate) fn draw(&mut self, frame: &mut Frame, bounds: Rect) {
        self.draw_rows(frame, bounds, 0..bounds.height, false);
    }

    pub(crate) fn draw_rows(
        &mut self,
        frame: &mut Frame,
        bounds: Rect,
        rows: Range<u16>,
        dimmed: bool,
    ) -> Option<String> {
        // Center against the full thumbnail, then slice the prepared image at the list edge.
        let image_top = (bounds.height - self.size.height) / 2;
        let top = image_top.max(rows.start);
        let bottom = (image_top + self.size.height).min(rows.end);
        if top >= bottom {
            return None;
        }

        let x = bounds.x + (bounds.width - self.size.width) / 2;
        let y = bounds.y + top - rows.start;
        let area = Rect::new(x, y, self.size.width, bottom - top);

        if dimmed && let Some(backdrop) = &mut self.backdrop {
            backdrop.draw(frame, area, top - image_top, 0);

            return take_cover_upload(&mut frame.buffer_mut()[area.as_position()]);
        }

        self.page.draw(frame, area, top - image_top, 0);
        None
    }

    pub(crate) fn uploaded_ids(&self) -> impl Iterator<Item = NonZeroU32> {
        self.uploaded_id()
            .into_iter()
            .chain(self.backdrop.as_ref().and_then(PreparedPage::uploaded_id))
    }

    pub(crate) fn uploaded_id(&self) -> Option<NonZeroU32> {
        self.page.uploaded_id()
    }
}

// Settings can erase the first cell while leaving other rows visible.
// Send the one-time Kitty upload separately so clipping cannot discard it.
fn take_cover_upload(first: &mut Cell) -> Option<String> {
    let symbol = first.symbol();
    let start = symbol.find(super::KITTY_PLACEHOLDER)?;
    if start == 0 {
        return None;
    }

    let upload = symbol[..start].to_owned();
    let placeholder = symbol[start..].to_owned();
    first.set_symbol(&placeholder);
    Some(upload)
}
