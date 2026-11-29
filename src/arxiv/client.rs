use std::{
    io,
    sync::{Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

use reqwest::{Url, blocking::Client as HttpClient, redirect::Policy, retry};

use crate::paper::Paper;

use super::{FeedError, Query, parse_feed};

const API_ENDPOINT: &str = "https://export.arxiv.org/api/query";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const MIN_REQUEST_INTERVAL: Duration = Duration::from_secs(3);

// The legacy API shares its limit across every subject and search scope.
static LAST_REQUEST: Mutex<Option<Instant>> = Mutex::new(None);

#[derive(Debug)]
pub struct Request {
    pub generation: u64,
    pub query: Option<Query>,
}

#[derive(Debug)]
pub struct Completion {
    pub generation: u64,
    pub result: Result<Vec<Paper>, String>,
}

pub struct Client {
    updates: mpsc::Sender<Request>,
    completions: mpsc::Receiver<Completion>,
}

impl Client {
    pub fn start() -> io::Result<Self> {
        let endpoint = Url::parse(API_ENDPOINT).expect("arXiv endpoint is a valid URL");
        Self::spawn(endpoint, &LAST_REQUEST)
    }

    pub fn submit(&self, request: Request) -> Result<(), mpsc::SendError<Request>> {
        self.updates.send(request)
    }

    pub fn try_completion(&self) -> Option<Completion> {
        self.completions.try_recv().ok()
    }

    fn spawn(endpoint: Url, rate_limit: &'static Mutex<Option<Instant>>) -> io::Result<Self> {
        let (updates, incoming) = mpsc::channel();
        let (outgoing, completions) = mpsc::channel();

        thread::Builder::new()
            .name("arxiv-discovery".into())
            .spawn(move || run(incoming, outgoing, endpoint, rate_limit))?;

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
    rate_limit: &Mutex<Option<Instant>>,
) {
    let http = HttpClient::builder()
        .timeout(REQUEST_TIMEOUT)
        .user_agent(concat!("dactyl/", env!("CARGO_PKG_VERSION")))
        .redirect(Policy::none())
        .retry(retry::never())
        .build();

    while let Ok(mut request) = incoming.recv() {
        if request.query.is_none() {
            continue;
        }

        // Keep one request in flight across clients. Re-read updates during the wait so
        // superseded searches and cancellation never consume an additional request.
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

        let url = query.url(&endpoint);
        *last_start = Some(Instant::now());
        let result = match &http {
            Ok(http) => fetch(http, url),
            Err(error) => Err(format!("Could not initialize arXiv HTTP client: {error}")),
        };
        drop(last_start);

        let completion = Completion {
            generation: request.generation,
            result,
        };
        if outgoing.send(completion).is_err() {
            return;
        }
    }
}

fn fetch(http: &HttpClient, url: Url) -> Result<Vec<Paper>, String> {
    let response = http
        .get(url)
        .send()
        .map_err(|error| format!("Could not request arXiv: {}", error.without_url()))?;

    let status = response.status();
    let body = response.text();
    if !status.is_success() {
        if let Ok(xml) = body
            && let Err(error @ FeedError::Rejected(_)) = parse_feed(&xml)
        {
            return Err(error.to_string());
        }

        return Err(format!("arXiv returned HTTP {status}"));
    }

    let xml =
        body.map_err(|error| format!("Could not read arXiv response: {}", error.without_url()))?;
    parse_feed(&xml).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests;
