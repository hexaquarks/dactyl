mod works;

use std::{io, sync::mpsc, thread, time::Duration};

use futures_util::future::{Either, select};
use reqwest::{StatusCode, Url, redirect::Policy, retry};
use tokio::{sync::watch, time::Instant};

use crate::{
    arxiv::{Completion, FeedResults, Query, Request},
    pdf::PdfCache,
};
use works::{PAGE_SIZE, Page};

const DEBOUNCE: Duration = Duration::from_millis(180);
const REQUEST_INTERVAL: Duration = Duration::from_secs(1);
const API_TIMEOUT: Duration = Duration::from_secs(10);
const QUOTA_PAUSE: Duration = Duration::from_secs(60);
const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
const MAX_ATTEMPTS: usize = 6;
const SEARCH_LIMIT: usize = 10_000;
const RATE_LIMIT: &str = "Search limit reached. Try again later.";
const UNAVAILABLE: &str = "Could not reach the paper index.";

pub(crate) struct Client {
    updates: watch::Sender<Option<Request>>,
    completions: mpsc::Receiver<Completion>,
}

impl Client {
    pub(crate) fn start(cache: PdfCache) -> io::Result<Self> {
        let (updates, incoming) = watch::channel(None);
        let (outgoing, completions) = mpsc::channel();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let http = reqwest::Client::builder()
            .user_agent(concat!("Didakt/", env!("CARGO_PKG_VERSION")))
            .redirect(Policy::none())
            .retry(retry::never())
            .timeout(API_TIMEOUT)
            .build()
            .map_err(io::Error::other)?;

        thread::Builder::new()
            .name("openalex".into())
            .spawn(move || {
                let mut worker = Worker {
                    cache,
                    http,
                    page: None,
                    next_request: Instant::now(),
                    limited_until: None,
                };
                runtime.block_on(worker.run(incoming, outgoing));
                runtime.shutdown_background();
            })?;

        Ok(Self {
            updates,
            completions,
        })
    }

    pub(crate) fn submit(&self, request: Request) -> Result<(), mpsc::SendError<Request>> {
        self.updates
            .send(Some(request))
            .map_err(|error| mpsc::SendError(error.0.expect("submitted a discovery request")))
    }

    pub(crate) fn cancel(&self) {
        let _ = self.updates.send(None);
    }

    pub(crate) fn try_completion(&self) -> Option<Completion> {
        self.completions.try_recv().ok()
    }
}

struct Worker {
    cache: PdfCache,
    http: reqwest::Client,
    // Keep just the current page while walking its unverified locations.
    page: Option<(Url, Page)>,
    next_request: Instant,
    limited_until: Option<Instant>,
}

impl Worker {
    async fn run(
        &mut self,
        mut incoming: watch::Receiver<Option<Request>>,
        outgoing: mpsc::Sender<Completion>,
    ) {
        while incoming.changed().await.is_ok() {
            loop {
                let Some(request) = incoming.borrow_and_update().clone() else {
                    break;
                };
                let Some(query) = request.query else {
                    break;
                };

                // Dropping the future also closes a slow response and its partial file.
                let changed = std::pin::pin!(incoming.changed());
                let pending = std::pin::pin!(self.discover(query));
                match select(changed, pending).await {
                    Either::Left((Ok(()), _)) => continue,
                    Either::Left((Err(_), _)) => return,
                    Either::Right((result, _)) => {
                        let completion = Completion {
                            generation: request.generation,
                            result,
                        };
                        if outgoing.send(completion).is_err() {
                            return;
                        }
                        break;
                    }
                }
            }
        }
    }

    async fn discover(&mut self, query: Query) -> Result<FeedResults, String> {
        if query.start == 0 {
            tokio::time::sleep(DEBOUNCE).await;
        }

        let url = works::url(&query);
        if self
            .page
            .as_ref()
            .is_none_or(|(previous, _)| previous != &url)
            || query.start == 0
        {
            let page = self.load_page(url.clone()).await?;
            self.page = Some((url, page));
        }

        let (_, page) = self.page.as_ref().expect("loaded metadata");
        let limit = page.meta.count.min(SEARCH_LIMIT);
        let mut offset = query.start;
        let mut attempts = 0;

        for work in page.results.iter().skip(query.start % PAGE_SIZE) {
            offset += 1;
            let Some(key) = work.key() else {
                continue;
            };

            for url in work.copies() {
                attempts += 1;
                if let Ok(file) = self.cache.stage_external(url.as_str()).await
                    && let Ok(id) = self.cache.accept_external(key, file).await
                {
                    return Ok(FeedResults::Verified {
                        papers: vec![work.paper(id, url)],
                        next: (offset < limit).then_some(offset),
                    });
                }

                if attempts >= MAX_ATTEMPTS {
                    return Ok(FeedResults::Skipped {
                        next: (offset < limit).then_some(offset),
                    });
                }
            }
        }

        if offset > query.start {
            return Ok(FeedResults::Skipped {
                next: (offset < limit).then_some(offset),
            });
        }

        Ok(FeedResults::Verified {
            papers: Vec::new(),
            next: None,
        })
    }

    async fn load_page(&mut self, url: Url) -> Result<Page, String> {
        if self
            .limited_until
            .is_some_and(|until| until > Instant::now())
        {
            return Err(RATE_LIMIT.into());
        }

        tokio::time::sleep_until(self.next_request).await;
        self.next_request = Instant::now() + REQUEST_INTERVAL;
        let mut response = self.http.get(url).send().await.map_err(|_| UNAVAILABLE)?;

        if response.status() == StatusCode::TOO_MANY_REQUESTS {
            let delay = response
                .headers()
                .get("retry-after")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse().ok())
                .map(Duration::from_secs)
                .unwrap_or(QUOTA_PAUSE);
            let now = Instant::now();
            self.limited_until = Some(
                now.checked_add(delay.max(QUOTA_PAUSE))
                    .unwrap_or(now + QUOTA_PAUSE),
            );

            return Err(RATE_LIMIT.into());
        }

        if !response.status().is_success() {
            return Err(format!(
                "Search failed (HTTP {}).",
                response.status().as_u16()
            ));
        }

        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| UNAVAILABLE)? {
            if chunk.len() > MAX_RESPONSE_BYTES - bytes.len() {
                return Err("Search response exceeds the size limit.".into());
            }
            bytes.extend_from_slice(&chunk);
        }

        serde_json::from_slice(&bytes).map_err(|_| "Could not read search results.".into())
    }
}
