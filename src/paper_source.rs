use std::{fmt, io, num::NonZeroUsize};

use serde::{Deserialize, Serialize};

use crate::paper::{Paper, PaperId};
use crate::pdf::{PdfCache, PdfDocument};

/// A captured physical PDF page that survives library and project unlinking.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PaperSource {
    paper: Paper,
    page: NonZeroUsize,
}

impl PaperSource {
    pub fn new(paper: Paper, page: NonZeroUsize) -> Self {
        Self { paper, page }
    }

    pub fn paper(&self) -> &Paper {
        &self.paper
    }

    pub fn page(&self) -> NonZeroUsize {
        self.page
    }

    /// Use this snapshot when scheduling a load through the reader's PDF worker.
    pub fn opening_paper(&self) -> Paper {
        self.paper.clone().with_exact_pdf_url()
    }

    /// Open with the shared cache on a worker thread. Library membership is irrelevant to the load.
    pub fn open(&self, cache: &PdfCache) -> io::Result<PdfDocument> {
        let paper = self.opening_paper();
        let document = cache
            .open(&paper.id, &paper.pdf_url)
            .map_err(|error| io::Error::new(error.kind(), format!("{self}: {error}")))?;

        self.page_in(&document)?;
        Ok(document)
    }

    /// Validate against the loaded edition's page count before positioning the reader.
    pub fn page_in(&self, document: &PdfDocument) -> io::Result<NonZeroUsize> {
        if self.page.get() > document.page_count() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{self}: PDF has {} physical pages", document.page_count()),
            ));
        }

        Ok(self.page)
    }

    pub(crate) fn location(&self) -> (&PaperId, NonZeroUsize) {
        (&self.paper.id, self.page)
    }
}

impl fmt::Display for PaperSource {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{} ({}), page {}",
            self.paper.title, self.paper.id, self.page
        )
    }
}
