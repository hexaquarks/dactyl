use std::{fmt, num::NonZeroU32};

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
    pub published_at: OffsetDateTime,
}
