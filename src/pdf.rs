use std::fs;
use std::io::{self, BufReader, BufWriter, Write};
use std::path::{self, Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use reqwest::{Url, blocking::Client, redirect};
use serde::{Deserialize, Serialize};
use tempfile::{NamedTempFile, TempPath};

use crate::paper::PaperId;
use crate::paper_files;

mod preview;
pub(crate) use preview::PreviewPdf;

const PDF_USER_AGENT: &str = concat!("Dactyl/", env!("CARGO_PKG_VERSION"));
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(45);
const PDF_OPEN_ERROR: i32 = 1;
// pdfinfo treats an end page above its page count as the last physical page.
const ALL_PDF_PAGES: &str = "2147483647";
const PDF_PAGE_BREAK: char = '\x0c';

#[derive(Clone, Debug)]
pub struct PdfCache {
    directory: PathBuf,
    previews: preview::StagedPreviews,
}

impl PdfCache {
    pub fn new(directory: PathBuf) -> Self {
        Self {
            directory,
            previews: preview::StagedPreviews::default(),
        }
    }

    pub fn open(&self, id: &PaperId, url: &str) -> io::Result<PdfDocument> {
        self.open_for_reader(id, url, false, || {})
    }

    /// Read the local PDF, or report that opening it would require a download.
    pub(crate) fn open_cached(
        &self,
        id: &PaperId,
        repair: bool,
    ) -> io::Result<Option<PdfDocument>> {
        let _transfer = self.reserve_pdf(id, None)?;
        match self.plan_open(id, repair)? {
            OpenPlan::Cached(document) => Ok(Some(document)),
            OpenPlan::Download { .. } => Ok(None),
        }
    }

    pub(crate) fn open_for_reader(
        &self,
        id: &PaperId,
        url: &str,
        repair: bool,
        download_started: impl FnOnce(),
    ) -> io::Result<PdfDocument> {
        let _transfer = self.reserve_pdf(id, None)?;
        let (path, corrupt_digest) = match self.plan_open(id, repair)? {
            OpenPlan::Cached(document) => return Ok(document),
            OpenPlan::Download {
                path,
                corrupt_digest,
            } => (path, corrupt_digest),
        };

        download_started();
        let (staged, dimensions) = self.stage_download(id, url)?;
        if let Some(digest) = corrupt_digest {
            return replace_corrupt_pdf(path, &digest, staged, dimensions);
        }

        publish_new_pdf(path, staged, dimensions)
    }

    pub(crate) fn directory(&self) -> &Path {
        &self.directory
    }

    pub(crate) fn cached_path(&self, id: &PaperId) -> io::Result<PathBuf> {
        let filename = format!("{}.pdf", paper_files::file_stem(id)?);
        Ok(self.directory.join(filename))
    }

    pub(crate) fn thumbnail_path(&self, id: &PaperId, pdf_bytes: u64) -> io::Result<PathBuf> {
        let filename = format!("{}-{pdf_bytes}.png", paper_files::file_stem(id)?);
        Ok(self.directory.join("thumbnails").join(filename))
    }

    fn plan_open(&self, id: &PaperId, repair: bool) -> io::Result<OpenPlan> {
        let path = self.cached_path(id)?;
        let corrupt_digest = if path.try_exists()? {
            match read_cached_pdf(path.clone())? {
                CachedPdf::Ready(document) => return Ok(OpenPlan::Cached(document)),
                CachedPdf::Corrupt { digest, .. } if repair => Some(digest),
                CachedPdf::Corrupt { error, .. } => return Err(error),
            }
        } else {
            if let Some(staged) = self.previews.take(id)
                && let Some(document) = open_staged_preview(path.clone(), &staged)?
            {
                return Ok(OpenPlan::Cached(document));
            }

            None
        };

        Ok(OpenPlan::Download {
            path,
            corrupt_digest,
        })
    }

    fn stage_download(
        &self,
        id: &PaperId,
        url: &str,
    ) -> io::Result<(NamedTempFile, Vec<PageDimensions>)> {
        fs::create_dir_all(&self.directory)?;
        let mut staged = NamedTempFile::new_in(&self.directory)?;

        let url = versioned_url(id, url)?;
        download(id, url, &mut staged)?;

        let dimensions = read_page_dimensions(staged.path())?;
        staged.as_file().sync_all()?;

        Ok((staged, dimensions))
    }
}

enum OpenPlan {
    Cached(PdfDocument),
    Download {
        path: PathBuf,
        corrupt_digest: Option<String>,
    },
}

#[derive(Clone, Debug)]
pub struct PdfDocument {
    path: PathBuf,
    dimensions: Arc<[PageDimensions]>,
    evidence: Arc<OnceLock<Vec<String>>>,
}

impl PdfDocument {
    fn new(path: PathBuf, dimensions: Vec<PageDimensions>) -> Self {
        Self {
            path,
            dimensions: dimensions.into(),
            evidence: Arc::default(),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn page_count(&self) -> usize {
        self.dimensions.len()
    }

    pub(crate) fn dimensions(&self) -> &[PageDimensions] {
        &self.dimensions
    }

    /// Assistant evidence in physical page order. Empty pages keep their original index.
    pub fn pages(&self) -> &[String] {
        self.evidence
            .get_or_init(|| self.load_evidence().unwrap_or_default())
    }

    fn load_evidence(&self) -> io::Result<Vec<String>> {
        let pdf_digest = pdf_digest(&self.path)?;
        if let Some(text) = ExtractedText::read(&self.path)
            && text.pdf_digest == pdf_digest
            && text.pages.len() == self.page_count()
        {
            return Ok(text.pages);
        }

        let mut pages = extract_text(&self.path)?;
        pages.resize(self.page_count(), String::new());
        let text = ExtractedText { pdf_digest, pages };

        // A missing or damaged sidecar never affects the original PDF.
        let _ = text.write(&self.path);

        Ok(text.pages)
    }
}

impl PartialEq for PdfDocument {
    fn eq(&self, other: &Self) -> bool {
        self.path == other.path && self.dimensions == other.dimensions
    }
}

impl Eq for PdfDocument {}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PageDimensions {
    pub(crate) height_over_width: f64,
}

/// Check reader compatibility without downloading, publishing previews, or repairing files.
pub(crate) fn validate_cached_pdf(path: &Path) -> io::Result<()> {
    if !fs::metadata(path)?.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Not a PDF file"));
    }

    read_page_dimensions(path).map(|_| ())
}

fn read_page_dimensions(path: &Path) -> io::Result<Vec<PageDimensions>> {
    let output = Command::new("pdfinfo")
        .env("LC_ALL", "C")
        .args(["-f", "1", "-l", ALL_PDF_PAGES, "-box"])
        .arg(path::absolute(path)?)
        .output()
        .map_err(|error| io::Error::other(format!("Could not run Poppler pdfinfo: {error}")))?;

    if !output.status.success() {
        let details = String::from_utf8_lossy(&output.stderr);
        let reason = details.lines().next().unwrap_or("pdfinfo failed");
        // Open errors can also mean a password or inaccessible file. Only repair syntax failures.
        let corrupt = output.status.code() == Some(PDF_OPEN_ERROR)
            && details
                .lines()
                .any(|line| line.starts_with("Syntax Error:"));
        let kind = if corrupt {
            io::ErrorKind::InvalidData
        } else {
            io::ErrorKind::Other
        };

        return Err(io::Error::new(
            kind,
            format!("Could not open PDF: {reason}"),
        ));
    }

    let information = String::from_utf8_lossy(&output.stdout);
    parse_dimensions(&information).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "Could not determine PDF page dimensions",
        )
    })
}

fn parse_dimensions(information: &str) -> Option<Vec<PageDimensions>> {
    let count: usize = information
        .lines()
        .find_map(|line| line.strip_prefix("Pages:"))?
        .trim()
        .parse()
        .ok()?;
    if count == 0 {
        return None;
    }

    let mut rotations = vec![false; count];
    let mut crop_boxes = vec![None; count];
    let mut page_sizes = vec![None; count];
    for line in information.lines() {
        let Some((attribute, values)) = line.split_once(':') else {
            continue;
        };
        let mut words = attribute.split_whitespace();
        if words.next() != Some("Page") {
            continue;
        }

        let index = words.next()?.parse::<usize>().ok()?.checked_sub(1)?;
        match words.next() {
            Some("size") if index < count => {
                page_sizes[index] = page_size_ratio(values);
            }
            Some("rot") => {
                let rotation: i16 = values.trim().parse().ok()?;
                *rotations.get_mut(index)? = rotation.rem_euclid(180) == 90;
            }
            Some("CropBox") => {
                *crop_boxes.get_mut(index)? = crop_box_ratio(values);
            }
            _ => {}
        }
    }

    crop_boxes
        .into_iter()
        .zip(page_sizes)
        .zip(rotations)
        .map(|((crop_box, page_size), rotated)| {
            // pdfinfo rounds box coordinates to two decimals. Its size line can
            // still describe a positive crop when those coordinates collapse.
            let ratio = crop_box.or(page_size)?;
            let height_over_width = if rotated { ratio.recip() } else { ratio };
            Some(PageDimensions { height_over_width })
        })
        .collect()
}

fn page_size_ratio(values: &str) -> Option<f64> {
    let mut words = values.split_whitespace();
    let width = words.next()?.parse().ok()?;
    if words.next()? != "x" {
        return None;
    }
    let height = words.next()?.parse().ok()?;

    positive_ratio(width, height)
}

fn crop_box_ratio(values: &str) -> Option<f64> {
    let mut coordinates = values.split_whitespace();
    let mut coordinate = || coordinates.next()?.parse::<f64>().ok();
    let (left, bottom, right, top) = (coordinate()?, coordinate()?, coordinate()?, coordinate()?);
    positive_ratio(right - left, top - bottom)
}

fn positive_ratio(width: f64, height: f64) -> Option<f64> {
    let ratio = height / width;

    (width > 0.0 && height > 0.0 && ratio.is_finite() && ratio > 0.0).then_some(ratio)
}

enum CachedPdf {
    Ready(PdfDocument),
    Corrupt { digest: String, error: io::Error },
}

impl CachedPdf {
    fn into_result(self) -> io::Result<PdfDocument> {
        match self {
            Self::Ready(document) => Ok(document),
            Self::Corrupt { error, .. } => Err(error),
        }
    }
}

fn read_cached_pdf(path: PathBuf) -> io::Result<CachedPdf> {
    match read_page_dimensions(&path) {
        Ok(dimensions) => Ok(CachedPdf::Ready(PdfDocument::new(path, dimensions))),
        Err(error) if error.kind() == io::ErrorKind::InvalidData => {
            let digest = pdf_digest(&path)?;

            Ok(CachedPdf::Corrupt { digest, error })
        }
        Err(error) => Err(error),
    }
}

fn publish_new_pdf(
    path: PathBuf,
    staged: NamedTempFile,
    dimensions: Vec<PageDimensions>,
) -> io::Result<PdfDocument> {
    let publication = staged
        .persist_noclobber(&path)
        .map(|_| ())
        .map_err(|error| error.error);

    resolve_publication(path, dimensions, publication)
}

fn open_staged_preview(path: PathBuf, staged: &TempPath) -> io::Result<Option<PdfDocument>> {
    let dimensions = match read_page_dimensions(staged) {
        Ok(dimensions) => dimensions,
        // The first page can draw even when later pages are invalid. Fetch a fresh copy.
        Err(error) if error.kind() == io::ErrorKind::InvalidData => return Ok(None),
        Err(error) => return Err(error),
    };

    fs::File::open(staged)?.sync_all()?;
    // The staged path can still be in use by a raster job. Publish without moving it.
    let publication = fs::hard_link(staged, &path);

    resolve_publication(path, dimensions, publication).map(Some)
}

fn resolve_publication(
    path: PathBuf,
    dimensions: Vec<PageDimensions>,
    publication: io::Result<()>,
) -> io::Result<PdfDocument> {
    match publication {
        Ok(_) => Ok(PdfDocument::new(path, dimensions)),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            read_cached_pdf(path)?.into_result()
        }
        Err(error) => Err(error),
    }
}

fn replace_corrupt_pdf(
    path: PathBuf,
    corrupt_digest: &str,
    staged: NamedTempFile,
    dimensions: Vec<PageDimensions>,
) -> io::Result<PdfDocument> {
    let lock = fs::File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))?;
    lock.lock()?;

    // Another process may have repaired this version while the replacement downloaded.
    match pdf_digest(&path) {
        Ok(digest) if digest == corrupt_digest => {
            staged.persist(&path).map_err(|error| error.error)?;
            Ok(PdfDocument::new(path, dimensions))
        }
        Ok(_) => read_cached_pdf(path)?.into_result(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            publish_new_pdf(path, staged, dimensions)
        }
        Err(error) => Err(error),
    }
}

#[derive(Deserialize, Serialize)]
struct ExtractedText {
    pdf_digest: String,
    pages: Vec<String>,
}

impl ExtractedText {
    fn read(pdf_path: &Path) -> Option<Self> {
        let cached = fs::File::open(pdf_path.with_extension("text.json")).ok()?;

        serde_json::from_reader(BufReader::new(cached)).ok()
    }

    fn write(&self, pdf_path: &Path) -> io::Result<()> {
        let directory = pdf_path
            .parent()
            .ok_or_else(|| io::Error::other("PDF has no cache directory"))?;
        let mut staged = NamedTempFile::new_in(directory)?;
        let mut output = BufWriter::new(staged.as_file_mut());

        serde_json::to_writer(&mut output, self)?;
        output.flush()?;
        drop(output);
        staged
            .persist(pdf_path.with_extension("text.json"))
            .map_err(|error| error.error)?;

        Ok(())
    }
}

fn pdf_digest(path: &Path) -> io::Result<String> {
    let file = fs::File::open(path)?;
    let mut digest = blake3::Hasher::new();
    digest.update_reader(file)?;

    Ok(digest.finalize().to_hex().to_string())
}

fn versioned_url(id: &PaperId, source: &str) -> io::Result<Url> {
    let url = Url::parse(source)
        .map_err(|error| io::Error::other(format!("Download failed: invalid PDF URL: {error}")))?;

    Ok(id.pin_arxiv_pdf_url(url))
}

fn pdf_redirects(id: &PaperId, url: &Url) -> redirect::Policy {
    let redirects = redirect::Policy::default();
    if !id.matches_pdf_url(url) {
        return redirects;
    }

    let id = id.clone();
    redirect::Policy::custom(move |attempt| {
        // A redirected PDF would otherwise be stored under the original edition's cache key.
        if id.matches_pdf_url(attempt.url()) && attempt.url().query().is_none() {
            return redirects.redirect(attempt);
        }

        attempt.error(format!("PDF redirect does not match {id}"))
    })
}

fn download(id: &PaperId, url: Url, staged: &mut NamedTempFile) -> io::Result<()> {
    let client = Client::builder()
        .user_agent(PDF_USER_AGENT)
        .timeout(DOWNLOAD_TIMEOUT)
        .redirect(pdf_redirects(id, &url))
        .build()
        .map_err(download_error)?;

    let mut response = client
        .get(url)
        .send()
        .and_then(|response| response.error_for_status())
        .map_err(download_error)?;
    response.copy_to(staged).map_err(download_error)?;

    Ok(())
}

fn download_error(error: reqwest::Error) -> io::Error {
    io::Error::other(format!("Download failed: {error}"))
}

fn extract_text(path: &Path) -> io::Result<Vec<String>> {
    // Default Poppler reading order includes a form feed after every physical page.
    let output = Command::new("pdftotext")
        .args(["-enc", "UTF-8"])
        .arg(path)
        .arg("-")
        .output()
        .map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                io::Error::other("Poppler pdftotext is unavailable. Install Poppler, then retry.")
            } else {
                io::Error::other(format!("Could not run pdftotext: {error}"))
            }
        })?;

    if !output.status.success() {
        return Err(io::Error::other("Could not extract PDF text"));
    }

    let text = String::from_utf8(output.stdout).map_err(io::Error::other)?;
    let pages: Vec<_> = text
        .split_terminator(PDF_PAGE_BREAK)
        .map(|page| page.trim().to_owned())
        .collect();

    if pages.is_empty() {
        return Err(io::Error::other("PDF contains no readable pages"));
    }

    Ok(pages)
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use super::*;

    #[test]
    fn rounded_crop_box_uses_the_page_size_with_rotation() {
        let report = concat!(
            "Pages: 2\n",
            "Page 1 size: 0.004 x 0.009 pts\n",
            "Page 2 size: 0.004 x 0.009 pts\n",
            "Page 1 rot: 0\n",
            "Page 2 rot: 90\n",
            "Page 1 CropBox: 0.00 0.00 0.00 0.01\n",
            "Page 2 CropBox: 0.00 0.00 0.00 0.01",
        );

        let dimensions = parse_dimensions(report).expect("nonzero page size");
        let portrait = dimensions[0].height_over_width;
        let landscape = dimensions[1].height_over_width;

        assert!((portrait - 2.25).abs() < f64::EPSILON);
        assert!((landscape - portrait.recip()).abs() < f64::EPSILON);
    }

    #[test]
    fn usable_crop_box_takes_precedence_over_page_size() {
        let report = concat!(
            "Pages: 1\n",
            "Page 99 size: 1 x 1 pts\n",
            "Page 1 size: 240 x 320 pts\n",
            "Page 1 rot: 0\n",
            "Page 1 CropBox: 20.00 40.00 100.00 200.00",
        );

        let dimensions = parse_dimensions(report).unwrap();
        assert!((dimensions[0].height_over_width - 2.0).abs() < f64::EPSILON);
    }

    #[test]
    fn a_staged_preview_with_invalid_later_pages_can_be_downloaded_again() {
        use crate::pdf::preview::PreviewPdf;

        let mut pdf = include_bytes!("../tests/fixtures/continuous-pages.pdf").to_vec();
        let page_box = b"/MediaBox [0 0 320 160]";
        let page_box_start = pdf
            .windows(page_box.len())
            .position(|bytes| bytes == page_box)
            .expect("fixture second page MediaBox");
        // Keep PDF object offsets intact while making the second page invalid.
        pdf[page_box_start..page_box_start + page_box.len()]
            .copy_from_slice(b"/MediaBox [0 0   0 160]");

        let directory = tempfile::tempdir().unwrap();
        let cache = PdfCache::new(directory.path().into());
        let id = PaperId::new("2501.01234", NonZeroU32::MIN);
        let mut staged = NamedTempFile::new_in(directory.path()).unwrap();
        staged.write_all(&pdf).unwrap();
        let staged = PreviewPdf::Staged(Arc::new(staged.into_temp_path()));
        let staged_path = staged.path().to_owned();
        cache.keep_preview(id.clone(), staged);

        assert!(cache.open_cached(&id, false).unwrap().is_none());
        assert!(!cache.cached_path(&id).unwrap().exists());
        assert!(!staged_path.exists());
    }

    #[test]
    fn official_pdf_urls_are_pinned_to_the_selected_version() {
        let id = PaperId::new("astro-ph/9901234", NonZeroU32::new(2).unwrap());

        for source in [
            "https://arxiv.org/pdf/astro-ph/9901234",
            "http://export.arxiv.org/pdf/astro-ph/9901234v1?download=1",
        ] {
            let url = versioned_url(&id, source).unwrap();
            assert_eq!(url.path(), "/pdf/astro-ph/9901234v2");
            assert_eq!(url.scheme(), "https");
            assert!(url.query().is_none());
        }
    }
}
