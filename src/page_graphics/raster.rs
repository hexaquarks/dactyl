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
pub(super) const RASTER_ROUNDING_PIXELS: u32 = 1;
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
    let edge = edge_pixels.to_string();
    let page = source.page.to_string();

    // MuPDF clamps out-of-range requests to the last page. Only accept the
    // requested page's filename, and keep directory names out of the pattern.
    let mut command = Command::new("mutool");
    command
        .current_dir(temporary.path())
        .args(["draw", "-q", "-F", "pnm", "-c", "rgb", "-b", "CropBox"])
        .args(["-w", &edge, "-h", &edge])
        .args(["-o", "page-%d.ppm"])
        .arg(pdf)
        .arg(&page)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    let child = command.spawn().map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("Could not start mutool draw. Check the MuPDF tools installation: {error}"),
        )
    })?;

    let mut process = RasterProcess(child);
    process.wait(cancelled)?;
    check_cancelled(cancelled)?;

    // Allow one pixel for rounding when scaling the page.
    let max_decoded_edge = edge_pixels + RASTER_ROUNDING_PIXELS;
    let mut limits = Limits::default();
    limits.max_image_width = Some(max_decoded_edge);
    limits.max_image_height = Some(max_decoded_edge);

    let output = temporary.path().join(format!("page-{page}.ppm"));
    let mut reader = ImageReader::open(output).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("mutool draw did not produce page {page}: {error}"),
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
                    "MuPDF mutool draw failed ({status})"
                )));
            }

            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "MuPDF mutool draw timed out",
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
