use super::{EMPTY_FEED, FIXTURE_TIMEOUT, serve, serve_before_response, spawn_client, submit};
use super::{MIN_REQUEST_INTERVAL, Request};
use crate::{
    arxiv::{
        CoverageCompletion, CoverageRequest, CoverageResult, coverage::CoverageJob,
        parse_search_page,
    },
    workspace::{
        Workspace,
        inbox::{InboxState, RefreshStatus, store::InboxStore},
    },
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};
use reqwest::Url;
use std::{
    fs,
    sync::{Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

#[test]
fn inbox_pages_through_ties_while_discover_can_supersede_and_run_first() {
    static RATE_LIMIT: Mutex<Option<Instant>> = Mutex::new(None);

    let first_page = inbox_page(0, 31, 100..125);
    let last_page = inbox_page(24, 31, 124..131);
    let (release, hold) = mpsc::channel();
    let (endpoint, requests) = serve_before_response(
        [
            ("200 OK", first_page),
            ("200 OK", EMPTY_FEED.to_owned()),
            ("200 OK", last_page),
        ],
        move || hold.recv_timeout(FIXTURE_TIMEOUT).unwrap(),
    );
    let client = spawn_client(endpoint.clone(), endpoint, &RATE_LIMIT).unwrap();

    let mut inbox = InboxState::default();
    let followed_at = timestamp("2026-10-01T08:00:30-04:00");
    let through = timestamp("2026-10-02T18:00:42Z");
    inbox.follow("cs.AI", followed_at);
    let refresh = inbox.refresh_request("cs.AI", through).unwrap();

    client.submit_coverage(refresh).unwrap();
    let (first, first_start) = requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();
    assert!(first.starts_with("GET /api/query?"), "{first}");
    let first = request_url(&first);
    let params: std::collections::HashMap<_, _> = first.query_pairs().collect();
    assert_eq!(
        params["search_query"],
        "cat:cs.AI AND submittedDate:[202609281200 TO 202610021800]"
    );
    assert_eq!(params["start"], "0");
    assert_eq!(params["max_results"], "25");

    let overlapping = inbox
        .refresh_request("cs.AI", through + time::Duration::seconds(1))
        .unwrap();
    client.submit_coverage(overlapping).unwrap();
    submit(&client, 1, Some("cs.CL"), "cancel me");
    client
        .submit(Request {
            generation: 2,
            query: None,
        })
        .unwrap();
    submit(&client, 3, Some("cs.LG"), "interactive");
    release.send(()).unwrap();

    let (interactive, interactive_start) = requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();
    assert!(interactive.contains("cat%3Acs.LG"), "{interactive}");
    assert!(interactive.contains("interactive"), "{interactive}");
    assert_spacing(first_start, interactive_start);
    release.send(()).unwrap();

    let (last, last_start) = requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();
    assert!(last.starts_with("GET /api/query?"), "{last}");
    assert_eq!(
        request_url(&last)
            .query_pairs()
            .find(|(name, _)| name == "start")
            .unwrap()
            .1,
        "24"
    );
    assert_spacing(interactive_start, last_start);
    release.send(()).unwrap();

    let discovery = client.completions.recv_timeout(FIXTURE_TIMEOUT).unwrap();
    assert_eq!(discovery.generation, 3);
    let completion = client
        .coverage_completions
        .recv_timeout(FIXTURE_TIMEOUT)
        .unwrap();
    assert_eq!(inbox.apply(completion, through), RefreshStatus::Complete);
    assert_eq!(inbox.events().len(), 31);
    assert_eq!(
        inbox
            .events()
            .values()
            .filter(|event| !event.is_read())
            .count(),
        30
    );
    assert!(inbox.events()["2610.00130"].is_read());
    assert!(inbox.events().contains_key("2610.00124"));
    assert!(inbox.events().contains_key("2610.00125"));
    assert_eq!(inbox.checkpoint("cs.AI"), Some(through));
    assert!(client.try_coverage_completion().is_none());
    assert!(client.try_completion().is_none());
    assert!(requests.try_recv().is_err());
}

#[test]
fn a_catch_up_uses_bounded_windows_with_a_shared_minute_and_retains_exact_check_time() {
    let endpoint = Url::parse("http://fixture.test/api/query").unwrap();
    let followed_at = timestamp("2026-10-01T12:00:30Z");
    let final_check = timestamp("2026-10-08T12:30:40Z");
    let mut inbox = InboxState::default();
    inbox.follow("cs.AI", followed_at);
    let request = inbox.refresh_request("cs.AI", final_check).unwrap();
    let mut job = CoverageJob::new(request);

    assert_eq!(
        search_expression(&job.url(&endpoint)),
        "cat:cs.AI AND submittedDate:[202609281200 TO 202610051200]"
    );
    let seam_timestamp = "2026-10-05T12:00:55Z";
    let seam_page = inbox_page(0, 1, 100..101).replace("2026-10-01T12:00:31Z", seam_timestamp);
    let page = parse_search_page(&seam_page).unwrap();
    assert!(job.accept_page(page).is_none());

    assert_eq!(
        search_expression(&job.url(&endpoint)),
        "cat:cs.AI AND submittedDate:[202610051200 TO 202610081230]"
    );
    let mut page = parse_search_page(&seam_page).unwrap();
    let future_page =
        inbox_page(0, 1, 101..102).replace("2026-10-01T12:00:31Z", "2026-10-08T12:30:41Z");
    page.papers
        .extend(parse_search_page(&future_page).unwrap().papers);
    page.total = page.papers.len();
    let Some(CoverageResult::Complete(papers)) = job.accept_page(page) else {
        panic!("both windows should be complete");
    };

    assert_eq!(papers.len(), 1);
    assert_eq!(papers[0].published_at, Some(timestamp(seam_timestamp)));
    let completion = crate::arxiv::CoverageCompletion {
        request: job.request,
        result: CoverageResult::Complete(papers),
    };
    assert_eq!(
        inbox.apply(completion, final_check),
        RefreshStatus::Complete
    );
    assert_eq!(inbox.checkpoint("cs.AI"), Some(final_check));

    let next_check = timestamp("2026-10-08T13:30:00Z");
    let next_request = inbox.refresh_request("cs.AI", next_check).unwrap();
    let next_job = CoverageJob::new(next_request);
    assert_eq!(
        search_expression(&next_job.url(&endpoint)),
        "cat:cs.AI AND submittedDate:[202610051230 TO 202610081330]"
    );
}

#[test]
fn repeated_offsets_and_missing_tied_ids_cannot_certify_coverage() {
    let mut inbox = InboxState::default();
    let followed_at = timestamp("2026-10-01T12:00:30Z");
    let through = timestamp("2026-10-02T18:00:42Z");
    inbox.follow("cs.AI", followed_at);
    let request = inbox.refresh_request("cs.AI", through).unwrap();

    // The overlap changed even though the returned rows still add up to the reported total.
    let repeated_id = inbox_page(24, 31, 124..131).replace("00130v1", "00129v1");
    let shifted_page = inbox_page(24, 31, 124..131)
        .replace("00124v1", "00123v1")
        .replace("00130v1", "00132v1");

    for last_page in [inbox_page(0, 31, 124..131), repeated_id, shifted_page] {
        let mut job = CoverageJob::new(request.clone());
        let first_page = parse_search_page(&inbox_page(0, 31, 100..125)).unwrap();
        assert!(job.accept_page(first_page).is_none());

        let last_page = parse_search_page(&last_page).unwrap();
        assert!(matches!(
            job.accept_page(last_page),
            Some(CoverageResult::Limited { .. })
        ));
    }
}

#[test]
fn inbox_distinguishes_an_incomplete_page_and_failed_subject_from_a_complete_check() {
    static RATE_LIMIT: Mutex<Option<Instant>> = Mutex::new(None);

    let (endpoint, requests) = serve([
        ("200 OK", inbox_page(0, 31, 100..101)),
        (
            "503 Service Unavailable",
            "<html>Unavailable</html>".to_owned(),
        ),
        ("200 OK", inbox_page(0, 0, 100..100)),
    ]);
    let client = spawn_client(endpoint.clone(), endpoint, &RATE_LIMIT).unwrap();

    let mut inbox = InboxState::default();
    let followed_at = timestamp("2026-10-01T12:00:30Z");
    let through = timestamp("2026-10-02T18:00:42Z");
    for subject in ["cs.AI", "cs.CL", "cs.LG"] {
        inbox.follow(subject, followed_at);
        client
            .submit_coverage(inbox.refresh_request(subject, through).unwrap())
            .unwrap();
    }

    let incomplete = client
        .coverage_completions
        .recv_timeout(FIXTURE_TIMEOUT)
        .unwrap();
    let failed = client
        .coverage_completions
        .recv_timeout(FIXTURE_TIMEOUT)
        .unwrap();
    let complete = client
        .coverage_completions
        .recv_timeout(FIXTURE_TIMEOUT)
        .unwrap();
    assert!(matches!(incomplete.result, CoverageResult::Limited { .. }));
    assert!(matches!(&failed.result, CoverageResult::Failed(reason) if reason.contains("503")));
    assert_eq!(inbox.apply(complete, through), RefreshStatus::Complete);
    assert!(matches!(
        inbox.apply(incomplete, through),
        RefreshStatus::Limited(_)
    ));
    assert!(matches!(
        inbox.apply(failed, through),
        RefreshStatus::Failed(_)
    ));
    assert_eq!(inbox.checkpoint("cs.AI"), None);
    assert_eq!(inbox.checkpoint("cs.CL"), None);
    assert_eq!(inbox.checkpoint("cs.LG"), Some(through));
    assert!(inbox.events().is_empty());

    for subject in ["cs.AI", "cs.CL", "cs.LG"] {
        let (request, _) = requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();
        assert!(
            request.starts_with("GET /api/query?") && request.contains(subject),
            "{request}"
        );
    }
}

fn inbox_page(start: usize, total: usize, numbers: std::ops::Range<usize>) -> String {
    let items = numbers.len();
    let mut xml = format!(
        r#"<feed xmlns="http://www.w3.org/2005/Atom" xmlns:os="http://a9.com/-/spec/opensearch/1.1/">
<os:totalResults>{total}</os:totalResults>
<os:startIndex>{start}</os:startIndex>
<os:itemsPerPage>{items}</os:itemsPerPage>"#,
    );

    for number in numbers {
        let published = if number == 130 {
            "2026-10-01T12:00:30Z"
        } else {
            "2026-10-01T12:00:31Z"
        };
        xml.push_str(&format!(
            r#"<entry>
<id>https://arxiv.org/abs/2610.{number:05}v1</id>
<title>Fixture paper {number}</title>
<summary>Fixture abstract</summary>
<published>{published}</published>
<category term="cs.AI" />
<link rel="related" type="application/pdf" href="https://arxiv.org/pdf/2610.{number:05}v1" />
</entry>"#
        ));
    }

    xml.push_str("</feed>");
    xml
}

fn request_url(request: &str) -> Url {
    let path = request.split_whitespace().nth(1).unwrap();
    Url::parse(&format!("http://fixture.test{path}")).unwrap()
}

fn search_expression(url: &Url) -> String {
    url.query_pairs()
        .find(|(name, _)| name == "search_query")
        .unwrap()
        .1
        .into_owned()
}

fn timestamp(value: &str) -> OffsetDateTime {
    OffsetDateTime::parse(value, &Rfc3339).unwrap()
}

fn assert_spacing(first: Instant, next: Instant) {
    assert!(next.duration_since(first) >= MIN_REQUEST_INTERVAL - Duration::from_millis(100));
}

#[test]
fn daily_announcements_reach_the_inbox_with_observation_time_and_limited_coverage() {
    static RATE_LIMIT: Mutex<Option<Instant>> = Mutex::new(None);
    let undated = super::ANNOUNCEMENTS
        .lines()
        .filter(|line| !line.contains("<published>") && !line.contains("<updated>"))
        .collect::<Vec<_>>()
        .join("\n");
    let (endpoint, requests) = serve([
        ("403 Forbidden", super::FORBIDDEN.to_owned()),
        ("200 OK", undated),
    ]);
    let client = spawn_client(endpoint.clone(), endpoint, &RATE_LIMIT).unwrap();
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let pdf = profile.path().join("pdf");
    fs::create_dir_all(library.join("workspace")).unwrap();
    fs::write(
        library.join("workspace/discover-favorites.json"),
        r#"["eess.AS"]"#,
    )
    .unwrap();
    let mut workspace = Workspace::with_profile(library.clone(), pdf.clone()).unwrap();
    client
        .submit_coverage(open_inbox_for_check(&mut workspace))
        .unwrap();

    let (search, search_start) = requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();
    let (fallback, fallback_start) = requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();
    assert!(search.starts_with("GET /api/query?"));
    assert_eq!(fallback, "GET /atom/eess.AS HTTP/1.1\r\n");
    assert_spacing(search_start, fallback_start);

    let completion = client
        .coverage_completions
        .recv_timeout(FIXTURE_TIMEOUT)
        .unwrap();
    let before = OffsetDateTime::now_utc();
    assert!(workspace.finish_inbox_coverage(completion));

    let screen = wait_for_announcement(&mut workspace, "Limited coverage for eess.AS");
    assert!(!screen.contains("✓ Checked"), "{screen}");
    drop(workspace);

    let inbox = InboxStore::new(&library).load().unwrap();
    let event = &inbox.events()["2611.12345"];
    assert_eq!(event.paper.published_at, None);
    assert_eq!(event.event_time(), event.observed_at);
    assert!(event.observed_at >= before);
    assert!(event.is_read());
    assert!(event.subjects.is_empty());
    assert_eq!(inbox.checkpoint("eess.AS"), None);

    let mut restarted = Workspace::with_profile(library.clone(), pdf.clone()).unwrap();
    let request = open_inbox_for_check(&mut restarted);
    assert!(restarted.finish_inbox_coverage(CoverageCompletion {
        request,
        result: CoverageResult::Offline("Connection refused".into()),
    }));
    let screen = wait_for_announcement(&mut restarted, "Offline for eess.AS");
    assert!(
        screen.contains("▌   A replacement announcement"),
        "{screen}"
    );
    assert!(!screen.contains("✓ Checked"), "{screen}");
    let cached = InboxStore::new(&library).load().unwrap();
    assert_eq!(cached.events()["2611.12345"].observed_at, event.observed_at);
    assert_eq!(cached.checkpoint("eess.AS"), None);
    assert!(!pdf.exists());
}

fn open_inbox_for_check(workspace: &mut Workspace) -> CoverageRequest {
    let input = [
        KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL),
        KeyEvent::from(KeyCode::Char('r')),
        KeyEvent::from(KeyCode::Home),
        KeyEvent::from(KeyCode::Down),
        KeyEvent::from(KeyCode::Down),
        KeyEvent::from(KeyCode::Down),
        KeyEvent::from(KeyCode::Down),
        KeyEvent::from(KeyCode::Enter),
    ];
    for key in input {
        assert!(workspace.handle_key(key).is_continue());
    }

    let start = Instant::now();
    loop {
        workspace.poll();
        if let Some(request) = workspace.take_inbox_request() {
            return request;
        }
        assert!(start.elapsed() < FIXTURE_TIMEOUT, "No inbox request");
        thread::sleep(Duration::from_millis(5));
    }
}

fn wait_for_announcement(workspace: &mut Workspace, status: &str) -> String {
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let start = Instant::now();
    loop {
        workspace.poll();
        terminal.draw(|frame| workspace.draw(frame)).unwrap();
        let screen = terminal.backend().to_string();
        if screen.contains("A replacement announcement") && screen.contains(status) {
            return screen;
        }
        assert!(start.elapsed() < FIXTURE_TIMEOUT, "{screen}");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn unfollowing_during_a_held_page_skips_the_remaining_pages() {
    static RATE_LIMIT: Mutex<Option<Instant>> = Mutex::new(None);
    let (release, hold) = mpsc::channel();
    let (endpoint, requests) = serve_before_response(
        [
            ("200 OK", inbox_page(0, 31, 100..125)),
            ("200 OK", inbox_page(0, 0, 100..100)),
        ],
        move || hold.recv_timeout(FIXTURE_TIMEOUT).unwrap(),
    );
    let client = spawn_client(endpoint.clone(), endpoint, &RATE_LIMIT).unwrap();
    let mut inbox = InboxState::default();
    let followed = timestamp("2026-10-01T12:00:30Z");
    let through = timestamp("2026-10-02T18:00:42Z");
    inbox.follow("cs.AI", followed);
    inbox.follow("cs.CL", followed);

    let old = inbox.refresh_request("cs.AI", through).unwrap();
    client.submit_coverage(old.clone()).unwrap();
    let (request, _) = requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();
    assert!(request.contains("cat%3Acs.AI"));

    client.cancel_coverage(old).unwrap();
    client
        .submit_coverage(inbox.refresh_request("cs.CL", through).unwrap())
        .unwrap();
    release.send(()).unwrap();

    let (request, _) = requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();
    assert!(request.contains("cat%3Acs.CL"), "{request}");
    release.send(()).unwrap();
    let completion = client
        .coverage_completions
        .recv_timeout(FIXTURE_TIMEOUT)
        .unwrap();
    assert_eq!(completion.request.subject(), "cs.CL");
    assert!(matches!(completion.result, CoverageResult::Complete(papers) if papers.is_empty()));
}

#[test]
fn an_unreachable_metadata_endpoint_reports_offline_coverage() {
    static RATE_LIMIT: Mutex<Option<Instant>> = Mutex::new(None);
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let endpoint = Url::parse(&format!(
        "http://{}/api/query",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    drop(listener);

    let client = spawn_client(endpoint.clone(), endpoint, &RATE_LIMIT).unwrap();
    let mut inbox = InboxState::default();
    let followed = timestamp("2026-10-01T12:00:30Z");
    let through = timestamp("2026-10-02T18:00:42Z");
    inbox.follow("cs.AI", followed);

    client
        .submit_coverage(inbox.refresh_request("cs.AI", through).unwrap())
        .unwrap();

    let completion = client
        .coverage_completions
        .recv_timeout(FIXTURE_TIMEOUT)
        .unwrap();
    assert!(matches!(completion.result, CoverageResult::Offline(_)));
    assert_eq!(inbox.checkpoint("cs.AI"), None);
}

#[test]
fn prefetch_shares_the_queue_with_inbox_and_yields_to_new_searches() {
    use super::super::{Work, WorkQueue};
    use crate::discovery::{Query, Route};

    let mut inbox = InboxState::default();
    inbox.follow("cs.AI", timestamp("2026-10-01T08:00:30Z"));
    let through = timestamp("2026-10-02T18:00:42Z");
    let check = inbox.refresh_request("cs.AI", through).unwrap();

    let (_, incoming) = mpsc::channel();
    let mut queue = WorkQueue::new(incoming);
    queue.push(Work::Coverage(check));

    let subject = Query::new(Route::Arxiv(Some("cs.AI")), "").unwrap();
    queue.push(Work::Discover(Request {
        generation: 1,
        query: Some(subject.page(25)),
    }));
    assert!(queue.next_discovery().is_none());

    queue.coverage_turn = false;
    assert_eq!(queue.next_discovery().unwrap().generation, 1);

    queue.push(Work::Discover(Request {
        generation: 2,
        query: Some(subject.page(50)),
    }));
    assert!(queue.next_discovery().is_none());

    queue.push(Work::Discover(Request {
        generation: 3,
        query: Query::new(Route::Arxiv(None), "stars"),
    }));
    assert_eq!(queue.next_discovery().unwrap().generation, 3);
    assert!(queue.discovery.is_none());
    assert_eq!(queue.coverage.len(), 1);
}

#[test]
fn full_final_page_stops_and_wrong_offsets_are_rejected() {
    let feed = inbox_page(25, 50, 125..150);
    let (papers, last) = crate::arxiv::atom::browse_page(&feed, 25).unwrap();

    assert_eq!(papers.len(), 25);
    assert!(last);
    assert!(crate::arxiv::atom::browse_page(&feed, 50).is_err());
}
