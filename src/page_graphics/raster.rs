use std::{
    io, path,
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

use image::{DynamicImage, ImageReader, Limits};

use super::worker::PageSource;

pub(super) const MAX_IMAGE_EDGE_PIXELS: u32 = 1600;
const POPPLER_ROUNDING_PIXELS: u32 = 1;
const RASTER_TIMEOUT: Duration = Duration::from_secs(12);
const PROCESS_POLL_INTERVAL: Duration = Duration::from_millis(20);

pub(super) fn render(source: &PageSource, cancelled: &AtomicBool) -> io::Result<DynamicImage> {
    render_at_scale(source, cancelled, MAX_IMAGE_EDGE_PIXELS)
}

pub(super) fn render_at_scale(
    source: &PageSource,
    cancelled: &AtomicBool,
    edge_pixels: u32,
) -> io::Result<DynamicImage> {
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
            "-scale-to",
        ])
        .arg(edge_pixels.to_string())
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
    let max_decoded_edge = edge_pixels + POPPLER_ROUNDING_PIXELS;
    let mut limits = Limits::default();
    limits.max_image_width = Some(max_decoded_edge);
    limits.max_image_height = Some(max_decoded_edge);

    // Poppler's default PPM avoids compressing a temporary file that we immediately decode.
    let mut reader = ImageReader::open(output.with_extension("ppm")).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("pdftoppm did not produce page {page}: {error}"),
        )
    })?;
    reader.limits(limits);
    reader
        .decode()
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
