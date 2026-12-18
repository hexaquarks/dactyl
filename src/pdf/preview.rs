use std::{
    collections::HashSet,
    fs,
    io::{self, Write},
    num::NonZeroUsize,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use lru::LruCache;
use reqwest::{Client, Url};
use tempfile::{NamedTempFile, TempPath};

use super::{PDF_USER_AGENT, PdfCache, download_error, pdf_redirects, versioned_url};
use crate::paper::PaperId;

const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(8);
const DOWNLOAD_LIMIT_BYTES: u64 = 32 * 1024 * 1024;
const CANCEL_INTERVAL: Duration = Duration::from_millis(25);
const STAGED_PDF_LIMIT: NonZeroUsize = NonZeroUsize::new(8).unwrap();

#[derive(Clone, Debug)]
pub(super) struct StagedPreviews {
    files: Arc<Mutex<LruCache<PaperId, Arc<TempPath>>>>,
    transfers: Arc<Transfers>,
}

#[derive(Debug, Default)]
struct Transfers {
    active: Mutex<HashSet<PaperId>>,
    finished: Condvar,
}

pub(crate) struct PdfTransfer<'a> {
    transfers: &'a Transfers,
    paper: &'a PaperId,
}

impl Default for StagedPreviews {
    fn default() -> Self {
        Self {
            files: Arc::new(Mutex::new(LruCache::new(STAGED_PDF_LIMIT))),
            transfers: Arc::default(),
        }
    }
}

impl StagedPreviews {
    pub(super) fn take(&self, id: &PaperId) -> Option<Arc<TempPath>> {
        self.files.lock().unwrap().pop(id)
    }
}

impl Drop for PdfTransfer<'_> {
    fn drop(&mut self) {
        self.transfers.active.lock().unwrap().remove(self.paper);
        self.transfers.finished.notify_all();
    }
}

pub(crate) enum PreviewPdf {
    Cached(PathBuf),
    Staged(Arc<TempPath>),
}

impl PdfCache {
    /// Let workers reuse bytes acquired by another surface before fetching the same edition.
    pub(crate) fn reserve_pdf<'a>(
        &'a self,
        paper: &'a PaperId,
        cancelled: Option<&AtomicBool>,
    ) -> io::Result<PdfTransfer<'a>> {
        let transfers = &self.previews.transfers;
        let mut active = transfers.active.lock().unwrap();

        loop {
            if cancelled.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "PDF preview cancelled",
                ));
            }
            if active.insert(paper.clone()) {
                return Ok(PdfTransfer { transfers, paper });
            }

            active = if cancelled.is_some() {
                transfers
                    .finished
                    .wait_timeout(active, CANCEL_INTERVAL)
                    .unwrap()
                    .0
            } else {
                transfers.finished.wait(active).unwrap()
            };
        }
    }

    pub(crate) fn local_preview_pdf(&self, paper: &PaperId) -> io::Result<Option<PreviewPdf>> {
        let path = self.cached_path(paper)?;
        if path.try_exists()? {
            return Ok(Some(PreviewPdf::Cached(path)));
        }
        if let Some(staged) = self.previews.files.lock().unwrap().get(paper) {
            return Ok(Some(PreviewPdf::Staged(Arc::clone(staged))));
        }

        Ok(self.inbox_pdf(paper)?.map(PreviewPdf::Cached))
    }

    // Called by thumbnail workers only. The per-frame Saved papers probe must
    // stay metadata-only, even when a cached document is very large.
    pub(crate) fn verified_preview(&self, id: &PaperId) -> io::Result<Option<PreviewPdf>> {
        let preview = self.local_preview_pdf(id)?;
        if let Some(PreviewPdf::Cached(path)) = &preview {
            super::external::check_edition(id, path)?;
        }

        Ok(preview)
    }

    pub(crate) fn download_preview_pdf(
        &self,
        paper: &PaperId,
        url: &str,
        cancelled: &AtomicBool,
    ) -> io::Result<PreviewPdf> {
        if matches!(paper, PaperId::OpenAlex { .. }) {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            let transfer = runtime.block_on(fetch_cancellable(self.stage_external(url), cancelled));
            runtime.shutdown_background();

            let staged = transfer?;
            super::external::check_edition(paper, staged.path())?;

            return Ok(PreviewPdf::Staged(Arc::new(staged.into_temp_path())));
        }

        let url = versioned_url(paper, url)?;
        if !paper.matches_pdf_url(&url) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "PDF preview URL does not match the paper edition",
            ));
        }

        fs::create_dir_all(&self.directory)?;
        let mut staged = NamedTempFile::new_in(&self.directory)?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;

        let transfer =
            runtime.block_on(fetch_cancellable(fetch(paper, url, &mut staged), cancelled));
        runtime.shutdown_background();
        transfer?;

        Ok(PreviewPdf::Staged(Arc::new(staged.into_temp_path())))
    }

    pub(crate) fn keep_preview(&self, paper: PaperId, pdf: PreviewPdf) {
        if let PreviewPdf::Staged(staged) = pdf {
            let replaced = self.previews.files.lock().unwrap().push(paper, staged);
            drop(replaced);
        }
    }
}

impl PreviewPdf {
    pub(crate) fn path(&self) -> &Path {
        match self {
            Self::Cached(path) => path,
            Self::Staged(path) => path.as_ref(),
        }
    }
}

async fn fetch_cancellable<T>(
    transfer: impl Future<Output = io::Result<T>>,
    cancelled: &AtomicBool,
) -> io::Result<T> {
    let mut pending = std::pin::pin!(transfer);
    loop {
        if cancelled.load(Ordering::Relaxed) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "PDF preview cancelled",
            ));
        }

        if let Ok(result) = tokio::time::timeout(CANCEL_INTERVAL, &mut pending).await {
            return result;
        }
    }
}

async fn fetch(paper: &PaperId, url: Url, staged: &mut NamedTempFile) -> io::Result<()> {
    let client = Client::builder()
        .user_agent(PDF_USER_AGENT)
        .timeout(DOWNLOAD_TIMEOUT)
        .redirect(pdf_redirects(paper, &url))
        .build()
        .map_err(download_error)?;
    let mut response = client
        .get(url)
        .send()
        .await
        .and_then(|response| response.error_for_status())
        .map_err(download_error)?;

    if response
        .content_length()
        .is_some_and(|size| size > DOWNLOAD_LIMIT_BYTES)
    {
        return Err(download_limit_error());
    }

    let mut received = 0;
    while let Some(chunk) = response.chunk().await.map_err(download_error)? {
        received += chunk.len() as u64;
        if received > DOWNLOAD_LIMIT_BYTES {
            return Err(download_limit_error());
        }

        staged.write_all(&chunk)?;
    }

    Ok(())
}

fn download_limit_error() -> io::Error {
    io::Error::other("PDF exceeds the preview download limit")
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use super::*;

    #[test]
    fn preview_eviction_unlinks_only_the_oldest_staged_pdf() {
        let directory = tempfile::tempdir().unwrap();
        let cache = PdfCache::new(directory.path().into());
        let paths: Vec<_> = (1..=STAGED_PDF_LIMIT.get() + 1)
            .map(|number| {
                let id = PaperId::new(format!("2501.{number:05}"), NonZeroU32::MIN);
                let staged = NamedTempFile::new_in(directory.path()).unwrap();
                let path = staged.path().to_owned();
                cache.keep_preview(id, PreviewPdf::Staged(Arc::new(staged.into_temp_path())));

                path
            })
            .collect();

        assert!(!paths[0].exists());
        assert!(paths[1..].iter().all(|path| path.exists()));

        drop(cache);
        assert!(paths.iter().all(|path| !path.exists()));
    }
}
