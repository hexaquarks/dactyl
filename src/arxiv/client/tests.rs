use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    sync::{Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};
use reqwest::Url;
use time::{Date, Month};

use super::{Client, FeedResults, MIN_REQUEST_INTERVAL, Request};
use crate::{
    discovery::{DiscoveryError, Feed, OpenAlexFilter, PublicationWindow, Query, Route},
    workspace::Workspace,
};

const PAPERS: &str = include_str!("../../../tests/fixtures/arxiv/papers.xml");
const RANKING: &str =
    r#"[{"paper":{"id":"2501.01234","upvotes":20,"submittedOnDailyAt":"2025-01-06T00:00:00Z"}}]"#;
const EMPTY_FEED: &str = include_str!("../../../tests/fixtures/arxiv/empty.xml");
const ERROR_FEED: &str = include_str!("../../../tests/fixtures/arxiv/error.xml");
const FORBIDDEN: &str = include_str!("../../../tests/fixtures/arxiv/forbidden.html");
const ANNOUNCEMENTS: &str = include_str!("../../../tests/fixtures/arxiv/announcements.xml");
const RECENT_AUDIO_REQUEST: &str = "GET /api/query?search_query=cat%3Aeess.AS&sortBy=submittedDate&sortOrder=descending&max_results=25 HTTP/1.1\r\n";
const FIXTURE_TIMEOUT: Duration = Duration::from_secs(8);

impl Client {
    pub(crate) fn capture_requests() -> (Self, impl Fn() -> Request) {
        let (updates, incoming) = mpsc::channel();
        let client = Self {
            updates,
            completions: mpsc::channel().1,
            coverage_completions: mpsc::channel().1,
        };

        let next = move || {
            let super::Work::Discover(request) = incoming.try_recv().unwrap() else {
                panic!("expected discovery work");
            };

            request
        };

        (client, next)
    }
}

#[test]
fn queued_searches_share_one_rate_limit_and_only_the_latest_is_sent() {
    static RATE_LIMIT: Mutex<Option<Instant>> = Mutex::new(None);

    let (endpoint, requests) = serve([("200 OK", EMPTY_FEED), ("400 Bad Request", ERROR_FEED)]);
    let browser = spawn_client(endpoint.clone(), endpoint, &RATE_LIMIT).unwrap();

    submit(&browser, 1, Some("astro-ph.GA"), "");
    let (first_request, first_start) = requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();
    assert!(first_request.contains("cat%3Aastro-ph.GA"));
    let first = browser.completions.recv_timeout(FIXTURE_TIMEOUT).unwrap();
    assert_eq!(first.generation, 1);
    assert!(matches!(first.result.unwrap(), FeedResults::Papers(papers) if papers.is_empty()));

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
        DiscoveryError::Failed("arXiv rejected the query: Invalid search query".into())
    );
}

#[test]
fn a_non_atom_http_error_reports_the_status() {
    static RATE_LIMIT: Mutex<Option<Instant>> = Mutex::new(None);

    let (endpoint, _requests) = serve([("503 Service Unavailable", "<html>Unavailable</html>")]);
    let browser = spawn_client(endpoint.clone(), endpoint, &RATE_LIMIT).unwrap();
    submit(&browser, 1, None, "galaxies");

    let completion = browser.completions.recv_timeout(FIXTURE_TIMEOUT).unwrap();
    assert_eq!(
        completion.result.unwrap_err(),
        DiscoveryError::Unavailable("arXiv returned HTTP 503 Service Unavailable".into())
    );
}

#[test]
fn popular_recovery_credits_the_active_ranking_source() {
    static RATE_LIMIT: Mutex<Option<Instant>> = Mutex::new(None);
    let (endpoint, requests) = serve([("503 Service Unavailable", "Offline")]);
    let client = spawn_client(endpoint.clone(), endpoint, &RATE_LIMIT).unwrap();
    let mut workspace = Workspace::default();

    let shortcut = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL);
    assert!(workspace.handle_key(shortcut).is_continue());
    let filter = "fcs.AI".chars().map(KeyCode::Char);
    for code in filter.chain([KeyCode::Enter, KeyCode::Enter, KeyCode::Char('s')]) {
        let key = KeyEvent::new(code, KeyModifiers::NONE);
        assert!(workspace.handle_key(key).is_continue());
    }

    send_and_complete(&client, &mut workspace);
    let (request, _) = requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();
    assert!(request.contains("month="), "{request}");

    let recovery = workspace.take_discovery_update().unwrap().query.unwrap();
    let expected = Route::OpenAlex(Some(OpenAlexFilter::Subfield("1702")));
    assert_eq!(recovery.route(), expected);
    assert_eq!(recovery.feed, Feed::Popular);

    for (width, height) in [(141, 35), (58, 18)] {
        let screen = render_picker(&workspace, width, height);
        assert!(screen.contains("Most cited"), "{screen}");
        assert!(!screen.contains("Hugging Face"), "{screen}");
    }
}

#[test]
fn recent_audio_recovers_from_the_live_forbidden_response() {
    static RATE_LIMIT: Mutex<Option<Instant>> = Mutex::new(None);
    let (endpoint, requests) = serve([("403 Forbidden", FORBIDDEN), ("200 OK", ANNOUNCEMENTS)]);
    let browser = spawn_client(endpoint.clone(), endpoint, &RATE_LIMIT).unwrap();
    let mut workspace = Workspace::default();
    choose_audio_subject(&mut workspace);

    send_and_complete(&browser, &mut workspace);
    let (request, search_start) = requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();
    assert_eq!(request, RECENT_AUDIO_REQUEST);

    let screen = render_compact_picker(&workspace);
    let compact_text = screen
        .lines()
        .flat_map(|line| line.trim_matches('"').split_whitespace())
        .filter(|word| *word != "(1/1)")
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        compact_text.contains("arXiv daily announcements"),
        "{screen}"
    );
    assert!(screen.contains("(1/1)"), "{screen}");
    assert!(screen.contains("A replacement announcement"), "{screen}");

    let short = render_picker(&workspace, 55, 3);
    assert!(short.contains("arXiv daily announcements"), "{short}");
    assert!(short.contains("A replacement announcement"), "{short}");

    let paper = workspace.selected_paper().unwrap();
    assert_eq!(paper.id.to_string(), "2611.12345v3");
    assert_eq!(paper.pdf_url, "https://arxiv.org/pdf/2611.12345v3");
    assert_eq!(paper.summary, "A reproducible audio evaluation.");
    assert_eq!(paper.authors, ["Rowan Example", "Tessa Example"]);
    assert_eq!(paper.categories, ["cs.SD", "eess.AS"]);
    assert_eq!(paper.published_at, None);

    let (request, announcement_start) = requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();
    assert_eq!(request, "GET /atom/eess.AS HTTP/1.1\r\n");
    assert!(
        announcement_start.duration_since(search_start)
            >= MIN_REQUEST_INTERVAL - Duration::from_millis(100)
    );
}

#[test]
fn a_failed_announcements_request_keeps_both_upstream_errors_visible() {
    static RATE_LIMIT: Mutex<Option<Instant>> = Mutex::new(None);
    let (endpoint, _requests) = serve([
        ("403 Forbidden", FORBIDDEN),
        ("503 Service Unavailable", "<html>Unavailable</html>"),
    ]);
    let browser = spawn_client(endpoint.clone(), endpoint, &RATE_LIMIT).unwrap();
    let mut workspace = Workspace::default();
    choose_audio_subject(&mut workspace);

    send_and_complete(&browser, &mut workspace);

    let screen = render_compact_picker(&workspace);
    assert!(screen.contains("HTTP 403 Forbidden"), "{screen}");
    let message = screen
        .lines()
        .flat_map(|line| line.trim_matches('"').split_whitespace())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(message.contains("HTTP 503 Service Unavailable"), "{screen}");
    assert!(screen.contains("Retry"), "{screen}");
    assert!(workspace.selected_paper().is_none());
}

#[test]
fn a_recent_category_uses_healthy_search_results_as_before() {
    static RATE_LIMIT: Mutex<Option<Instant>> = Mutex::new(None);
    let (endpoint, requests) = serve([("200 OK", PAPERS)]);
    let browser = spawn_client(endpoint.clone(), endpoint, &RATE_LIMIT).unwrap();
    submit(&browser, 1, Some("astro-ph.GA"), "");

    let completion = browser.completions.recv_timeout(FIXTURE_TIMEOUT).unwrap();
    assert!(matches!(completion.result.unwrap(), FeedResults::Papers(papers) if papers.len() == 2));
    assert!(requests.try_recv().unwrap().0.contains("cat%3Aastro-ph.GA"));
}

#[test]
fn a_forbidden_search_or_date_filter_keeps_the_search_error() {
    static RATE_LIMIT: Mutex<Option<Instant>> = Mutex::new(None);
    let (endpoint, requests) = serve([("403 Forbidden", FORBIDDEN), ("403 Forbidden", FORBIDDEN)]);
    let browser = spawn_client(endpoint.clone(), endpoint, &RATE_LIMIT).unwrap();
    let today = Date::from_calendar_date(2026, Month::December, 1).unwrap();

    for (text, window, expected_clause) in [
        ("speech", PublicationWindow::Any, "all%3A%22speech%22"),
        ("", PublicationWindow::Week, "submittedDate%3A%5B"),
    ] {
        let query = Query::for_feed(
            Route::Arxiv(Some("eess.AS")),
            text,
            Feed::Recent,
            window,
            today,
        );
        browser
            .submit(Request {
                generation: 1,
                query,
            })
            .unwrap();

        let completion = browser.completions.recv_timeout(FIXTURE_TIMEOUT).unwrap();
        assert_eq!(
            completion.result.unwrap_err(),
            DiscoveryError::Failed("arXiv returned HTTP 403 Forbidden".into())
        );
        let (request, _) = requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();
        assert!(
            request.starts_with("GET /api/query?") && request.contains(expected_clause),
            "{request}"
        );
    }
}

fn choose_audio_subject(workspace: &mut Workspace) {
    let shortcut = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL);
    assert!(workspace.handle_key(shortcut).is_continue());

    let filter = "feess.AS".chars().map(KeyCode::Char);
    for code in filter.chain([KeyCode::Enter, KeyCode::Enter]) {
        assert!(
            workspace
                .handle_key(KeyEvent::new(code, KeyModifiers::NONE))
                .is_continue()
        );
    }
}

#[test]
fn compact_discover_retries_a_failed_http_request_with_the_same_query() {
    static RATE_LIMIT: Mutex<Option<Instant>> = Mutex::new(None);

    let (endpoint, requests) = serve([
        ("503 Service Unavailable", "<html>Unavailable</html>"),
        ("200 OK", EMPTY_FEED),
    ]);
    let browser = spawn_client(endpoint.clone(), endpoint, &RATE_LIMIT).unwrap();
    let mut workspace = Workspace::default();
    choose_audio_subject(&mut workspace);

    let query = "/galaxies".chars().map(KeyCode::Char);
    for code in query.chain([KeyCode::Enter]) {
        assert!(
            workspace
                .handle_key(KeyEvent::new(code, KeyModifiers::NONE))
                .is_continue()
        );
    }

    send_and_complete(&browser, &mut workspace);
    let failure = render_compact_picker(&workspace);
    assert!(
        failure.contains("HTTP 503 Service Unavailable"),
        "{failure}"
    );
    assert!(failure.contains("Retry"), "{failure}");

    let retry = KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE);
    assert!(workspace.handle_key(retry).is_continue());

    send_and_complete(&browser, &mut workspace);
    let recovered = render_compact_picker(&workspace);
    assert!(recovered.contains("No papers found"), "{recovered}");
    let (first, _) = requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();
    let (second, _) = requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();
    assert_eq!(first, second);
}

fn send_and_complete(client: &Client, workspace: &mut Workspace) {
    client
        .submit(workspace.take_discovery_update().unwrap())
        .unwrap();

    let completion = client.completions.recv_timeout(FIXTURE_TIMEOUT).unwrap();
    assert!(workspace.finish_discovery(completion));
}

fn render_compact_picker(workspace: &Workspace) -> String {
    render_picker(workspace, 55, 15)
}

fn render_picker(workspace: &Workspace, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| workspace.draw(frame)).unwrap();

    terminal.backend().to_string()
}

fn spawn_client(
    endpoint: Url,
    daily_papers: Url,
    rate_limit: &'static Mutex<Option<Instant>>,
) -> std::io::Result<Client> {
    let announcements = endpoint.join("/atom").unwrap();
    Client::spawn(endpoint, announcements, daily_papers, rate_limit)
}

fn submit(client: &Client, generation: u64, category: Option<&'static str>, text: &str) {
    client
        .submit(Request {
            generation,
            query: Query::new(Route::Arxiv(category), text),
        })
        .unwrap();
}

fn serve(
    responses: impl IntoIterator<Item = (&'static str, impl AsRef<str> + Send + 'static)>
    + Send
    + 'static,
) -> (Url, mpsc::Receiver<(String, Instant)>) {
    serve_before_response(responses, || {})
}

fn serve_before_response(
    responses: impl IntoIterator<Item = (&'static str, impl AsRef<str> + Send + 'static)>
    + Send
    + 'static,
    before_response: impl Fn() + Send + 'static,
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
            before_response();
            let body = body.as_ref();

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

#[test]
fn monthly_votes_and_weekly_votes_per_day_reorder_versioned_atom_results() {
    static RATE_LIMIT: Mutex<Option<Instant>> = Mutex::new(None);
    const SCORES: &str = r#"[
        {"paper":{"id":"2501.01234","upvotes":40,"submittedOnDailyAt":"2025-01-06T00:00:00Z"}},
        {"paper":{"id":"astro-ph/9901234","upvotes":18,"submittedOnDailyAt":"2025-01-10T00:00:00Z"}},
        {"paper":{"id":"unscored"}},
        {"paper":{"id":"missing-metadata","upvotes":100,"submittedOnDailyAt":"2025-01-10T00:00:00Z"}}
    ]"#;
    let missing_scores = vec!["{}"; 50].join(",");
    let full_page = format!("[{missing_scores}]");

    let (arxiv, metadata_requests) = serve([("200 OK", PAPERS), ("200 OK", PAPERS)]);
    let (daily, ranking_requests) = serve([
        ("200 OK", full_page),
        ("200 OK", SCORES.to_owned()),
        ("200 OK", SCORES.to_owned()),
    ]);
    let client = spawn_client(arxiv, daily, &RATE_LIMIT).unwrap();
    let today = Date::from_calendar_date(2025, Month::January, 10).unwrap();

    for (feed, period, first) in [
        (Feed::Popular, "month=2025-01", "2501.01234v3"),
        (Feed::Hot, "week=2025-W02", "astro-ph/9901234v2"),
    ] {
        let query = Query::for_feed(Route::Arxiv(None), "", feed, PublicationWindow::Any, today);
        client
            .submit(Request {
                generation: 1,
                query,
            })
            .unwrap();

        let completion = client.completions.recv_timeout(FIXTURE_TIMEOUT).unwrap();
        let FeedResults::Papers(papers) = completion.result.unwrap() else {
            panic!("expected ranked papers");
        };
        assert_eq!(papers.len(), 2);
        assert_eq!(papers[0].id.to_string(), first);

        let (source_request, _) = ranking_requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();
        assert!(source_request.contains(period), "{source_request}");
        assert!(source_request.contains("limit=50&p=0"), "{source_request}");
        if feed == Feed::Popular {
            let (next_page, _) = ranking_requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();
            assert!(next_page.contains("limit=50&p=1"), "{next_page}");
        }

        let (metadata_request, _) = metadata_requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();
        assert!(metadata_request.contains("id_list="));
        assert!(!metadata_request.contains("unscored"));
    }
}

#[test]
fn an_empty_voting_period_does_not_fall_back_to_a_recent_feed() {
    static RATE_LIMIT: Mutex<Option<Instant>> = Mutex::new(None);
    let (arxiv, metadata_requests) = serve([("200 OK", PAPERS)]);
    let (daily, ranking_requests) = serve([("200 OK", "[]")]);
    let client = spawn_client(arxiv, daily, &RATE_LIMIT).unwrap();

    submit_ranked(&client, Some("astro-ph.GA"));
    let completion = client.completions.recv_timeout(FIXTURE_TIMEOUT).unwrap();

    assert!(matches!(
        completion.result.unwrap(),
        FeedResults::ScoresUnavailable
    ));
    assert!(
        ranking_requests
            .try_recv()
            .unwrap()
            .0
            .contains("week=2025-W02")
    );
    assert!(ranking_requests.try_recv().is_err());
    assert!(metadata_requests.try_recv().is_err());
}

#[test]
fn empty_ranked_joins_distinguish_a_topic_without_scores_from_a_topic_without_papers() {
    for (probe_result, has_unranked_paper) in [(EMPTY_FEED, false), (PAPERS, true)] {
        // Keep the two scenarios independent while still checking spacing for each arXiv join/probe.
        static EMPTY_LIMIT: Mutex<Option<Instant>> = Mutex::new(None);
        static UNSCORED_LIMIT: Mutex<Option<Instant>> = Mutex::new(None);
        let rate_limit = if has_unranked_paper {
            &UNSCORED_LIMIT
        } else {
            &EMPTY_LIMIT
        };
        let (arxiv, metadata_requests) = serve([("200 OK", EMPTY_FEED), ("200 OK", probe_result)]);
        let (daily, _ranking_requests) = serve([("200 OK", RANKING)]);
        let client = spawn_client(arxiv, daily, rate_limit).unwrap();

        submit_ranked(&client, Some("astro-ph.GA"));

        let (join, join_started) = metadata_requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();
        let (probe, probe_started) = metadata_requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();
        assert!(join.contains("id_list=2501.01234"));
        assert!(join.contains("cat%3Aastro-ph.GA"));
        assert!(join.contains("submittedDate"));
        assert!(probe.contains("cat%3Aastro-ph.GA") && probe.contains("submittedDate"));
        assert!(probe.contains("max_results=1") && !probe.contains("id_list"));
        assert!(
            probe_started.duration_since(join_started)
                >= MIN_REQUEST_INTERVAL - Duration::from_millis(100)
        );

        let result = client
            .completions
            .recv_timeout(FIXTURE_TIMEOUT)
            .unwrap()
            .result
            .unwrap();
        if has_unranked_paper {
            assert!(matches!(result, FeedResults::NoRankedMatches));
        } else {
            assert!(matches!(result, FeedResults::Papers(papers) if papers.is_empty()));
        }
    }
}

#[test]
fn a_category_change_during_the_score_lookup_skips_the_old_metadata_join() {
    static RATE_LIMIT: Mutex<Option<Instant>> = Mutex::new(None);
    let (release, gate) = mpsc::channel();
    let (arxiv, metadata_requests) = serve([("200 OK", EMPTY_FEED)]);
    let (daily, ranking_requests) = serve_before_response([("200 OK", RANKING)], move || {
        gate.recv_timeout(FIXTURE_TIMEOUT).unwrap();
    });
    let client = spawn_client(arxiv, daily, &RATE_LIMIT).unwrap();

    submit_ranked(&client, Some("astro-ph.GA"));
    ranking_requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();
    submit(&client, 2, Some("cs.AI"), "");
    release.send(()).unwrap();

    let (metadata, _) = metadata_requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();
    assert!(metadata.contains("cat%3Acs.AI"), "{metadata}");
    assert!(!metadata.contains("id_list"), "{metadata}");

    let result = client.completions.recv_timeout(FIXTURE_TIMEOUT).unwrap();
    assert_eq!(result.generation, 2);
    assert!(client.try_completion().is_none());
}

fn submit_ranked(client: &Client, category: Option<&'static str>) {
    let today = Date::from_calendar_date(2025, Month::January, 10).unwrap();
    let query = Query::for_feed(
        Route::Arxiv(category),
        "",
        Feed::Hot,
        PublicationWindow::Week,
        today,
    );

    client
        .submit(Request {
            generation: 1,
            query,
        })
        .unwrap();
}

#[path = "inbox_tests.rs"]
mod inbox_tests;
