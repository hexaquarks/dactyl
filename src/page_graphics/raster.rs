use std::{
    io, path,
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

use image::{
    DynamicImage, ImageReader, Limits, Rgb, RgbImage,
    imageops::{self, FilterType},
};
use ratatui::layout::Size;
use ratatui_image::FontSize;

use super::PageSource;

pub(super) const MAX_IMAGE_EDGE_PIXELS: u32 = 1600;
const POPPLER_ROUNDING_PIXELS: u32 = 1;
const RASTER_TIMEOUT: Duration = Duration::from_secs(12);
const PROCESS_POLL_INTERVAL: Duration = Duration::from_millis(20);

pub(super) fn render(source: &PageSource, cancelled: &AtomicBool) -> io::Result<DynamicImage> {
    check_cancelled(cancelled)?;

    let pdf = path::absolute(&source.pdf_path)?;
    let temporary = tempfile::tempdir()?;
    let output = temporary.path().join("page");
    let page = source.page.to_string();
    let mut command = Command::new("pdftoppm");
    command
        .args([
            "-f",
            &page,
            "-l",
            &page,
            "-singlefile",
            "-cropbox",
            "-png",
            "-scale-to",
        ])
        .arg(MAX_IMAGE_EDGE_PIXELS.to_string())
        .arg(pdf)
        .arg(&output)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    let child = command.spawn().map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("Could not start Poppler pdftoppm: {error}"),
        )
    })?;
    let mut process = RasterProcess(child);
    process.wait(cancelled)?;
    check_cancelled(cancelled)?;

    // Poppler can round a scaled dimension up by one pixel.
    let max_decoded_edge = MAX_IMAGE_EDGE_PIXELS + POPPLER_ROUNDING_PIXELS;
    let mut limits = Limits::default();
    limits.max_image_width = Some(max_decoded_edge);
    limits.max_image_height = Some(max_decoded_edge);

    let mut png = ImageReader::open(output.with_extension("png")).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("pdftoppm did not produce page {page}: {error}"),
        )
    })?;
    png.limits(limits);
    png.decode()
        .map_err(|error| io::Error::other(format!("Could not decode PDF page {page}: {error}")))
}

pub(super) fn check_cancelled(cancelled: &AtomicBool) -> io::Result<()> {
    if cancelled.load(Ordering::Relaxed) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "PDF render cancelled",
        ));
    }

    Ok(())
}

struct RasterProcess(Child);

impl RasterProcess {
    fn wait(&mut self, cancelled: &AtomicBool) -> io::Result<()> {
        let deadline = Instant::now() + RASTER_TIMEOUT;

        loop {
            check_cancelled(cancelled)?;

            if let Some(status) = self.0.try_wait()? {
                if status.success() {
                    return Ok(());
                }

                return Err(io::Error::other(format!(
                    "Poppler pdftoppm failed ({status})"
                )));
            }

            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Poppler pdftoppm timed out",
                ));
            }

            thread::sleep(PROCESS_POLL_INTERVAL);
        }
    }
}

impl Drop for RasterProcess {
    fn drop(&mut self) {
        // Reap the subprocess on cancellation, timeout, or a failed status check.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub(super) struct PageSlice {
    pub(super) cells: Size,
    pub(super) source_y: u32,
    pub(super) source_height: u32,
    pub(super) scroll_row: u32,
    pub(super) max_scroll_row: u32,
    image_height: u32,
}

impl PageSlice {
    pub(super) fn new(
        source: Size,
        area: Size,
        cell: FontSize,
        requested_row: u32,
    ) -> Option<Self> {
        if source.width == 0 || source.height == 0 || cell.width == 0 || cell.height == 0 {
            return None;
        }

        let cell_width = u32::from(cell.width);
        let cell_height = u32::from(cell.height);
        let columns = u32::from(area.width).min(MAX_IMAGE_EDGE_PIXELS / cell_width);
        let view_rows = u32::from(area.height).min(MAX_IMAGE_EDGE_PIXELS / cell_height);
        if columns == 0 || view_rows == 0 {
            return None;
        }

        let source_width = u32::from(source.width);
        let source_height = u32::from(source.height);
        let image_width = columns * cell_width;
        let page_height = (source_height * image_width).div_ceil(source_width);
        let view_height = view_rows * cell_height;
        let max_offset = page_height.saturating_sub(view_height);

        let max_scroll_row = max_offset.div_ceil(cell_height);
        let scroll_row = requested_row.min(max_scroll_row);
        // Clamp the last scroll step to the bottom edge even when it falls midway through a cell.
        let offset = (scroll_row * cell_height).min(max_offset);
        let image_height = (page_height - offset).min(view_height);

        // Map the viewport back to the raster and include every pixel touching its bounds.
        let source_y = offset * source_width / image_width;
        let source_end = ((offset + image_height) * source_width)
            .div_ceil(image_width)
            .min(source_height);

        let rows = image_height.div_ceil(cell_height);
        Some(Self {
            cells: Size::new(columns as u16, rows as u16),
            source_y,
            source_height: source_end - source_y,
            scroll_row,
            max_scroll_row,
            image_height,
        })
    }

    pub(super) fn image(&self, source: &DynamicImage, cell: FontSize) -> DynamicImage {
        let width = u32::from(self.cells.width) * u32::from(cell.width);
        let height = u32::from(self.cells.height) * u32::from(cell.height);

        let visible = source
            .crop_imm(0, self.source_y, source.width(), self.source_height)
            .resize_exact(width, self.image_height, FilterType::Triangle)
            .into_rgb8();

        if visible.height() == height {
            return DynamicImage::ImageRgb8(visible);
        }

        // Complete the partial bottom cell with paper background to preserve the aspect ratio.
        let mut aligned = RgbImage::from_pixel(width, height, Rgb([255; 3]));
        imageops::replace(&mut aligned, &visible, 0, 0);
        DynamicImage::ImageRgb8(aligned)
    }
}
