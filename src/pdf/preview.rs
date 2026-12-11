use std::{
    fs,
    io::{self, Write},
    num::NonZeroUsize,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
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
pub(super) struct StagedPreviews(Arc<Mutex<LruCache<PaperId, Arc<TempPath>>>>);

impl Default for StagedPreviews {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(LruCache::new(STAGED_PDF_LIMIT))))
    }
}

impl StagedPreviews {
    pub(super) fn take(&self, id: &PaperId) -> Option<Arc<TempPath>> {
        self.0.lock().unwrap().pop(id)
    }
}

pub(crate) enum PreviewPdf {
    Cached(PathBuf),
    Staged(Arc<TempPath>),
}

impl PdfCache {
    pub(crate) fn local_preview_pdf(&self, paper: &PaperId) -> io::Result<Option<PreviewPdf>> {
        let path = self.cached_path(paper)?;
        if path.try_exists()? {
            return Ok(Some(PreviewPdf::Cached(path)));
        }
        if let Some(staged) = self.previews.0.lock().unwrap().get(paper) {
            return Ok(Some(PreviewPdf::Staged(Arc::clone(staged))));
        }

        Ok(None)
    }

    pub(crate) fn download_preview_pdf(
        &self,
        paper: &PaperId,
        url: &str,
        cancelled: &AtomicBool,
    ) -> io::Result<PreviewPdf> {
        let url = versioned_url(paper, url)?;

        fs::create_dir_all(&self.directory)?;
        let mut staged = NamedTempFile::new_in(&self.directory)?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;

        let transfer = runtime.block_on(fetch_cancellable(paper, url, &mut staged, cancelled));
        runtime.shutdown_background();
        transfer?;

        Ok(PreviewPdf::Staged(Arc::new(staged.into_temp_path())))
    }

    pub(crate) fn keep_preview(&self, paper: PaperId, pdf: PreviewPdf) {
        if let PreviewPdf::Staged(staged) = pdf {
            let replaced = self.previews.0.lock().unwrap().push(paper, staged);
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

async fn fetch_cancellable(
    paper: &PaperId,
    url: Url,
    staged: &mut NamedTempFile,
    cancelled: &AtomicBool,
) -> io::Result<()> {
    let mut pending = std::pin::pin!(fetch(paper, url, staged));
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
