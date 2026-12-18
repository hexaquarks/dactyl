mod query;

use std::io;

use crate::{arxiv, openalex, paper::Paper, pdf::PdfCache};

pub use crate::openalex::{ArrivalBatch, ArrivalCompletion, ArrivalRequest, OpenAlexQuota};
pub(crate) use query::MAX_RESULTS;
pub use query::{Feed, PublicationWindow, Query};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Provider {
    Arxiv,
    OpenAlex,
}

impl Provider {
    pub fn supports(self, feed: Feed) -> bool {
        !matches!((self, feed), (Self::OpenAlex, Feed::Hot))
    }

    pub(crate) fn verifies_pdfs(self) -> bool {
        self == Self::OpenAlex
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OpenAlexFilter {
    Domain(&'static str),
    Field(&'static str),
    Subfield(&'static str),
    Topic(&'static str),
}

/// A missing native filter means a global search on the selected provider.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Route {
    Arxiv(Option<&'static str>),
    OpenAlex(Option<OpenAlexFilter>),
}

impl Route {
    pub fn global(feed: Feed) -> Self {
        match feed {
            Feed::Recent => Self::OpenAlex(None),
            Feed::Popular | Feed::Hot => Self::Arxiv(None),
        }
    }

    pub fn provider(self) -> Provider {
        match self {
            Self::Arxiv(_) => Provider::Arxiv,
            Self::OpenAlex(_) => Provider::OpenAlex,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Request {
    pub generation: u64,
    pub query: Option<Query>,
}

#[derive(Debug)]
pub struct Completion {
    pub generation: u64,
    pub result: Result<FeedResults, DiscoveryError>,
}

/// Only a provider outage may change the route. Quota, validation and query
/// failures must reach the reader without another provider request.
#[derive(Debug, PartialEq, Eq)]
pub enum DiscoveryError {
    Unavailable(String),
    Failed(String),
}

impl DiscoveryError {
    pub(crate) fn http(status: reqwest::StatusCode, message: String) -> Self {
        if status.is_server_error() || status == reqwest::StatusCode::REQUEST_TIMEOUT {
            Self::Unavailable(message)
        } else {
            Self::Failed(message)
        }
    }

    pub(crate) fn transport(error: &reqwest::Error, message: String) -> Self {
        if error.is_connect() || error.is_timeout() {
            Self::Unavailable(message)
        } else {
            Self::Failed(message)
        }
    }

    pub(crate) fn into_message(self) -> String {
        match self {
            Self::Unavailable(message) | Self::Failed(message) => message,
        }
    }
}

impl From<&str> for DiscoveryError {
    fn from(message: &str) -> Self {
        Self::Failed(message.to_owned())
    }
}

#[derive(Debug)]
pub enum FeedResults {
    // A verified copy can be shown while other candidates are still in flight.
    Readable(Box<Paper>),
    Skipped { next: Option<usize> },
    Verified { next: Option<usize> },
    Papers(Vec<Paper>),
    // A full page can still be the last when the total is an exact multiple of the limit.
    LastPage(Vec<Paper>),
    Announcements(Vec<Paper>),
    ScoresUnavailable,
    NoRankedMatches,
}

pub struct Client {
    arxiv: arxiv::Client,
    openalex: Option<openalex::Client>,
}

impl Client {
    pub(crate) fn start(cache: Option<PdfCache>) -> io::Result<Self> {
        Ok(Self {
            arxiv: arxiv::Client::start()?,
            openalex: cache.map(openalex::Client::start).transpose()?,
        })
    }

    // Inbox coverage shares the arXiv request queue and its rate limit.
    pub fn arxiv(&self) -> &arxiv::Client {
        &self.arxiv
    }

    pub fn submit_arrivals(&self, request: ArrivalRequest) -> Result<(), DiscoveryError> {
        self.openalex
            .as_ref()
            .ok_or("OpenAlex requires a PDF cache")?
            .submit_arrivals(request)
    }

    pub fn cancel_arrivals(&self) {
        if let Some(client) = &self.openalex {
            client.cancel_arrivals();
        }
    }

    pub fn try_arrivals(&self) -> Option<ArrivalCompletion> {
        self.openalex.as_ref()?.try_arrivals()
    }

    pub fn openalex_quota(&self) -> OpenAlexQuota {
        self.openalex
            .as_ref()
            .map(openalex::Client::quota)
            .unwrap_or_default()
    }

    pub fn submit(&self, request: Request) -> Result<(), Completion> {
        let generation = request.generation;
        let stopped = |_| Completion {
            generation,
            result: Err(DiscoveryError::Unavailable(
                "Discovery worker stopped".into(),
            )),
        };

        let provider = request.query.as_ref().map(|query| query.route().provider());
        if provider == Some(Provider::OpenAlex) {
            // Cancel queued work without waiting for the legacy API rate limit.
            let _ = self.arxiv.submit(Request {
                generation,
                query: None,
            });

            let Some(client) = &self.openalex else {
                return Err(Completion {
                    generation,
                    result: Err(DiscoveryError::Unavailable(
                        "OpenAlex requires a PDF cache".into(),
                    )),
                });
            };

            return client.submit(request).map_err(stopped);
        }

        if let Some(client) = &self.openalex {
            client.cancel();
        }

        self.arxiv.submit(request).map_err(stopped)
    }

    pub fn try_completion(&self) -> Option<Completion> {
        self.arxiv
            .try_completion()
            .or_else(|| self.openalex.as_ref()?.try_completion())
    }
}

#[cfg(test)]
mod tests;
