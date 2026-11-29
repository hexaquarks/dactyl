use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    sync::{Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

use reqwest::Url;

use super::{Client, MIN_REQUEST_INTERVAL, Request};
use crate::arxiv::Query;

const EMPTY_FEED: &str = include_str!("../../../tests/fixtures/arxiv/empty.xml");
const ERROR_FEED: &str = include_str!("../../../tests/fixtures/arxiv/error.xml");
const FIXTURE_TIMEOUT: Duration = Duration::from_secs(8);

#[test]
fn queued_searches_share_one_rate_limit_and_only_the_latest_is_sent() {
    static RATE_LIMIT: Mutex<Option<Instant>> = Mutex::new(None);

    let (endpoint, requests) = serve([("200 OK", EMPTY_FEED), ("400 Bad Request", ERROR_FEED)]);
    let browser = Client::spawn(endpoint, &RATE_LIMIT).unwrap();

    submit(&browser, 1, Some("astro-ph.GA"), "");
    let (first_request, first_start) = requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();
    assert!(first_request.contains("cat%3Aastro-ph.GA"));
    let first = browser.completions.recv_timeout(FIXTURE_TIMEOUT).unwrap();
    assert_eq!(first.generation, 1);
    assert!(first.result.unwrap().is_empty());

    submit(&browser, 2, Some("cs.AI"), "research");
    submit(&browser, 3, None, "final search");

    let (latest_request, latest_start) = requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();
    assert!(latest_request.contains("all%3A%22final%22"));
    assert!(
        latest_start.duration_since(first_start)
            >= MIN_REQUEST_INTERVAL - Duration::from_millis(100)
    );

    let latest = browser.completions.recv_timeout(FIXTURE_TIMEOUT).unwrap();
    assert_eq!(latest.generation, 3);
    assert_eq!(
        latest.result.unwrap_err(),
        "arXiv rejected the query: Invalid search query"
    );
}

#[test]
fn a_non_atom_http_error_reports_the_status() {
    static RATE_LIMIT: Mutex<Option<Instant>> = Mutex::new(None);

    let (endpoint, _requests) = serve([("503 Service Unavailable", "<html>Unavailable</html>")]);
    let browser = Client::spawn(endpoint, &RATE_LIMIT).unwrap();
    submit(&browser, 1, None, "galaxies");

    let completion = browser.completions.recv_timeout(FIXTURE_TIMEOUT).unwrap();
    assert_eq!(
        completion.result.unwrap_err(),
        "arXiv returned HTTP 503 Service Unavailable"
    );
}

fn submit(client: &Client, generation: u64, category: Option<&str>, text: &str) {
    client
        .submit(Request {
            generation,
            query: Query::new(category, text),
        })
        .unwrap();
}

fn serve(
    responses: impl IntoIterator<Item = (&'static str, &'static str)> + Send + 'static,
) -> (Url, mpsc::Receiver<(String, Instant)>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let endpoint = Url::parse(&format!(
        "http://{}/api/query",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let (sender, requests) = mpsc::channel();

    thread::spawn(move || {
        for (status, body) in responses {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(FIXTURE_TIMEOUT)).unwrap();

            let mut reader = BufReader::new(&stream);
            let mut request = String::new();
            reader.read_line(&mut request).unwrap();

            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                if header.is_empty() || header == "\r\n" {
                    break;
                }
            }

            let _ = sender.send((request, Instant::now()));
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });

    (endpoint, requests)
}
