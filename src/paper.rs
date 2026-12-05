use std::{fmt, num::NonZeroU32};

use reqwest::Url;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct PaperId {
    arxiv_id: String,
    version: NonZeroU32,
}

impl PaperId {
    /// Supply the arXiv identifier without its version suffix, including the archive prefix for legacy IDs.
    pub fn new(arxiv_id: impl Into<String>, version: NonZeroU32) -> Self {
        Self {
            arxiv_id: arxiv_id.into(),
            version,
        }
    }

    pub fn arxiv_id(&self) -> &str {
        &self.arxiv_id
    }

    pub fn version(&self) -> NonZeroU32 {
        self.version
    }

    pub(crate) fn pdf_path(&self) -> String {
        format!("/pdf/{self}")
    }

    pub(crate) fn matches_pdf_url(&self, url: &Url) -> bool {
        let path = url.path().strip_suffix(".pdf").unwrap_or(url.path());

        matches!(url.scheme(), "http" | "https") && path == self.pdf_path()
    }

    pub(crate) fn pin_arxiv_pdf_url(&self, mut url: Url) -> Url {
        let official_host = matches!(
            url.host_str(),
            Some("arxiv.org" | "www.arxiv.org" | "export.arxiv.org")
        );

        if official_host {
            // Atom can advertise a bare link or a different version.
            let _ = url.set_scheme("https");
            url.set_path(&self.pdf_path());
        }

        // A mirror query can select different bytes even when the path names the right edition.
        if self.matches_pdf_url(&url) {
            url.set_query(None);
            url.set_fragment(None);
        }

        url
    }
}

impl fmt::Display for PaperId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}v{}", self.arxiv_id, self.version)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Paper {
    pub id: PaperId,
    pub title: String,
    pub authors: Vec<String>,
    pub summary: String,
    pub categories: Vec<String>,
    pub pdf_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published_at: Option<OffsetDateTime>,
}

impl Paper {
    pub(crate) fn with_exact_pdf_url(mut self) -> Self {
        let pinned = Url::parse(&self.pdf_url)
            .ok()
            .map(|url| self.id.pin_arxiv_pdf_url(url))
            .filter(|url| self.id.matches_pdf_url(url));

        // A snapshot may carry an old URL. Its edition still supplies an exact arXiv URL.
        self.pdf_url = pinned
            .map(String::from)
            .unwrap_or_else(|| format!("https://arxiv.org{}", self.id.pdf_path()));
        self
    }
}
