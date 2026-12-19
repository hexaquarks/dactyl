pub(crate) mod inbox;
mod quota;
mod works;

pub use inbox::{ArrivalBatch, ArrivalCompletion, ArrivalRequest};
pub(crate) use inbox::{LOAD_LIMIT, RECENT_DAYS};
pub use quota::OpenAlexQuota;
use quota::{FILTER_COST, Quota, SEARCH_COST};

use std::{cell::RefCell, io, num::NonZeroUsize, rc::Rc, sync::mpsc, thread, time::Duration};

use futures_util::{
    future::{Either, join, select},
    stream::{FuturesUnordered, StreamExt},
};
use lru::LruCache;
use reqwest::{StatusCode, Url, redirect::Policy, retry};
use tokio::{
    sync::{Mutex, watch},
    time::Instant,
};

use crate::{
    discovery::{Completion, DiscoveryError, FeedResults, Query, Request},
    paper::{Paper, PaperId},
    pdf::PdfCache,
};
use works::{PAGE_SIZE, Page, Work};

const DEBOUNCE: Duration = Duration::from_millis(300);
const MAX_METADATA_PAGES: NonZeroUsize = NonZeroUsize::new(4).unwrap();
const MAX_PARALLEL_PDFS: usize = 4;
const REQUEST_INTERVAL: Duration = Duration::from_secs(1);
const API_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_EDITIONS: NonZeroUsize = NonZeroUsize::new(MAX_METADATA_PAGES.get() * PAGE_SIZE).unwrap();
const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
const MAX_EXTRA_ATTEMPTS: usize = 3;
const SEARCH_LIMIT: usize = 10_000;
const RATE_LIMIT: &str = "Search limit reached. Try again later.";
const UNAVAILABLE: &str = "Could not reach the paper index.";

pub(crate) struct Client {
    arrivals: watch::Sender<Option<ArrivalRequest>>,
    batches: mpsc::Receiver<ArrivalCompletion>,
    quota: Quota,
    updates: watch::Sender<Option<Request>>,
    completions: mpsc::Receiver<Completion>,
}

impl Client {
    pub(crate) fn start(cache: PdfCache) -> io::Result<Self> {
        let (updates, incoming) = watch::channel(None);
        let (outgoing, completions) = mpsc::channel();
        let (arrivals, requests) = watch::channel(None);
        let (results, batches) = mpsc::channel();
        let quota = Quota::default();
        let budget = quota.clone();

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
                let shared = Rc::new(Shared::new(cache, http, budget));
                let mut browse = Worker::new(shared.clone());
                let mut inbox = Worker::new(shared);

                runtime.block_on(join(
                    browse.run(incoming, outgoing),
                    inbox.run_arrivals(requests, results),
                ));
                runtime.shutdown_background();
            })?;

        Ok(Self {
            updates,
            completions,
            arrivals,
            batches,
            quota,
        })
    }

    pub(crate) fn submit_arrivals(&self, request: ArrivalRequest) -> Result<(), DiscoveryError> {
        self.arrivals
            .send(Some(request))
            .map_err(|_| "OpenAlex worker stopped".into())
    }

    pub(crate) fn cancel_arrivals(&self) {
        let _ = self.arrivals.send(None);
    }

    pub(crate) fn try_arrivals(&self) -> Option<ArrivalCompletion> {
        self.batches.try_recv().ok()
    }

    pub(crate) fn quota(&self) -> OpenAlexQuota {
        self.quota.snapshot()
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

type Edition = Rc<Mutex<Option<(PaperId, Url)>>>;

struct Shared {
    cache: PdfCache,
    http: reqwest::Client,
    quota: Quota,
    next_request: Mutex<Instant>,
    editions: RefCell<LruCache<String, Edition>>,
}

struct Worker {
    shared: Rc<Shared>,
    pages: LruCache<Url, Page>,
}

impl Page {
    fn next(&self, start: usize, offset: usize) -> Option<usize> {
        let limit = self.meta.count.min(SEARCH_LIMIT);
        let page_start = start - start % PAGE_SIZE;
        // A short page can still have successors when the index changes.
        // Don't resume inside an exhausted page.
        let next = if offset >= page_start + self.results.len() {
            page_start + PAGE_SIZE
        } else {
            offset
        };
        (next < limit && next > start).then_some(next)
    }
}

impl Worker {
    fn new(shared: Rc<Shared>) -> Self {
        Self {
            shared,
            pages: LruCache::new(MAX_METADATA_PAGES),
        }
    }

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
            let page = self.shared.load_page(url.clone()).await?;
            self.pages.put(url.clone(), page);
        }

        let page = self.pages.get(&url).expect("loaded metadata");
        let target = query.verification_target.unwrap_or(MAX_PARALLEL_PDFS);
        let mut found = false;
        let candidates = page
            .results
            .iter()
            .take(PAGE_SIZE)
            .skip(query.start % PAGE_SIZE);
        let checked = self
            .shared
            .verify_batch(candidates, target, None, |paper| {
                found = true;
                publish(paper);
            })
            .await;

        let offset = query.start + checked;
        let next = page.next(query.start, offset);
        if !found && offset > query.start {
            return Ok(FeedResults::Skipped { next });
        }

        Ok(FeedResults::Verified { next })
    }
}

impl Shared {
    fn new(cache: PdfCache, http: reqwest::Client, quota: Quota) -> Self {
        Self {
            cache,
            http,
            quota,
            next_request: Mutex::new(Instant::now()),
            editions: RefCell::new(LruCache::new(MAX_EDITIONS)),
        }
    }

    async fn verify_batch<'a>(
        &self,
        candidates: impl Iterator<Item = &'a Work>,
        target: usize,
        slots: Option<&tokio::sync::Semaphore>,
        mut publish: impl FnMut(Paper),
    ) -> usize {
        let mut candidates = candidates.peekable();
        let mut offset = 0;
        let mut remaining = target + MAX_EXTRA_ATTEMPTS;
        let mut found = 0;
        let mut active = FuturesUnordered::new();
        // A slow publication day must leave room for other days in the
        // shared inbox queue. Browse has no competing day groups.
        let parallel = if slots.is_some() {
            MAX_PARALLEL_PDFS.div_ceil(2)
        } else {
            MAX_PARALLEL_PDFS
        };

        loop {
            // Leave slots for all pending successes. Never download the whole
            // metadata page merely because the provider returned it.
            while active.len() < parallel && found + active.len() < target {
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
                active.push(async move {
                    // Concurrent day samples share the same inbox transfer limit.
                    let _permit = match slots {
                        Some(slots) => Some(slots.acquire().await.expect("open PDF queue")),
                        None => None,
                    };
                    self.verify(work, copies).await
                });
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

        offset
    }

    async fn load_page(&self, url: Url) -> Result<Page, DiscoveryError> {
        let cost = if url.query_pairs().any(|(key, _)| key == "search") {
            SEARCH_COST
        } else {
            FILTER_COST
        };

        // Serialize only through the headers so the next reservation sees
        // the network's balance. Body reads and PDF checks run independently.
        let mut next = self.next_request.lock().await;
        tokio::time::sleep_until(*next).await;
        self.quota.reserve(cost)?;
        *next = Instant::now() + REQUEST_INTERVAL;

        let mut response = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|error| DiscoveryError::transport(&error, UNAVAILABLE.into()))?;
        self.quota
            .observe(response.status(), response.headers(), cost);
        drop(next);

        if response.status() == StatusCode::TOO_MANY_REQUESTS {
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

    fn edition(&self, key: &str) -> Edition {
        self.editions
            .borrow_mut()
            .get_or_insert_ref(key, Edition::default)
            .clone()
    }

    async fn verify(&self, work: &Work, copies: Vec<Url>) -> (Option<Paper>, usize) {
        let key = work.key().expect("checked work identifier");

        // Browse and arrivals can race for the same work. Wait only for that
        // work, then recheck its edition. Dropping either future releases its lock.
        let edition = self.edition(key);
        let mut verified = edition.lock().await;
        if let Some((id, url)) = verified.as_ref()
            && copies.contains(url)
            && matches!(self.cache.verified_preview(id), Ok(Some(_)))
        {
            return (Some(work.paper(id.clone(), url.clone())), copies.len());
        }

        let mut copies = copies.into_iter();
        while let Some(url) = copies.next() {
            if let Ok(file) = self.cache.stage_external(url.as_str()).await
                && let Ok(id) = self.cache.accept_external(key, file).await
            {
                *verified = Some((id.clone(), url.clone()));
                let paper = work.paper(id, url);
                return (Some(paper), copies.len());
            }
        }

        (None, 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discovery::Route;
    use serde_json::json;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
    };

    #[test]
    fn a_short_page_advances_to_the_next_numbered_page() {
        let page: Page = serde_json::from_value(json!({
            "meta": {"count": PAGE_SIZE + 1},
            "results": [{"id": "https://openalex.org/W1"}]
        }))
        .unwrap();
        assert_eq!(page.next(0, 1), Some(PAGE_SIZE));
        assert_eq!(page.next(PAGE_SIZE, PAGE_SIZE + 1), None);
    }

    #[test]
    fn cancelling_a_transfer_releases_the_waiting_verifier() {
        let blocked = tempfile::NamedTempFile::new().unwrap();
        let cache = PdfCache::new(blocked.path().to_owned());
        let shared = Shared::new(cache, reqwest::Client::new(), Quota::default());
        let work: Work = serde_json::from_value(json!({
            "id": "https://openalex.org/W1",
            "language": "en",
            "has_content": {"pdf": true},
            "locations": [{"is_oa": true, "pdf_url": "https://example.org/copy"}]
        }))
        .unwrap();

        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        runtime.block_on(async {
            let edition = shared.edition("W1");
            let pending = edition.lock().await;
            let waiting = std::pin::pin!(shared.verify(&work, work.copies()));
            let ready = std::pin::pin!(std::future::ready(()));
            let Either::Right(((), waiting)) = select(waiting, ready).await else {
                panic!("A second verifier bypassed the active transfer");
            };

            drop(pending);
            // The file in place of a cache directory stops the new attempt before DNS.
            let (paper, unused) = waiting.await;
            assert!(paper.is_none());
            assert_eq!(unused, 0);
        });
    }

    #[test]
    fn a_loopback_429_blocks_other_queries_without_retry_or_provider_fallback() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let url = Url::parse(&format!("http://{}/works", listener.local_addr().unwrap())).unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(API_TIMEOUT)).unwrap();
            for line in BufReader::new(&stream).lines() {
                if line.unwrap().is_empty() {
                    break;
                }
            }

            stream
                .write_all(
                    concat!(
                        "HTTP/1.1 429 Too Many Requests\r\n",
                        "Retry-After: 120\r\n",
                        "X-RateLimit-Remaining: 32\r\n",
                        "Content-Length: 0\r\n\r\n"
                    )
                    .as_bytes(),
                )
                .unwrap();
        });

        let directory = tempfile::tempdir().unwrap();
        let cache = PdfCache::new(directory.path().to_owned());
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(API_TIMEOUT)
            .build()
            .unwrap();
        let shared = Shared::new(cache, http, Quota::default());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let first = runtime.block_on(shared.load_page(url.clone()));
        server.join().unwrap();
        assert!(matches!(first, Err(DiscoveryError::Failed(message)) if message == RATE_LIMIT));

        let snapshot = shared.quota.snapshot();
        assert_eq!(snapshot.remaining, 32);
        assert_eq!(snapshot.cost, None);
        assert!(!snapshot.estimated);
        assert!(snapshot.retry_in.unwrap() > Duration::from_secs(60));

        let mut search = url;
        search.set_query(Some("search=example"));
        let blocked = runtime.block_on(shared.load_page(search));
        assert!(matches!(blocked, Err(DiscoveryError::Failed(message)) if message == RATE_LIMIT));
        assert_eq!(shared.quota.snapshot().remaining, 32);
    }

    impl Client {
        pub(crate) fn capture_requests() -> (Self, watch::Receiver<Option<Request>>) {
            let (updates, incoming) = watch::channel(None);

            let client = Self {
                updates,
                completions: mpsc::channel().1,
                arrivals: watch::channel(None).0,
                batches: mpsc::channel().1,
                quota: Quota::default(),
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

        let page: Page = serde_json::from_value(json!({
            "meta": {"count": 1},
            "results": [{
                "id": "https://openalex.org/W123",
                "language": "en",
                "has_content": {"pdf": true},
                "locations": [{"is_oa": true, "pdf_url": "https://example.org/first"}]
            }]
        }))
        .unwrap();
        let mut query = Query::new(Route::OpenAlex(None), "botany").unwrap();
        let quota = Quota::default();
        quota.observe(StatusCode::TOO_MANY_REQUESTS, &Default::default(), 0);
        let shared = Rc::new(Shared::new(cache, reqwest::Client::new(), quota));
        let url = page.results[0].copies().remove(0);
        *shared.edition("W123").blocking_lock() = Some((id.clone(), url));

        let mut worker = Worker::new(shared);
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
        let cache = PdfCache::new(blocked.path().to_owned());
        let shared = Shared::new(cache, reqwest::Client::new(), Quota::default());
        let mut worker = Worker::new(Rc::new(shared));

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
