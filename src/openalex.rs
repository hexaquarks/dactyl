mod works;

use std::{io, num::NonZeroUsize, sync::mpsc, thread, time::Duration};

use futures_util::{
    future::{Either, select},
    stream::{FuturesUnordered, StreamExt},
};
use lru::LruCache;
use reqwest::{StatusCode, Url, redirect::Policy, retry};
use tokio::{sync::watch, time::Instant};

use crate::{
    discovery::{Completion, DiscoveryError, FeedResults, Query, Request},
    paper::Paper,
    pdf::PdfCache,
};
use works::{PAGE_SIZE, Page, Work};

const DEBOUNCE: Duration = Duration::from_millis(300);
const MAX_METADATA_PAGES: NonZeroUsize = NonZeroUsize::new(4).unwrap();
const MAX_PARALLEL_PDFS: usize = 4;
const REQUEST_INTERVAL: Duration = Duration::from_secs(1);
const API_TIMEOUT: Duration = Duration::from_secs(10);
const QUOTA_PAUSE: Duration = Duration::from_secs(60);
const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
const MAX_EXTRA_ATTEMPTS: usize = 3;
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
                    pages: LruCache::new(MAX_METADATA_PAGES),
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
    // Keep recently visited pages in memory so revisits and retries don't spend API quota.
    pages: LruCache<Url, Page>,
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
                let pending = std::pin::pin!(self.discover(query, |paper| {
                    let _ = outgoing.send(Completion {
                        generation: request.generation,
                        result: Ok(FeedResults::Readable(Box::new(paper))),
                    });
                }));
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

    async fn discover(
        &mut self,
        query: Query,
        mut publish: impl FnMut(Paper),
    ) -> Result<FeedResults, DiscoveryError> {
        let url = works::url(&query).ok_or("Expected an OpenAlex route")?;
        if !self.pages.contains(&url) {
            if query.start == 0 {
                tokio::time::sleep(DEBOUNCE).await;
            }
            let page = self.load_page(url.clone()).await?;
            self.pages.put(url.clone(), page);
        }

        let page = self.pages.get_mut(&url).expect("loaded metadata");
        let limit = page.meta.count.min(SEARCH_LIMIT);
        let mut candidates = page
            .results
            .iter_mut()
            .skip(query.start % PAGE_SIZE)
            .peekable();
        let target = query.verification_target.unwrap_or(MAX_PARALLEL_PDFS);
        let mut offset = query.start;
        let mut remaining = target + MAX_EXTRA_ATTEMPTS;
        let mut found = 0;
        let mut active = FuturesUnordered::new();

        loop {
            // Leave slots for all pending successes. Never download the whole
            // metadata page merely because the provider returned it.
            while active.len() < MAX_PARALLEL_PDFS && found + active.len() < target {
                let Some(work) = candidates.peek() else {
                    break;
                };

                // Paging counts whole works. Don't split an alternate copy
                // across batches or let a slow host hold up a faster one.
                let copies = work.copies();
                if copies.len() > remaining {
                    break;
                }

                let work = candidates.next().expect("peeked at the next work");
                offset += 1;
                if copies.is_empty() || work.key().is_none() {
                    continue;
                }

                remaining -= copies.len();
                active.push(verify(&self.cache, work, copies));
            }

            let Some((result, unused)) = active.next().await else {
                break;
            };

            // A working first copy releases its alternate's reservation now,
            // even if another publisher is still responding.
            remaining += unused;
            if let Some(paper) = result {
                found += 1;
                publish(paper);
            }
        }

        let next = (offset < limit && offset > query.start).then_some(offset);
        if found == 0 && offset > query.start {
            return Ok(FeedResults::Skipped { next });
        }

        Ok(FeedResults::Verified { next })
    }

    async fn load_page(&mut self, url: Url) -> Result<Page, DiscoveryError> {
        if self
            .limited_until
            .is_some_and(|until| until > Instant::now())
        {
            return Err(RATE_LIMIT.into());
        }

        tokio::time::sleep_until(self.next_request).await;
        self.next_request = Instant::now() + REQUEST_INTERVAL;
        let mut response = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|error| DiscoveryError::transport(&error, UNAVAILABLE.into()))?;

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
            let status = response.status();
            let message = format!("Search failed (HTTP {}).", status.as_u16());
            return Err(DiscoveryError::http(status, message));
        }

        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| DiscoveryError::transport(&error, UNAVAILABLE.into()))?
        {
            if chunk.len() > MAX_RESPONSE_BYTES - bytes.len() {
                return Err("Search response exceeds the size limit.".into());
            }
            bytes.extend_from_slice(&chunk);
        }

        serde_json::from_slice(&bytes).map_err(|_| "Could not read search results.".into())
    }
}

async fn verify(cache: &PdfCache, work: &mut Work, copies: Vec<Url>) -> (Option<Paper>, usize) {
    // A cancelled batch resumes at its original raw offset. Reuse any
    // completed editions still held by the reader or preview cache.
    if let Some(paper) = &work.verified
        && matches!(cache.verified_preview(&paper.id), Ok(Some(_)))
    {
        return (Some(paper.clone()), copies.len());
    }

    let key = work.key().expect("checked work identifier");
    let mut copies = copies.into_iter();
    while let Some(url) = copies.next() {
        if let Ok(file) = cache.stage_external(url.as_str()).await
            && let Ok(id) = cache.accept_external(key, file).await
        {
            let paper = work.paper(id, url);
            work.verified = Some(paper.clone());
            return (Some(paper), copies.len());
        }
    }

    (None, 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discovery::Route;
    use serde_json::json;

    impl Client {
        pub(crate) fn capture_requests() -> (Self, watch::Receiver<Option<Request>>) {
            let (updates, incoming) = watch::channel(None);
            let client = Self {
                updates,
                completions: mpsc::channel().1,
            };

            (client, incoming)
        }
    }

    #[test]
    fn revisits_reuse_metadata_and_verified_editions_during_cooldown() {
        let directory = tempfile::tempdir().unwrap();
        let cache = PdfCache::new(directory.path().to_owned());
        let bytes = include_bytes!("../tests/fixtures/pixel-smoke.pdf");
        let digest = blake3::hash(bytes).to_hex();
        let id = crate::paper::PaperId::openalex("W123", &digest).unwrap();
        std::fs::write(cache.cached_path(&id).unwrap(), bytes).unwrap();

        let mut page: Page = serde_json::from_value(json!({
            "meta": {"count": 1},
            "results": [{
                "id": "https://openalex.org/W123",
                "language": "en",
                "has_content": {"pdf": true},
                "locations": [{"is_oa": true, "pdf_url": "https://example.org/first"}]
            }]
        }))
        .unwrap();
        let work = &mut page.results[0];
        work.verified = Some(work.paper(id.clone(), work.copies().remove(0)));

        let mut query = Query::new(Route::OpenAlex(None), "botany").unwrap();
        let mut worker = Worker {
            cache,
            http: reqwest::Client::new(),
            pages: LruCache::new(MAX_METADATA_PAGES),
            next_request: Instant::now(),
            limited_until: Some(Instant::now() + QUOTA_PAUSE),
        };
        worker.pages.put(works::url(&query).unwrap(), page);
        query.verification_target = Some(2);

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let mut published = Vec::new();
        let result = runtime
            .block_on(worker.discover(query.clone(), |paper| published.push(paper.id)))
            .unwrap();
        assert_eq!(published, vec![id]);
        assert!(matches!(result, FeedResults::Verified { next: None }));

        let error = runtime
            .block_on(worker.discover(query.page(PAGE_SIZE), |_| panic!("unexpected paper")))
            .unwrap_err();
        assert_eq!(error, DiscoveryError::Failed(RATE_LIMIT.into()));
    }

    #[test]
    fn the_attempt_limit_keeps_both_copies_of_the_next_work_together() {
        let first = json!({"is_oa": true, "pdf_url": "https://example.org/first"});
        let second = json!({"is_oa": true, "pdf_url": "https://example.org/second"});
        let work = json!({
            "id": "https://openalex.org/W123",
            "language": "en",
            "has_content": {"pdf": true},
            "locations": [first]
        });

        const MAX_ATTEMPTS: usize = MAX_PARALLEL_PDFS + MAX_EXTRA_ATTEMPTS;
        let mut results = vec![work; MAX_ATTEMPTS + 1];
        results.last_mut().unwrap()["locations"] = json!([first, second]);
        let page = serde_json::from_value(json!({
            "meta": {"count": results.len()},
            "results": results
        }))
        .unwrap();

        // Start one work into a cached page. Using a file for the cache
        // directory makes every location fail before any network access.
        let query = Query::new(Route::OpenAlex(None), "botany").unwrap().page(1);
        let blocked = tempfile::NamedTempFile::new().unwrap();
        let mut worker = Worker {
            cache: PdfCache::new(blocked.path().to_owned()),
            http: reqwest::Client::new(),
            pages: LruCache::new(MAX_METADATA_PAGES),
            next_request: Instant::now(),
            limited_until: None,
        };

        worker.pages.put(works::url(&query).unwrap(), page);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let result = runtime
            .block_on(worker.discover(query, |_| panic!("unreachable copy")))
            .unwrap();
        assert!(matches!(
            result,
            FeedResults::Skipped {
                next: Some(MAX_ATTEMPTS)
            }
        ));
    }
}
