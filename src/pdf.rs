use std::fs;
use std::io::{self, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use reqwest::{Url, blocking::Client};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::paper::PaperId;
use crate::paper_files;

const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(45);
const PDF_PAGE_BREAK: char = '\x0c';

#[derive(Clone, Debug)]
pub struct PdfCache {
    directory: PathBuf,
}

impl PdfCache {
    pub fn new(directory: PathBuf) -> Self {
        Self { directory }
    }

    pub fn open(&self, id: &PaperId, url: &str) -> io::Result<PdfDocument> {
        let filename = format!("{}.pdf", paper_files::file_stem(id)?);
        let path = self.directory.join(filename);

        if path.try_exists()? {
            return PdfDocument::open_cached(path);
        }

        fs::create_dir_all(&self.directory)?;
        let mut staged = NamedTempFile::new_in(&self.directory)?;

        let url = versioned_url(id, url)?;
        download(url, &mut staged)?;

        let text = ExtractedText {
            pages: extract_text(staged.path())?,
            pdf_digest: pdf_digest(staged.path())?,
        };
        staged.as_file().sync_all()?;

        // A second reader can finish the same version first. Use the file that won the race.
        match staged.persist_noclobber(&path) {
            Ok(_) => Ok(text.into_document(path)),
            Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
                PdfDocument::open_cached(path)
            }
            Err(error) => Err(error.error),
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub struct PdfDocument {
    path: PathBuf,
    pages: Vec<String>,
}

impl PdfDocument {
    fn open_cached(path: PathBuf) -> io::Result<Self> {
        let digest = pdf_digest(&path)?;
        let cached = ExtractedText::read(&path);
        if let Some(text) = cached
            && text.pdf_digest == digest
            && !text.pages.is_empty()
        {
            return Ok(Self {
                path,
                pages: text.pages,
            });
        }

        let pages = extract_text(&path).map_err(|error| {
            io::Error::other(format!("{error} (cached PDF: {})", path.display()))
        })?;
        let text = ExtractedText {
            pdf_digest: digest,
            pages,
        };

        Ok(text.into_document(path))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Entries are in physical PDF order, including pages with no extractable text.
    pub fn pages(&self) -> &[String] {
        &self.pages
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

    fn into_document(self, path: PathBuf) -> PdfDocument {
        // The sidecar is derived. It can be missing or damaged while the PDF is still readable.
        let _ = self.write(&path);

        PdfDocument {
            path,
            pages: self.pages,
        }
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
    let mut url = Url::parse(source)
        .map_err(|error| io::Error::other(format!("Download failed: invalid PDF URL: {error}")))?;

    if matches!(
        url.host_str(),
        Some("arxiv.org" | "www.arxiv.org" | "export.arxiv.org")
    ) {
        let _ = url.set_scheme("https");
        url.set_path(&format!("/pdf/{id}"));
        url.set_query(None);
        url.set_fragment(None);
    }

    Ok(url)
}

fn download(url: Url, staged: &mut NamedTempFile) -> io::Result<()> {
    let client = Client::builder()
        .user_agent(concat!("Dactyl/", env!("CARGO_PKG_VERSION")))
        .timeout(DOWNLOAD_TIMEOUT)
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
        let details = String::from_utf8_lossy(&output.stderr);
        let reason = details.lines().find(|line| !line.trim().is_empty());
        let reason = reason.unwrap_or("pdftotext exited unsuccessfully");
        return Err(io::Error::other(format!(
            "Could not extract PDF text: {reason}"
        )));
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
