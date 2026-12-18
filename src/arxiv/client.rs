use std::{
    collections::VecDeque,
    io,
    sync::{Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

use reqwest::{StatusCode, Url, blocking::Client as HttpClient, redirect::Policy, retry};

use crate::paper::Paper;

use super::{
    CoverageCompletion, CoverageRequest, CoverageResult, Feed, FeedError, Query, announcements,
    coverage::CoverageJob,
    parse_feed, parse_search_page,
    query::MAX_RESULTS,
    ranking::{DAILY_PAPERS_ENDPOINT, Ranking},
};

const API_ENDPOINT: &str = "https://export.arxiv.org/api/query";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const MIN_REQUEST_INTERVAL: Duration = Duration::from_secs(3);

// arXiv applies one legacy API limit to search and announcements together.
static LAST_REQUEST: Mutex<Option<Instant>> = Mutex::new(None);

#[derive(Clone, Debug)]
pub struct Request {
    pub generation: u64,
    pub query: Option<Query>,
}

#[derive(Debug)]
pub struct Completion {
    pub generation: u64,
    pub result: Result<FeedResults, String>,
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
    openalex: Option<crate::openalex::Client>,
    updates: mpsc::Sender<Work>,
    completions: mpsc::Receiver<Completion>,
    coverage_completions: mpsc::Receiver<CoverageCompletion>,
}

impl Client {
    pub fn start() -> io::Result<Self> {
        let endpoint = Url::parse(API_ENDPOINT).expect("arXiv endpoint is a valid URL");
        let announcements =
            Url::parse(announcements::ENDPOINT).expect("Announcing endpoint is a valid URL");
        let daily_papers =
            Url::parse(DAILY_PAPERS_ENDPOINT).expect("Daily Papers endpoint is a valid URL");
        Self::spawn(endpoint, announcements, daily_papers, &LAST_REQUEST)
    }

    pub(crate) fn enable_openalex(&mut self, cache: crate::pdf::PdfCache) -> io::Result<()> {
        self.openalex = Some(crate::openalex::Client::start(cache)?);
        Ok(())
    }

    pub fn submit(&self, request: Request) -> Result<(), mpsc::SendError<Request>> {
        if let Some(client) = &self.openalex {
            if request.query.as_ref().is_some_and(Query::uses_openalex) {
                // Supersede queued arXiv work without waiting on its legacy rate limit.
                self.updates
                    .send(Work::Discover(Request {
                        generation: request.generation,
                        query: None,
                    }))
                    .ok();

                return client.submit(request);
            }

            client.cancel();
        }

        self.updates.send(Work::Discover(request)).map_err(|error| {
            let Work::Discover(request) = error.0 else {
                unreachable!("send error returns the discovery request");
            };

            mpsc::SendError(request)
        })
    }

    pub fn submit_coverage(&self, request: CoverageRequest) -> io::Result<()> {
        self.updates
            .send(Work::Coverage(request))
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "arXiv worker has stopped"))
    }

    pub fn cancel_coverage(&self, request: CoverageRequest) -> io::Result<()> {
        self.updates
            .send(Work::CancelCoverage(request))
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "arXiv worker has stopped"))
    }

    pub fn try_coverage_completion(&self) -> Option<CoverageCompletion> {
        self.coverage_completions.try_recv().ok()
    }

    pub fn try_completion(&self) -> Option<Completion> {
        self.completions
            .try_recv()
            .ok()
            .or_else(|| self.openalex.as_ref()?.try_completion())
    }

    fn spawn(
        endpoint: Url,
        announcements: Url,
        daily_papers: Url,
        rate_limit: &'static Mutex<Option<Instant>>,
    ) -> io::Result<Self> {
        let (updates, incoming) = mpsc::channel();
        let (discovery, completions) = mpsc::channel();
        let (coverage, coverage_completions) = mpsc::channel();
        let outgoing = Outgoing {
            discovery,
            coverage,
        };

        thread::Builder::new()
            .name("arxiv-discovery".into())
            .spawn(move || {
                run(
                    incoming,
                    outgoing,
                    endpoint,
                    announcements,
                    daily_papers,
                    rate_limit,
                )
            })?;

        Ok(Self {
            openalex: None,
            updates,
            completions,
            coverage_completions,
        })
    }
}

enum Work {
    Discover(Request),
    Coverage(CoverageRequest),
    CancelCoverage(CoverageRequest),
}

struct Outgoing {
    discovery: mpsc::Sender<Completion>,
    coverage: mpsc::Sender<CoverageCompletion>,
}

struct WorkQueue {
    incoming: mpsc::Receiver<Work>,
    discovery: Option<Request>,
    coverage: VecDeque<CoverageJob>,
    coverage_turn: bool,
}

impl WorkQueue {
    fn new(incoming: mpsc::Receiver<Work>) -> Self {
        Self {
            incoming,
            discovery: None,
            coverage: VecDeque::new(),
            coverage_turn: true,
        }
    }

    fn receive(&mut self) -> bool {
        while self.discovery.is_none() && self.coverage.is_empty() {
            let Ok(work) = self.incoming.recv() else {
                return false;
            };

            self.push(work);
        }

        true
    }

    fn push(&mut self, work: Work) {
        match work {
            Work::Discover(request) => {
                self.discovery = request.query.is_some().then_some(request);
            }
            Work::Coverage(request) => {
                if !self
                    .coverage
                    .iter()
                    .any(|job| job.request.same_check(&request))
                {
                    self.coverage.push_back(CoverageJob::new(request));
                }
            }
            Work::CancelCoverage(request) => {
                self.coverage
                    .retain(|job| !job.request.same_check(&request));
            }
        }
    }

    fn next_discovery(&mut self) -> Option<Request> {
        // Foreground searches always win. Alternate speculative pages with Inbox catch-up.
        let query = self.discovery.as_ref()?.query.as_ref()?;
        if query.start > 0 && self.coverage_turn && !self.coverage.is_empty() {
            return None;
        }

        self.coverage_turn = true;
        self.discovery.take()
    }

    fn read_updates(&mut self, wait: Duration, interrupt_discovery: bool) -> bool {
        let deadline = Instant::now() + wait;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match self.incoming.recv_timeout(remaining) {
                Ok(work) => {
                    let supersedes = interrupt_discovery && matches!(&work, Work::Discover(_));
                    self.push(work);
                    if supersedes {
                        return true;
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return true,
                Err(mpsc::RecvTimeoutError::Timeout) => return false,
            }
        }
    }
}

fn run(
    incoming: mpsc::Receiver<Work>,
    outgoing: Outgoing,
    endpoint: Url,
    announcements: Url,
    daily_papers: Url,
    rate_limit: &Mutex<Option<Instant>>,
) {
    let http = build_http();
    let mut queue = WorkQueue::new(incoming);

    while queue.receive() {
        // Keep only one legacy request in flight across clients. Accept priority work during the wait.
        let mut last_start = rate_limit.lock().unwrap_or_else(|error| error.into_inner());
        if queue.read_updates(until_next_request(*last_start), false) {
            return;
        }

        if let Some(request) = queue.next_discovery() {
            let completion = check_discovery(
                request,
                &http,
                &endpoint,
                &announcements,
                &daily_papers,
                &mut last_start,
                |wait| queue.read_updates(wait, true),
            );
            if let Some(completion) = completion
                && outgoing.discovery.send(completion).is_err()
            {
                return;
            }
        } else if let Some(completion) = check_coverage(
            &mut queue,
            &http,
            &endpoint,
            &announcements,
            &mut last_start,
        ) && outgoing.coverage.send(completion).is_err()
        {
            return;
        }
    }
}

fn check_discovery(
    request: Request,
    http: &Result<HttpClient, reqwest::Error>,
    endpoint: &Url,
    announcements: &Url,
    daily_papers: &Url,
    last_start: &mut Option<Instant>,
    mut superseded: impl FnMut(Duration) -> bool,
) -> Option<Completion> {
    let query = request.query?;
    let outcome = match http {
        Ok(http) => discover(
            http,
            &query,
            endpoint,
            announcements,
            daily_papers,
            last_start,
            &mut superseded,
        ),
        Err(error) => Err(format!(
            "Could not initialize discovery HTTP client: {error}"
        )),
    };
    let result = outcome.transpose()?;

    Some(Completion {
        generation: request.generation,
        result,
    })
}

fn check_coverage(
    queue: &mut WorkQueue,
    http: &Result<HttpClient, reqwest::Error>,
    endpoint: &Url,
    announcements: &Url,
    last_start: &mut Option<Instant>,
) -> Option<CoverageCompletion> {
    let job = queue.coverage.front_mut()?;
    queue.coverage_turn = false;
    let request = job.request.clone();
    let result = match http {
        Ok(http) => fetch_coverage_page(http, job, endpoint, announcements, last_start),
        Err(error) => Some(CoverageResult::Failed(format!(
            "Could not initialize coverage HTTP client: {error}"
        ))),
    };

    // Take cancellation and duplicate updates that arrived during the blocking page.
    if queue.read_updates(Duration::ZERO, false) {
        return None;
    }

    let index = queue
        .coverage
        .iter()
        .position(|job| job.request.same_check(&request))?;
    if let Some(result) = result {
        queue.coverage.remove(index);
        Some(CoverageCompletion { request, result })
    } else {
        // A long catch-up shares the worker with other followed subjects.
        let job = queue
            .coverage
            .remove(index)
            .expect("active coverage is still queued");
        queue.coverage.push_back(job);
        None
    }
}

fn fetch_coverage_page(
    http: &HttpClient,
    job: &mut CoverageJob,
    endpoint: &Url,
    announcements: &Url,
    last_start: &mut Option<Instant>,
) -> Option<CoverageResult> {
    if job.daily_fallback {
        let url = announcement_url(announcements, job.request.subject());
        return Some(
            match legacy_request(http, url, last_start, announcements::parse_feed) {
                Ok(papers) => CoverageResult::Announcements(papers),
                Err(error) => CoverageResult::Limited {
                    reason: format!(
                        "Full search unavailable. Daily announcements failed ({})",
                        error.message()
                    ),
                },
            },
        );
    }

    match legacy_request(http, job.url(endpoint), last_start, parse_search_page) {
        Ok(page) => job.accept_page(page),
        Err(FetchError::Http(StatusCode::FORBIDDEN)) => {
            job.daily_fallback = true;
            None
        }
        Err(FetchError::Feed(error @ FeedError::Incomplete(_))) => Some(CoverageResult::Limited {
            reason: error.to_string(),
        }),
        Err(FetchError::Connection(message)) => Some(CoverageResult::Offline(message)),
        Err(error) => Some(CoverageResult::Failed(error.message())),
    }
}

fn announcement_url(endpoint: &Url, category: &str) -> Url {
    let mut url = endpoint.clone();
    url.path_segments_mut()
        .expect("arXiv announcement URL has a path")
        .push(category);
    url
}

fn build_http() -> Result<HttpClient, reqwest::Error> {
    HttpClient::builder()
        .timeout(REQUEST_TIMEOUT)
        .user_agent(concat!("didakt/", env!("CARGO_PKG_VERSION")))
        .redirect(Policy::none())
        .retry(retry::never())
        .pool_max_idle_per_host(0)
        .build()
}

fn until_next_request(last_start: Option<Instant>) -> Duration {
    last_start.map_or(Duration::ZERO, |start| {
        (start + MIN_REQUEST_INTERVAL).saturating_duration_since(Instant::now())
    })
}

fn discover(
    http: &HttpClient,
    query: &Query,
    endpoint: &Url,
    announcements: &Url,
    daily_papers: &Url,
    last_start: &mut Option<Instant>,
    superseded: &mut impl FnMut(Duration) -> bool,
) -> Result<Option<FeedResults>, String> {
    if query.feed == Feed::Recent {
        return discover_recent(http, query, endpoint, announcements, last_start, superseded);
    }

    let Some(ranking) = Ranking::fetch(http, daily_papers, query, || superseded(Duration::ZERO))?
    else {
        return Ok(None);
    };
    if superseded(Duration::ZERO) {
        return Ok(None);
    }
    let Some(url) = ranking.metadata_url(query, endpoint) else {
        return Ok(Some(FeedResults::ScoresUnavailable));
    };

    let papers = legacy_request(http, url, last_start, parse_feed).map_err(FetchError::message)?;
    let papers = ranking.order(papers);
    if !papers.is_empty() || !query.has_scope() {
        return Ok(Some(FeedResults::Papers(papers)));
    }

    // An empty join can also mean the topic has papers outside Daily Papers coverage.
    // Ask arXiv for one unranked match only when needed to tell the two states apart.
    if superseded(until_next_request(*last_start)) {
        return Ok(None);
    }

    let url = query.probe_url(endpoint);
    let matches = legacy_request(http, url, last_start, parse_feed).map_err(FetchError::message)?;
    let result = if matches.is_empty() {
        FeedResults::Papers(matches)
    } else {
        FeedResults::NoRankedMatches
    };

    Ok(Some(result))
}

fn discover_recent(
    http: &HttpClient,
    query: &Query,
    endpoint: &Url,
    announcements: &Url,
    last_start: &mut Option<Instant>,
    superseded: &mut impl FnMut(Duration) -> bool,
) -> Result<Option<FeedResults>, String> {
    let url = query.url(endpoint);
    let parse = |xml: &str| super::atom::browse_page(xml, query.start);
    let search_error = match legacy_request(http, url, last_start, parse) {
        Ok((papers, true)) if papers.len() == MAX_RESULTS => {
            return Ok(Some(FeedResults::LastPage(papers)));
        }
        Ok((papers, _)) => return Ok(Some(FeedResults::Papers(papers))),
        Err(error) => error,
    };

    // Daily announcements can fill in for the plain 403, but only for unfiltered browsing.
    let (FetchError::Http(StatusCode::FORBIDDEN), Some(category)) =
        (&search_error, query.announcement_category())
    else {
        return Err(search_error.message());
    };

    let url = announcement_url(announcements, category);

    if superseded(until_next_request(*last_start)) {
        return Ok(None);
    }

    let mut papers =
        legacy_request(http, url, last_start, announcements::parse_feed).map_err(|error| {
            format!(
                "{} / Daily announcements failed ({})",
                search_error.message(),
                error.message()
            )
        })?;
    papers.truncate(MAX_RESULTS);

    Ok(Some(FeedResults::Announcements(papers)))
}

enum FetchError {
    Http(StatusCode),
    Feed(FeedError),
    Connection(String),
    Other(String),
}

impl FetchError {
    fn message(self) -> String {
        match self {
            Self::Http(status) => format!("arXiv returned HTTP {status}"),
            Self::Feed(error) => error.to_string(),
            Self::Connection(message) | Self::Other(message) => message,
        }
    }
}

// The worker holds the shared request lock and waits for a slot before calling this helper.
fn legacy_request<T>(
    http: &HttpClient,
    url: Url,
    last_start: &mut Option<Instant>,
    parse: impl Fn(&str) -> Result<T, FeedError>,
) -> Result<T, FetchError> {
    *last_start = Some(Instant::now());
    let response = http.get(url).send().map_err(|error| {
        let unreachable = error.is_connect();
        let message = format!("Could not request arXiv: {}", error.without_url());
        if unreachable {
            FetchError::Connection(message)
        } else {
            FetchError::Other(message)
        }
    })?;

    let status = response.status();
    let body = response.text();
    if !status.is_success() {
        if let Ok(xml) = body
            && let Err(error @ FeedError::Rejected(_)) = parse(&xml)
        {
            return Err(FetchError::Feed(error));
        }

        return Err(FetchError::Http(status));
    }

    let xml = body.map_err(|error| {
        FetchError::Other(format!(
            "Could not read arXiv response: {}",
            error.without_url()
        ))
    })?;
    parse(&xml).map_err(FetchError::Feed)
}

#[cfg(test)]
mod tests;
