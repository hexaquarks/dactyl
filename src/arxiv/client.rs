use std::{
    io,
    sync::{Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

use reqwest::{StatusCode, Url, blocking::Client as HttpClient, redirect::Policy, retry};

use crate::paper::Paper;

use super::{
    Feed, FeedError, Query, announcements, parse_feed,
    query::MAX_RESULTS,
    ranking::{DAILY_PAPERS_ENDPOINT, Ranking},
};

const API_ENDPOINT: &str = "https://export.arxiv.org/api/query";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const MIN_REQUEST_INTERVAL: Duration = Duration::from_secs(3);

// arXiv applies one legacy API limit to search and announcements together.
static LAST_REQUEST: Mutex<Option<Instant>> = Mutex::new(None);

#[derive(Debug)]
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
    Papers(Vec<Paper>),
    Announcements(Vec<Paper>),
    ScoresUnavailable,
    NoRankedMatches,
}

pub struct Client {
    updates: mpsc::Sender<Request>,
    completions: mpsc::Receiver<Completion>,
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

    pub fn submit(&self, request: Request) -> Result<(), mpsc::SendError<Request>> {
        self.updates.send(request)
    }

    pub fn try_completion(&self) -> Option<Completion> {
        self.completions.try_recv().ok()
    }

    fn spawn(
        endpoint: Url,
        announcements: Url,
        daily_papers: Url,
        rate_limit: &'static Mutex<Option<Instant>>,
    ) -> io::Result<Self> {
        let (updates, incoming) = mpsc::channel();
        let (outgoing, completions) = mpsc::channel();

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
            updates,
            completions,
        })
    }
}

fn run(
    incoming: mpsc::Receiver<Request>,
    outgoing: mpsc::Sender<Completion>,
    endpoint: Url,
    announcements: Url,
    daily_papers: Url,
    rate_limit: &Mutex<Option<Instant>>,
) {
    let http = HttpClient::builder()
        .timeout(REQUEST_TIMEOUT)
        .user_agent(concat!("dactyl/", env!("CARGO_PKG_VERSION")))
        .redirect(Policy::none())
        .retry(retry::never())
        .pool_max_idle_per_host(0)
        .build();

    let mut superseding_request = None;
    while let Ok(mut request) = superseding_request
        .take()
        .map_or_else(|| incoming.recv(), Ok)
    {
        if request.query.is_none() {
            continue;
        }

        // Keep one arXiv request in flight across clients. Read updates until the rate limit clears.
        let mut last_start = rate_limit.lock().unwrap_or_else(|error| error.into_inner());
        let ready_at = last_start.map_or_else(Instant::now, |start| start + MIN_REQUEST_INTERVAL);

        loop {
            let remaining = ready_at.saturating_duration_since(Instant::now());
            match incoming.recv_timeout(remaining) {
                Ok(update) => request = update,
                Err(mpsc::RecvTimeoutError::Timeout) => break,
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
        }

        let Some(query) = request.query else {
            continue;
        };

        let mut superseded = |wait| match incoming.recv_timeout(wait) {
            Ok(update) => {
                superseding_request = Some(incoming.try_iter().last().unwrap_or(update));
                true
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => true,
            Err(mpsc::RecvTimeoutError::Timeout) => false,
        };
        let outcome = match &http {
            Ok(http) => discover(
                http,
                &query,
                &endpoint,
                &announcements,
                &daily_papers,
                &mut last_start,
                &mut superseded,
            ),
            Err(error) => Err(format!(
                "Could not initialize discovery HTTP client: {error}"
            )),
        };
        drop(last_start);

        let result = match outcome {
            Ok(Some(results)) => Ok(results),
            Ok(None) => continue,
            Err(error) => Err(error),
        };

        let completion = Completion {
            generation: request.generation,
            result,
        };
        if outgoing.send(completion).is_err() {
            return;
        }
    }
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

    let start = Instant::now();
    *last_start = Some(start);
    let papers = ranking.order(fetch(http, url, parse_feed).map_err(FetchError::message)?);
    if !papers.is_empty() || !query.has_scope() {
        return Ok(Some(FeedResults::Papers(papers)));
    }

    // An empty join can also mean the topic has papers outside Daily Papers coverage.
    // Ask arXiv for one unranked match only when needed to tell the two states apart.
    let wait = (start + MIN_REQUEST_INTERVAL).saturating_duration_since(Instant::now());
    if superseded(wait) {
        return Ok(None);
    }

    *last_start = Some(Instant::now());
    let matches =
        fetch(http, query.probe_url(endpoint), parse_feed).map_err(FetchError::message)?;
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
    let start = Instant::now();
    *last_start = Some(start);
    let search_error = match fetch(http, query.url(endpoint), parse_feed) {
        Ok(papers) => return Ok(Some(FeedResults::Papers(papers))),
        Err(error) => error,
    };

    // Daily announcements can fill in for the plain 403, but only for unfiltered browsing.
    let (FetchError::Http(StatusCode::FORBIDDEN), Some(category)) =
        (&search_error, query.announcement_category())
    else {
        return Err(search_error.message());
    };

    let mut url = announcements.clone();
    url.path_segments_mut()
        .expect("arXiv announcement URL has a path")
        .push(category);

    let wait = (start + MIN_REQUEST_INTERVAL).saturating_duration_since(Instant::now());
    if superseded(wait) {
        return Ok(None);
    }

    *last_start = Some(Instant::now());
    let mut papers = fetch(http, url, announcements::parse_feed).map_err(|error| {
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
    Other(String),
}

impl FetchError {
    fn message(self) -> String {
        match self {
            Self::Http(status) => format!("arXiv returned HTTP {status}"),
            Self::Other(message) => message,
        }
    }
}

fn fetch(
    http: &HttpClient,
    url: Url,
    parse: impl Fn(&str) -> Result<Vec<Paper>, FeedError>,
) -> Result<Vec<Paper>, FetchError> {
    let response = http.get(url).send().map_err(|error| {
        FetchError::Other(format!("Could not request arXiv: {}", error.without_url()))
    })?;

    let status = response.status();
    let body = response.text();
    if !status.is_success() {
        if let Ok(xml) = body
            && let Err(error @ FeedError::Rejected(_)) = parse(&xml)
        {
            return Err(FetchError::Other(error.to_string()));
        }

        return Err(FetchError::Http(status));
    }

    let xml = body.map_err(|error| {
        FetchError::Other(format!(
            "Could not read arXiv response: {}",
            error.without_url()
        ))
    })?;
    parse(&xml).map_err(|error| FetchError::Other(error.to_string()))
}

#[cfg(test)]
mod tests;
