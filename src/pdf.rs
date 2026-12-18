use std::fs;
use std::io::{self, BufReader, BufWriter, Write};
use std::path::{self, Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use reqwest::{Url, blocking::Client, redirect};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::paper::PaperId;
use crate::paper_files;

mod external;
mod inbox;
mod preview;
pub(crate) use external::{check_edition, external_url};
pub(crate) use preview::PreviewPdf;

const PDF_USER_AGENT: &str = concat!("Didakt/", env!("CARGO_PKG_VERSION"));
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(45);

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
            external::check_edition(id, &path)?;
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

            if let Some(inbox) = self.inbox_pdf(id)? {
                external::check_edition(id, &inbox)?;
                if let Some(document) = open_staged_preview(path.clone(), &inbox)? {
                    return Ok(OpenPlan::Cached(document));
                }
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
        if matches!(id, PaperId::OpenAlex { .. }) {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            let transfer = runtime.block_on(self.stage_external(url));
            runtime.shutdown_background();

            let staged = transfer?;
            external::check_edition(id, staged.path())?;
            let dimensions = read_page_dimensions(staged.path())?;
            staged.as_file().sync_all()?;

            return Ok((staged, dimensions));
        }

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

        let pages = extract_text(&self.path, self.page_count())?;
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

fn page_bounds_script() -> io::Result<NamedTempFile> {
    // mutool run needs a seekable script. Keep the script embedded in the binary
    // and pass the PDF path separately, including for extensionless staged files.
    let mut script = NamedTempFile::new()?;
    script.write_all(include_bytes!("pdf/page_bounds.js"))?;

    Ok(script)
}

fn read_page_dimensions(path: &Path) -> io::Result<Vec<PageDimensions>> {
    let script = page_bounds_script()?;
    let output = Command::new("mutool")
        .arg("run")
        .arg(script.path())
        .arg(path::absolute(path)?)
        .output()
        .map_err(|error| io::Error::other(format!("Could not run MuPDF (mutool run): {error}")))?;

    parse_page_dimensions(output)
}

fn parse_page_dimensions(output: std::process::Output) -> io::Result<Vec<PageDimensions>> {
    if !output.status.success() {
        return Err(page_bounds_error(&String::from_utf8_lossy(&output.stderr)));
    }

    let bounds: Vec<[f64; 4]> = serde_json::from_slice(&output.stdout)
        .map_err(|error| io::Error::other(format!("Unexpected MuPDF page bounds: {error}")))?;
    if bounds.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "PDF contains no pages",
        ));
    }

    bounds.into_iter().map(page_dimensions).collect()
}

fn page_bounds_error(details: &str) -> io::Error {
    let reason = details
        .lines()
        .find_map(|line| line.strip_prefix("Error: "))
        .unwrap_or("mutool run failed");

    // Only confirmed damage permits replacement of a cached PDF on retry.
    // A missing tool, password prompt or filesystem failure must preserve it.
    let missing_page = reason.starts_with("cannot find page ") && reason.ends_with(" in page tree");
    let kind = if missing_page || matches!(reason, "Invalid PDF page box" | "no objects found") {
        io::ErrorKind::InvalidData
    } else {
        io::ErrorKind::Other
    };

    io::Error::new(kind, format!("Could not open PDF: {reason}"))
}

fn page_dimensions([left, top, right, bottom]: [f64; 4]) -> io::Result<PageDimensions> {
    let width = right - left;
    let height = bottom - top;
    let height_over_width = height / width;
    if width <= 0.0 || height <= 0.0 || !height_over_width.is_finite() || height_over_width <= 0.0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid PDF page dimensions",
        ));
    }

    Ok(PageDimensions { height_over_width })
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

fn open_staged_preview(path: PathBuf, staged: &Path) -> io::Result<Option<PdfDocument>> {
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

fn extract_text(pdf: &Path, page_count: usize) -> io::Result<Vec<String>> {
    // One draw writes a numbered file even for blank pages. A missing file
    // must fail extraction rather than shift later citations or cache partial text.
    let output = tempfile::tempdir()?;

    // Keep line-end hyphens. Automatic joining alters model names and citation URLs.
    let result = Command::new("mutool")
        .current_dir(output.path())
        .args(["draw", "-q", "-F", "txt"])
        .args(["-o", "page-%d.txt"])
        .arg(path::absolute(pdf)?)
        .output()?;

    if !result.status.success() {
        return Err(io::Error::other("Could not extract PDF text"));
    }

    let mut pages = Vec::with_capacity(page_count);
    for page in 1..=page_count {
        let text = fs::read_to_string(output.path().join(format!("page-{page}.txt")))?;
        pages.push(text.trim().to_owned());
    }

    Ok(pages)
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use super::*;

    #[test]
    fn inherited_crop_and_rotation_match_the_rotated_sheet() {
        // The same boxes and rotation as rotated-crop.pdf, stored on the parent Pages node.
        let path = Path::new("tests/fixtures/inherited-geometry.pdf");
        let dimensions = read_page_dimensions(path).unwrap();

        assert_eq!(dimensions.len(), 1);
        assert_eq!(dimensions[0].height_over_width, 2.0 / 3.0);
    }

    #[test]
    fn invalid_page_bounds_are_rejected() {
        for bounds in [
            [0.0, 0.0, 0.0, 100.0],
            [0.0, 0.0, 100.0, -1.0],
            [0.0, 0.0, f64::NAN, 100.0],
        ] {
            assert_eq!(
                page_dimensions(bounds).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
    }

    #[test]
    fn a_broken_page_tree_or_crop_allows_cache_repair() {
        let directory = tempfile::tempdir().unwrap();
        let cache = PdfCache::new(directory.path().into());
        let id = PaperId::new("2501.01234", NonZeroU32::MIN);
        let path = cache.cached_path(&id).unwrap();

        let missing_page = ("/Count 1", "/Count 2");
        let invalid_crop = ("40 40 200 280", "40 40 null 90");
        for (original, broken) in [missing_page, invalid_crop] {
            // Preserve object offsets so each case isolates a single broken field.
            let mut pdf = include_bytes!("../tests/fixtures/rotated-crop.pdf").to_vec();
            let start = pdf
                .windows(original.len())
                .position(|bytes| bytes == original.as_bytes())
                .unwrap();
            pdf[start..start + original.len()].copy_from_slice(broken.as_bytes());
            fs::write(&path, &pdf).unwrap();

            assert!(cache.open_cached(&id, true).unwrap().is_none());
            assert_eq!(fs::read(&path).unwrap(), pdf);
        }
    }

    #[test]
    fn password_protected_cache_is_never_replaced_on_retry() {
        let directory = tempfile::tempdir().unwrap();
        let cache = PdfCache::new(directory.path().into());
        let id = PaperId::new("2501.01234", NonZeroU32::MIN);
        let path = cache.cached_path(&id).unwrap();

        let status = Command::new("mutool")
            .args(["clean", "-E", "aes-256", "-U", "fixture-password"])
            .arg("tests/fixtures/continuous-pages.pdf")
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success());

        let error = cache.open_cached(&id, true).unwrap_err();
        assert!(error.to_string().contains("password"));
        assert!(path.exists());
    }

    #[test]
    fn a_missing_pdf_is_not_repairable_corruption() {
        let directory = tempfile::tempdir().unwrap();
        let missing = directory.path().join("missing.pdf");

        let error = read_page_dimensions(&missing).unwrap_err();
        assert_ne!(error.kind(), io::ErrorKind::InvalidData);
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
