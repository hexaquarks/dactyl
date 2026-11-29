use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use reqwest::blocking::Client;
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
            return PdfDocument::extract(path);
        }

        fs::create_dir_all(&self.directory)?;
        let mut staged = NamedTempFile::new_in(&self.directory)?;

        download(url, &mut staged)?;
        let pages = extract_text(staged.path())?;
        staged.as_file().sync_all()?;

        // A second reader can finish the same version first. Use the file that won the race.
        match staged.persist_noclobber(&path) {
            Ok(_) => Ok(PdfDocument { path, pages }),
            Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
                PdfDocument::extract(path)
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
    fn extract(path: PathBuf) -> io::Result<Self> {
        let pages = extract_text(&path)?;

        Ok(Self { path, pages })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Entries are in physical PDF order, including pages with no extractable text.
    pub fn pages(&self) -> &[String] {
        &self.pages
    }
}

fn download(url: &str, staged: &mut NamedTempFile) -> io::Result<()> {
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
