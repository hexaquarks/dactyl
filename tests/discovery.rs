use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    num::NonZeroU32,
    ops::ControlFlow,
    thread,
    time::{Duration, Instant},
};

use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use didakt::{
    arxiv::{Search, parse_feed},
    assistant::{
        Answer, AnswerFuture, AnswerProgress, AssistantError, AssistantPrompt, AssistantTransport,
        Passage,
    },
    discovery::{Completion, DiscoveryError, FeedResults, OpenAlexFilter, Request, Route},
    library::{Library, ReadingPosition},
    paper::PaperId,
    theme,
    workspace::Workspace,
};
use ratatui::{
    Terminal,
    backend::TestBackend,
    buffer::Buffer,
    layout::{Position, Rect},
    style::Modifier,
};

const PAPERS: &str = include_str!("fixtures/arxiv/papers.xml");
const EMPTY: &str = include_str!("fixtures/arxiv/empty.xml");
const PDF: &[u8] = include_bytes!("fixtures/physical-pages.pdf");
const GALAXIES_FAVORITE_MARKER: &str = "★   astro.GA";
const PDF_FIXTURE_TIMEOUT: Duration = Duration::from_secs(5);
const WORKER_POLL_INTERVAL: Duration = Duration::from_millis(5);
const UNEXPECTED_REQUEST_WAIT: Duration = Duration::from_millis(100);
const API_ERROR: &str = include_str!("fixtures/arxiv/error.xml");

#[test]
fn findings_are_explicit_and_preserve_the_selected_paper() {
    let (mut workspace, requests) = findings_workspace(Workspace::default());
    let paper_id = workspace.selected_paper().unwrap().id.clone();

    workspace.poll();
    assert!(requests.try_recv().is_err());
    press(&mut workspace, KeyCode::Char('i'));
    let request = requests.recv_timeout(PDF_FIXTURE_TIMEOUT).unwrap();

    for width in [120, 55] {
        let pending = render(&workspace, width, 24);
        assert!(pending.contains("Working (0s)"), "{pending}");
    }

    assert_eq!(request.input["paper_version"], paper_id.to_string());
    assert!(request.input["abstract"].is_string());
    assert!(request.input.get("earlier_dialogue").is_none());
    let finding = "The sample revealed a second galaxy population.";
    request.finish(Ok(finding_answer(finding, vec![]))).unwrap();

    let screen = wait_for_discovery_text(&mut workspace, finding);
    assert!(screen.contains("Abstract only"), "{screen}");
    assert!(!screen.contains("[PDF p."), "{screen}");
    assert_eq!(workspace.selected_paper().unwrap().id, paper_id);

    assert_eq!(
        workspace.handle_key(KeyEvent::new_with_kind(
            KeyCode::Char('i'),
            KeyModifiers::NONE,
            KeyEventKind::Repeat,
        )),
        ControlFlow::Continue(())
    );
    assert!(requests.recv_timeout(UNEXPECTED_REQUEST_WAIT).is_err());
    press(&mut workspace, KeyCode::Char('i'));
    assert!(requests.recv_timeout(UNEXPECTED_REQUEST_WAIT).is_err());
}

#[test]
fn findings_hide_the_stop_key_while_the_prefix_consumes_escape() {
    let (mut workspace, requests) = findings_workspace(Workspace::default());
    press(&mut workspace, KeyCode::Char('i'));
    let _request = requests.recv_timeout(PDF_FIXTURE_TIMEOUT).unwrap();

    let prefix = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL);
    assert_eq!(workspace.handle_key(prefix), ControlFlow::Continue(()));

    let armed = render(&workspace, 120, 24);
    assert!(armed.contains("Stop"), "{armed}");
    assert!(!armed.contains("Esc  Stop"), "{armed}");

    press(&mut workspace, KeyCode::Esc);
    let pending = render(&workspace, 120, 24);
    assert!(pending.contains("Esc  Stop"), "{pending}");
    assert!(pending.contains("Working (0s)"), "{pending}");
}

#[test]
fn findings_quote_the_abstract_while_waiting_and_clear_it_on_selection_change() {
    let (sender, requests) = std::sync::mpsc::channel();
    let mut workspace = Workspace::default().with_assistant_transport(FindingsFixture(sender));
    let request = browse_galaxies(&mut workspace);
    let mut papers = parse_feed(PAPERS).unwrap();
    let result = "We find no evidence for a second population.";
    papers[0].summary = format!("We studied nearby galaxies. {result}");
    workspace.finish_discovery(Completion {
        generation: request.generation,
        result: Ok(FeedResults::Papers(papers)),
    });

    press(&mut workspace, KeyCode::Char('i'));
    let request = requests.recv_timeout(PDF_FIXTURE_TIMEOUT).unwrap();
    let screen = wait_for_discovery_text(&mut workspace, &format!("“{result}”"));
    assert!(screen.contains("Abstract only"), "{screen}");
    assert!(!screen.contains("[PDF p."), "{screen}");
    assert!(workspace.assistant_reply_pending());

    press(&mut workspace, KeyCode::Down);
    let _ = request.finish(Ok(finding_answer("Stale finding.", vec![])));
    workspace.poll();
    let screen = render(&workspace, 120, 32);
    assert!(!screen.contains(result), "{screen}");
    assert!(!screen.contains("Stale finding."), "{screen}");
}

#[test]
fn findings_reuse_only_completed_answers_for_the_same_evidence() {
    let profile = tempfile::tempdir().unwrap();
    let cache = profile.path().join("pdf");
    std::fs::create_dir(&cache).unwrap();
    let workspace = Workspace::with_profile(profile.path().join("library"), cache.clone()).unwrap();
    let (mut workspace, requests) = findings_workspace(workspace);

    press(&mut workspace, KeyCode::Char('i'));
    let request = requests.recv_timeout(PDF_FIXTURE_TIMEOUT).unwrap();
    let finding = "A finding from the abstract.";
    request.finish(Ok(finding_answer(finding, vec![]))).unwrap();
    wait_for_discovery_text(&mut workspace, finding);

    press(&mut workspace, KeyCode::Esc);
    press(&mut workspace, KeyCode::Down);
    press(&mut workspace, KeyCode::Up);
    press(&mut workspace, KeyCode::Char('i'));
    wait_for_discovery_text(&mut workspace, finding);
    assert!(requests.try_recv().is_err());

    press(&mut workspace, KeyCode::Esc);
    std::fs::write(cache.join("2501.01234v3.pdf"), PDF).unwrap();
    press(&mut workspace, KeyCode::Char('i'));
    let request = requests.recv_timeout(PDF_FIXTURE_TIMEOUT).unwrap();
    assert!(request.input["excerpts"].is_array());
    request
        .finish(Ok(finding_answer("Updated finding.", vec![3])))
        .unwrap();

    let screen = wait_for_discovery_text(&mut workspace, "Updated finding.");
    assert!(!screen.contains("[PDF p."), "{screen}");
    assert!(!screen.contains(finding), "{screen}");
}

#[test]
fn stopped_findings_are_not_reused_when_the_provider_finishes_before_polling() {
    let (mut workspace, requests) = findings_workspace(Workspace::default());
    press(&mut workspace, KeyCode::Char('i'));
    let request = requests.recv_timeout(PDF_FIXTURE_TIMEOUT).unwrap();
    request
        .finish(Ok(finding_answer("Discarded answer.", vec![])))
        .unwrap();

    press(&mut workspace, KeyCode::Esc);
    press(&mut workspace, KeyCode::Esc);
    press(&mut workspace, KeyCode::Char('i'));
    let retry = requests.recv_timeout(PDF_FIXTURE_TIMEOUT).unwrap();
    retry
        .finish(Ok(finding_answer("Fresh answer.", vec![])))
        .unwrap();

    let screen = wait_for_discovery_text(&mut workspace, "Fresh answer.");
    assert!(!screen.contains("Discarded answer."), "{screen}");
}

#[test]
fn a_late_stop_click_cannot_restart_findings() {
    let (mut workspace, requests) = findings_workspace(Workspace::default());
    press(&mut workspace, KeyCode::Char('i'));
    let request = requests.recv_timeout(PDF_FIXTURE_TIMEOUT).unwrap();
    let mut terminal = Terminal::new(TestBackend::new(120, 32)).unwrap();
    let stop = find_label_after_draw(&workspace, &mut terminal, "Stop");
    let screen = terminal.backend().buffer().area;

    request
        .finish(Ok(finding_answer("Answer completed.", vec![])))
        .unwrap();
    wait_for_discovery_text(&mut workspace, "Answer completed.");
    assert!(send_mouse(&mut workspace, screen, stop, LEFT_CLICK));
    assert!(requests.recv_timeout(UNEXPECTED_REQUEST_WAIT).is_err());
    assert_eq!(
        workspace.selected_paper().unwrap().id.to_string(),
        "2501.01234v3"
    );
}

#[test]
fn findings_click_uses_cached_physical_pages_without_touching_reader_chat() {
    let profile = tempfile::tempdir().unwrap();
    let cache = profile.path().join("pdf");
    std::fs::create_dir(&cache).unwrap();
    std::fs::write(cache.join("2501.01234v3.pdf"), PDF).unwrap();
    let workspace = Workspace::with_profile(profile.path().join("library"), cache).unwrap();
    let (mut workspace, requests) = findings_workspace(workspace);
    let paper_id = workspace.selected_paper().unwrap().id.clone();
    press(&mut workspace, KeyCode::Enter);
    wait_for_discovery_text(&mut workspace, "Page 1 / 3");
    assert_eq!(
        workspace.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL)),
        ControlFlow::Continue(())
    );
    type_text(&mut workspace, "A draft to keep");
    open_shortcut(&mut workspace);

    let mut terminal = Terminal::new(TestBackend::new(120, 32)).unwrap();
    assert!(mouse_at(
        &mut workspace,
        &mut terminal,
        "i  Findings",
        LEFT_CLICK,
    ));
    let request = requests.recv_timeout(PDF_FIXTURE_TIMEOUT).unwrap();
    assert_eq!(request.input["paper_version"], paper_id.to_string());
    assert!(request.input.get("abstract").is_none());
    assert!(request.input.get("earlier_dialogue").is_none());
    let pages = request.input["excerpts"].as_array().unwrap();
    assert!(pages.iter().any(|excerpt| excerpt["pdf_page"] == 3));
    assert!(!pages.iter().any(|excerpt| excerpt["pdf_page"] == 2));

    let finding = "The third physical page follows a blank page.";
    request
        .finish(Ok(finding_answer(finding, vec![3])))
        .unwrap();

    let screen = wait_for_discovery_text(&mut workspace, finding);
    assert!(!screen.contains("PDF excerpts"), "{screen}");
    assert!(!screen.contains("[PDF p."), "{screen}");

    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    let buffer = terminal.backend().buffer();
    let heading = find_label(buffer, "Findings");
    let body = find_label(buffer, "The third physical page");
    assert_eq!(body.y, heading.y + 2);

    press(&mut workspace, KeyCode::Esc);
    press(&mut workspace, KeyCode::Esc);
    let reader = render(&workspace, 120, 32);
    assert!(reader.contains("A draft to keep"), "{reader}");
    assert!(!reader.contains(finding), "{reader}");
    assert_eq!(workspace.active_document().unwrap().0.id, paper_id);
}

#[test]
fn switching_papers_and_stopping_findings_drop_in_flight_replies() {
    let (mut workspace, requests) = findings_workspace(Workspace::default());
    press(&mut workspace, KeyCode::Char('i'));
    let first = requests.recv_timeout(PDF_FIXTURE_TIMEOUT).unwrap();
    first.push(r#"{"passages":[{"text":"Old findings body"#);
    let partial = wait_for_discovery_text(&mut workspace, "Old findings body");
    assert!(partial.contains("Working ("), "{partial}");
    assert!(!partial.contains("Streaming"), "{partial}");

    press(&mut workspace, KeyCode::Down);
    let screen = render(&workspace, 120, 32);
    assert!(screen.contains("(2/2)"), "{screen}");
    assert!(!screen.contains("Old findings body"), "{screen}");
    let _ = first.finish(Ok(finding_answer("Late findings", vec![])));
    assert!(requests.try_recv().is_err());

    press(&mut workspace, KeyCode::Char('i'));
    let second = requests.recv_timeout(PDF_FIXTURE_TIMEOUT).unwrap();
    assert_eq!(second.input["paper_version"], "astro-ph/9901234v2");
    let mut terminal = Terminal::new(TestBackend::new(55, 18)).unwrap();
    assert!(mouse_at(&mut workspace, &mut terminal, "Stop", LEFT_CLICK,));
    let _ = second.finish(Ok(finding_answer("Cancelled findings body", vec![])));
    let screen = wait_for_discovery_text(&mut workspace, "Request cancelled.");
    assert!(screen.contains("(2/2)"), "{screen}");
    assert!(!screen.contains("Late findings"), "{screen}");
    assert!(!screen.contains("Cancelled findings body"), "{screen}");
}

#[test]
fn offline_and_provider_errors_allow_an_explicit_retry() {
    let (mut workspace, requests) = findings_workspace(Workspace::default());

    for (outcome, message) in [
        (
            Err(AssistantError::ProviderNetwork),
            "Could not reach the provider.",
        ),
        (
            Err(AssistantError::CodexSessionRejected),
            "Codex sign-in rejected.",
        ),
        (
            Ok(finding_answer("Invalid abstract citation", vec![1])),
            "The provider returned an invalid reply",
        ),
    ] {
        press(&mut workspace, KeyCode::Char('i'));
        let request = requests.recv_timeout(PDF_FIXTURE_TIMEOUT).unwrap();
        request.finish(outcome).unwrap();

        let screen = wait_for_discovery_text(&mut workspace, message);
        assert!(screen.contains("(1/2)"), "{screen}");
        assert!(!screen.contains("Working ("), "{screen}");
        assert!(requests.try_recv().is_err());
        press(&mut workspace, KeyCode::Esc);
    }
}

#[test]
fn findings_without_evidence_never_reach_the_provider() {
    let (sender, requests) = std::sync::mpsc::channel();
    let mut workspace = Workspace::default().with_assistant_transport(FindingsFixture(sender));
    let request = browse_galaxies(&mut workspace);
    let mut papers = parse_feed(PAPERS).unwrap();
    papers[0].summary.clear();
    workspace.finish_discovery(Completion {
        generation: request.generation,
        result: Ok(FeedResults::Papers(papers)),
    });

    press(&mut workspace, KeyCode::Char('i'));
    wait_for_discovery_text(
        &mut workspace,
        "No abstract or readable PDF text is available.",
    );
    assert!(requests.try_recv().is_err());
}

#[test]
fn compact_findings_scroll_by_track_drag_and_page_key() {
    let (mut workspace, requests) = findings_workspace(Workspace::default());
    press(&mut workspace, KeyCode::Char('i'));
    let request = requests.recv_timeout(PDF_FIXTURE_TIMEOUT).unwrap();
    let response = [
        "Start of findings.",
        "The next section explains which populations are present and how the authors separated them.",
        "The final section explains how the distribution could affect later observations and calibration.",
        "End of findings.",
    ];
    request
        .finish(Ok(finding_answer(&response.join("\n\n"), vec![])))
        .unwrap();
    wait_for_discovery_text(&mut workspace, "Start of findings.");

    let mut terminal = Terminal::new(TestBackend::new(55, 18)).unwrap();
    let heading = find_label_after_draw(&workspace, &mut terminal, "Abstract only");
    let buffer = terminal.backend().buffer();
    let findings_position = |symbol| {
        buffer
            .area
            .rows()
            .filter(|row| row.y > heading.y)
            .flat_map(|row| row.positions())
            .find(|&point| buffer[point].symbol() == symbol)
            .expect("the findings scrollbar is below its evidence heading")
    };
    let thumb = findings_position("▐");
    let track = findings_position("▕");
    let screen = buffer.area;
    assert!(track.y > thumb.y);
    assert!(send_mouse(&mut workspace, screen, thumb, LEFT_CLICK));
    let below_track = Position::new(thumb.x, screen.bottom() - 1);
    assert!(send_mouse(
        &mut workspace,
        screen,
        below_track,
        MouseEventKind::Drag(MouseButton::Left),
    ));
    assert!(send_mouse(
        &mut workspace,
        screen,
        below_track,
        MouseEventKind::Up(MouseButton::Left),
    ));
    let bottom = render(&workspace, 55, 18);
    assert!(bottom.contains("End of findings."), "{bottom}");

    press(&mut workspace, KeyCode::PageUp);
    press(&mut workspace, KeyCode::PageUp);
    let top = render(&workspace, 55, 18);
    assert!(top.contains("Start of findings."), "{top}");
    assert!(!top.contains("End of findings."), "{top}");

    let wide = render(&workspace, 132, 42);
    assert!(wide.contains("End of findings."), "{wide}");
    assert!(!wide.contains('▐'), "{wide}");

    let heading = find_label_after_draw(&workspace, &mut terminal, "Abstract only");
    let paper_track = Position::new(thumb.x, heading.y - 1);
    assert_eq!(terminal.backend().buffer()[paper_track].symbol(), "▕");
    assert!(send_mouse(&mut workspace, screen, paper_track, LEFT_CLICK));
    let selected = render(&workspace, 55, 18);
    assert!(selected.contains("(2/2)"), "{selected}");
    assert!(!selected.contains("Abstract only"), "{selected}");
    assert!(requests.try_recv().is_err());
}

fn wait_for_discovery_text(workspace: &mut Workspace, expected: &str) -> String {
    let deadline = Instant::now() + PDF_FIXTURE_TIMEOUT;
    loop {
        workspace.poll();
        let screen = render(workspace, 120, 32);
        if screen.contains(expected) {
            return screen;
        }

        assert!(Instant::now() < deadline, "Expected {expected:?}\n{screen}");
        thread::sleep(WORKER_POLL_INTERVAL);
    }
}

fn assert_galaxies_favorite(screen: &str) {
    assert!(
        screen_text(screen).contains("★ astro.GA Astrophysics of Galaxies"),
        "{screen}"
    );
}

fn findings_workspace(
    workspace: Workspace,
) -> (Workspace, std::sync::mpsc::Receiver<FindingsRequest>) {
    let (sender, requests) = std::sync::mpsc::channel();
    let mut workspace = workspace.with_assistant_transport(FindingsFixture(sender));
    let request = browse_galaxies(&mut workspace);
    complete(&mut workspace, request, PAPERS);

    (workspace, requests)
}

fn finding_answer(text: &str, pages: Vec<usize>) -> Answer {
    Answer {
        passages: vec![Passage {
            text: text.to_owned(),
            pages,
        }],
        evidence_limit: String::new(),
    }
}

struct FindingsRequest {
    input: serde_json::Value,
    progress: AnswerProgress,
    outcome: tokio::sync::oneshot::Sender<Result<Answer, AssistantError>>,
}

impl FindingsRequest {
    fn push(&self, delta: &str) {
        self.progress.push(delta).unwrap();
    }

    fn finish(
        self,
        result: Result<Answer, AssistantError>,
    ) -> Result<(), Result<Answer, AssistantError>> {
        self.outcome.send(result)
    }
}

struct FindingsFixture(std::sync::mpsc::Sender<FindingsRequest>);

impl AssistantTransport for FindingsFixture {
    fn answer<'a>(&'a self, _: &'a AssistantPrompt) -> AnswerFuture<'a> {
        panic!("Findings must use streaming");
    }

    fn answer_streaming<'a>(
        &'a self,
        prompt: &'a AssistantPrompt,
        progress: AnswerProgress,
    ) -> AnswerFuture<'a> {
        let (outcome, reply) = tokio::sync::oneshot::channel();
        let input = serde_json::from_str(&prompt.input).unwrap();
        assert!(
            self.0
                .send(FindingsRequest {
                    input,
                    progress,
                    outcome
                })
                .is_ok()
        );
        Box::pin(async { reply.await.unwrap_or(Err(AssistantError::Unavailable)) })
    }
}

#[test]
fn fresh_profile_starts_in_idle_browse_without_fetching() {
    for (width, height) in [(160, 44), (55, 13)] {
        let profile = tempfile::tempdir().unwrap();
        let mut workspace =
            Workspace::with_profile(profile.path().join("library"), profile.path().join("pdf"))
                .unwrap();

        let deadline = Instant::now() + PDF_FIXTURE_TIMEOUT;
        loop {
            workspace.poll();
            let screen = render(&workspace, width, height);
            if screen.contains("Choose a subject or search papers") {
                break;
            }

            assert!(Instant::now() < deadline, "{screen}");
            thread::sleep(WORKER_POLL_INTERVAL);
        }

        press(&mut workspace, KeyCode::Esc);
        let screen = render(&workspace, width, height);
        assert!(
            screen.contains("Choose a subject or search papers"),
            "{screen}"
        );
        assert!(workspace.take_discovery_update().is_none());

        reopen_sidebar_browse(&mut workspace, width, height);

        let request = workspace.take_discovery_update().unwrap();
        assert_eq!(parameter(&request, "search_query"), "cat:cs.AI");
        assert!(render(&workspace, width, height).contains("Loading papers"));
    }
}

#[test]
fn startup_loads_the_first_imported_star_in_sidebar_order() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    seed_browse_favorites(&library);
    let mut workspace = Workspace::with_profile(library, profile.path().join("pdf")).unwrap();
    let loading = wait_for_discovery_text(&mut workspace, "Loading papers");
    assert!(loading.contains("Programming Languages"), "{loading}");
    let request = workspace.take_discovery_update().unwrap();
    assert_eq!(parameter(&request, "search_query"), "cat:cs.PL");

    reopen_sidebar_browse(&mut workspace, 160, 44);
    assert!(workspace.take_discovery_update().is_none());
    complete(&mut workspace, request, PAPERS);
    assert!(workspace.selected_paper().is_some());
}

#[test]
fn reopening_browse_remembers_a_favorite_until_it_is_unstarred() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    seed_browse_favorites(&library);
    let cache = profile.path().join("pdf");
    let mut workspace = Workspace::with_profile(library.clone(), cache.clone()).unwrap();
    let mut terminal = Terminal::new(TestBackend::new(160, 44)).unwrap();

    open_from_navigation(&mut workspace);
    let initial = workspace.take_discovery_update().unwrap();
    assert_eq!(parameter(&initial, "search_query"), "cat:cs.PL");
    complete(&mut workspace, initial, PAPERS);

    prefix(&mut workspace, 'r');
    assert!(mouse_at(
        &mut workspace,
        &mut terminal,
        "Following",
        LEFT_CLICK
    ));
    assert!(mouse_at(
        &mut workspace,
        &mut terminal,
        "astro-ph.GA",
        LEFT_CLICK
    ));
    let followed = workspace.take_discovery_update().unwrap();
    assert_eq!(parameter(&followed, "search_query"), "cat:astro-ph.GA");
    complete(&mut workspace, followed, PAPERS);

    reopen_sidebar_browse(&mut workspace, 160, 44);
    assert!(workspace.take_discovery_update().is_none());
    let remembered = render(&workspace, 160, 44);
    assert!(
        remembered.contains("Astrophysics of Galaxies"),
        "{remembered}"
    );
    assert!(workspace.selected_paper().is_some());

    let mut restarted = Workspace::with_profile(library, cache).unwrap();
    open_from_navigation(&mut restarted);
    let restarted_request = restarted.take_discovery_update().unwrap();
    assert_eq!(parameter(&restarted_request, "search_query"), "cat:cs.PL");

    press(&mut workspace, KeyCode::Tab);
    press(&mut workspace, KeyCode::Char('s'));
    wait_for_discovery_text(&mut workspace, "☆ ✦ astro.GA");
    assert!(workspace.take_discovery_update().is_none());

    assert!(mouse_at(
        &mut workspace,
        &mut terminal,
        "Saved papers",
        LEFT_CLICK
    ));
    reopen_sidebar_browse(&mut workspace, 160, 44);
    assert!(workspace.take_discovery_update().is_none());
    let fallback = render(&workspace, 160, 44);
    assert!(fallback.contains("Programming Languages"), "{fallback}");
    assert!(
        fallback.contains("Galaxies & their neighbors"),
        "{fallback}"
    );
}

fn seed_browse_favorites(library: &std::path::Path) {
    let settings = library.join("workspace");
    std::fs::create_dir_all(&settings).unwrap();
    std::fs::write(
        settings.join("discover-favorites.json"),
        r#"["astro-ph.GA", "cs.PL"]"#,
    )
    .unwrap();
}

#[test]
fn fresh_papers_offers_subject_selection_or_search_without_requesting_a_feed() {
    for (width, height) in [(132, 42), (55, 15)] {
        let mut workspace = Workspace::default();
        open_shortcut(&mut workspace);
        press(&mut workspace, KeyCode::Tab);
        press(&mut workspace, KeyCode::Down);
        press(&mut workspace, KeyCode::Enter);

        let screen = render(&workspace, width, height);
        let labels = screen_text(&screen);
        assert!(labels.contains("Browse"), "{screen}");
        assert!(
            labels.contains("Choose a subject or search papers"),
            "{screen}"
        );
        assert!(labels.contains("Tab Subjects"), "{screen}");
        assert!(labels.contains("/ Search"), "{screen}");
        assert!(!screen.contains("All subjects"), "{screen}");
        assert!(workspace.take_discovery_update().is_none());

        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| workspace.draw(frame)).unwrap();
        let buffer = terminal.backend().buffer();
        let date = find_label(buffer, "Any date");
        let prompt = find_label(buffer, "Choose a subject");
        if width == 132 {
            assert_eq!(prompt.y, find_label(buffer, "▸ ☆   Agriculture").y);
        } else {
            assert_eq!(prompt.y, date.y + 2);
        }
        assert_eq!(buffer[(prompt.x, date.y + 1)].symbol(), " ");
    }
}

#[test]
fn split_paper_results_keep_search_without_repeating_navigation_hints() {
    let mut workspace = Workspace::default();
    let request = browse_galaxies(&mut workspace);
    complete(&mut workspace, request, PAPERS);

    for width in [72, 92, 160] {
        let screen = render(&workspace, width, 26);
        let labels = screen.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(labels.contains("/ Search"), "{screen}");
        assert!(!labels.contains("j/k Browse"), "{screen}");
        assert!(!labels.contains("Tab Focus"), "{screen}");
        assert!(!labels.contains("All subjects"), "{screen}");
    }
}

#[test]
fn s1_navigating_the_tree_loads_recent_galaxy_papers() {
    let mut workspace = Workspace::default();
    let request = browse_galaxies(&mut workspace);
    let loading = render(&workspace, 120, 26);
    assert!(loading.contains("Astrophysics of Galaxies"));
    assert!(loading.contains("astro.GA"));
    assert!(loading.contains("◐ Loading papers"), "{loading}");
    assert_eq!(parameter(&request, "sortBy"), "submittedDate");

    complete(&mut workspace, request, PAPERS);
    let results = render(&workspace, 120, 26);
    assert!(results.contains("Recent"));
    assert!(results.contains("Subjects"));
    assert!(results.contains("(1/2)"));
    assert!(!results.contains("Assistant"));
    assert!(results.contains("Galaxies & their neighbors"));

    press(&mut workspace, KeyCode::Down);
    let selected = workspace.selected_paper().unwrap();
    assert_eq!(selected.id.to_string(), "astro-ph/9901234v2");
    assert_eq!(selected.pdf_url, "https://arxiv.org/pdf/astro-ph/9901234v2");
}

#[test]
fn discover_renders_paper_math_before_wrapping_and_keeps_the_atom_source() {
    let title = r"Bounds for $x_1$ and $\alpha^2$";
    let abstract_text = r"Cost: \$5 for $x_1,\ldots,x_k\in A$.";
    let feed = PAPERS
        .replace("Historical survey of galaxies", title)
        .replace("An earlier study of galaxy populations.", abstract_text);
    let mut workspace = Workspace::default();
    let request = browse_galaxies(&mut workspace);
    complete(&mut workspace, request, &feed);
    press(&mut workspace, KeyCode::Down);

    for width in [132, 72] {
        let results = render(&workspace, width, 42);
        assert!(results.contains("Bounds for x₁ and α²"), "{results}");

        press(&mut workspace, KeyCode::Char('b'));
        let abstract_view = render(&workspace, width, 42);
        assert!(
            abstract_view.contains("Cost: $5 for x₁,…,xₖ∈ A."),
            "{abstract_view}"
        );
        press(&mut workspace, KeyCode::Esc);
    }

    let selected = workspace.selected_paper().unwrap();
    assert_eq!(selected.title, title);
    assert_eq!(selected.summary, abstract_text);
}

#[test]
fn enter_downloads_the_versioned_pdf_from_atom_and_escape_restores_selection() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let cache = profile.path().join("pdf");
    let mut workspace = Workspace::with_profile(library, cache).unwrap();

    let versioned_path = "/pdf/astro-ph/9901234v2";
    let (pdf_url, download) = serve_pdf(versioned_path);
    let feed = PAPERS.replace("https://arxiv.org/pdf/astro-ph/9901234v2", &pdf_url);
    let request = browse_galaxies(&mut workspace);
    complete(&mut workspace, request, &feed);
    press(&mut workspace, KeyCode::Down);
    press(&mut workspace, KeyCode::Enter);

    let deadline = Instant::now() + PDF_FIXTURE_TIMEOUT;
    let (opened, document, position) = loop {
        workspace.poll();
        if let Some(document) = workspace.active_document() {
            break document;
        }

        assert!(Instant::now() < deadline, "{}", render(&workspace, 120, 26));
        thread::sleep(WORKER_POLL_INTERVAL);
    };
    assert_eq!(opened.id.to_string(), "astro-ph/9901234v2");
    assert_eq!(opened.pdf_url, pdf_url);
    assert_eq!(position.page, 1);
    assert!(document.pages()[0].contains("An original fixture for the Didakt PDF reader."));
    let opened_id = opened.id.clone();
    let request_line = download.join().unwrap();
    assert_eq!(request_line.split_whitespace().nth(1), Some(versioned_path));

    press(&mut workspace, KeyCode::Esc);
    assert!(workspace.active_document().is_none());
    assert_eq!(
        workspace.selected_paper().unwrap().id.to_string(),
        "astro-ph/9901234v2"
    );
    let results = render(&workspace, 120, 26);
    assert!(results.contains("Historical survey of galaxies"));
    assert!(results.contains("Subjects"));

    // This visit started at Browse's sidebar entry, so Esc leaves it in place.
    press(&mut workspace, KeyCode::Esc);
    assert!(render(&workspace, 120, 26).contains("Historical survey of galaxies"));
    assert!(
        Library::new(profile.path().join("library"))
            .load()
            .unwrap()
            .position(&opened_id)
            .is_none()
    );
}

#[test]
fn selecting_an_open_library_paper_returns_to_its_discover_result() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let cache = profile.path().join("pdf");
    let paper = parse_feed(PAPERS).unwrap().pop().unwrap();
    let position = ReadingPosition {
        page: 2,
        ..ReadingPosition::default()
    };

    Library::new(library.clone())
        .save(paper.clone(), position)
        .unwrap();
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(cache.join("astro-ph_9901234v2.pdf"), PDF).unwrap();

    let mut workspace = Workspace::with_profile(library, cache).unwrap();
    let deadline = Instant::now() + PDF_FIXTURE_TIMEOUT;
    loop {
        workspace.poll();
        let screen = render(&workspace, 120, 26);
        if screen.contains(&paper.title) {
            break;
        }

        assert!(Instant::now() < deadline, "{screen}");
        thread::sleep(WORKER_POLL_INTERVAL);
    }

    press(&mut workspace, KeyCode::Tab);
    press(&mut workspace, KeyCode::Enter);

    let deadline = Instant::now() + PDF_FIXTURE_TIMEOUT;
    while workspace.active_document().is_none() {
        workspace.poll();
        assert!(Instant::now() < deadline, "{}", render(&workspace, 120, 26));
        thread::sleep(WORKER_POLL_INTERVAL);
    }
    assert_eq!(workspace.active_document().unwrap().2.page, position.page);

    open_shortcut(&mut workspace);
    press(&mut workspace, KeyCode::Char('/'));
    type_text(&mut workspace, "galaxy");
    press(&mut workspace, KeyCode::Enter);
    let request = workspace.take_discovery_update().unwrap();
    complete(&mut workspace, request, PAPERS);
    press(&mut workspace, KeyCode::Down);
    assert_eq!(workspace.selected_paper().unwrap().id, paper.id);
    press(&mut workspace, KeyCode::Enter);

    assert_eq!(workspace.active_document().unwrap().2.page, position.page);
    press(&mut workspace, KeyCode::Esc);
    let results = render(&workspace, 120, 26);
    assert!(
        results.contains("▌ Historical survey of galaxies"),
        "{results}"
    );
}

#[test]
fn nested_browse_restores_each_result_and_the_interrupted_chat_draft() {
    let profile = tempfile::tempdir().unwrap();
    let cache = profile.path().join("pdf");
    std::fs::create_dir(&cache).unwrap();
    let papers = parse_feed(PAPERS).unwrap();
    let first = &papers[0].id;
    let second = &papers[1].id;
    for id in [first, second] {
        let filename = format!("{}.pdf", id.to_string().replace('/', "_"));
        std::fs::write(cache.join(filename), PDF).unwrap();
    }
    let mut workspace = Workspace::with_profile(profile.path().join("library"), cache).unwrap();
    let search = |workspace: &mut Workspace, query: &str| {
        open_shortcut(workspace);
        press(workspace, KeyCode::Char('/'));
        let clear = KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL);
        let _ = workspace.handle_key(clear);
        type_text(workspace, query);
        press(workspace, KeyCode::Enter);
        workspace.take_discovery_update().unwrap()
    };
    let request = search(&mut workspace, "original galaxy");
    complete(&mut workspace, request, PAPERS);
    press(&mut workspace, KeyCode::End);
    press(&mut workspace, KeyCode::Enter);
    wait_for_document(&mut workspace, second);
    press(&mut workspace, KeyCode::Right);
    let _ = workspace.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL));
    assert!(workspace.handle_paste("Unsent galaxy question".into()));

    let request = search(&mut workspace, "comparison galaxy");
    complete(&mut workspace, request, PAPERS);
    press(&mut workspace, KeyCode::Enter);
    wait_for_document(&mut workspace, first);

    let late = search(&mut workspace, "pending galaxy");
    press(&mut workspace, KeyCode::Esc);
    press(&mut workspace, KeyCode::Esc);
    assert_eq!(&workspace.selected_paper().unwrap().id, first);
    assert!(render(&workspace, 80, 24).contains("comparison galaxy"));
    assert!(!workspace.finish_discovery(Completion {
        generation: late.generation,
        result: Ok(FeedResults::Papers(papers.clone())),
    }));

    press(&mut workspace, KeyCode::Esc);
    let (restored, _, position) = workspace.active_document().unwrap();
    assert_eq!(&restored.id, second);
    assert_eq!(position.page, 2);
    press(&mut workspace, KeyCode::Char('!'));
    assert!(render(&workspace, 80, 24).contains("Unsent galaxy question!"));

    press(&mut workspace, KeyCode::Esc);
    assert_eq!(&workspace.selected_paper().unwrap().id, second);
    assert!(render(&workspace, 80, 24).contains("original galaxy"));
    press(&mut workspace, KeyCode::Esc);
    assert!(workspace.active_document().is_none());

    let request = search(&mut workspace, "first round trip");
    complete(&mut workspace, request, PAPERS);
    press(&mut workspace, KeyCode::End);
    press(&mut workspace, KeyCode::Enter);
    wait_for_document(&mut workspace, second);
    press(&mut workspace, KeyCode::Right);

    let request = search(&mut workspace, "second round trip");
    complete(&mut workspace, request, PAPERS);
    press(&mut workspace, KeyCode::Enter);
    wait_for_document(&mut workspace, first);

    let request = search(&mut workspace, "return to the earlier edition");
    complete(&mut workspace, request, PAPERS);
    press(&mut workspace, KeyCode::End);
    press(&mut workspace, KeyCode::Enter);
    wait_for_document(&mut workspace, second);
    assert_eq!(workspace.active_document().unwrap().2.page, 2);

    press(&mut workspace, KeyCode::Esc);
    assert_eq!(&workspace.selected_paper().unwrap().id, second);
    assert!(render(&workspace, 80, 24).contains("return to the earlier edition"));
    press(&mut workspace, KeyCode::Esc);
    assert!(workspace.active_document().is_none());
}

#[test]
fn a_browse_detour_restores_the_sidebar_leaf_when_the_tree_had_focus() {
    let profile = tempfile::tempdir().unwrap();
    let cache = profile.path().join("pdf");
    std::fs::create_dir(&cache).unwrap();
    let papers = parse_feed(PAPERS).unwrap();
    for paper in &papers {
        let filename = format!("{}.pdf", paper.id.to_string().replace('/', "_"));
        std::fs::write(cache.join(filename), PDF).unwrap();
    }

    let mut workspace = Workspace::with_profile(profile.path().join("library"), cache).unwrap();
    workspace.open(papers[0].clone());
    wait_for_document(&mut workspace, &papers[0].id);
    let show_tree = |workspace: &mut Workspace| {
        let _ = workspace.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
        press(workspace, KeyCode::Char('r'));
    };
    show_tree(&mut workspace);

    open_shortcut(&mut workspace);
    press(&mut workspace, KeyCode::Char('/'));
    type_text(&mut workspace, "galaxy");
    press(&mut workspace, KeyCode::Enter);
    let request = workspace.take_discovery_update().unwrap();
    complete(&mut workspace, request, PAPERS);
    press(&mut workspace, KeyCode::End);
    press(&mut workspace, KeyCode::Enter);
    wait_for_document(&mut workspace, &papers[1].id);
    show_tree(&mut workspace);
    render(&workspace, 100, 24);
    press(&mut workspace, KeyCode::Down);
    let _ = workspace.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
    press(&mut workspace, KeyCode::Char('t'));
    press(&mut workspace, KeyCode::Esc);
    assert!(render(&workspace, 100, 24).contains("Subjects"));

    press(&mut workspace, KeyCode::Esc);
    assert_eq!(workspace.active_document().unwrap().0.id, papers[0].id);
    assert!(render(&workspace, 100, 24).contains("Saved papers"));
    press(&mut workspace, KeyCode::Enter);
    assert!(workspace.active_document().is_none());
    assert!(!render(&workspace, 100, 24).contains("Subjects"));
}

fn wait_for_document(workspace: &mut Workspace, id: &PaperId) {
    let deadline = Instant::now() + PDF_FIXTURE_TIMEOUT;
    loop {
        workspace.poll();
        if workspace
            .active_document()
            .is_some_and(|(paper, _, _)| &paper.id == id)
        {
            break;
        }
        assert!(Instant::now() < deadline, "{}", render(workspace, 80, 24));
        thread::sleep(WORKER_POLL_INTERVAL);
    }
}

fn serve_pdf(path: &str) -> (String, thread::JoinHandle<String>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let url = format!("http://{}{path}", listener.local_addr().unwrap());

    let worker = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(PDF_FIXTURE_TIMEOUT)).unwrap();

        let mut headers = BufReader::new(&stream).lines();
        let request_line = headers.next().unwrap().unwrap();
        for header in headers {
            if header.unwrap().is_empty() {
                break;
            }
        }

        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/pdf\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            PDF.len()
        )
        .unwrap();
        stream.write_all(PDF).unwrap();

        request_line
    });

    (url, worker)
}

#[test]
fn discovery_paste_keeps_the_full_search_draft_until_enter() {
    let mut workspace = Workspace::default();
    open_shortcut(&mut workspace);
    press(&mut workspace, KeyCode::Char('/'));
    type_text(&mut workspace, "stellar ");

    assert!(workspace.accepts_paste());
    assert!(workspace.handle_paste("evolution\r\nlow\tmetalli\x07city".into()));
    let wide = render(&workspace, 132, 28);
    assert!(wide.contains("stellar evolution low metallicity"), "{wide}");
    let tight = render(&workspace, 110, 28);
    assert!(tight.contains("low metallicity"), "{tight}");
    assert!(workspace.take_discovery_update().is_none());

    press(&mut workspace, KeyCode::Enter);
    let request = workspace.take_discovery_update().unwrap();
    let query = request.query.unwrap();
    assert_eq!(query.route(), Route::OpenAlex(None));
    assert_eq!(
        query.terms(),
        ["stellar", "evolution", "low", "metallicity"]
    );
}

#[test]
fn discovery_paste_filters_categories_only_while_editing() {
    let mut workspace = Workspace::default();
    open_shortcut(&mut workspace);
    let categories = render(&workspace, 110, 28);

    assert!(!workspace.handle_paste("/find\nsubjects".into()));
    assert_eq!(render(&workspace, 110, 28), categories);

    press(&mut workspace, KeyCode::Char('f'));
    assert!(workspace.accepts_paste());
    assert!(workspace.handle_paste("Computer\nScience".into()));
    let draft = render(&workspace, 110, 28);
    assert!(draft.contains("Computer Science"));
    assert!(!draft.contains("Economics"));

    press(&mut workspace, KeyCode::Esc);
    assert_eq!(render(&workspace, 110, 28), categories);
}

#[test]
fn s2_global_and_scoped_search_keep_the_scope_and_ignore_a_stale_response() {
    let mut workspace = Workspace::default();
    open_shortcut(&mut workspace);
    press(&mut workspace, KeyCode::Char('/'));
    type_text(&mut workspace, "galaxy formation");
    press(&mut workspace, KeyCode::Enter);
    let global = workspace.take_discovery_update().unwrap();
    let query = global.query.as_ref().unwrap();
    assert_eq!(query.route(), Route::OpenAlex(None));
    assert_eq!(query.terms(), ["galaxy", "formation"]);
    assert!(render(&workspace, 120, 26).contains("All subjects"));

    press(&mut workspace, KeyCode::Char('f'));
    type_text(&mut workspace, "ASTRO-PH.ga");
    let filtering = render(&workspace, 120, 26);
    assert!(filtering.contains("Astrophysics"));
    assert!(!filtering.contains("Computer Science"));
    press(&mut workspace, KeyCode::Enter);
    press(&mut workspace, KeyCode::Enter);
    let scoped = workspace.take_discovery_update().unwrap();
    assert_eq!(
        parameter(&scoped, "search_query"),
        r#"cat:astro-ph.GA AND (all:"galaxy" AND all:"formation")"#
    );
    complete(&mut workspace, scoped, EMPTY);
    complete(&mut workspace, global, PAPERS);

    let empty = render(&workspace, 120, 26);
    assert!(empty.contains("No papers found"));
    assert!(empty.contains("Astrophysics of Galaxies"));
    assert!(empty.contains("galaxy formation"));
    assert!(workspace.selected_paper().is_none());

    press(&mut workspace, KeyCode::Char('x'));
    let recent = workspace.take_discovery_update().unwrap();
    assert_eq!(parameter(&recent, "search_query"), "cat:astro-ph.GA");
    assert_eq!(parameter(&recent, "sortBy"), "submittedDate");

    press(&mut workspace, KeyCode::Char('/'));
    type_text(&mut workspace, "spiral");
    press(&mut workspace, KeyCode::Enter);
    let scoped = workspace.take_discovery_update().unwrap();
    assert_eq!(
        parameter(&scoped, "search_query"),
        r#"cat:astro-ph.GA AND (all:"spiral")"#
    );

    press(&mut workspace, KeyCode::Char('g'));
    let global = workspace.take_discovery_update().unwrap();
    let query = global.query.unwrap();
    assert_eq!(query.route(), Route::OpenAlex(None));
    assert_eq!(query.terms(), ["spiral"]);
}

#[test]
fn s6_atom_errors_can_be_retried_after_changing_panes_in_a_small_terminal() {
    let mut workspace = Workspace::default();
    let request = browse_galaxies(&mut workspace);
    let previous_generation = request.generation;
    complete(&mut workspace, request, API_ERROR);

    let error = render(&workspace, 55, 15);
    assert!(error.contains("Invalid search query"), "{error}");
    assert!(error.contains("Retry"));

    press(&mut workspace, KeyCode::Tab);
    assert!(render(&workspace, 55, 15).contains("Subjects"));
    press(&mut workspace, KeyCode::Char('r'));

    let retry = workspace.take_discovery_update().unwrap();
    assert_ne!(retry.generation, previous_generation);
    assert_eq!(parameter(&retry, "search_query"), "cat:astro-ph.GA");
    assert!(render(&workspace, 55, 15).contains("Loading papers"));
    complete(&mut workspace, retry, EMPTY);
    assert!(render(&workspace, 55, 15).contains("No papers found"));
}

#[test]
fn short_results_keep_retry_visible_when_the_error_wraps() {
    let mut workspace = Workspace::default();
    let request = browse_galaxies(&mut workspace);
    let long_error = API_ERROR.replace(
        "Invalid search query",
        "The discovery service could not connect to arXiv while waiting for the current query.",
    );
    complete(&mut workspace, request, &long_error);

    let screen = render(&workspace, 50, 8);
    assert!(screen.contains("Could not load papers"), "{screen}");
    assert!(retry_is_first_in_footer(&screen), "{screen}");

    press(&mut workspace, KeyCode::Char('r'));
    let retry = workspace.take_discovery_update().unwrap();
    assert_eq!(parameter(&retry, "search_query"), "cat:astro-ph.GA");
}

#[test]
fn long_query_failure_keeps_retry_and_error_at_96_by_8() {
    assert_long_query_failure(96, 8);
}

#[test]
fn long_query_failure_keeps_retry_and_error_at_55_by_13() {
    assert_long_query_failure(55, 13);
}

#[test]
fn long_query_failure_keeps_retry_and_error_at_36_by_7() {
    assert_long_query_failure(36, 7);
}

fn assert_long_query_failure(width: u16, height: u16) {
    let mut workspace = Workspace::default();
    browse_galaxies(&mut workspace);
    press(&mut workspace, KeyCode::Char('/'));
    type_text(
        &mut workspace,
        "galaxy formation and mergers in the early universe",
    );
    press(&mut workspace, KeyCode::Enter);

    let request = workspace.take_discovery_update().unwrap();
    let previous_generation = request.generation;
    complete(&mut workspace, request, API_ERROR);

    let screen = render(&workspace, width, height);
    assert!(retry_is_first_in_footer(&screen), "{screen}");
    assert!(!screen.contains("b Abstract"), "{screen}");
    assert!(screen.contains("arXiv rejected the query"), "{screen}");
    assert!(screen.contains("Could not load papers"), "{screen}");

    press(&mut workspace, KeyCode::Char('r'));
    let retry = workspace.take_discovery_update().unwrap();
    assert_ne!(retry.generation, previous_generation);
    assert_eq!(parameter(&retry, "sortBy"), "relevance");
}

#[test]
fn clearing_subject_scope_without_text_cancels_pending_discovery() {
    let mut workspace = Workspace::default();
    let request = browse_galaxies(&mut workspace);

    press(&mut workspace, KeyCode::Char('g'));
    let cancellation = workspace.take_discovery_update().unwrap();
    assert!(cancellation.query.is_none());

    complete(&mut workspace, request, PAPERS);
    let idle = render(&workspace, 120, 26);
    assert!(idle.contains("Choose a subject or search papers"));
    assert!(!idle.contains("Galaxies & their neighbors"));
}

#[test]
fn compact_browse_switches_panes_and_escape_keeps_its_root_result() {
    let mut workspace = Workspace::default();
    let request = browse_galaxies(&mut workspace);
    complete(&mut workspace, request, PAPERS);
    press(&mut workspace, KeyCode::Down);

    let papers = render(&workspace, 55, 15);
    assert!(papers.contains("Historical survey of galaxies"), "{papers}");
    assert!(papers.contains("Subjects"), "{papers}");

    press(&mut workspace, KeyCode::Char('f'));
    type_text(&mut workspace, "nonexistent subject");
    let filtering = render(&workspace, 55, 15);
    assert!(filtering.contains("No matching categories"), "{filtering}");

    press(&mut workspace, KeyCode::Esc);
    let papers = render(&workspace, 55, 15);
    assert!(papers.contains("Historical survey of galaxies"), "{papers}");
    assert!(!papers.contains("nonexistent subject"), "{papers}");

    press(&mut workspace, KeyCode::BackTab);
    let categories = render(&workspace, 55, 15);
    assert!(
        categories.contains("Astrophysics of Galaxies"),
        "{categories}"
    );
    assert!(
        !categories.contains("Historical survey of galaxies"),
        "{categories}"
    );

    press(&mut workspace, KeyCode::Tab);
    open_shortcut(&mut workspace);
    press(&mut workspace, KeyCode::Esc);
    let root = render(&workspace, 55, 15);
    assert!(root.contains("Historical survey of galaxies"), "{root}");
    assert!(workspace.take_discovery_update().is_none());
    assert_eq!(
        workspace.selected_paper().unwrap().id.to_string(),
        "astro-ph/9901234v2"
    );
}

#[test]
fn papers_show_the_current_position_and_keep_two_records_visible_at_55_columns() {
    let mut workspace = Workspace::default();
    let request = browse_galaxies(&mut workspace);
    let feed = PAPERS.replace(
        "Galaxies &amp;\n      their neighbors",
        "Measuring the ages of galactic neighbors with repeated observations",
    );
    complete(&mut workspace, request, &feed);

    let first = render(&workspace, 55, 15);
    assert!(first.contains("(1/2)"), "{first}");
    assert!(first.contains("Measuring the ages"), "{first}");
    assert!(first.contains("Historical survey of galaxies"), "{first}");
    assert!(screen_text(&first).contains("Enter Open"), "{first}");

    press(&mut workspace, KeyCode::Down);
    let second = render(&workspace, 100, 28);
    assert!(second.contains("(2/2)"), "{second}");
    assert!(second.contains("▌ Historical survey of"), "{second}");
    assert_eq!(
        workspace.selected_paper().unwrap().id.to_string(),
        "astro-ph/9901234v2"
    );
    assert!(
        second.contains("An earlier study of galaxy populations."),
        "{second}"
    );
}

#[test]
fn focused_subject_shows_its_full_name_before_activation() {
    let mut workspace = Workspace::default();
    focus_galaxies(&mut workspace);

    let compact = render(&workspace, 55, 15);
    assert!(
        compact.contains("astro.GA Astrophysics of Galaxies"),
        "{compact}"
    );

    let mut terminal = Terminal::new(TestBackend::new(100, 28)).unwrap();
    for part in ["astro.GA", "Astrophysics of", "Galaxies"] {
        let position = find_label_after_draw(&workspace, &mut terminal, part);
        assert_eq!(
            terminal.backend().buffer()[position].bg,
            didakt::theme::SELECTION
        );
    }

    assert!(workspace.take_discovery_update().is_none());
    press(&mut workspace, KeyCode::Up);

    let position = find_label_after_draw(&workspace, &mut terminal, "▾ ☆   astro");
    assert_eq!(
        terminal.backend().buffer()[position].bg,
        didakt::theme::SELECTION
    );
}

#[test]
fn browse_fields_keep_the_lists_and_preview_in_place() {
    let mut workspace = Workspace::default();
    let request = browse_galaxies(&mut workspace);
    complete(&mut workspace, request, PAPERS);
    press(&mut workspace, KeyCode::Down);
    let selected = workspace.selected_paper().unwrap().id.clone();

    let mut terminal = Terminal::new(TestBackend::new(136, 31)).unwrap();
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    let normal = terminal.backend().buffer().clone();
    let labels = [
        "Favorites",
        "Subjects",
        "astro.GA",
        "Astrophysics of Galaxies",
        "Galaxies & their neighbors",
        "Historical survey",
        "(2/2)",
        "Preview",
    ];

    for (key, prompt) in [('/', "Search"), ('f', "Filter")] {
        press(&mut workspace, KeyCode::Char(key));
        let field = find_label_after_draw(&workspace, &mut terminal, prompt);
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[field].bg, theme::CANVAS);
        assert_eq!(buffer[find_label(buffer, "▏")].fg, theme::FOCUS);

        for label in labels {
            assert_eq!(
                find_label(buffer, label),
                find_label(&normal, label),
                "{label}"
            );
        }

        press(&mut workspace, KeyCode::Esc);
        terminal.draw(|frame| workspace.draw(frame)).unwrap();
        assert_eq!(terminal.backend().buffer(), &normal);
        assert_eq!(workspace.selected_paper().unwrap().id, selected);
    }

    press(&mut workspace, KeyCode::Char('f'));
    type_text(&mut workspace, "astro");
    press(&mut workspace, KeyCode::Enter);
    let filter = find_label_after_draw(&workspace, &mut terminal, "Filter");
    assert_eq!(filter.y, find_label(&normal, "Subjects").y);
    assert_eq!(
        find_label(terminal.backend().buffer(), "Preview"),
        find_label(&normal, "Preview")
    );

    assert!(mouse_at(
        &mut workspace,
        &mut terminal,
        "Filter",
        LEFT_CLICK
    ));
    type_text(&mut workspace, "missing");
    assert!(render(&workspace, 136, 31).contains("No matching categories"));
    press(&mut workspace, KeyCode::Esc);
    assert_eq!(workspace.selected_paper().unwrap().id, selected);
    assert!(workspace.take_discovery_update().is_none());
}

#[test]
fn search_keeps_the_first_result_row_through_resize_apply_and_clear() {
    let mut workspace = Workspace::default();
    let request = browse_galaxies(&mut workspace);
    complete(&mut workspace, request, PAPERS);

    let mut compact = Terminal::new(TestBackend::new(55, 20)).unwrap();
    let title = "Galaxies & their neighbors";
    let first = find_label_after_draw(&workspace, &mut compact, title);
    press(&mut workspace, KeyCode::Char('/'));
    type_text(&mut workspace, "stellar");

    for (width, height) in [(136, 31), (55, 20), (28, 18)] {
        let screen = render(&workspace, width, height);
        assert!(screen.contains("stellar▏"), "{screen}");
    }
    assert_eq!(
        find_label_after_draw(&workspace, &mut compact, title),
        first
    );

    press(&mut workspace, KeyCode::Enter);
    let request = workspace.take_discovery_update().unwrap();
    complete(&mut workspace, request, PAPERS);
    assert_eq!(
        find_label_after_draw(&workspace, &mut compact, title),
        first
    );

    assert!(mouse_at(&mut workspace, &mut compact, "Query", LEFT_CLICK));
    assert!(render(&workspace, 55, 20).contains("stellar▏"));
    press(&mut workspace, KeyCode::Esc);
    assert!(mouse_at(&mut workspace, &mut compact, "Clear", LEFT_CLICK));

    assert!(workspace.take_discovery_update().is_none());
    assert_eq!(
        find_label_after_draw(&workspace, &mut compact, title),
        first
    );

    type_text(&mut workspace, "/empty");
    press(&mut workspace, KeyCode::Enter);
    let request = workspace.take_discovery_update().unwrap();
    complete(&mut workspace, request, EMPTY);
    let empty = find_label_after_draw(&workspace, &mut compact, "No papers found");
    press(&mut workspace, KeyCode::Char('/'));
    assert_eq!(
        find_label_after_draw(&workspace, &mut compact, "No papers found"),
        empty
    );
}

#[test]
fn search_keeps_the_effective_scope_visible_while_the_draft_scrolls() {
    let mut workspace = Workspace::default();
    let request = browse_galaxies(&mut workspace);
    complete(&mut workspace, request, PAPERS);

    press(&mut workspace, KeyCode::Char('/'));
    type_text(
        &mut workspace,
        "a long query about the formation of galaxies with visible tail",
    );
    let short = render(&workspace, 19, 8);
    assert!(short.contains("astro.GA"), "{short}");

    let scoped = render(&workspace, 55, 15);
    assert!(
        scoped.contains("Search") && scoped.matches("Astrophysics of Galaxies").count() == 1,
        "{scoped}"
    );
    assert!(scoped.contains("visible tail"), "{scoped}");

    press(&mut workspace, KeyCode::Esc);
    assert!(workspace.take_discovery_update().is_none());
    press(&mut workspace, KeyCode::Char('g'));
    press(&mut workspace, KeyCode::Char('/'));

    let narrow = render(&workspace, 17, 15);
    assert!(narrow.contains("All subjects  ▏"), "{narrow}");

    let global = render(&workspace, 55, 15);
    assert!(global.contains("Search [All subjects]"), "{global}");
}

#[test]
fn compact_search_shows_one_row_for_cross_listed_favorites() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let settings = library.join("workspace");
    std::fs::create_dir_all(&settings).unwrap();
    std::fs::write(
        settings.join("discover-favorites.json"),
        r#"["cs.LG", "stat.ML"]"#,
    )
    .unwrap();

    let mut workspace = Workspace::with_profile(library, profile.path().join("pdf")).unwrap();
    open_shortcut(&mut workspace);
    press(&mut workspace, KeyCode::Char('v'));
    let favorites = render(&workspace, 58, 18);
    assert_eq!(
        favorites.matches("Machine Learning").count(),
        1,
        "{favorites}"
    );

    press(&mut workspace, KeyCode::Enter);
    let request = workspace.take_discovery_update().unwrap();
    assert_eq!(parameter(&request, "search_query"), "cat:cs.LG");
    complete(&mut workspace, request, PAPERS);

    press(&mut workspace, KeyCode::Char('/'));
    type_text(&mut workspace, "a long query with a visible tail");
    let editing = render(&workspace, 28, 18);
    assert!(editing.contains("Machine Learning"), "{editing}");
    assert!(editing.contains("visible tail"), "{editing}");
}

#[test]
fn abstract_and_reader_shortcuts_fit_at_55_by_13() {
    assert_short_paper_hints(55, 13);
}

#[test]
fn abstract_and_reader_shortcuts_fit_at_50_by_8() {
    assert_short_paper_hints(50, 8);
}

#[test]
fn abstract_and_reader_shortcuts_fit_at_36_by_7() {
    assert_short_paper_hints(36, 7);
}

fn assert_short_paper_hints(width: u16, height: u16) {
    let mut workspace = Workspace::default();
    let request = browse_galaxies(&mut workspace);
    complete(&mut workspace, request, PAPERS);
    let paper_id = workspace.selected_paper().unwrap().id.clone();

    let screen = render(&workspace, width, height);
    let labels = screen_text(&screen);
    assert!(screen.contains("▌ Galaxies & their neighbors"), "{screen}");
    assert!(labels.contains("Subjects"), "{screen}");
    for action in ["Open", "Findings", "Abstract", "Actions"] {
        assert!(labels.contains(action), "{screen}");
    }

    prefix(&mut workspace, 'a');
    assert!(!render(&workspace, width, height).contains("Save to library"));

    press(&mut workspace, KeyCode::Char('b'));
    let abstract_view = render(&workspace, width, height);
    assert!(abstract_view.contains("Abstract"), "{abstract_view}");
    assert!(abstract_view.contains("Esc"), "{abstract_view}");

    press(&mut workspace, KeyCode::Esc);
    assert_eq!(workspace.selected_paper().unwrap().id, paper_id);
    assert!(render(&workspace, width, height).contains("▌ Galaxies & their neighbors"));
}

#[test]
fn browse_opened_with_the_prefix_has_room_for_actions_and_back() {
    let mut workspace = Workspace::default();
    render(&workspace, 121, 25);
    prefix(&mut workspace, 'n');
    press(&mut workspace, KeyCode::Char('/'));
    type_text(&mut workspace, "galaxies");
    press(&mut workspace, KeyCode::Enter);

    let request = workspace.take_discovery_update().unwrap();
    complete(&mut workspace, request, PAPERS);
    let screen = render(&workspace, 121, 25);
    let labels = screen_text(&screen);
    assert!(labels.contains("a Actions"), "{screen}");
    assert!(labels.contains("Esc Back"), "{screen}");
}

#[test]
fn compact_abstract_scrolls_and_returns_to_the_same_result() {
    let mut workspace = Workspace::default();
    let request = browse_galaxies(&mut workspace);
    let opening = "An earlier study of galaxy populations.";
    let body = "A group of neighboring galaxies can trace the local density. ".repeat(12);
    let ending = "Conclusions.";
    let feed = PAPERS.replace(opening, &format!("{opening} {body}{ending}"));
    complete(&mut workspace, request, &feed);
    press(&mut workspace, KeyCode::Down);
    let selected = workspace.selected_paper().unwrap().id.clone();

    let papers = render(&workspace, 55, 15);
    assert!(screen_text(&papers).contains("b Abstract"), "{papers}");
    assert!(
        papers.contains("▌ Historical survey of galaxies"),
        "{papers}"
    );

    press(&mut workspace, KeyCode::Char('b'));
    let preview = render(&workspace, 55, 15);
    let heading = preview
        .lines()
        .position(|line| line.contains("Abstract"))
        .unwrap();
    let title = preview
        .lines()
        .position(|line| line.contains("Historical survey of galaxies"))
        .unwrap();
    assert_eq!(title, heading + 2, "{preview}");
    assert!(preview.contains(opening), "{preview}");
    assert!(!preview.contains(ending), "{preview}");
    assert!(screen_text(&preview).contains("Esc Papers"), "{preview}");

    press(&mut workspace, KeyCode::Tab);
    press(&mut workspace, KeyCode::Enter);
    press(&mut workspace, KeyCode::Char('q'));
    for _ in 0..25 {
        press(&mut workspace, KeyCode::Down);
        render(&workspace, 55, 15);
    }

    let tail = render(&workspace, 55, 15);
    assert!(tail.contains(ending), "{tail}");
    assert!(!tail.contains(opening), "{tail}");

    let screen = Rect::new(0, 0, 55, 15);
    let body = Position::new(5, title as u16 + 2);
    for _ in 0..3 {
        assert!(send_mouse(
            &mut workspace,
            screen,
            body,
            MouseEventKind::ScrollDown
        ));
    }
    assert!(send_mouse(
        &mut workspace,
        screen,
        body,
        MouseEventKind::ScrollUp
    ));

    let reversed = render(&workspace, screen.width, screen.height);
    assert!(!reversed.contains(ending), "{reversed}");
    assert_eq!(workspace.selected_paper().unwrap().id, selected);

    press(&mut workspace, KeyCode::Esc);
    let papers = render(&workspace, 55, 15);
    assert!(papers.contains("(2/2)"), "{papers}");
    assert!(
        papers.contains("▌ Historical survey of galaxies"),
        "{papers}"
    );
    assert!(!papers.contains(ending), "{papers}");
    assert_eq!(workspace.selected_paper().unwrap().id, selected);
}

#[test]
fn expanded_abstract_page_keys_scroll_wrapped_text_without_changing_papers() {
    const SECTION_COUNT: usize = 160;
    for (width, height) in [(130, 35), (55, 15)] {
        let mut workspace = Workspace::default();
        let request = browse_galaxies(&mut workspace);
        let opening = "An earlier study of galaxy populations.";
        let ending = "Conclusions.";
        let body = (1..=SECTION_COUNT)
            .map(|section| format!("Survey {section} traces the density of neighboring galaxies. "))
            .collect::<String>();
        let feed = PAPERS.replace(opening, &format!("{opening} {body}{ending}"));
        complete(&mut workspace, request, &feed);

        press(&mut workspace, KeyCode::Down);
        let selected = workspace.selected_paper().unwrap().id.clone();
        press(&mut workspace, KeyCode::Char('b'));
        let first = render(&workspace, width, height);
        assert!(first.contains(opening), "{first}");

        press(&mut workspace, KeyCode::PageDown);
        let second = render(&workspace, width, height);
        assert!(!second.contains(opening), "{second}");
        press(&mut workspace, KeyCode::PageDown);
        assert_ne!(render(&workspace, width, height), second);

        press(&mut workspace, KeyCode::PageUp);
        assert_eq!(render(&workspace, width, height), second);
        press(&mut workspace, KeyCode::PageUp);
        assert_eq!(render(&workspace, width, height), first);
        press(&mut workspace, KeyCode::PageUp);
        assert_eq!(render(&workspace, width, height), first);

        let mut last = first;
        for _ in 0..SECTION_COUNT {
            if last.contains(ending) {
                break;
            }
            press(&mut workspace, KeyCode::PageDown);
            last = render(&workspace, width, height);
        }
        assert!(last.contains(ending), "{last}");
        press(&mut workspace, KeyCode::PageDown);
        assert_eq!(render(&workspace, width, height), last);

        press(&mut workspace, KeyCode::Esc);
        let papers = render(&workspace, width, height);
        assert!(
            papers.contains("▌ Historical survey of galaxies"),
            "{papers}"
        );
        assert_eq!(workspace.selected_paper().unwrap().id, selected);
    }
}

fn open_from_navigation(workspace: &mut Workspace) {
    press(workspace, KeyCode::Down);
    press(workspace, KeyCode::Down);
    press(workspace, KeyCode::Down);
    press(workspace, KeyCode::Enter);
}

fn reopen_sidebar_browse(workspace: &mut Workspace, width: u16, height: u16) {
    prefix(workspace, 'r');
    render(workspace, width, height);
    press(workspace, KeyCode::Home);
    open_from_navigation(workspace);
}

fn open_shortcut(workspace: &mut Workspace) {
    let key = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL);
    assert_eq!(workspace.handle_key(key), ControlFlow::Continue(()));
}

fn browse_galaxies(workspace: &mut Workspace) -> Request {
    focus_galaxies(workspace);
    press(workspace, KeyCode::Enter);

    workspace.take_discovery_update().unwrap()
}

fn focus_galaxies(workspace: &mut Workspace) {
    open_from_navigation(workspace);
    press(workspace, KeyCode::Char('g'));
    workspace.take_discovery_update();
    press(workspace, KeyCode::Tab);

    // Close the default Computer Science branch before visiting Physics.
    press(workspace, KeyCode::Left);
    press(workspace, KeyCode::Left);

    // Physics precedes Psychology, Social Science Disciplines and Veterinary Medicine.
    press(workspace, KeyCode::End);
    for _ in 0..3 {
        press(workspace, KeyCode::Up);
    }
    press(workspace, KeyCode::Right);

    // Astronomy and Astrophysics is the fourth branch, Galaxies its first child.
    for _ in 0..4 {
        press(workspace, KeyCode::Down);
    }
    press(workspace, KeyCode::Right);
    press(workspace, KeyCode::Down);
}

fn expand_computer_science(workspace: &mut Workspace) {
    press(workspace, KeyCode::Home);
    // Computer Science is the seventh alphabetical field.
    for _ in 0..6 {
        press(workspace, KeyCode::Down);
    }
    press(workspace, KeyCode::Right);
}

fn filter_subjects(workspace: &mut Workspace, filter: &str) {
    press(workspace, KeyCode::Char('f'));
    let clear = KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL);
    let _ = workspace.handle_key(clear);
    type_text(workspace, filter);
    press(workspace, KeyCode::Enter);
}

fn parameter(request: &Request, name: &str) -> String {
    Search::new(request.query.as_ref().unwrap())
        .unwrap()
        .parameters()
        .into_iter()
        .find(|(key, _)| *key == name)
        .unwrap()
        .1
}

fn complete(workspace: &mut Workspace, request: Request, fixture: &str) {
    workspace.finish_discovery(Completion {
        generation: request.generation,
        result: parse_feed(fixture)
            .map(FeedResults::Papers)
            .map_err(|error| DiscoveryError::Failed(error.to_string())),
    });
}

fn type_text(workspace: &mut Workspace, text: &str) {
    for character in text.chars() {
        press(workspace, KeyCode::Char(character));
    }
}

fn press(workspace: &mut Workspace, key: KeyCode) {
    let flow = workspace.handle_key(KeyEvent::new(key, KeyModifiers::NONE));
    assert_eq!(flow, ControlFlow::Continue(()));
}

fn prefix(workspace: &mut Workspace, action: char) {
    let key = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL);
    assert_eq!(workspace.handle_key(key), ControlFlow::Continue(()));
    press(workspace, KeyCode::Char(action));
}

fn retry_is_first_in_footer(screen: &str) -> bool {
    screen.lines().any(|line| {
        line.trim_matches('"')
            .split_whitespace()
            .take(2)
            .eq(["r", "Retry"])
    })
}

fn screen_text(screen: &str) -> String {
    screen
        .lines()
        .flat_map(|line| line.trim_matches('"').split_whitespace())
        .collect::<Vec<_>>()
        .join(" ")
}

fn render(workspace: &Workspace, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| workspace.draw(frame)).unwrap();

    terminal
        .backend()
        .to_string()
        .replace('󰓎', "★")
        .replace('󰓒', "☆")
        .replace('', "✦")
}

#[test]
fn browse_title_is_bold_only_while_the_page_has_focus() {
    let mut workspace = Workspace::default();
    open_from_navigation(&mut workspace);

    press(&mut workspace, KeyCode::Char('/'));
    type_text(&mut workspace, "figures");
    press(&mut workspace, KeyCode::Enter);

    let mut terminal = Terminal::new(TestBackend::new(141, 35)).unwrap();
    let title = find_label_after_draw(&workspace, &mut terminal, "Browse");
    let buffer = terminal.backend().buffer();
    let focused = &buffer[title];
    assert_eq!(focused.fg, theme::ACCENT);
    assert!(focused.modifier.contains(Modifier::BOLD));

    for label in ["Query", "figures", "Clear"] {
        let position = find_label(buffer, label);
        assert!(
            !buffer[position].modifier.contains(Modifier::BOLD),
            "{label}"
        );
    }

    prefix(&mut workspace, 'h');
    terminal.draw(|frame| workspace.draw(frame)).unwrap();

    let unfocused = &terminal.backend().buffer()[title];
    assert_eq!(unfocused.symbol(), "B");
    assert_eq!(unfocused.fg, theme::ACCENT);
    assert!(!unfocused.modifier.contains(Modifier::BOLD));
}

#[test]
fn wide_browse_fills_the_content_area_beside_the_sidebar() {
    let profile = tempfile::tempdir().unwrap();
    let cache = profile.path().join("pdf");
    std::fs::create_dir(&cache).unwrap();
    std::fs::write(cache.join("2501.01234v3.pdf"), PDF).unwrap();

    let mut workspace = Workspace::with_profile(profile.path().join("library"), cache).unwrap();
    let request = browse_galaxies(&mut workspace);
    let mut terminal = Terminal::new(TestBackend::new(160, 44)).unwrap();
    let loading_sort = find_label_after_draw(&workspace, &mut terminal, "Recent");
    let loading_date = find_label(terminal.backend().buffer(), "Any date");

    complete(&mut workspace, request, PAPERS);
    wait_for_thumbnail(&mut workspace, 160, 44);
    terminal.draw(|frame| workspace.draw(frame)).unwrap();

    let buffer = terminal.backend().buffer();
    let sidebar = find_label(buffer, "Saved papers");
    let browse = find_heading(buffer, "Browse", &["", "⚲"]);
    let subjects = find_heading(buffer, "Subjects", &[""]);
    let count = find_label(buffer, "(1/2)");
    let sort = find_label(buffer, "Recent");
    let date = find_label(buffer, "Any date");
    let preview = find_heading(buffer, "Preview", &[""]);
    let all = find_label(buffer, "All");
    let favorites = find_label(buffer, "Favorites");
    let open = find_label(buffer, "Open");

    assert_eq!(buffer[all].fg, theme::TEXT);
    assert_ne!(buffer[all].bg, theme::CANVAS);
    assert_eq!(buffer[(all.x - 1, all.y)].bg, buffer[all].bg);
    assert!(buffer[all].modifier.contains(Modifier::BOLD));
    assert!(!buffer[all].modifier.contains(Modifier::UNDERLINED));
    assert_eq!(buffer[favorites].bg, theme::CANVAS);
    assert!(!buffer[favorites].modifier.contains(Modifier::UNDERLINED));
    assert_eq!(buffer[open].fg, theme::ON_PRIMARY_ACTION);
    assert_eq!(buffer[open].bg, theme::PRIMARY_ACTION);

    assert!(sidebar.x < subjects.x);
    assert_eq!(browse.x, subjects.x);
    assert_eq!(browse.y, buffer.area.y + 2);
    assert_eq!(sort.y, browse.y + 2);
    assert_eq!(sort.y, date.y);
    assert!(sort.x < date.x);
    assert_eq!(sort, loading_sort);
    assert_eq!(date, loading_date);
    assert_eq!(subjects.y, sort.y + 2);
    let border = Position::new(browse.x - 1 - theme::PANEL_PADDING, buffer.area.y);
    assert_eq!(buffer[border].symbol(), "┌");
    assert_eq!(buffer[border].fg, theme::ACCENT);
    assert_eq!(buffer[(browse.x, browse.y - 1)].symbol(), " ");
    assert_eq!(buffer[(browse.x - 1, browse.y)].symbol(), " ");
    let scope = find_label(buffer, "Astrophysics of Galaxies");
    let first_paper = find_label(buffer, "Galaxies & their neighbors");
    let first_category = find_label(buffer, "▸ ☆  ");
    assert_eq!(subjects.y, scope.y);
    assert_eq!(count.y, scope.y);
    assert_eq!(count.x + "(1/2)".len() as u16, preview.x - 3);
    assert_eq!(subjects.y, preview.y);
    assert_eq!(first_category.y, first_paper.y);
    assert_eq!(
        terminal.backend().to_string().matches("Subjects").count(),
        1
    );
    let papers = find_heading(buffer, "Astrophysics of Galaxies", &[""]);
    for (heading, label, color) in [
        (browse, "Browse", theme::ACCENT),
        (subjects, "Subjects", theme::TEXT),
        (papers, "Astrophysics of Galaxies", theme::TEXT),
        (preview, "Preview", theme::TEXT),
    ] {
        assert_eq!(buffer[heading].fg, color, "{label} icon");
        assert_eq!(buffer[find_label(buffer, label)].fg, color, "{label}");
    }

    assert!(subjects.x < papers.x && papers.x < preview.x);
    assert!(preview.x > buffer.area.width / 2);

    // One blank row separates the full-height cover from the paper title.
    let cover_rows = 15;
    let title_row = preview.y + 2 + cover_rows + 1;
    let title = (preview.x..buffer.area.right())
        .map(|x| buffer[(x, title_row)].symbol())
        .collect::<String>();
    assert!(title.starts_with("Galaxies & their neighbors"), "{title}");

    assert_eq!(buffer[preview].bg, theme::BACKGROUND);
    assert_eq!(buffer[(preview.x, preview.y + 1)].symbol(), " ");
    for gutter in [papers.x - 1, preview.x - 2] {
        for y in subjects.y..=title_row {
            assert_eq!(buffer[(gutter, y)].symbol(), " ");
        }
    }
    assert_eq!(buffer[subjects].bg, theme::BACKGROUND);
    assert_eq!(buffer[papers].bg, theme::BACKGROUND);

    prefix(&mut workspace, 'r');
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    let buffer = terminal.backend().buffer();
    assert_eq!(buffer[border].fg, theme::DIVIDER);
    let paper_id = workspace.selected_paper().unwrap().id.clone();
    let top_edge = Position::new(papers.x, border.y);
    assert!(send_mouse(
        &mut workspace,
        buffer.area,
        top_edge,
        LEFT_CLICK
    ));
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    assert_eq!(terminal.backend().buffer()[border].fg, theme::ACCENT);
    assert_eq!(workspace.selected_paper().unwrap().id, paper_id);
}

#[test]
fn narrow_browse_keeps_scope_count_and_both_controls_clickable() {
    let mut workspace = Workspace::default();
    let request = browse_galaxies(&mut workspace);
    let mut terminal = Terminal::new(TestBackend::new(39, 19)).unwrap();
    let loading_sort = find_label_after_draw(&workspace, &mut terminal, "Recent");
    let loading_date = find_label(terminal.backend().buffer(), "Any date");

    complete_numbered_results(&mut workspace, request, 25, 10);
    let count = find_label_after_draw(&workspace, &mut terminal, "(1/25)");
    let buffer = terminal.backend().buffer();
    let sort = find_label(buffer, "Recent");
    let date = find_label(buffer, "Any date");
    assert!(count.y > sort.y);
    assert_eq!(sort.y, date.y);
    assert_eq!(sort, loading_sort);
    assert_eq!(date, loading_date);

    assert!(mouse_at(
        &mut workspace,
        &mut terminal,
        "Recent",
        LEFT_CLICK
    ));
    let popular = workspace.take_discovery_update().unwrap();
    assert!(mouse_at(
        &mut workspace,
        &mut terminal,
        "Any date",
        LEFT_CLICK
    ));
    let week = workspace.take_discovery_update().unwrap();
    assert!(week.generation > popular.generation);
    assert!(parameter(&week, "search_query").contains("submittedDate"));
}

#[test]
fn narrow_browse_keeps_subjects_visible_and_clickable_while_papers_load() {
    let profile = tempfile::tempdir().unwrap();
    let mut workspace =
        Workspace::with_profile(profile.path().join("library"), profile.path().join("pdf"))
            .unwrap();
    let request = browse_galaxies(&mut workspace);
    let mut terminal = Terminal::new(TestBackend::new(20, 12)).unwrap();

    find_label_after_draw(&workspace, &mut terminal, "Loading papers…");
    assert!(mouse_at(
        &mut workspace,
        &mut terminal,
        "Subjects",
        LEFT_CLICK
    ));
    find_label_after_draw(&workspace, &mut terminal, "Subjects");
    assert!(mouse_at(
        &mut workspace,
        &mut terminal,
        "Papers",
        LEFT_CLICK
    ));
    find_label_after_draw(&workspace, &mut terminal, "Loading papers…");

    complete(&mut workspace, request, PAPERS);
    find_label_after_draw(&workspace, &mut terminal, "Subjects");
    find_label(terminal.backend().buffer(), "(1/2)");
}

#[test]
fn choosing_a_subject_keeps_the_tree_in_place_while_papers_load_and_finish() {
    for (width, height, split, aligns_headings) in [
        (160, 44, true, true),
        (80, 28, true, false),
        (61, 23, false, false),
    ] {
        let outcomes = [
            (
                Ok(FeedResults::Papers(parse_feed(PAPERS).unwrap())),
                "Galaxies & their neighbors",
            ),
            (
                Ok(FeedResults::Announcements(parse_feed(PAPERS).unwrap())),
                "Galaxies & their neighbors",
            ),
            (Ok(FeedResults::Papers(Vec::new())), "No papers found"),
            (Err("Offline fixture".into()), "Could not load papers"),
        ];

        for (result, message) in outcomes {
            let profile = tempfile::tempdir().unwrap();
            let mut workspace =
                Workspace::with_profile(profile.path().join("library"), profile.path().join("pdf"))
                    .unwrap();
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            open_shortcut(&mut workspace);
            expand_computer_science(&mut workspace);
            press(&mut workspace, KeyCode::Down);

            let tree_positions = |terminal: &Terminal<TestBackend>| {
                let buffer = terminal.backend().buffer();
                [
                    find_label(buffer, "Subjects"),
                    find_label(buffer, "▾ ☆   Computer Science"),
                    find_label(buffer, "cs.AI"),
                ]
            };

            terminal.draw(|frame| workspace.draw(frame)).unwrap();
            let before = tree_positions(&terminal);
            assert!(mouse_at(
                &mut workspace,
                &mut terminal,
                "Artificial",
                LEFT_CLICK
            ));
            let request = workspace.take_discovery_update().unwrap();
            find_label_after_draw(&workspace, &mut terminal, "Loading papers…");
            if !split {
                press(&mut workspace, KeyCode::Tab);
                terminal.draw(|frame| workspace.draw(frame)).unwrap();
            }
            let loading = tree_positions(&terminal);
            assert_eq!(terminal.backend().buffer()[loading[0]].fg, theme::TEXT);

            let loaded_papers = matches!(
                &result,
                Ok(FeedResults::Papers(papers) | FeedResults::Announcements(papers))
                    if !papers.is_empty()
            );
            workspace.finish_discovery(Completion {
                generation: request.generation,
                result,
            });
            if !split {
                press(&mut workspace, KeyCode::Tab);
            }
            find_label_after_draw(&workspace, &mut terminal, message);
            if aligns_headings {
                let buffer = terminal.backend().buffer();
                assert_eq!(
                    find_label(buffer, "Artificial Intelligence").y,
                    loading[0].y
                );
                if loaded_papers {
                    assert_eq!(find_label(buffer, "Preview").y, loading[0].y);
                }
            }
            if !split {
                press(&mut workspace, KeyCode::Tab);
                terminal.draw(|frame| workspace.draw(frame)).unwrap();
            }

            assert_eq!(before, loading, "{width}x{height}, loading");
            assert_eq!(
                loading,
                tree_positions(&terminal),
                "{width}x{height}, {message}"
            );
        }
    }
}

#[test]
fn aligned_browse_headings_keep_their_spacer_when_details_just_fit() {
    let mut workspace = Workspace::default();
    let request = browse_galaxies(&mut workspace);
    workspace.finish_discovery(Completion {
        generation: request.generation,
        result: Ok(FeedResults::Announcements(parse_feed(PAPERS).unwrap())),
    });

    for height in [25, 26, 27, 28] {
        let mut terminal = Terminal::new(TestBackend::new(160, height)).unwrap();
        let preview = find_label_after_draw(&workspace, &mut terminal, "Preview");
        let buffer = terminal.backend().buffer();
        let subjects = find_label(buffer, "Subjects");
        let favorites = find_label(buffer, "Favorites");
        let scope = find_label(buffer, "Astrophysics of Galaxies");
        let paper = find_label(buffer, "Galaxies & their neighbors");

        assert_eq!(preview.y, subjects.y);
        assert_eq!(scope.y, subjects.y);
        assert_eq!(favorites.y + 2, subjects.y);
        assert_eq!(paper.y, subjects.y + 2, "160 by {height}");
        assert_eq!(buffer[(paper.x, paper.y - 1)].symbol(), " ");
    }

    let mut tight = Terminal::new(TestBackend::new(127, 27)).unwrap();
    let source = find_label_after_draw(&workspace, &mut tight, "arXiv daily announcements");
    let subjects = find_label(tight.backend().buffer(), "Subjects");
    assert_eq!(source.y, subjects.y);
}

#[test]
fn browse_subject_drag_and_prefix_share_limits_across_terminal_sizes() {
    let mut workspace = Workspace::default();
    let request = browse_galaxies(&mut workspace);
    complete(&mut workspace, request, PAPERS);

    let mut wide = Terminal::new(TestBackend::new(160, 40)).unwrap();
    let handle = |workspace: &Workspace, terminal: &mut Terminal<TestBackend>| {
        terminal.draw(|frame| workspace.draw(frame)).unwrap();
        let buffer = terminal.backend().buffer();
        let subjects = find_heading(buffer, "Subjects", &[""]);
        let x = (subjects.x..buffer.area.right())
            .find(|&x| buffer[(x, subjects.y)].symbol() == "│")
            .unwrap();
        Position::new(x, subjects.y)
    };

    let initial = handle(&workspace, &mut wide);
    let screen = wide.backend().buffer().area;
    let divider = wide.backend().buffer()[initial].clone();

    send_mouse(&mut workspace, screen, initial, MouseEventKind::Moved);
    assert_eq!(handle(&workspace, &mut wide), initial);
    assert_eq!(wide.backend().buffer()[initial], divider);

    let drag = MouseEventKind::Drag(MouseButton::Left);
    let release = MouseEventKind::Up(MouseButton::Left);
    let wider = Position::new(initial.x + 10, initial.y);
    assert!(send_mouse(&mut workspace, screen, initial, LEFT_CLICK));
    assert!(send_mouse(&mut workspace, screen, wider, drag));
    assert_eq!(handle(&workspace, &mut wide), wider);
    assert_eq!(wide.backend().buffer()[wider], divider);
    assert!(send_mouse(&mut workspace, screen, wider, release));
    assert!(wide.backend().to_string().contains("Preview"));

    prefix(&mut workspace, 'H');
    assert_eq!(handle(&workspace, &mut wide), initial);
    prefix(&mut workspace, 'L');
    assert_eq!(handle(&workspace, &mut wide), wider);

    let right = Position::new(screen.right() - 1, wider.y);
    assert!(send_mouse(&mut workspace, screen, wider, LEFT_CLICK));
    assert!(send_mouse(&mut workspace, screen, right, release));
    let maximum = handle(&workspace, &mut wide);
    assert!(maximum.x > wider.x);
    assert!(
        wide.backend()
            .to_string()
            .contains("Galaxies & their neighbors")
    );

    let mut narrow = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let clamped = handle(&workspace, &mut narrow);
    assert!(clamped.x < maximum.x);
    assert!(
        narrow
            .backend()
            .to_string()
            .contains("Galaxies & their neighbors")
    );

    let compact = render(&workspace, 58, 18);
    assert!(!compact.contains("Favorites"));
    assert!(compact.contains("Galaxies & their neighbors"));
    assert_eq!(handle(&workspace, &mut wide), maximum);

    let left = Position::new(0, maximum.y);
    assert!(send_mouse(&mut workspace, screen, maximum, LEFT_CLICK));
    assert!(send_mouse(&mut workspace, screen, left, release));
    assert_eq!(handle(&workspace, &mut wide), initial);
}

#[test]
fn browse_resize_moves_the_sidebar_when_the_subject_split_is_hidden() {
    let mut workspace = Workspace::default();
    let request = browse_galaxies(&mut workspace);
    complete(&mut workspace, request, PAPERS);

    let mut terminal = Terminal::new(TestBackend::new(100, 28)).unwrap();
    let initial = find_label_after_draw(&workspace, &mut terminal, "Browse");
    prefix(&mut workspace, 'h');
    prefix(&mut workspace, 'L');
    prefix(&mut workspace, 'l');

    let narrow = find_label_after_draw(&workspace, &mut terminal, "Browse");
    assert!(narrow.x > initial.x);
    assert!(!terminal.backend().to_string().contains("Favorites"));

    prefix(&mut workspace, 'H');
    let restored = find_label_after_draw(&workspace, &mut terminal, "Browse");
    assert_eq!(restored, initial);
    assert!(terminal.backend().to_string().contains("Favorites"));
}

#[test]
fn browse_split_uses_content_width_and_height_after_sidebar_and_status() {
    let mut workspace = Workspace::default();
    let request = browse_galaxies(&mut workspace);
    complete(&mut workspace, request, PAPERS);

    for (width, height, has_sidebar, has_split) in [
        (55, 24, false, false),
        (80, 24, false, true),
        (96, 8, false, false),
        (100, 24, true, true),
        (180, 24, true, true),
    ] {
        let screen = render(&workspace, width, height);
        assert_eq!(screen.contains("Saved papers"), has_sidebar, "{screen}");
        let shows_both_panes = screen.contains("Subjects") && screen.contains("Favorites");
        assert_eq!(shows_both_panes, has_split, "{screen}");
        assert!(screen.contains("Galaxies & their neighbors"), "{screen}");
    }

    let mut terminal = Terminal::new(TestBackend::new(55, 15)).unwrap();
    assert!(mouse_at(
        &mut workspace,
        &mut terminal,
        "Subjects",
        LEFT_CLICK
    ));

    let subjects = render(&workspace, 55, 15);
    assert!(subjects.contains("Astrophysics of Galaxies"), "{subjects}");
    assert!(
        !subjects.contains("Galaxies & their neighbors"),
        "{subjects}"
    );

    assert!(mouse_at(
        &mut workspace,
        &mut terminal,
        "Papers",
        LEFT_CLICK
    ));
    let papers = render(&workspace, 55, 15);
    assert!(papers.contains("▌ Galaxies & their neighbors"), "{papers}");
}

#[test]
fn picker_vim_movement_matches_arrows_and_restores_paper_focus() {
    let mut workspace = Workspace::default();
    let request = browse_galaxies(&mut workspace);
    complete(&mut workspace, request, PAPERS);

    let first = workspace.selected_paper().unwrap().id.clone();
    press(&mut workspace, KeyCode::Char('j'));
    let second = workspace.selected_paper().unwrap().id.clone();
    assert_ne!(first, second);

    press(&mut workspace, KeyCode::Char('k'));
    assert_eq!(workspace.selected_paper().unwrap().id, first);

    press(&mut workspace, KeyCode::Tab);
    press(&mut workspace, KeyCode::Char('k'));
    let categories = render(&workspace, 55, 15);
    assert!(
        categories.contains("Astronomy and Astrophysics"),
        "{categories}"
    );

    press(&mut workspace, KeyCode::BackTab);
    let papers = render(&workspace, 55, 15);
    assert!(papers.contains("(1/2)"), "{papers}");
}

#[test]
fn vim_category_keys_expand_branches_and_return_to_the_parent() {
    let mut workspace = Workspace::default();
    open_shortcut(&mut workspace);

    let collapsed = render(&workspace, 55, 15);
    assert!(collapsed.contains("▸ ☆   Agriculture"), "{collapsed}");
    press(&mut workspace, KeyCode::Char('l'));
    press(&mut workspace, KeyCode::Char('j'));
    let child = render(&workspace, 55, 15);
    assert!(child.contains("bio.ACS"), "{child}");

    press(&mut workspace, KeyCode::Char('h'));
    press(&mut workspace, KeyCode::Char('h'));
    assert_eq!(render(&workspace, 55, 15), collapsed);
}

#[test]
fn category_focus_uses_shading_and_one_expansion_marker() {
    let mut workspace = Workspace::default();
    open_shortcut(&mut workspace);

    for (width, height) in [(110, 28), (55, 15)] {
        let screen = render(&workspace, width, height);
        assert!(screen.contains("▸ ☆   Agriculture"), "{screen}");
        assert!(!screen.contains("› ▸"), "{screen}");
        assert!(!screen.contains("▸ Agriculture"), "{screen}");
    }

    press(&mut workspace, KeyCode::Right);
    let mut terminal = Terminal::new(TestBackend::new(110, 28)).unwrap();
    terminal.draw(|frame| workspace.draw(frame)).unwrap();

    let buffer = terminal.backend().buffer();
    let branch = find_label(buffer, "▾ ☆   Agriculture");
    assert_eq!(buffer[branch].bg, theme::SELECTION);
    assert!(buffer[branch].modifier.contains(Modifier::BOLD));
}

#[test]
fn field_rows_align_and_keep_disclosure_star_and_name_independent() {
    for (width, height) in [(141, 35), (58, 18)] {
        let mut workspace = Workspace::default();
        open_shortcut(&mut workspace);
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let first = find_label_after_draw(&workspace, &mut terminal, "▸ ☆   Agriculture");
        let second = find_label(terminal.backend().buffer(), "▸ ☆   Arts & Humanities");
        assert_eq!(second.x, first.x);
        assert_eq!(second.y, first.y + 1);

        assert!(mouse_at(
            &mut workspace,
            &mut terminal,
            "▸ ☆   Agriculture",
            LEFT_CLICK
        ));
        let branch = find_label_after_draw(&workspace, &mut terminal, "▾ ☆   Agriculture");
        let child = find_label(terminal.backend().buffer(), "☆   bio.ACS");
        assert_eq!(child.y, branch.y + 1);

        assert!(mouse_at(
            &mut workspace,
            &mut terminal,
            "☆   Agriculture",
            LEFT_CLICK
        ));
        assert!(workspace.take_discovery_update().is_none());
        assert!(workspace.take_inbox_request().is_none());
        assert!(render(&workspace, width, height).contains("▾ ★   Agriculture"));

        assert!(mouse_at(
            &mut workspace,
            &mut terminal,
            "Agriculture",
            LEFT_CLICK
        ));
        let query = workspace.take_discovery_update().unwrap().query.unwrap();
        assert_eq!(
            query.route(),
            Route::OpenAlex(Some(OpenAlexFilter::Field("11")))
        );
    }
}

#[test]
fn long_fields_show_the_complete_name_before_the_last_root() {
    for (width, height) in [(141, 35), (58, 18)] {
        let mut workspace = Workspace::default();
        open_shortcut(&mut workspace);
        press(&mut workspace, KeyCode::End);
        let screen = render(&workspace, width, height);
        for label in [
            "Pharmacology,",
            "Toxicology",
            "Pharmaceutics",
            "Veterinary Medicine",
        ] {
            assert!(screen.contains(label), "{screen}");
        }
    }
}

#[test]
fn expanded_field_ends_immediately_before_the_next_field() {
    let mut workspace = Workspace::default();
    open_shortcut(&mut workspace);
    let mut terminal = Terminal::new(TestBackend::new(58, 36)).unwrap();
    assert!(mouse_at(
        &mut workspace,
        &mut terminal,
        "▸ ☆   Dentistry",
        LEFT_CLICK
    ));

    let last = find_label_after_draw(&workspace, &mut terminal, "dent.PER");
    let next = find_label(terminal.backend().buffer(), "▸ ☆   Earth");
    assert_eq!(next.y, last.y + 1);
}

#[test]
fn subjects_background_fills_the_list_through_its_last_visible_row() {
    for (width, height, list_width) in [(132, 56, 29), (61, 42, 55)] {
        let mut workspace = Workspace::default();
        open_shortcut(&mut workspace);
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let first = find_label_after_draw(&workspace, &mut terminal, "▸ ☆   Agriculture");
        let buffer = terminal.backend().buffer();
        let last = find_label(buffer, "▸ ☆   Veterinary");
        let footer = find_label(buffer, "Enter  Choose");
        assert!(last.y + 1 < footer.y);

        let scrollbar_column = first.x + list_width - 1;
        for y in first.y..footer.y {
            for x in first.x..first.x + list_width {
                let expected = if y == first.y && x < scrollbar_column {
                    theme::SELECTION
                } else {
                    theme::CANVAS
                };
                assert_eq!(
                    buffer[(x, y)].bg,
                    expected,
                    "{width} by {height}, ({x}, {y})"
                );
            }
        }

        let empty = Position::new(first.x, footer.y - 2);
        assert_eq!(buffer[empty].symbol(), " ");
        assert_blank_click_in_active_pane(&mut workspace, buffer, empty, width == 132);
    }
}

#[test]
fn subject_labels_keep_their_wrap_when_the_scrollbar_appears() {
    for (width, height, label_edge) in [(132, 49, 49), (46, 42, 42)] {
        let mut workspace = Workspace::default();
        open_shortcut(&mut workspace);
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let label_rows = |buffer: &Buffer| {
            let label = find_label(buffer, "Agriculture");
            let rows = (label.y..label.y + 3)
                .map(|row| {
                    (label.x..label_edge)
                        .map(|column| buffer[(column, row)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>();
            (label, rows)
        };

        terminal.draw(|frame| workspace.draw(frame)).unwrap();
        let before = label_rows(terminal.backend().buffer());
        assert!(!terminal.backend().to_string().contains(['▐', '▕']));
        assert!(mouse_at(
            &mut workspace,
            &mut terminal,
            "▸ ☆   Computer Science",
            LEFT_CLICK
        ));

        let _ = find_label_after_draw(&workspace, &mut terminal, "cs.AI");
        let after = label_rows(terminal.backend().buffer());
        assert!(terminal.backend().to_string().contains(['▐', '▕']));
        assert_eq!(before, after, "{width} by {height}");

        assert!(mouse_at(
            &mut workspace,
            &mut terminal,
            "▾ ☆   Computer Science",
            LEFT_CLICK
        ));
        terminal.draw(|frame| workspace.draw(frame)).unwrap();
        assert_eq!(label_rows(terminal.backend().buffer()), before);
        assert!(!terminal.backend().to_string().contains(['▐', '▕']));
    }
}

#[test]
fn long_subject_caps_the_name_and_keeps_the_full_code_clickable() {
    let mut workspace = Workspace::default();
    focus_galaxies(&mut workspace);
    press(&mut workspace, KeyCode::Down);

    let mut terminal = Terminal::new(TestBackend::new(120, 28)).unwrap();
    // Reveal the next row as well as the clipped title above it.
    press(&mut workspace, KeyCode::Down);
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    press(&mut workspace, KeyCode::Up);
    let code = find_label_after_draw(&workspace, &mut terminal, "astro.CO");
    let buffer = terminal.backend().buffer();
    let next = find_label(buffer, "astro.EP");
    assert_eq!(next.y, code.y + 3);

    let last = (code.x..buffer.area.right())
        .map(|x| Position::new(x, next.y - 1))
        .find(|point| buffer[*point].symbol() == "…")
        .expect("the second line ends with an ellipsis");
    assert_eq!(buffer[last].bg, theme::SELECTION);
    assert!(send_mouse(&mut workspace, buffer.area, last, LEFT_CLICK));

    let request = workspace.take_discovery_update().unwrap();
    assert_eq!(parameter(&request, "search_query"), "cat:astro-ph.CO");
}

#[test]
fn wrapped_subject_continuation_aligns_and_clicks_the_same_subject() {
    let mut workspace = Workspace::default();
    open_shortcut(&mut workspace);
    expand_computer_science(&mut workspace);

    let mut terminal = Terminal::new(TestBackend::new(110, 28)).unwrap();
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    let buffer = terminal.backend().buffer();
    let first_line = find_label(buffer, "Artificial");
    let continuation = find_label(buffer, "Intelligence");

    assert_eq!(continuation.y, first_line.y + 1);
    assert_eq!(continuation.x, first_line.x);
    let clicked = send_mouse(&mut workspace, buffer.area, continuation, LEFT_CLICK);
    assert!(clicked);

    let request = workspace.take_discovery_update().unwrap();
    assert_eq!(parameter(&request, "search_query"), "cat:cs.AI");

    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    let buffer = terminal.backend().buffer();
    assert_eq!(buffer[continuation].fg, theme::REFERENCE_TEXT);
    assert_eq!(buffer[continuation].bg, theme::CANVAS);

    press(&mut workspace, KeyCode::Tab);
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    let buffer = terminal.backend().buffer();
    assert_eq!(buffer[first_line].bg, theme::SELECTION);
    assert_eq!(buffer[continuation].bg, theme::SELECTION);
}

#[test]
fn discover_leaves_a_blank_row_after_standalone_headings() {
    let mut workspace = Workspace::default();
    let request = browse_galaxies(&mut workspace);
    complete(&mut workspace, request, PAPERS);

    let mut wide = Terminal::new(TestBackend::new(110, 24)).unwrap();
    wide.draw(|frame| workspace.draw(frame)).unwrap();
    let buffer = wide.backend().buffer();
    let categories = find_label(buffer, "Subjects");
    let favorites = find_label(buffer, "Favorites");
    let feed = find_label(buffer, "Recent");
    assert_eq!(favorites.y, categories.y + 2);
    let scope = find_label(buffer, "Astrophysics of Galaxies");
    assert_eq!(scope.y, feed.y + 2);

    let mut compact = Terminal::new(TestBackend::new(39, 19)).unwrap();
    let feed = find_label_after_draw(&workspace, &mut compact, "Recent");
    let count = find_label(compact.backend().buffer(), "(1/2)");
    assert_eq!(count.y, feed.y + 2);

    press(&mut workspace, KeyCode::Tab);
    let categories = find_label_after_draw(&workspace, &mut compact, "Subjects");
    let all = find_label_after_draw(&workspace, &mut compact, "All");
    assert_eq!(all.y, categories.y + 2);
}

#[test]
fn discover_control_gaps_keep_the_first_records_and_preview_aligned() {
    let profile = tempfile::tempdir().unwrap();
    let cache = profile.path().join("pdf");
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(cache.join("2501.01234v3.pdf"), PDF).unwrap();

    let mut workspace = Workspace::with_profile(profile.path().join("library"), cache).unwrap();
    let request = browse_galaxies(&mut workspace);
    complete(&mut workspace, request, PAPERS);
    wait_for_thumbnail(&mut workspace, 132, 42);

    for (width, height) in [(132, 42), (80, 28), (55, 19)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| workspace.draw(frame)).unwrap();

        let buffer = terminal.backend().buffer();
        let feed = find_label(buffer, "Recent");
        let scope = find_label(buffer, "Astrophysics of Galaxies");
        let first = find_label(buffer, "Galaxies & their neighbors");
        assert_eq!(scope.y, feed.y + 2, "{width} by {height}");
        assert!(first.y > scope.y, "{width} by {height}");
        if width == 132 {
            let preview = find_label(buffer, "Preview");
            assert_eq!(preview.y, scope.y);
            assert_eq!(buffer[(preview.x, feed.y + 1)].bg, theme::BACKGROUND);
        }
        if width == 80 {
            let cover = buffer
                .area
                .positions()
                .find(|position| matches!(buffer[*position].symbol(), "▀" | "▄"))
                .expect("compact cover");
            assert!(cover.y >= first.y);
            assert_eq!(buffer[(cover.x, feed.y + 1)].bg, theme::BACKGROUND);
        }

        let gap = Position::new(first.x, feed.y + 1);
        assert_eq!(buffer[gap].symbol(), " ");
        assert_blank_click_in_active_pane(&mut workspace, buffer, gap, width != 55);
        assert!(!send_mouse(
            &mut workspace,
            buffer.area,
            gap,
            MouseEventKind::ScrollDown,
        ));
        assert!(mouse_at(
            &mut workspace,
            &mut terminal,
            "Galaxies & their neighbors",
            LEFT_CLICK
        ));
        press(&mut workspace, KeyCode::Esc);
        assert_eq!(
            workspace.selected_paper().unwrap().title,
            "Galaxies & their neighbors"
        );
    }

    let mut workspace = Workspace::default();
    open_shortcut(&mut workspace);
    for (width, height) in [(132, 42), (55, 15)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| workspace.draw(frame)).unwrap();

        let buffer = terminal.backend().buffer();
        let tabs = find_label(buffer, "Favorites");
        let first = find_label(buffer, "▸ ☆   Agriculture");
        if width == 132 {
            let subjects = find_label(buffer, "Subjects");
            assert_eq!(subjects.y, tabs.y + 2);
            assert_eq!(first.y, subjects.y + 2);
        } else {
            assert_eq!(first.y, tabs.y + 2);
        }

        let gap = Position::new(first.x, first.y - 1);
        assert_eq!(buffer[gap].symbol(), " ");
        assert_blank_click_in_active_pane(&mut workspace, buffer, gap, width == 132);
        assert!(!send_mouse(
            &mut workspace,
            buffer.area,
            gap,
            MouseEventKind::ScrollDown,
        ));
    }
}

#[test]
fn short_discover_keeps_the_first_category_and_paper_clickable() {
    let mut workspace = Workspace::default();
    open_shortcut(&mut workspace);
    let mut short = Terminal::new(TestBackend::new(55, 7)).unwrap();
    assert!(mouse_at(
        &mut workspace,
        &mut short,
        "▸ ☆   Agriculture",
        LEFT_CLICK
    ));
    let expanded = render(&workspace, 55, 7);
    assert!(expanded.contains("bio.ACS"), "{expanded}");

    let mut workspace = Workspace::default();
    let request = browse_galaxies(&mut workspace);
    complete(&mut workspace, request, PAPERS);
    assert!(mouse_at(
        &mut workspace,
        &mut short,
        "Galaxies & their neighbors",
        LEFT_CLICK
    ));
}

#[test]
fn narrow_category_markers_and_wrapped_subjects_keep_their_mouse_targets() {
    let mut workspace = Workspace::default();
    open_shortcut(&mut workspace);

    let mut terminal = Terminal::new(TestBackend::new(24, 15)).unwrap();
    assert!(mouse_at(&mut workspace, &mut terminal, "▸ ", LEFT_CLICK));
    assert!(mouse_at(&mut workspace, &mut terminal, "▾ ", LEFT_CLICK));
    assert!(mouse_at(&mut workspace, &mut terminal, "▸ ", LEFT_CLICK));

    let clicked = mouse_at(&mut workspace, &mut terminal, "bio.ACS", LEFT_CLICK);
    assert!(clicked);

    let request = workspace.take_discovery_update().unwrap();
    assert_eq!(
        request.query.unwrap().route(),
        Route::OpenAlex(Some(OpenAlexFilter::Subfield("1102")))
    );
}

#[test]
fn browse_mouse_activates_subjects_and_navigates_to_saved_in_one_click() {
    for (width, height) in [(160, 44), (80, 24)] {
        let profile = tempfile::tempdir().unwrap();
        let mut workspace =
            Workspace::with_profile(profile.path().join("library"), profile.path().join("pdf"))
                .unwrap();
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        open_from_navigation(&mut workspace);
        press(&mut workspace, KeyCode::Tab);
        press(&mut workspace, KeyCode::Home);
        press(&mut workspace, KeyCode::Left);

        filter_subjects(&mut workspace, "astro-ph.GA");
        assert!(mouse_at(
            &mut workspace,
            &mut terminal,
            "Galaxies",
            LEFT_CLICK
        ));
        let request = workspace.take_discovery_update().unwrap();
        assert_eq!(parameter(&request, "search_query"), "cat:astro-ph.GA");
        complete(&mut workspace, request, PAPERS);

        assert!(mouse_at(
            &mut workspace,
            &mut terminal,
            "Ana Example",
            MouseEventKind::ScrollDown,
        ));
        assert_eq!(
            workspace.selected_paper().unwrap().id.to_string(),
            "2501.01234v3"
        );
        press(&mut workspace, KeyCode::Down);
        let selected = workspace.selected_paper().unwrap().id.clone();
        assert_eq!(selected.to_string(), "astro-ph/9901234v2");

        if width < 100 {
            prefix(&mut workspace, 'r');
        }
        assert!(mouse_at(
            &mut workspace,
            &mut terminal,
            "Saved papers",
            LEFT_CLICK
        ));
        let saved = render(&workspace, width, height);
        assert!(!saved.contains("(2/2)"), "{saved}");
        assert!(saved.contains("Saved papers"), "{saved}");

        if width < 100 {
            prefix(&mut workspace, 'r');
        }
        assert!(mouse_at(
            &mut workspace,
            &mut terminal,
            "Browse",
            LEFT_CLICK
        ));
        let browse = render(&workspace, width, height);
        assert!(browse.contains("(2/2)"), "{browse}");
        assert_eq!(workspace.selected_paper().unwrap().id, selected);
        assert!(workspace.take_discovery_update().is_none());
    }
}

#[test]
fn separators_scroll_the_viewport_but_do_not_select_a_paper() {
    let mut workspace = Workspace::default();
    let request = browse_galaxies(&mut workspace);
    complete_numbered_results(&mut workspace, request, 8, 3);

    let mut terminal = Terminal::new(TestBackend::new(104, 34)).unwrap();
    terminal.draw(|frame| workspace.draw(frame)).unwrap();

    for _ in 0..4 {
        press(&mut workspace, KeyCode::Down);
        terminal.draw(|frame| workspace.draw(frame)).unwrap();
    }

    let pictured = terminal.backend().to_string();
    assert!(pictured.contains("(5/8)"), "{pictured}");
    assert!(!pictured.contains("Author 1"), "{pictured}");
    assert!(!pictured.contains("Paper 6 is short"), "{pictured}");

    let buffer = terminal.backend().buffer();
    let authors = find_label(buffer, "Author 5");
    // Click the trailing separator after the last visible record.
    let blank = Position::new(authors.x, authors.y + 1);
    assert_eq!(buffer[blank].symbol(), " ");
    assert!(send_mouse(&mut workspace, buffer.area, blank, LEFT_CLICK));
    assert_eq!(
        workspace.selected_paper().unwrap().title,
        "Paper 5 is short"
    );

    assert!(send_mouse(
        &mut workspace,
        buffer.area,
        blank,
        MouseEventKind::ScrollDown,
    ));
    assert_eq!(
        workspace.selected_paper().unwrap().title,
        "Paper 5 is short"
    );
}

#[test]
fn wide_picker_click_on_a_wrapped_title_previews_before_opening() {
    let original_title = "Historical survey of galaxies";
    let title = concat!(
        "Historical survey of galaxies with repeated observations of stellar populations ",
        "using high resolution infrared spectroscopy and improved measurements of distant stellar systems"
    );
    let feed = PAPERS.replace(original_title, title);
    let mut workspace = Workspace::default();
    let request = browse_galaxies(&mut workspace);
    complete(&mut workspace, request, &feed);

    for width in [111, 112] {
        let picker = render(&workspace, width, 42);
        assert!(picker.contains("with repeated observations"), "{picker}");
    }

    let mut terminal = Terminal::new(TestBackend::new(128, 38)).unwrap();
    let first_line = find_label_after_draw(&workspace, &mut terminal, original_title);
    let buffer = terminal.backend().buffer();
    let continuation = find_label(buffer, "observations");
    assert!(continuation.y > first_line.y);
    assert!(send_mouse(
        &mut workspace,
        buffer.area,
        continuation,
        LEFT_CLICK
    ));

    let picker = render(&workspace, 128, 38);
    assert!(picker.contains("(2/2)"), "{picker}");
    assert!(
        picker.contains("▌ Historical survey of galaxies"),
        "{picker}"
    );
    assert!(picker.contains("An earlier study of galaxy"), "{picker}");

    assert!(mouse_at(&mut workspace, &mut terminal, "Open", LEFT_CLICK));
    let reader = render(&workspace, 128, 38);
    assert!(reader.contains("9901234v2"), "{reader}");
    assert!(!reader.contains("(2/2)"), "{reader}");
}

#[test]
fn compact_picker_selects_a_scrolled_paper_before_enter_opens_it() {
    const COUNT: u32 = 18;
    let mut workspace = Workspace::default();
    let request = browse_galaxies(&mut workspace);
    complete_numbered_results(&mut workspace, request, COUNT, COUNT);

    let mut terminal = Terminal::new(TestBackend::new(55, 15)).unwrap();
    let first = find_label_after_draw(&workspace, &mut terminal, "Author 1");
    let area = terminal.backend().buffer().area;
    for _ in 0..100 {
        assert!(send_mouse(
            &mut workspace,
            area,
            first,
            MouseEventKind::ScrollDown
        ));
    }
    assert!(
        workspace
            .selected_paper()
            .unwrap()
            .title
            .starts_with("Paper 1 ")
    );

    mouse_at(&mut workspace, &mut terminal, "Author 18", LEFT_CLICK);
    let picker = render(&workspace, 55, 15);
    assert!(picker.contains("(18/18)"), "{picker}");

    press(&mut workspace, KeyCode::Enter);
    let reader = render(&workspace, 55, 15);
    assert!(reader.contains("Paper 18"), "{reader}");
    assert!(!reader.contains("(18/18)"), "{reader}");

    press(&mut workspace, KeyCode::Esc);
    let picker = render(&workspace, 55, 15);
    assert!(picker.contains("(18/18)"), "{picker}");
}

fn complete_numbered_results(
    workspace: &mut Workspace,
    request: Request,
    count: u32,
    long_titles: u32,
) {
    let original = parse_feed(PAPERS).unwrap().remove(0);
    let papers = (1..=count)
        .map(|number| {
            let mut paper = original.clone();
            paper.id = PaperId::new(format!("2501.{number:05}"), NonZeroU32::MIN);
            paper.title = if number <= long_titles {
                format!(
                    "Paper {number} measures the age of nearby galaxies with repeat observations from infrared telescopes"
                )
            } else {
                format!("Paper {number} is short")
            };
            paper.authors = vec![format!("Author {number}")];
            paper
        })
        .collect();

    workspace.finish_discovery(Completion {
        generation: request.generation,
        result: Ok(FeedResults::Papers(papers)),
    });
}

const LEFT_CLICK: MouseEventKind = MouseEventKind::Down(MouseButton::Left);

fn mouse_at(
    workspace: &mut Workspace,
    terminal: &mut Terminal<TestBackend>,
    label: &str,
    kind: MouseEventKind,
) -> bool {
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    let buffer = terminal.backend().buffer();
    let position = find_label(buffer, label);
    send_mouse(workspace, buffer.area, position, kind)
}

fn assert_blank_click_in_active_pane(
    workspace: &mut Workspace,
    before: &Buffer,
    point: Position,
    split_view: bool,
) {
    // Only split views consume blank clicks to assign keyboard focus.
    let handled = send_mouse(workspace, before.area, point, LEFT_CLICK);
    assert_eq!(handled, split_view, "screen {:?}", before.area);

    let mut terminal =
        Terminal::new(TestBackend::new(before.area.width, before.area.height)).unwrap();
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    assert_eq!(terminal.backend().buffer(), before);
}

fn send_mouse(
    workspace: &mut Workspace,
    screen: Rect,
    position: Position,
    kind: MouseEventKind,
) -> bool {
    let mouse = MouseEvent {
        kind,
        column: position.x,
        row: position.y,
        modifiers: KeyModifiers::NONE,
    };
    workspace.handle_mouse(mouse, screen)
}

fn find_label(buffer: &Buffer, label: &str) -> Position {
    let length = label.chars().count() as u16;

    for row in buffer.area.rows() {
        for x in row.left()..=row.right().saturating_sub(length) {
            let matches = (x..x + length)
                .flat_map(|column| buffer[(column, row.y)].symbol().chars())
                .map(|glyph| match glyph {
                    '󰓎' => '★',
                    '󰓒' => '☆',
                    '' => '✦',
                    fallback => fallback,
                })
                .eq(label.chars());
            if matches {
                return Position::new(x, row.y);
            }
        }
    }

    panic!("Missing hit target {label:?}\n{buffer:?}");
}

fn find_heading(buffer: &Buffer, label: &str, glyphs: &[&str]) -> Position {
    let label = find_label(buffer, label);
    if label.x >= 2 && glyphs.contains(&buffer[(label.x - 2, label.y)].symbol()) {
        return Position::new(label.x - 2, label.y);
    }

    label
}

#[test]
fn browse_findings_keycap_follows_preview_and_returns_to_the_compact_controls() {
    let (mut workspace, requests) = findings_workspace(Workspace::default());
    let mut wide = Terminal::new(TestBackend::new(160, 40)).unwrap();

    for direction in ['L', 'H'] {
        wide.draw(|frame| workspace.draw(frame)).unwrap();
        prefix(&mut workspace, direction);
        let key = find_label_after_draw(&workspace, &mut wide, "i  Findings");
        let buffer = wide.backend().buffer();
        let preview = find_heading(buffer, "Preview", &[""]);
        let open = find_label(buffer, "Open");
        let actions = find_label(buffer, "Actions");

        assert_eq!(key.x - 1, preview.x);
        assert_eq!(key.y, open.y);
        assert!(actions.x < key.x);
        assert_eq!(wide.backend().to_string().matches("Findings").count(), 1);
    }

    let mut compact = Terminal::new(TestBackend::new(58, 18)).unwrap();
    let key = find_label_after_draw(&workspace, &mut compact, "i  Findings");
    let buffer = compact.backend().buffer();
    assert!(key.x < find_label(buffer, "Abstract").x);

    let label = find_label_after_draw(&workspace, &mut wide, "Findings");
    let screen = wide.backend().buffer().area;
    assert!(send_mouse(&mut workspace, screen, label, LEFT_CLICK));
    let _request = requests.recv_timeout(PDF_FIXTURE_TIMEOUT).unwrap();
    assert!(render(&workspace, 160, 40).contains("Stop"));
}

#[test]
fn browse_groups_paper_actions_on_one_row_with_a_single_primary_button() {
    for (width, height) in [(132, 42), (55, 15), (38, 23)] {
        let mut workspace = Workspace::default();
        let request = browse_galaxies(&mut workspace);
        complete(&mut workspace, request, PAPERS);

        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let open = find_label_after_draw(&workspace, &mut terminal, "Open");
        let buffer = terminal.backend().buffer();
        let screen = terminal.backend().to_string();
        assert_eq!(buffer[open].bg, theme::PRIMARY_ACTION);

        for label in ["Open", "Findings", "Abstract", "Actions"] {
            let action = find_label(buffer, label);
            assert_eq!(action.y, open.y, "{screen}");
            assert_eq!(screen.matches(label).count(), 1, "{screen}");
        }

        if width >= 55 {
            for control in ["Enter  Open", "i  Findings", "b  Abstract", "a  Actions"] {
                let key = find_label(buffer, control);
                assert_eq!(buffer[key].bg, theme::KEYCAP, "{screen}");
            }
        }
    }
}

#[test]
fn compact_browse_keeps_search_and_paper_controls_interactive() {
    let mut workspace = Workspace::default();
    let request = browse_galaxies(&mut workspace);
    complete(&mut workspace, request, PAPERS);
    let mut terminal = Terminal::new(TestBackend::new(55, 20)).unwrap();

    let scope = find_label_after_draw(&workspace, &mut terminal, "Astrophysics of Galaxies");
    let first = find_label(terminal.backend().buffer(), "Galaxies & their neighbors");
    assert_eq!(first.y, scope.y + 2);

    for label in [
        "Search", "Recent", "Any date", "Open", "Findings", "Abstract", "Actions",
    ] {
        let position = find_label_after_draw(&workspace, &mut terminal, label);
        let buffer = terminal.backend().buffer();
        let normal = buffer[position].clone();
        assert!(send_mouse(
            &mut workspace,
            buffer.area,
            position,
            MouseEventKind::Moved
        ));

        terminal.draw(|frame| workspace.draw(frame)).unwrap();
        assert_ne!(terminal.backend().buffer()[position], normal, "{label}");
    }

    assert!(mouse_at(
        &mut workspace,
        &mut terminal,
        "Abstract",
        LEFT_CLICK
    ));
    assert!(mouse_at(
        &mut workspace,
        &mut terminal,
        "Esc  Papers",
        LEFT_CLICK
    ));
    assert!(mouse_at(
        &mut workspace,
        &mut terminal,
        "Search",
        LEFT_CLICK
    ));
    type_text(&mut workspace, "stellar");
    assert!(mouse_at(&mut workspace, &mut terminal, "Apply", LEFT_CLICK));

    let search = workspace.take_discovery_update().unwrap();
    assert!(parameter(&search, "search_query").contains("stellar"));
}

#[test]
fn compact_findings_stays_in_the_footer_below_the_scope_count() {
    let mut workspace = Workspace::default();
    let request = browse_galaxies(&mut workspace);
    complete_numbered_results(&mut workspace, request, 25, 0);
    for _ in 1..10 {
        press(&mut workspace, KeyCode::Down);
    }

    let mut terminal = Terminal::new(TestBackend::new(28, 13)).unwrap();
    let count = find_label_after_draw(&workspace, &mut terminal, "(10/25)");
    let buffer = terminal.backend().buffer();
    let findings = find_label(buffer, "Findings");
    assert_eq!(buffer[findings].bg, theme::CANVAS);
    assert!(findings.y > count.y);
    assert_eq!(count.y, find_label(buffer, "Astrophysics").y);
}

#[test]
fn selected_paper_bar_covers_only_visible_record_rows_after_wheeling() {
    let mut workspace = Workspace::default();
    let request = browse_galaxies(&mut workspace);
    complete_numbered_results(&mut workspace, request, 18, 18);
    let selected = workspace.selected_paper().unwrap().id.clone();
    let mut terminal = Terminal::new(TestBackend::new(131, 33)).unwrap();

    let title = find_label_after_draw(&workspace, &mut terminal, "Paper 1 measures");
    let authors = find_label(terminal.backend().buffer(), "Author 1");
    let author_row = authors.y;
    let marker = title.x - 2;
    assert!(title.y + 1 < authors.y);
    for y in title.y..=authors.y {
        let cell = &terminal.backend().buffer()[(marker, y)];
        assert_eq!(cell.symbol(), "▌");
        assert_eq!(cell.fg, theme::ACCENT);
    }

    let area = terminal.backend().buffer().area;
    assert!(send_mouse(
        &mut workspace,
        area,
        title,
        MouseEventKind::ScrollDown
    ));
    terminal.draw(|frame| workspace.draw(frame)).unwrap();

    let buffer = terminal.backend().buffer();
    let authors = find_label(buffer, "Author 1");
    assert_eq!(authors.y + 1, author_row);
    assert_eq!(buffer[(marker, title.y)].symbol(), "▌");
    assert_eq!(buffer[(marker, authors.y)].symbol(), "▌");
    assert_eq!(buffer[(marker, authors.y + 1)].symbol(), " ");
    assert_eq!(buffer[(marker, authors.y + 2)].symbol(), " ");
    assert_eq!(workspace.selected_paper().unwrap().id, selected);
}

#[test]
fn paper_selection_accents_authors_and_separates_records_when_there_is_room() {
    let mut workspace = Workspace::default();
    let request = browse_galaxies(&mut workspace);
    complete(&mut workspace, request, PAPERS);

    let mut terminal = Terminal::new(TestBackend::new(132, 42)).unwrap();
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    let buffer = terminal.backend().buffer();

    let title = &buffer[find_label(buffer, "Galaxies & their neighbors")];
    assert_eq!(title.bg, theme::SELECTION);
    assert!(title.modifier.contains(Modifier::BOLD));

    let authors = find_label(buffer, "Ana Example");
    let author = &buffer[authors];
    assert_eq!(author.bg, theme::SELECTION);
    assert_eq!(author.fg, theme::LAVENDER);
    assert!(!author.modifier.contains(Modifier::BOLD));

    let next = find_label(buffer, "Historical survey of galaxies");
    assert_eq!(next.y, authors.y + 2);
    let first_date = find_label(buffer, "2025-01-03");
    let second_date = find_label(buffer, "1999-01-05");
    assert_eq!(first_date.x, second_date.x);
    assert_eq!(buffer[first_date].fg, theme::METADATA);
    assert_eq!(buffer[next].fg, theme::TEXT);
    assert!(!buffer[next].modifier.contains(Modifier::BOLD));
    assert!(authors.x < first_date.x);

    let gap = Position::new(authors.x, authors.y + 1);
    assert_eq!(buffer[gap].bg, theme::BACKGROUND);
    assert_eq!(buffer[gap].symbol(), " ");

    assert_blank_click_in_active_pane(&mut workspace, buffer, gap, true);
    let picker = render(&workspace, 132, 42);
    assert!(picker.contains("(1/2)"), "{picker}");
}

#[test]
fn browse_result_background_extends_through_metadata_padding_and_the_scrollbar() {
    let mut workspace = Workspace::default();
    let request = browse_galaxies(&mut workspace);
    complete_numbered_results(&mut workspace, request, 18, 0);

    let mut terminal = Terminal::new(TestBackend::new(132, 32)).unwrap();
    for (width, height) in [(132, 32), (61, 23)] {
        terminal.backend_mut().resize(width, height);
        press(&mut workspace, KeyCode::Home);
        terminal.draw(|frame| workspace.draw(frame)).unwrap();

        let buffer = terminal.backend().buffer();
        let first = find_label(buffer, "Author 1");
        let second = find_label(buffer, "Author 2");
        assert_eq!(second.y, first.y + 3);

        let track = (first.x..buffer.area.right())
            .find(|&x| matches!(buffer[(x, first.y)].symbol(), "▐" | "▕"))
            .unwrap();
        let left = find_heading(buffer, "Astrophysics of Galaxies", &[""]).x;

        let published = "2025-01-03";
        let date = find_label(buffer, published);
        let inset = Position::new(date.x + published.len() as u16, date.y);
        assert_eq!(inset.x + 1, track);
        assert_eq!(buffer[inset].symbol(), " ");
        assert_eq!(buffer[inset].bg, theme::SELECTION);

        for x in left..track {
            assert_eq!(buffer[(x, first.y)].bg, theme::SELECTION);
            assert_eq!(buffer[(x, first.y + 1)].bg, theme::BACKGROUND);
            assert_eq!(buffer[(x, first.y + 1)].symbol(), " ");
            assert_eq!(buffer[(x, second.y - 1)].bg, theme::CANVAS);
            assert_eq!(buffer[(x, second.y)].bg, theme::CANVAS);
        }
        assert_eq!(buffer[(track, first.y)].bg, theme::CANVAS);

        let right_padding = Position::new(track - 1, second.y);
        assert!(send_mouse(
            &mut workspace,
            buffer.area,
            right_padding,
            LEFT_CLICK
        ));
        terminal.draw(|frame| workspace.draw(frame)).unwrap();
        let buffer = terminal.backend().buffer();
        for x in left..track {
            assert_eq!(buffer[(x, first.y)].bg, theme::CANVAS);
            assert_eq!(buffer[(x, second.y)].bg, theme::SELECTION);
        }
        assert_eq!(buffer[(left, second.y - 1)].symbol(), "▌");

        press(&mut workspace, KeyCode::Up);
        assert_eq!(
            workspace.selected_paper().unwrap().title,
            "Paper 1 is short"
        );
    }
}

#[test]
fn browse_keeps_selection_visible_when_subjects_have_focus() {
    let mut workspace = Workspace::default();
    let request = browse_galaxies(&mut workspace);
    complete(&mut workspace, request, PAPERS);

    let mut terminal = Terminal::new(TestBackend::new(132, 32)).unwrap();
    let title = find_label_after_draw(&workspace, &mut terminal, "Galaxies & their neighbors");
    let marker = title.x - 2;

    press(&mut workspace, KeyCode::Tab);
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    let buffer = terminal.backend().buffer();

    assert_eq!(buffer[(marker, title.y)].symbol(), "▌");
    assert_eq!(buffer[(marker, title.y)].bg, theme::SELECTION);
    assert_eq!(buffer[(marker, title.y)].fg, theme::MUTED);
    assert_eq!(buffer[title].bg, theme::SELECTION);
    assert_eq!(buffer[title].fg, theme::TEXT);
    assert_eq!(find_label(buffer, "Galaxies & their neighbors"), title);
}

#[test]
fn an_active_query_has_a_standout_subject_heading_with_room_to_breathe() {
    let mut workspace = Workspace::default();
    let mut wide = Terminal::new(TestBackend::new(132, 32)).unwrap();
    open_shortcut(&mut workspace);
    expand_computer_science(&mut workspace);
    assert!(mouse_at(
        &mut workspace,
        &mut wide,
        "Artificial",
        LEFT_CLICK
    ));
    workspace.take_discovery_update().unwrap();
    press(&mut workspace, KeyCode::Char('/'));
    type_text(&mut workspace, "harness");
    press(&mut workspace, KeyCode::Enter);
    let query = workspace.take_discovery_update().unwrap();
    assert!(parameter(&query, "search_query").starts_with("cat:cs.AI AND"));
    complete(&mut workspace, query, PAPERS);

    for (width, height) in [(132, 32), (61, 25)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let heading = find_label_after_draw(&workspace, &mut terminal, "Artificial Intelligence");
        let buffer = terminal.backend().buffer();
        let first = find_label(buffer, "Galaxies & their neighbors");
        let relevance = find_label(buffer, "Relevance");
        let date = find_label(buffer, "Any date");

        assert_eq!(buffer[heading].fg, theme::TEXT);
        assert!(buffer[heading].modifier.contains(Modifier::BOLD));
        assert_eq!(heading.y, relevance.y + 2, "{width} by {height}");
        assert_eq!(relevance.y, date.y);
        assert_eq!(first.y, heading.y + 2, "{width} by {height}");
        let gap = Position::new(first.x, heading.y + 1);
        assert_eq!(buffer[gap].symbol(), " ");
        assert_blank_click_in_active_pane(&mut workspace, buffer, gap, width == 132);
    }
}

#[test]
fn queued_browse_paper_keeps_the_preview_and_a_single_rule_above_the_keys() {
    use didakt::workspace::research::{QueueCommand, ResearchStore};

    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let cache = profile.path().join("pdf");
    let paper = parse_feed(PAPERS).unwrap().remove(0);

    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(cache.join(format!("{}.pdf", paper.id)), PDF).unwrap();
    Library::new(library.clone())
        .save(paper.clone(), ReadingPosition::default())
        .unwrap();
    ResearchStore::new(library.clone())
        .apply_queue(QueueCommand::Add {
            id: paper.id,
            queued_at: time::OffsetDateTime::UNIX_EPOCH,
            opened_at: None,
        })
        .unwrap();

    let mut workspace = Workspace::with_profile(library, cache).unwrap();
    let request = browse_galaxies(&mut workspace);
    complete(&mut workspace, request, PAPERS);
    wait_for_thumbnail(&mut workspace, 55, 20);

    for (width, height) in [(55, 20), (136, 31)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let queue = find_label_after_draw(&workspace, &mut terminal, "o  Open queue");
        let buffer = terminal.backend().buffer();
        let keys = find_label(buffer, "Findings");
        let start = find_label(buffer, " Open ").x;

        assert_eq!(queue.y, keys.y);
        assert_eq!(keys.y, height - 3);
        assert_eq!(buffer[queue].bg, theme::KEYCAP);
        assert!(!terminal.backend().to_string().contains("In reading queue"));

        let left = (0..start)
            .rev()
            .find(|&x| buffer[(x, keys.y)].symbol() == "│")
            .unwrap()
            + 1
            + theme::PANEL_PADDING;
        let end = width - 1 - theme::PANEL_PADDING;
        let rule = keys.y - 1;
        assert_eq!(buffer[(left - 1, rule)].symbol(), " ");
        assert_eq!(buffer[(end, rule)].symbol(), " ");
        for x in left..end {
            assert_eq!(buffer[(x, rule)].symbol(), "─");
            assert_eq!(buffer[(x, rule)].fg, theme::DIVIDER);
        }
    }

    press(&mut workspace, KeyCode::Char('b'));
    let preview = render(&workspace, 55, 20);
    assert!(
        preview
            .lines()
            .any(|row| row.contains("Esc  Papers") && row.contains("o  Open queue")),
        "{preview}"
    );
    press(&mut workspace, KeyCode::Char('o'));
    wait_for_discovery_text(&mut workspace, "Up next");
}

#[test]
fn resizing_discover_keeps_the_cached_page_beside_the_selected_title_at_80_columns() {
    let profile = tempfile::tempdir().unwrap();
    let cache = profile.path().join("pdf");
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(cache.join("2501.01234v3.pdf"), PDF).unwrap();
    let mut workspace = Workspace::with_profile(profile.path().join("library"), cache).unwrap();
    let request = browse_galaxies(&mut workspace);
    complete(&mut workspace, request, PAPERS);

    wait_for_thumbnail(&mut workspace, 132, 42);
    assert!(workspace.active_document().is_none());

    press(&mut workspace, KeyCode::Down);
    let next = render(&workspace, 132, 42);
    assert!(next.contains("Historical survey of galaxies"), "{next}");
    assert!(!next.contains(['▀', '▄']), "{next}");

    press(&mut workspace, KeyCode::Up);
    let revisited = render(&workspace, 132, 42);
    assert_unlabeled_cover(&revisited);

    // A portrait page fits at its wide-gallery size on the first compact frame.
    let compact = render(&workspace, 80, 24);
    assert!(compact.contains("(1/2)"), "{compact}");
    assert!(
        compact.contains("▌ Galaxies & their neighbors"),
        "{compact}"
    );
    assert_unlabeled_cover(&compact);

    let short = render(&workspace, 80, 23);
    assert_unlabeled_cover(&short);

    // The tree and Subjects both take space once the outer workspace splits.
    let split = render(&workspace, 100, 32);
    assert!(split.contains("▌ Galaxies & their neighbors"), "{split}");
    assert!(!split.contains("PDF page 1"), "{split}");
    assert!(!split.contains(['▀', '▄']), "{split}");

    // Check the inline preview alone and just above the minimum width beside both lists.
    for width in [47, 49, 104, 106] {
        let tight = render(&workspace, width, 32);
        assert_unlabeled_cover(&tight);
    }

    wait_for_thumbnail(&mut workspace, 132, 28);
    let wide = render(&workspace, 132, 28);
    assert_eq!(
        wide.matches("Galaxies & their neighbors").count(),
        2,
        "{wide}"
    );

    let narrow = render(&workspace, 55, 15);
    assert!(narrow.contains("Galaxies & their neighbors"), "{narrow}");
    assert!(!narrow.contains("PDF page 1"), "{narrow}");
    assert!(!narrow.contains(['▀', '▄']), "{narrow}");
}

#[test]
fn confirming_a_downloaded_thumbnail_opens_the_same_cached_pdf() {
    let profile = tempfile::tempdir().unwrap();
    let cache = profile.path().join("pdf");
    let mut workspace = Workspace::with_profile(profile.path().join("library"), cache).unwrap();

    let versioned_path = "/pdf/astro-ph/9901234v2";
    let (pdf_url, download) = serve_pdf(versioned_path);
    let feed = PAPERS.replace("https://arxiv.org/pdf/astro-ph/9901234v2", &pdf_url);
    let request = browse_galaxies(&mut workspace);
    complete(&mut workspace, request, &feed);

    // Visit the first result briefly, then settle on the second paper.
    let _ = render(&workspace, 80, 24);
    press(&mut workspace, KeyCode::Down);
    wait_for_thumbnail(&mut workspace, 80, 24);
    let request_line = download.join().unwrap();
    assert_eq!(request_line.split_whitespace().nth(1), Some(versioned_path));
    assert!(!profile.path().join("pdf/2501.01234v3.pdf").exists());
    let opened_path = profile.path().join("pdf/astro-ph_9901234v2.pdf");
    assert!(!opened_path.exists());

    let wide = render(&workspace, 132, 42);
    assert_unlabeled_cover(&wide);

    press(&mut workspace, KeyCode::Enter);
    let deadline = Instant::now() + PDF_FIXTURE_TIMEOUT;
    loop {
        workspace.poll();
        if let Some((paper, _, position)) = workspace.active_document() {
            assert_eq!(paper.id.to_string(), "astro-ph/9901234v2");
            assert_eq!(position.page, 1);
            assert_eq!(std::fs::read(opened_path).unwrap(), PDF);
            break;
        }

        assert!(Instant::now() < deadline, "{}", render(&workspace, 132, 42));
        thread::sleep(WORKER_POLL_INTERVAL);
    }
}

fn assert_unlabeled_cover(screen: &str) {
    assert!(screen.contains(['▀', '▄']), "{screen}");
    assert!(!screen.contains("PDF page"), "{screen}");
}

fn wait_for_thumbnail(workspace: &mut Workspace, width: u16, height: u16) {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    let deadline = Instant::now() + PDF_FIXTURE_TIMEOUT;
    loop {
        workspace.poll();
        terminal.draw(|frame| workspace.draw(frame)).unwrap();
        let screen = terminal.backend().to_string();
        if screen.contains(['▀', '▄']) {
            assert!(!screen.contains("PDF page"), "{screen}");
            return;
        }

        assert!(Instant::now() < deadline, "{screen}");
        thread::sleep(WORKER_POLL_INTERVAL);
    }
}

#[test]
fn a_stalled_preview_does_not_delay_the_next_cached_paper() {
    let profile = tempfile::tempdir().unwrap();
    let cache = profile.path().join("pdf");
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(cache.join("2501.05678v2.pdf"), PDF).unwrap();
    let mut workspace = Workspace::with_profile(profile.path().join("library"), cache).unwrap();

    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let stalled_url = format!("http://{}/pdf/2501.01234v3", listener.local_addr().unwrap());
    let feed = PAPERS
        .replace("http://arxiv.org/pdf/2501.01234v3", &stalled_url)
        .replace("astro-ph/9901234v2", "2501.05678v2");
    let request = browse_galaxies(&mut workspace);
    complete(&mut workspace, request, &feed);
    let _ = render(&workspace, 132, 42);

    let deadline = Instant::now() + PDF_FIXTURE_TIMEOUT;
    let stalled_connection = loop {
        if workspace.poll() {
            render(&workspace, 132, 42);
        }
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(error) => panic!("{error}"),
        }

        assert!(
            Instant::now() < deadline,
            "Preview did not start downloading"
        );
        thread::sleep(WORKER_POLL_INTERVAL);
    };

    press(&mut workspace, KeyCode::Down);
    wait_for_thumbnail(&mut workspace, 132, 42);
    assert_eq!(
        workspace.selected_paper().unwrap().id.to_string(),
        "2501.05678v2"
    );
    drop(stalled_connection);
    assert!(!profile.path().join("pdf/2501.01234v3.pdf").exists());
}

#[test]
fn popular_limit_stays_visible_with_and_without_the_tree_as_results_load() {
    let mut workspace = Workspace::default();
    browse_galaxies(&mut workspace);
    press(&mut workspace, KeyCode::Char('s'));
    let popular = workspace.take_discovery_update().expect("Popular request");

    let check_limit = |workspace: &Workspace, expected: &str| {
        for (width, height, tree_action) in [
            (76, 23, "Show tree"),
            (100, 23, "Hide tree"),
            (141, 23, "Hide tree"),
            (141, 35, "Hide tree"),
        ] {
            let screen = render(workspace, width, height);
            assert!(screen.contains(tree_action), "{screen}");
            assert!(screen.contains(expected), "{screen}");
            assert!(screen.contains("(max 100)"), "{screen}");
        }
    };

    check_limit(&workspace, "Loading papers");
    complete(&mut workspace, popular, PAPERS);
    check_limit(&workspace, "(1/2)");
}

#[test]
fn feed_and_date_controls_preserve_scope_and_ignore_superseded_results() {
    let mut workspace = Workspace::default();
    let recent = browse_galaxies(&mut workspace);

    press(&mut workspace, KeyCode::Char('s'));
    let popular = workspace.take_discovery_update().expect("Popular request");
    assert_eq!(parameter(&popular, "search_query"), "cat:astro-ph.GA");
    assert!(render(&workspace, 100, 28).contains("Popular"));
    let compact = render(&workspace, 76, 23);
    assert!(compact.contains("(max 100)"), "{compact}");

    press(&mut workspace, KeyCode::Char('s'));
    let hot = workspace.take_discovery_update().expect("Hot request");
    press(&mut workspace, KeyCode::Char('d'));
    let filtered = workspace.take_discovery_update().expect("Date request");
    assert!(parameter(&filtered, "search_query").contains("cat:astro-ph.GA AND submittedDate:["));

    complete(&mut workspace, filtered, EMPTY);
    complete(&mut workspace, hot, PAPERS);
    complete(&mut workspace, popular, PAPERS);
    complete(&mut workspace, recent, PAPERS);

    let screen = render(&workspace, 55, 15);
    assert!(screen.contains("Hot"), "{screen}");
    assert!(screen.contains("7 days"), "{screen}");
    assert!(screen.contains("No papers found"), "{screen}");
    assert!(workspace.selected_paper().is_none());
}

#[test]
fn clicking_the_feed_and_date_controls_keeps_compact_empty_states_distinct() {
    let mut workspace = Workspace::default();
    browse_galaxies(&mut workspace);
    let mut terminal = Terminal::new(TestBackend::new(55, 16)).unwrap();
    mouse_at(&mut workspace, &mut terminal, "Recent", LEFT_CLICK);
    let popular = workspace.take_discovery_update().unwrap();
    workspace.finish_discovery(Completion {
        generation: popular.generation,
        result: Ok(FeedResults::ScoresUnavailable),
    });

    let missing_scores = render(&workspace, 55, 16);
    assert!(missing_scores.contains("Hugging Face"), "{missing_scores}");
    assert!(
        missing_scores.contains("No Hugging Face scores"),
        "{missing_scores}"
    );

    mouse_at(&mut workspace, &mut terminal, "Any date", LEFT_CLICK);
    let filtered = workspace.take_discovery_update().unwrap();
    assert!(parameter(&filtered, "search_query").contains("submittedDate"));
    workspace.finish_discovery(Completion {
        generation: filtered.generation,
        result: Ok(FeedResults::NoRankedMatches),
    });

    let no_ranked_matches = render(&workspace, 55, 16);
    assert!(no_ranked_matches.contains("7 days"), "{no_ranked_matches}");
    assert!(
        no_ranked_matches.contains("Matching papers have no ranking"),
        "{no_ranked_matches}"
    );
}

#[test]
fn favorites_tab_marker_and_label_share_a_hit_target_at_each_width() {
    let targets = [
        (100, "★ Favorites"),
        (100, "Favorites"),
        (36, "★ Favorites"),
        (36, "Favorites"),
        (13, "Favorites"),
    ];
    for (width, tab) in targets {
        let mut workspace = Workspace::default();
        open_shortcut(&mut workspace);
        let mut terminal = Terminal::new(TestBackend::new(width, 15)).unwrap();

        let marker = find_label_after_draw(&workspace, &mut terminal, tab);
        let buffer = terminal.backend().buffer();
        if tab.starts_with('★') {
            let label = Position::new(marker.x + 2, marker.y);
            assert_eq!(buffer[marker].fg, buffer[label].fg);
            assert_eq!(buffer[marker].bg, buffer[label].bg);
            assert!(buffer[marker].modifier.contains(Modifier::BOLD));
        }

        assert!(send_mouse(&mut workspace, buffer.area, marker, LEFT_CLICK));
        let favorites = render(&workspace, width, 15);
        assert!(
            screen_text(&favorites).contains("No favorites"),
            "{favorites}"
        );
    }
}

#[test]
fn favorites_inset_keeps_wrapped_subjects_and_star_clicks_aligned() {
    for (width, height, shows_both_panes) in [(132, 32, true), (21, 15, false)] {
        let mut workspace = Workspace::default();
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        open_shortcut(&mut workspace);
        expand_computer_science(&mut workspace);
        press(&mut workspace, KeyCode::Down);

        let star = find_label_after_draw(&workspace, &mut terminal, "☆   cs.AI");
        let buffer = terminal.backend().buffer();
        assert!(["☆", "󰓒"].contains(&buffer[star].symbol()));
        assert!(buffer[star].modifier.contains(Modifier::BOLD));
        assert!(send_mouse(&mut workspace, buffer.area, star, LEFT_CLICK));
        assert!(workspace.take_discovery_update().is_none());

        press(&mut workspace, KeyCode::Char('v'));
        let name = find_label_after_draw(&workspace, &mut terminal, "Artificial");
        let buffer = terminal.backend().buffer();
        let left = find_heading(buffer, "Subjects", &[""]).x;
        let star = find_label(buffer, "★   cs.AI");
        let continuation = find_label(buffer, "Intelligence");

        assert_eq!(star.x, left + 1);
        assert_eq!(buffer[(left, star.y)].symbol(), " ");
        assert_eq!(buffer[(left, star.y)].bg, theme::SELECTION);
        assert!(["★", "󰓎"].contains(&buffer[star].symbol()));
        assert!(buffer[star].modifier.contains(Modifier::BOLD));
        assert_eq!(continuation, Position::new(name.x, name.y + 1));
        assert!(send_mouse(
            &mut workspace,
            buffer.area,
            continuation,
            LEFT_CLICK
        ));
        let request = workspace.take_discovery_update().unwrap();
        assert_eq!(parameter(&request, "search_query"), "cat:cs.AI");
        if shows_both_panes {
            terminal.draw(|frame| workspace.draw(frame)).unwrap();
            let buffer = terminal.backend().buffer();
            assert_eq!(buffer[star].bg, theme::CANVAS);
            assert!(buffer[star].modifier.contains(Modifier::BOLD));
        }

        press(&mut workspace, KeyCode::Tab);
        let favorite = find_label_after_draw(&workspace, &mut terminal, "★   cs.AI");
        let buffer = terminal.backend().buffer();
        let star_slot = Position::new(favorite.x + 1, favorite.y);
        assert!(send_mouse(
            &mut workspace,
            buffer.area,
            star_slot,
            LEFT_CLICK
        ));
        assert!(workspace.take_discovery_update().is_none());
        let favorites = render(&workspace, width, height);
        assert!(screen_text(&favorites).contains("No favorites yet"));
    }
}

#[test]
fn opening_followed_subject_reveals_its_tree_row_and_keeps_paper_focus() {
    for (code, display, subject, ancestors) in [
        ("cs.PL", "cs.PL", "Programming Languages", &["cs.SOF"][..]),
        (
            "astro-ph.GA",
            "astro.GA",
            "Astrophysics of Galaxies",
            &["astro", "Physics & Astronomy"][..],
        ),
    ] {
        let profile = tempfile::tempdir().unwrap();
        let library = profile.path().join("library");
        let settings = library.join("workspace");
        std::fs::create_dir_all(&settings).unwrap();
        std::fs::write(
            settings.join("discover-favorites.json"),
            format!(r#"["{code}"]"#),
        )
        .unwrap();

        let mut workspace = Workspace::with_profile(library, profile.path().join("pdf")).unwrap();
        let mut terminal = Terminal::new(TestBackend::new(160, 24)).unwrap();

        prefix(&mut workspace, 'r');
        assert!(mouse_at(
            &mut workspace,
            &mut terminal,
            "Following",
            LEFT_CLICK
        ));
        let sidebar_code = find_label_after_draw(&workspace, &mut terminal, code);
        assert_eq!(terminal.backend().buffer()[sidebar_code].fg, theme::ACCENT);

        assert!(mouse_at(&mut workspace, &mut terminal, code, LEFT_CLICK));

        let request = workspace.take_discovery_update().unwrap();
        assert_eq!(parameter(&request, "search_query"), format!("cat:{code}"));
        complete(&mut workspace, request, PAPERS);

        let tree_row = format!("★ ✦ {display}");
        let position = find_label_after_draw(&workspace, &mut terminal, &tree_row);
        assert_ne!(terminal.backend().buffer()[position].bg, theme::SELECTION);

        let browse_code = find_label(terminal.backend().buffer(), display);
        assert_eq!(terminal.backend().buffer()[browse_code].fg, theme::ACCENT);

        press(&mut workspace, KeyCode::Down);
        assert_eq!(
            workspace.selected_paper().unwrap().id.to_string(),
            "astro-ph/9901234v2"
        );

        press(&mut workspace, KeyCode::Tab);
        let position = find_label_after_draw(&workspace, &mut terminal, &tree_row);
        assert_eq!(
            terminal.backend().buffer()[position].bg,
            theme::SELECTION,
            "{subject}"
        );

        for ancestor in ancestors {
            press(&mut workspace, KeyCode::Left);
            let label = format!("▾ ☆   {ancestor}");
            let position = find_label_after_draw(&workspace, &mut terminal, &label);
            assert_eq!(terminal.backend().buffer()[position].bg, theme::SELECTION);

            // Collapse the current branch before moving up to its parent.
            press(&mut workspace, KeyCode::Left);
        }
    }
}

#[test]
fn following_survives_unstarring_and_opens_unfiltered_papers_after_restart() {
    for (width, height) in [(160, 44), (80, 24)] {
        let profile = tempfile::tempdir().unwrap();
        let library = profile.path().join("library");
        let cache = profile.path().join("pdf");
        let mut workspace = Workspace::with_profile(library.clone(), cache.clone()).unwrap();
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();

        focus_galaxies(&mut workspace);
        press(&mut workspace, KeyCode::Char('s'));
        wait_for_discovery_text(&mut workspace, GALAXIES_FAVORITE_MARKER);
        press(&mut workspace, KeyCode::Char('w'));
        wait_for_discovery_text(&mut workspace, "Unfollow");
        assert!(workspace.take_discovery_update().is_none());

        prefix(&mut workspace, 'r');
        assert!(mouse_at(
            &mut workspace,
            &mut terminal,
            "Following",
            LEFT_CLICK
        ));
        assert!(mouse_at(
            &mut workspace,
            &mut terminal,
            "astro-ph.GA",
            LEFT_CLICK,
        ));

        let followed = workspace.take_discovery_update().unwrap();
        assert_eq!(parameter(&followed, "search_query"), "cat:astro-ph.GA");
        complete(&mut workspace, followed, PAPERS);

        press(&mut workspace, KeyCode::Down);
        assert_eq!(
            workspace.selected_paper().unwrap().id.to_string(),
            "astro-ph/9901234v2"
        );

        press(&mut workspace, KeyCode::Char('/'));
        type_text(&mut workspace, "galaxies");
        press(&mut workspace, KeyCode::Enter);
        let scoped = workspace.take_discovery_update().unwrap();
        assert!(parameter(&scoped, "search_query").starts_with("cat:astro-ph.GA AND"));
        complete(&mut workspace, scoped, PAPERS);

        drop(workspace);
        let mut restarted = Workspace::with_profile(library, cache).unwrap();
        prefix(&mut restarted, 'r');
        assert!(mouse_at(
            &mut restarted,
            &mut terminal,
            "Following",
            LEFT_CLICK
        ));
        assert!(mouse_at(
            &mut restarted,
            &mut terminal,
            "astro-ph.GA",
            LEFT_CLICK,
        ));
        let restored = restarted.take_discovery_update().unwrap();
        assert_eq!(parameter(&restored, "search_query"), "cat:astro-ph.GA");
        assert_eq!(parameter(&restored, "sortBy"), "submittedDate");

        press(&mut restarted, KeyCode::Tab);
        press(&mut restarted, KeyCode::Char('v'));
        press(&mut restarted, KeyCode::Char('s'));
        wait_for_discovery_text(&mut restarted, "No favorites yet");
        let empty = render(&restarted, width, height);
        assert!(empty.contains("No favorites yet"), "{empty}");

        press(&mut restarted, KeyCode::Char('v'));
        wait_for_discovery_text(&mut restarted, "Unfollow");
        press(&mut restarted, KeyCode::Char('w'));
        wait_for_discovery_text(&mut restarted, "w  Follow");

        prefix(&mut restarted, 'r');
        let sidebar = render(&restarted, width, height);
        assert!(!sidebar.contains("Following"), "{sidebar}");
    }
}

#[test]
fn failed_follow_write_keeps_membership_and_a_late_fetch_keeps_the_current_result() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let cache = profile.path().join("pdf");
    let mut workspace = Workspace::with_profile(library.clone(), cache).unwrap();

    focus_galaxies(&mut workspace);
    press(&mut workspace, KeyCode::Char('w'));
    wait_for_discovery_text(&mut workspace, "Unfollow");
    let settings = library.join("workspace");
    let favorites = settings.join("discover-favorites.json");
    let followed = std::fs::read(&favorites).unwrap();
    let lock = std::fs::File::options()
        .write(true)
        .open(settings.join("discover-favorites.lock"))
        .unwrap();
    lock.try_lock().unwrap();

    press(&mut workspace, KeyCode::Char('w'));
    let waiting = render(&workspace, 160, 44);
    assert!(!waiting.contains("Cannot save subscription"), "{waiting}");
    wait_for_discovery_text(&mut workspace, "Cannot save subscription");
    let failed = render(&workspace, 160, 44);
    assert!(failed.contains("Cannot save subscription"), "{failed}");
    assert!(failed.contains("Following"), "{failed}");
    assert!(screen_text(&failed).contains("w Unfollow"), "{failed}");
    assert_eq!(std::fs::read(&favorites).unwrap(), followed);
    drop(lock);

    press(&mut workspace, KeyCode::Enter);
    let stale = workspace.take_discovery_update().unwrap();
    press(&mut workspace, KeyCode::Char('/'));
    type_text(&mut workspace, "galaxy mergers");
    press(&mut workspace, KeyCode::Enter);
    let current = workspace.take_discovery_update().unwrap();
    complete(&mut workspace, current, PAPERS);
    press(&mut workspace, KeyCode::Down);

    assert!(!workspace.finish_discovery(Completion {
        generation: stale.generation,
        result: Ok(FeedResults::Papers(Vec::new())),
    }));
    assert_eq!(
        workspace.selected_paper().unwrap().id.to_string(),
        "astro-ph/9901234v2"
    );
    let screen = render(&workspace, 160, 44);
    assert!(screen.contains("galaxy mergers"), "{screen}");
    assert!(screen.contains("Following"), "{screen}");
}

#[test]
fn actions_saves_metadata_and_the_pdf_downloads_when_the_reader_opens() {
    let profile = tempfile::tempdir().unwrap();
    let library_path = profile.path().join("library");
    let pdf_path = profile.path().join("pdf");
    let cached_pdf = pdf_path.join("astro-ph_9901234v2.pdf");
    let mut workspace = Workspace::with_profile(library_path.clone(), pdf_path).unwrap();

    let versioned_path = "/pdf/astro-ph/9901234v2";
    let (pdf_url, download) = serve_pdf(versioned_path);
    let feed = PAPERS.replace("https://arxiv.org/pdf/astro-ph/9901234v2", &pdf_url);
    let request = browse_galaxies(&mut workspace);
    complete(&mut workspace, request, &feed);
    press(&mut workspace, KeyCode::Down);
    let paper_id = workspace.selected_paper().unwrap().id.clone();

    press(&mut workspace, KeyCode::Char('a'));
    let menu = render(&workspace, 55, 13);
    assert!(menu.contains("Bookmark"), "{menu}");
    assert!(menu.contains("i  Findings"), "{menu}");
    assert!(menu.contains(&paper_id.to_string()), "{menu}");
    press(&mut workspace, KeyCode::Esc);

    let mut terminal = Terminal::new(TestBackend::new(55, 13)).unwrap();
    assert!(mouse_at(
        &mut workspace,
        &mut terminal,
        "Actions",
        LEFT_CLICK
    ));
    press(&mut workspace, KeyCode::Enter);

    let deadline = Instant::now() + PDF_FIXTURE_TIMEOUT;
    loop {
        workspace.poll();
        let screen = render(&workspace, 55, 13);
        if screen.contains("PDF downloads on open") {
            break;
        }

        assert!(Instant::now() < deadline, "{screen}");
        thread::sleep(WORKER_POLL_INTERVAL);
    }

    let short = render(&workspace, 36, 7);
    assert!(short.contains("PDF downloads on open"), "{short}");
    assert!(short.contains("Findings"), "{short}");
    assert!(short.contains("Actions"), "{short}");

    let library = Library::new(library_path);
    assert_eq!(
        library.load().unwrap().position(&paper_id),
        Some(ReadingPosition::default())
    );
    assert!(workspace.active_document().is_none());
    assert!(!cached_pdf.exists());
    assert_eq!(workspace.selected_paper().unwrap().id, paper_id);
    assert!(!download.is_finished());

    press(&mut workspace, KeyCode::Enter);
    wait_for_document(&mut workspace, &paper_id);
    let request_line = download.join().unwrap();
    assert_eq!(request_line.split_whitespace().nth(1), Some(versioned_path));
    assert!(cached_pdf.exists());

    press(&mut workspace, KeyCode::Esc);
    let deadline = Instant::now() + PDF_FIXTURE_TIMEOUT;
    loop {
        workspace.poll();
        let screen = render(&workspace, 55, 13);
        let mut rows = screen.lines().rev().skip(1);
        let controls = rows.next().unwrap();
        let rule = rows.next().unwrap();
        let feedback = rows.next().unwrap();
        if feedback.contains("Saved") && !feedback.contains("PDF downloads on open") {
            assert!(rule.contains("────"), "{screen}");
            assert!(controls.contains("Findings"), "{screen}");
            break;
        }

        assert!(Instant::now() < deadline, "{screen}");
        thread::sleep(WORKER_POLL_INTERVAL);
    }
}

#[test]
fn an_existing_saved_paper_loads_a_cover_before_the_reader_caches_its_pdf() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let pdfs = profile.path().join("pdf");
    let edition_path = "/pdf/astro-ph/9901234v2";
    let (url, server) = serve_pdf(edition_path);
    let feed = PAPERS.replace("https://arxiv.org/pdf/astro-ph/9901234v2", &url);
    let paper = parse_feed(&feed)
        .unwrap()
        .into_iter()
        .find(|paper| paper.pdf_url == url)
        .unwrap();
    let id = paper.id.clone();
    let cached_pdf = pdfs.join("astro-ph_9901234v2.pdf");
    Library::new(library.clone())
        .save(paper, ReadingPosition::default())
        .unwrap();

    let mut workspace = Workspace::with_profile(library, pdfs.clone()).unwrap();
    press(&mut workspace, KeyCode::Tab);
    let deadline = Instant::now() + PDF_FIXTURE_TIMEOUT;
    loop {
        workspace.poll();
        let screen = render(&workspace, 120, 28);
        if screen.contains("▀") {
            break;
        }

        assert!(Instant::now() < deadline, "{screen}");
        thread::sleep(WORKER_POLL_INTERVAL);
    }

    let request = server.join().unwrap();
    assert_eq!(request.split_whitespace().nth(1), Some(edition_path));
    assert!(!cached_pdf.exists());
    assert!(!pdfs.join("thumbnails").exists());

    press(&mut workspace, KeyCode::Enter);
    wait_for_document(&mut workspace, &id);
    assert!(cached_pdf.is_file());
}

#[test]
fn switching_to_following_and_back_restores_the_active_browse_search() {
    for (width, height) in [(160, 44), (55, 13)] {
        let profile = tempfile::tempdir().unwrap();
        let library = profile.path().join("library");
        let cache = profile.path().join("pdf");
        let settings = library.join("workspace");
        std::fs::create_dir_all(&settings).unwrap();
        std::fs::write(
            settings.join("discover-favorites.json"),
            r#"["astro-ph.GA"]"#,
        )
        .unwrap();

        std::fs::create_dir(&cache).unwrap();
        for paper in parse_feed(PAPERS).unwrap() {
            let filename = format!("{}.pdf", paper.id.to_string().replace('/', "_"));
            std::fs::write(cache.join(filename), PDF).unwrap();
        }

        let mut workspace = Workspace::with_profile(library, cache).unwrap();
        open_from_navigation(&mut workspace);
        press(&mut workspace, KeyCode::Char('g'));
        press(&mut workspace, KeyCode::Char('/'));
        type_text(&mut workspace, "galaxy");
        press(&mut workspace, KeyCode::Enter);
        let submitted = workspace.take_discovery_update().unwrap();
        complete(&mut workspace, submitted, PAPERS);
        press(&mut workspace, KeyCode::Down);
        let selected = workspace.selected_paper().unwrap().id.clone();

        press(&mut workspace, KeyCode::Char('/'));
        type_text(&mut workspace, " draft");
        prefix(&mut workspace, 'r');
        render(&workspace, width, height);
        press(&mut workspace, KeyCode::Home);
        for _ in 0..5 {
            press(&mut workspace, KeyCode::Down);
        }
        press(&mut workspace, KeyCode::Enter);
        press(&mut workspace, KeyCode::Down);
        press(&mut workspace, KeyCode::Enter);

        let followed = workspace.take_discovery_update().unwrap();
        assert_eq!(parameter(&followed, "search_query"), "cat:astro-ph.GA");
        complete(&mut workspace, followed, PAPERS);
        let following = render(&workspace, width, height);
        assert!(!following.contains("draft"), "{following}");
        assert!(!workspace.handle_paste("wrong scope".to_owned()));

        prefix(&mut workspace, 'r');
        render(&workspace, width, height);
        press(&mut workspace, KeyCode::Home);
        open_from_navigation(&mut workspace);

        let browse = render(&workspace, width, height);
        assert!(
            browse.contains("Search") && browse.contains("All subjects"),
            "{browse}"
        );
        assert!(browse.contains("galaxy draft"), "{browse}");
        press(&mut workspace, KeyCode::Backspace);
        type_text(&mut workspace, "ts");
        let edited = render(&workspace, width, height);
        assert!(edited.contains("galaxy drafts"), "{edited}");
        assert_eq!(workspace.selected_paper().unwrap().id, selected);
        assert!(workspace.take_discovery_update().is_none());

        press(&mut workspace, KeyCode::Esc);
        let cancelled = render(&workspace, width, height);
        assert!(
            screen_text(&cancelled).contains("Query galaxy"),
            "{cancelled}"
        );
        assert!(!cancelled.contains("drafts"), "{cancelled}");
        assert_eq!(workspace.selected_paper().unwrap().id, selected);
        assert!(workspace.take_discovery_update().is_none());
    }
}

#[test]
fn switching_between_browse_saved_and_following_preserves_the_general_result() {
    for (width, height) in [(160, 44), (80, 24)] {
        let profile = tempfile::tempdir().unwrap();
        let mut workspace =
            Workspace::with_profile(profile.path().join("library"), profile.path().join("pdf"))
                .unwrap();
        focus_galaxies(&mut workspace);
        press(&mut workspace, KeyCode::Char('w'));
        wait_for_discovery_text(&mut workspace, "Unfollow");
        press(&mut workspace, KeyCode::Char('/'));
        type_text(&mut workspace, "graph search");
        press(&mut workspace, KeyCode::Enter);
        press(&mut workspace, KeyCode::Char('s'));
        press(&mut workspace, KeyCode::Char('d'));
        let global = workspace.take_discovery_update().unwrap();
        assert!(parameter(&global, "search_query").contains("submittedDate:"));
        complete(&mut workspace, global, PAPERS);
        press(&mut workspace, KeyCode::Down);
        let selected = workspace.selected_paper().unwrap().id.clone();

        prefix(&mut workspace, 'r');
        render(&workspace, width, height);
        press(&mut workspace, KeyCode::Home);
        for _ in 0..5 {
            press(&mut workspace, KeyCode::Down);
        }
        press(&mut workspace, KeyCode::Enter);
        press(&mut workspace, KeyCode::Down);
        press(&mut workspace, KeyCode::Enter);
        let followed = workspace.take_discovery_update().unwrap();
        assert_eq!(parameter(&followed, "search_query"), "cat:astro-ph.GA");

        press(&mut workspace, KeyCode::Char('/'));
        type_text(&mut workspace, "followed search");
        press(&mut workspace, KeyCode::Enter);
        let scoped = workspace.take_discovery_update().unwrap();
        let scoped_query = parameter(&scoped, "search_query");
        assert!(scoped_query.starts_with("cat:astro-ph.GA AND"));
        assert!(scoped_query.contains("followed"));
        assert!(scoped_query.contains("search"));
        complete(&mut workspace, scoped, PAPERS);

        prefix(&mut workspace, 'r');
        render(&workspace, width, height);
        press(&mut workspace, KeyCode::Home);
        press(&mut workspace, KeyCode::Enter);
        assert!(!workspace.finish_discovery(Completion {
            generation: followed.generation,
            result: Ok(FeedResults::Papers(Vec::new())),
        }));
        let saved = render(&workspace, width, height);
        assert!(saved.contains("Saved papers"), "{saved}");
        assert!(!saved.contains("graph search"), "{saved}");

        prefix(&mut workspace, 'r');
        render(&workspace, width, height);
        press(&mut workspace, KeyCode::Home);
        open_from_navigation(&mut workspace);
        let browse = render(&workspace, width, height);
        assert!(browse.contains("graph search"), "{browse}");
        assert!(browse.contains("Popular"), "{browse}");
        assert!(browse.contains("7 days"), "{browse}");
        assert!(!browse.contains("followed search"), "{browse}");
        assert_eq!(workspace.selected_paper().unwrap().id, selected);
        assert!(workspace.take_discovery_update().is_none());

        prefix(&mut workspace, 'r');
        render(&workspace, width, height);
        press(&mut workspace, KeyCode::Home);
        for _ in 0..5 {
            press(&mut workspace, KeyCode::Down);
        }
        press(&mut workspace, KeyCode::Down);
        press(&mut workspace, KeyCode::Enter);
        let reopened = workspace.take_discovery_update().unwrap();
        assert_eq!(parameter(&reopened, "search_query"), "cat:astro-ph.GA");
        assert_eq!(parameter(&reopened, "sortBy"), "submittedDate");
        complete(&mut workspace, reopened, PAPERS);

        press(&mut workspace, KeyCode::Down);
        assert_eq!(workspace.selected_paper().unwrap().id, selected);
    }
}

#[test]
fn discover_favorites_survive_restart_and_open_the_saved_subject() {
    let profile = tempfile::tempdir().unwrap();
    let reopen = || {
        Workspace::with_profile(profile.path().join("library"), profile.path().join("pdf")).unwrap()
    };
    let mut workspace = reopen();
    focus_galaxies(&mut workspace);
    let before = render(&workspace, 100, 28);
    assert!(screen_text(&before).contains("s Star"), "{before}");

    press(&mut workspace, KeyCode::Char('s'));
    wait_for_discovery_text(&mut workspace, GALAXIES_FAVORITE_MARKER);
    let starred = render(&workspace, 100, 28);
    assert!(starred.contains(GALAXIES_FAVORITE_MARKER), "{starred}");
    assert!(screen_text(&starred).contains("s Unstar"), "{starred}");
    assert!(workspace.take_discovery_update().is_none());

    press(&mut workspace, KeyCode::Char('s'));
    press(&mut workspace, KeyCode::Char('s'));
    drop(workspace);

    let mut workspace = reopen();
    open_shortcut(&mut workspace);
    press(&mut workspace, KeyCode::Char('v'));
    let favorites = render(&workspace, 36, 15);
    assert_galaxies_favorite(&favorites);
    assert!(!favorites.contains("Computer Science"), "{favorites}");

    let wide = render(&workspace, 141, 35);
    assert!(
        wide.contains("Astrophysics") && wide.contains("of Galaxies"),
        "{wide}"
    );

    press(&mut workspace, KeyCode::Enter);
    let request = workspace.take_discovery_update().unwrap();
    assert_eq!(parameter(&request, "search_query"), "cat:astro-ph.GA");

    press(&mut workspace, KeyCode::Tab);
    press(&mut workspace, KeyCode::Char('s'));
    wait_for_discovery_text(&mut workspace, "No favorites yet");

    let repeat =
        KeyEvent::new_with_kind(KeyCode::Char('s'), KeyModifiers::NONE, KeyEventKind::Repeat);
    assert_eq!(workspace.handle_key(repeat), ControlFlow::Continue(()));
    assert!(workspace.take_discovery_update().is_none());
    let favorites = render(&workspace, 36, 15);
    assert!(favorites.contains("Favorites"), "{favorites}");

    drop(workspace);

    let mut workspace = reopen();
    open_shortcut(&mut workspace);
    press(&mut workspace, KeyCode::Char('v'));
    assert!(render(&workspace, 36, 15).contains("No favorites yet"));
}

#[test]
fn discover_star_click_and_wheel_keep_wrapped_subject_hit_targets_separate() {
    for glyph in ["★", "☆", "󰓎", "󰓒"] {
        assert_eq!(ratatui::text::Span::raw(glyph).width(), 1);
    }

    let mut workspace = Workspace::default();
    open_shortcut(&mut workspace);
    let mut terminal = Terminal::new(TestBackend::new(24, 15)).unwrap();
    expand_computer_science(&mut workspace);
    press(&mut workspace, KeyCode::Down);
    press(&mut workspace, KeyCode::Down);

    let label = find_label_after_draw(&workspace, &mut terminal, "Artificial");
    let buffer = terminal.backend().buffer();
    let outline = find_label(buffer, "☆   cs.AI");
    assert!(["☆", "󰓒"].contains(&buffer[outline].symbol()));
    assert_eq!(buffer[(outline.x + 1, outline.y)].symbol(), " ");
    assert_eq!(buffer[(outline.x + 2, outline.y)].symbol(), " ");
    assert_eq!(buffer[(outline.x + 3, outline.y)].symbol(), " ");
    assert_eq!(buffer[(outline.x + 4, outline.y)].symbol(), "c");
    assert_eq!(buffer[outline].fg, theme::MUTED);
    assert_eq!(buffer[outline].bg, buffer[label].bg);
    assert!(buffer[outline].modifier.contains(Modifier::BOLD));
    assert!(send_mouse(
        &mut workspace,
        buffer.area,
        outline,
        MouseEventKind::ScrollDown
    ));
    assert!(workspace.take_discovery_update().is_none());
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    assert!(send_mouse(
        &mut workspace,
        terminal.backend().buffer().area,
        outline,
        MouseEventKind::ScrollUp
    ));
    let unselected = find_label_after_draw(&workspace, &mut terminal, "Artificial");
    assert_ne!(terminal.backend().buffer()[unselected].bg, theme::SELECTION);

    assert!(send_mouse(
        &mut workspace,
        terminal.backend().buffer().area,
        Position::new(outline.x + 1, outline.y),
        LEFT_CLICK
    ));
    assert!(workspace.take_discovery_update().is_none());

    let star = find_label_after_draw(&workspace, &mut terminal, "★");
    let buffer = terminal.backend().buffer();
    assert!(["★", "󰓎"].contains(&buffer[outline].symbol()));
    assert_ne!(
        star, outline,
        "the tab marker is drawn before the row marker"
    );
    assert_eq!(buffer[outline].fg, theme::ATTENTION);
    assert_eq!(buffer[outline].bg, buffer[label].bg);
    assert!(buffer[outline].modifier.contains(Modifier::BOLD));
    assert_eq!(find_label(buffer, "Artificial"), label);
    assert!(mouse_at(
        &mut workspace,
        &mut terminal,
        "Favorites",
        LEFT_CLICK
    ));
    assert!(mouse_at(
        &mut workspace,
        &mut terminal,
        "★   cs.AI",
        LEFT_CLICK
    ));
    let empty = render(&workspace, 24, 15);
    assert!(empty.contains("No favorites yet"), "{empty}");

    assert!(mouse_at(&mut workspace, &mut terminal, "All", LEFT_CLICK));
    assert!(mouse_at(
        &mut workspace,
        &mut terminal,
        "Intelligence",
        LEFT_CLICK
    ));
    let request = workspace.take_discovery_update().unwrap();
    assert_eq!(parameter(&request, "search_query"), "cat:cs.AI");
}

fn find_label_after_draw(
    workspace: &Workspace,
    terminal: &mut Terminal<TestBackend>,
    label: &str,
) -> Position {
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    find_label(terminal.backend().buffer(), label)
}

#[test]
fn a_star_from_an_older_workspace_still_adds_the_subject() {
    let profile = tempfile::tempdir().unwrap();
    let reopen = || {
        Workspace::with_profile(profile.path().join("library"), profile.path().join("pdf")).unwrap()
    };

    let mut first = reopen();
    let mut second = reopen();
    for workspace in [&mut first, &mut second] {
        focus_galaxies(workspace);
        press(workspace, KeyCode::Char('s'));
        wait_for_discovery_text(workspace, GALAXIES_FAVORITE_MARKER);
    }

    let mut restarted = reopen();
    open_shortcut(&mut restarted);
    press(&mut restarted, KeyCode::Char('v'));
    let favorites = render(&restarted, 36, 15);
    assert_galaxies_favorite(&favorites);
}

#[test]
fn favorites_tabs_are_visible_and_clickable_at_sixteen_columns() {
    let mut workspace = Workspace::default();
    open_shortcut(&mut workspace);
    let mut terminal = Terminal::new(TestBackend::new(16, 15)).unwrap();

    let all = find_label_after_draw(&workspace, &mut terminal, "All");
    let favorites = find_label(terminal.backend().buffer(), "Favorites");
    let buffer = terminal.backend().buffer();
    let active_fill = buffer[all].bg;
    let inactive_fill = buffer[favorites].bg;

    assert_ne!(active_fill, inactive_fill);
    assert_eq!(buffer[all].fg, theme::TEXT);
    assert!(buffer[all].modifier.contains(Modifier::BOLD));
    assert!(!buffer[all].modifier.contains(Modifier::UNDERLINED));

    assert!(mouse_at(
        &mut workspace,
        &mut terminal,
        "Favorites",
        LEFT_CLICK
    ));

    let favorites_position = find_label_after_draw(&workspace, &mut terminal, "Favorites");
    let buffer = terminal.backend().buffer();
    assert_eq!(buffer[all].bg, inactive_fill);
    assert_eq!(buffer[favorites_position].bg, active_fill);
    assert_eq!(buffer[favorites_position].fg, theme::TEXT);
    assert!(buffer[favorites_position].modifier.contains(Modifier::BOLD));
    assert!(
        !buffer[favorites_position]
            .modifier
            .contains(Modifier::UNDERLINED)
    );

    let favorites = render(&workspace, 16, 15);
    assert!(
        screen_text(&favorites).contains("No favorites yet"),
        "{favorites}"
    );
    assert!(mouse_at(&mut workspace, &mut terminal, "All", LEFT_CLICK));
}

#[test]
fn changing_category_lists_preserves_ranked_scopes_and_active_filters() {
    for (width, height) in [(100, 28), (55, 16)] {
        let mut workspace = Workspace::default();
        focus_galaxies(&mut workspace);
        press(&mut workspace, KeyCode::Char('s'));
        press(&mut workspace, KeyCode::Down);
        press(&mut workspace, KeyCode::Down);
        press(&mut workspace, KeyCode::Char('s'));
        assert!(workspace.take_discovery_update().is_none());

        press(&mut workspace, KeyCode::Char('f'));
        type_text(&mut workspace, "Galaxies");
        press(&mut workspace, KeyCode::Enter);

        press(&mut workspace, KeyCode::Enter);
        press(&mut workspace, KeyCode::Char('/'));
        type_text(&mut workspace, "spiral");
        press(&mut workspace, KeyCode::Enter);
        press(&mut workspace, KeyCode::Char('d'));

        for mode in ["Popular", "Hot"] {
            press(&mut workspace, KeyCode::Char('s'));
            let request = workspace.take_discovery_update().unwrap();
            let query = parameter(&request, "search_query");
            assert!(
                query.starts_with("cat:astro-ph.GA AND (all:\"spiral\") AND submittedDate:"),
                "{query}"
            );

            press(&mut workspace, KeyCode::Char('v'));
            let favorites = render(&workspace, width, height);
            assert!(favorites.contains("Galaxies"), "{favorites}");
            let subject_markers = favorites
                .lines()
                .filter(|row| !row.contains("★ Favorites"))
                .flat_map(str::chars)
                .filter(|&character| character == '★')
                .count();
            assert_eq!(subject_markers, 1, "{favorites}");
            assert!(!favorites.contains("Planetary"), "{favorites}");
            assert!(workspace.take_discovery_update().is_none());

            complete(&mut workspace, request, PAPERS);
            press(&mut workspace, KeyCode::Char('v'));
            assert!(workspace.take_discovery_update().is_none());
            press(&mut workspace, KeyCode::Enter);
            assert!(workspace.take_discovery_update().is_none());

            let results = render(&workspace, width, height);
            assert!(results.contains(mode), "{results}");
            assert!(results.contains("7 days"), "{results}");
            assert!(workspace.selected_paper().is_some());
        }

        press(&mut workspace, KeyCode::Char('v'));
        press(&mut workspace, KeyCode::Char('f'));
        let clear_filter = KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert_eq!(
            workspace.handle_key(clear_filter),
            ControlFlow::Continue(())
        );
        type_text(&mut workspace, "astro-ph.EP");
        press(&mut workspace, KeyCode::Enter);
        press(&mut workspace, KeyCode::Enter);

        let different_subject = workspace.take_discovery_update().unwrap();
        let query = parameter(&different_subject, "search_query");
        assert!(
            query.starts_with("cat:astro-ph.EP AND (all:\"spiral\") AND submittedDate:"),
            "{query}"
        );
        let results = render(&workspace, width, height);
        assert!(results.contains("Hot"), "{results}");
        assert!(results.contains("7 days"), "{results}");
    }
}

#[test]
fn sort_keycap_matches_which_action_the_key_performs() {
    let mut workspace = Workspace::default();
    open_shortcut(&mut workspace);

    let groups = render(&workspace, 132, 32);
    assert!(screen_text(&groups).contains("s Star"), "{groups}");
    assert!(!groups.contains("s  Recent"), "{groups}");

    press(&mut workspace, KeyCode::Tab);

    press(&mut workspace, KeyCode::Char('s'));
    let papers = render(&workspace, 132, 32);
    assert!(papers.contains("s  Popular"), "{papers}");

    let mut workspace = Workspace::default();
    focus_galaxies(&mut workspace);
    let subject = render(&workspace, 132, 32);
    let labels = screen_text(&subject);
    assert!(labels.contains("s Star"), "{subject}");
    assert!(!subject.contains(" s  Recent"), "{subject}");

    press(&mut workspace, KeyCode::Char('s'));
    assert!(workspace.take_discovery_update().is_none());
    let followed = render(&workspace, 132, 32);
    assert!(screen_text(&followed).contains("s Unstar"), "{followed}");
}

#[test]
fn split_heading_controls_work_while_the_category_list_has_focus() {
    let mut workspace = Workspace::default();
    focus_galaxies(&mut workspace);
    press(&mut workspace, KeyCode::Char('s'));
    let mut terminal = Terminal::new(TestBackend::new(100, 28)).unwrap();

    assert!(mouse_at(
        &mut workspace,
        &mut terminal,
        "Favorites",
        LEFT_CLICK
    ));
    assert!(workspace.take_discovery_update().is_none());
    let categories = render(&workspace, 100, 28);
    assert!(categories.contains("Recent"), "{categories}");
    assert!(!categories.contains("s  Recent"), "{categories}");

    assert!(mouse_at(
        &mut workspace,
        &mut terminal,
        "Recent",
        LEFT_CLICK
    ));
    let popular = workspace.take_discovery_update().unwrap();
    complete(&mut workspace, popular, EMPTY);
    let papers = render(&workspace, 100, 28);
    assert!(papers.contains("s  Popular"), "{papers}");

    press(&mut workspace, KeyCode::Char('v'));
    assert!(mouse_at(
        &mut workspace,
        &mut terminal,
        "Any date",
        LEFT_CLICK
    ));
    let dated = workspace.take_discovery_update().unwrap();
    assert!(parameter(&dated, "search_query").contains("submittedDate:"));
    assert!(render(&workspace, 100, 28).contains("Popular"));

    press(&mut workspace, KeyCode::Char('v'));
    assert!(mouse_at(
        &mut workspace,
        &mut terminal,
        "Popular",
        LEFT_CLICK
    ));
    assert!(workspace.take_discovery_update().is_some());
    let screen = render(&workspace, 100, 28);
    assert!(screen.contains("Hot"), "{screen}");
    assert!(screen.contains("7 days"), "{screen}");
    assert!(screen.contains('★'), "{screen}");
}

#[test]
fn paper_page_keys_advance_by_visible_wrapped_records_and_stop_at_both_ends() {
    const PAPERS: u32 = 26;
    const WRAPPED_TITLES: u32 = 3;
    for (width, height) in [(130, 35), (55, 18)] {
        let mut workspace = Workspace::default();
        let request = browse_galaxies(&mut workspace);
        complete_numbered_results(&mut workspace, request, PAPERS, WRAPPED_TITLES);

        let mut screen = render(&workspace, width, height);
        for _ in 0..2 {
            let first_unseen = (1..=PAPERS)
                .find(|number| screen.contains(&format!("▌ Paper {number} ")))
                .and_then(|selected| {
                    (selected..=PAPERS)
                        .find(|number| !screen.contains(&format!("Author {number} ")))
                })
                .expect("the selected paper starts a viewport with more results below");

            press(&mut workspace, KeyCode::PageDown);
            screen = render(&workspace, width, height);
            assert!(
                screen.contains(&format!("▌ Paper {first_unseen} ")),
                "{screen}"
            );
        }

        press(&mut workspace, KeyCode::End);
        let last = render(&workspace, width, height);
        press(&mut workspace, KeyCode::PageDown);
        assert_eq!(render(&workspace, width, height), last);

        press(&mut workspace, KeyCode::PageUp);
        let previous = render(&workspace, width, height);
        assert!(!previous.contains("▌ Paper 26 "), "{previous}");

        press(&mut workspace, KeyCode::Home);
        let first = render(&workspace, width, height);
        press(&mut workspace, KeyCode::PageUp);
        assert_eq!(render(&workspace, width, height), first);
        assert!(first.contains("▌ Paper 1 "), "{first}");
        assert!(workspace.take_discovery_update().is_none());
    }
}

#[test]
fn category_page_keys_keep_papers_and_the_filter_draft_in_place() {
    let mut workspace = Workspace::default();
    let request = browse_galaxies(&mut workspace);
    complete_numbered_results(&mut workspace, request, 26, 12);
    let selected = workspace.selected_paper().unwrap().id.clone();
    press(&mut workspace, KeyCode::Tab);
    press(&mut workspace, KeyCode::Char('f'));
    type_text(&mut workspace, "cs.");
    press(&mut workspace, KeyCode::Enter);

    let mut terminal = Terminal::new(TestBackend::new(52, 18)).unwrap();
    let (top, bottom) = scrollbar_endpoints(&workspace, &mut terminal);
    assert_eq!(terminal.backend().buffer()[top].symbol(), "▐");

    let initial = terminal.backend().to_string();
    press(&mut workspace, KeyCode::PageDown);
    scrollbar_endpoints(&workspace, &mut terminal);
    assert_ne!(terminal.backend().to_string(), initial);

    let second = terminal.backend().to_string();
    press(&mut workspace, KeyCode::PageDown);
    scrollbar_endpoints(&workspace, &mut terminal);
    assert_ne!(terminal.backend().to_string(), second);

    // A page of wrapped rows can move the thumb by less than one cell.
    press(&mut workspace, KeyCode::End);
    scrollbar_endpoints(&workspace, &mut terminal);
    assert_eq!(terminal.backend().buffer()[top].symbol(), "▕");
    assert_eq!(terminal.backend().buffer()[bottom].symbol(), "▐");
    let last = terminal.backend().to_string();
    press(&mut workspace, KeyCode::PageDown);
    scrollbar_endpoints(&workspace, &mut terminal);
    assert_eq!(terminal.backend().to_string(), last);

    press(&mut workspace, KeyCode::Home);
    scrollbar_endpoints(&workspace, &mut terminal);
    let first = terminal.backend().to_string();
    press(&mut workspace, KeyCode::PageUp);
    scrollbar_endpoints(&workspace, &mut terminal);
    assert_eq!(terminal.backend().to_string(), first);

    press(&mut workspace, KeyCode::Char('f'));
    type_text(&mut workspace, " draft");
    let draft = render(&workspace, 52, 18);
    press(&mut workspace, KeyCode::PageDown);
    assert_eq!(render(&workspace, 52, 18), draft);

    press(&mut workspace, KeyCode::Esc);
    press(&mut workspace, KeyCode::Tab);
    assert_eq!(workspace.selected_paper().unwrap().id, selected);
    assert!(workspace.take_discovery_update().is_none());
}

#[test]
fn discover_papers_show_a_track_only_when_the_rendered_rows_overflow() {
    let mut workspace = Workspace::default();
    let request = browse_galaxies(&mut workspace);
    complete_numbered_results(&mut workspace, request, 3, 2);

    let compact = render(&workspace, 54, 14);
    assert!(compact.contains('▐'), "Expected a Herdr thumb in {compact}");
    assert!(compact.contains('▕'), "Expected a Herdr track in {compact}");

    let tall = render(&workspace, 54, 100);
    assert!(!tall.contains('▐'), "All papers should fit in {tall}");
    assert!(!tall.contains('▕'), "All papers should fit in {tall}");
}

fn stream_verified_papers() -> (Workspace, Request) {
    let mut workspace = Workspace::default();
    open_shortcut(&mut workspace);
    filter_subjects(&mut workspace, "dec.GDS");
    press(&mut workspace, KeyCode::Enter);

    let first = workspace.take_discovery_update().unwrap();
    let mut paper = parse_feed(PAPERS).unwrap().remove(0);
    let digest = blake3::hash(PDF).to_hex().to_string();

    for index in 1..=7 {
        paper.id = PaperId::OpenAlex {
            openalex_id: format!("W{index}"),
            pdf_digest: digest.clone(),
        };
        paper.title = if matches!(index, 4 | 6) {
            format!("Paper {index} on decisions under uncertainty in distributed supply chains")
        } else {
            format!("Paper {index}")
        };

        assert!(workspace.finish_discovery(Completion {
            generation: first.generation,
            result: Ok(FeedResults::Readable(Box::new(paper.clone()))),
        }));
    }

    (workspace, first)
}

#[test]
fn loading_at_the_end_is_not_a_paper() {
    let (mut workspace, first) = stream_verified_papers();
    press(&mut workspace, KeyCode::End);
    let selected = workspace.selected_paper().unwrap().id.clone();

    for (width, height) in [(58, 18), (165, 38)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let label = find_label_after_draw(&workspace, &mut terminal, "Loading papers…");
        let area = terminal.backend().buffer().area;
        send_mouse(&mut workspace, area, label, LEFT_CLICK);

        let tail = render(&workspace, width, height);
        assert!(tail.contains("(7/7)"), "{tail}");
        assert_eq!(tail.matches("Loading papers…").count(), 1);
        assert_eq!(workspace.selected_paper().unwrap().id, selected);
        assert!(workspace.take_discovery_update().is_none());
    }

    workspace.finish_discovery(Completion {
        generation: first.generation,
        result: Ok(FeedResults::Verified { next: None }),
    });
    let stopped = render(&workspace, 58, 18);
    assert!(!stopped.contains("Loading papers…"));
    assert_eq!(workspace.selected_paper().unwrap().id, selected);
    assert!(workspace.take_discovery_update().is_none());
}

#[test]
fn verified_papers_use_the_last_row_for_a_clickable_wrapped_title() {
    let (mut workspace, _) = stream_verified_papers();
    let mut terminal = Terminal::new(TestBackend::new(58, 18)).unwrap();
    let partial = find_label_after_draw(&workspace, &mut terminal, "Paper 4");
    let area = terminal.backend().buffer().area;
    let (_, bottom) = scrollbar_endpoints(&workspace, &mut terminal);
    assert_eq!(partial.y, bottom.y);

    assert!(send_mouse(&mut workspace, area, partial, LEFT_CLICK));
    let selected = render(&workspace, 58, 18);
    assert!(selected.contains("(4/7)"), "{selected}");
    assert!(selected.contains("uncertainty"), "{selected}");

    press(&mut workspace, KeyCode::Down);
    let next = render(&workspace, 58, 18);
    assert!(next.contains("(5/7)"), "{next}");
}

#[test]
fn verified_papers_fill_the_rendered_list_after_resize_and_stop_at_exhaustion() {
    let (mut workspace, first) = stream_verified_papers();
    let selected = workspace.selected_paper().unwrap().id.clone();
    let wide = render(&workspace, 165, 42);
    assert!(wide.contains("Paper 7"), "{wide}");
    assert_eq!(wide.matches("Loading papers…").count(), 1);
    assert!(workspace.take_discovery_update().is_none());

    workspace.finish_discovery(Completion {
        generation: first.generation,
        result: Ok(FeedResults::Verified { next: Some(10) }),
    });
    let compact = render(&workspace, 58, 18);
    assert!(!compact.contains("Paper 7"), "{compact}");
    assert!(workspace.take_discovery_update().is_none());

    render(&workspace, 165, 42);
    let more = workspace.take_discovery_update().unwrap();
    assert!(workspace.take_discovery_update().is_none());

    workspace.finish_discovery(Completion {
        generation: more.generation,
        result: Ok(FeedResults::Skipped { next: Some(15) }),
    });
    render(&workspace, 165, 42);
    let last = workspace.take_discovery_update().unwrap();

    workspace.finish_discovery(Completion {
        generation: last.generation,
        result: Ok(FeedResults::Skipped { next: None }),
    });
    let exhausted = render(&workspace, 165, 42);
    assert!(exhausted.contains("(1/7)"), "{exhausted}");
    assert!(!exhausted.contains("Loading papers…"));
    assert_eq!(workspace.selected_paper().unwrap().id, selected);
    assert!(workspace.take_discovery_update().is_none());
}

#[test]
fn wheel_scrolls_wrapped_results_without_changing_the_selected_paper() {
    let mut workspace = Workspace::default();
    let request = browse_galaxies(&mut workspace);
    complete_numbered_results(&mut workspace, request, 26, 22);
    let selected = workspace.selected_paper().unwrap().id.clone();
    let mut terminal = Terminal::new(TestBackend::new(54, 18)).unwrap();
    let (top, _) = scrollbar_endpoints(&workspace, &mut terminal);
    let area = terminal.backend().buffer().area;
    let first = terminal.backend().to_string();

    assert!(send_mouse(
        &mut workspace,
        area,
        top,
        MouseEventKind::ScrollDown
    ));
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    assert_ne!(terminal.backend().to_string(), first);
    assert_eq!(workspace.selected_paper().unwrap().id, selected);

    for _ in 0..20 {
        assert!(send_mouse(
            &mut workspace,
            area,
            top,
            MouseEventKind::ScrollDown
        ));
        terminal.draw(|frame| workspace.draw(frame)).unwrap();
    }
    let scrolled = terminal.backend().to_string();
    assert!(!scrolled.contains("▌ Paper 1 "), "{scrolled}");
    assert_eq!(workspace.selected_paper().unwrap().id, selected);
    assert!(workspace.take_discovery_update().is_none());
    assert!(workspace.active_document().is_none());

    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    assert_eq!(terminal.backend().to_string(), scrolled);

    press(&mut workspace, KeyCode::Char('j'));
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    let revealed = terminal.backend().to_string();
    assert!(revealed.contains("▌ Paper 2 "), "{revealed}");
    assert_ne!(workspace.selected_paper().unwrap().id, selected);
}

#[test]
fn wheeling_the_subjects_leaves_keyboard_focus_on_the_papers() {
    let mut workspace = Workspace::default();
    let request = browse_galaxies(&mut workspace);
    complete_numbered_results(&mut workspace, request, 25, 12);
    next_page(&mut workspace, 25);

    press(&mut workspace, KeyCode::Tab);
    press(&mut workspace, KeyCode::Char('f'));
    type_text(&mut workspace, "Science");
    press(&mut workspace, KeyCode::Enter);
    press(&mut workspace, KeyCode::Tab);

    let mut terminal = Terminal::new(TestBackend::new(132, 24)).unwrap();
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    let buffer = terminal.backend().buffer();
    let subjects = find_label(buffer, "Subjects");
    let papers = find_heading(buffer, "Astrophysics of Galaxies", &[""]);
    let track = buffer
        .area
        .positions()
        .find(|&point| point.x > subjects.x && point.x < papers.x && buffer[point].symbol() == "▕")
        .unwrap();
    let area = buffer.area;
    let selected = workspace.selected_paper().unwrap().id.clone();
    let before = terminal.backend().to_string();

    for _ in 0..12 {
        assert!(send_mouse(
            &mut workspace,
            area,
            track,
            MouseEventKind::ScrollDown
        ));
    }
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    assert_ne!(terminal.backend().to_string(), before);
    assert_eq!(workspace.selected_paper().unwrap().id, selected);
    assert!(workspace.take_discovery_update().is_none());

    let scrolled = terminal.backend().to_string();
    press(&mut workspace, KeyCode::Char('f'));
    type_text(&mut workspace, " of computation");
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    press(&mut workspace, KeyCode::Esc);
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    assert_eq!(terminal.backend().to_string(), scrolled);

    press(&mut workspace, KeyCode::Char('j'));
    assert!(
        workspace
            .selected_paper()
            .unwrap()
            .title
            .starts_with("Paper 2 ")
    );
}

#[test]
fn wrapped_paper_scrollbar_clicks_drags_and_scrolls_without_opening_a_pdf() {
    let mut workspace = Workspace::default();
    let request = browse_galaxies(&mut workspace);
    complete_numbered_results(&mut workspace, request, 18, 12);
    let mut terminal = Terminal::new(TestBackend::new(54, 18)).unwrap();

    let (top, bottom) = scrollbar_endpoints(&workspace, &mut terminal);
    assert_eq!(terminal.backend().buffer()[top].symbol(), "▐");
    assert_eq!(terminal.backend().buffer()[bottom].symbol(), "▕");

    let area = terminal.backend().buffer().area;
    assert!(send_mouse(&mut workspace, area, bottom, LEFT_CLICK));
    let (_, bottom) = scrollbar_endpoints(&workspace, &mut terminal);
    assert_eq!(terminal.backend().buffer()[bottom].symbol(), "▐");
    assert!(terminal.backend().to_string().contains("Paper 18 is short"));

    assert!(send_mouse(&mut workspace, area, bottom, LEFT_CLICK));
    let outside = Position::new(0, 0);
    assert!(send_mouse(
        &mut workspace,
        area,
        outside,
        MouseEventKind::Drag(MouseButton::Left)
    ));
    assert!(send_mouse(
        &mut workspace,
        area,
        outside,
        MouseEventKind::Up(MouseButton::Left)
    ));
    assert!(!send_mouse(
        &mut workspace,
        area,
        bottom,
        MouseEventKind::Drag(MouseButton::Left)
    ));
    let (top, _) = scrollbar_endpoints(&workspace, &mut terminal);
    assert_eq!(terminal.backend().buffer()[top].symbol(), "▐");
    assert!(terminal.backend().to_string().contains("Paper 1 measures"));

    let previous = workspace.selected_paper().unwrap().id.to_string();
    assert!(send_mouse(
        &mut workspace,
        area,
        top,
        MouseEventKind::ScrollDown
    ));
    let next = workspace.selected_paper().unwrap().id.to_string();
    assert_eq!(next, previous);
    press(&mut workspace, KeyCode::End);
    let (_, bottom) = scrollbar_endpoints(&workspace, &mut terminal);
    assert_eq!(terminal.backend().buffer()[bottom].symbol(), "▐");
    assert_eq!(
        workspace.selected_paper().unwrap().title,
        "Paper 18 is short"
    );
    assert!(workspace.active_document().is_none());
}

#[test]
fn category_scrollbar_hides_after_filtering_and_reappears_when_cleared() {
    let mut workspace = Workspace::default();
    open_shortcut(&mut workspace);
    expand_computer_science(&mut workspace);

    let mut terminal = Terminal::new(TestBackend::new(52, 18)).unwrap();
    let (top, bottom) = scrollbar_endpoints(&workspace, &mut terminal);
    let area = terminal.backend().buffer().area;
    assert_eq!(terminal.backend().buffer()[top].symbol(), "▐");
    assert!(send_mouse(&mut workspace, area, bottom, LEFT_CLICK));
    let (_, bottom) = scrollbar_endpoints(&workspace, &mut terminal);
    assert_eq!(terminal.backend().buffer()[bottom].symbol(), "▐");

    assert!(send_mouse(&mut workspace, area, bottom, LEFT_CLICK));
    assert!(send_mouse(
        &mut workspace,
        area,
        top,
        MouseEventKind::Drag(MouseButton::Left)
    ));
    assert!(send_mouse(
        &mut workspace,
        area,
        top,
        MouseEventKind::Up(MouseButton::Left)
    ));
    assert!(send_mouse(
        &mut workspace,
        area,
        top,
        MouseEventKind::ScrollDown
    ));

    press(&mut workspace, KeyCode::Char('f'));
    type_text(&mut workspace, "Astrophysics of Galaxies");
    press(&mut workspace, KeyCode::Enter);
    let filtered = render(&workspace, 52, 18);
    assert!(filtered.contains("Astrophysics of Galaxies"), "{filtered}");
    assert!(!filtered.contains(['▐', '▕']), "{filtered}");

    press(&mut workspace, KeyCode::Char('f'));
    let _ = workspace.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    press(&mut workspace, KeyCode::Enter);
    let cleared = render(&workspace, 52, 18);
    assert!(cleared.contains('▐') && cleared.contains('▕'), "{cleared}");
}

fn scrollbar_endpoints(
    workspace: &Workspace,
    terminal: &mut Terminal<TestBackend>,
) -> (Position, Position) {
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    let buffer = terminal.backend().buffer();
    let x = find_label(buffer, "▐").x;
    let mut rows = buffer
        .area
        .rows()
        .map(|row| Position::new(x, row.y))
        .filter(|&point| matches!(buffer[point].symbol(), "▐" | "▕"));
    let first = rows.next().unwrap();
    let last = rows.next_back().unwrap();
    (first, last)
}

#[test]
fn favorites_and_rank_controls_keep_the_paper_scrollbar_in_sync() {
    let mut workspace = Workspace::default();
    let recent = browse_galaxies(&mut workspace);
    complete_numbered_results(&mut workspace, recent, 18, 14);

    let mut terminal = Terminal::new(TestBackend::new(56, 19)).unwrap();
    let (_, bottom) = scrollbar_endpoints(&workspace, &mut terminal);
    let area = terminal.backend().buffer().area;
    assert!(send_mouse(&mut workspace, area, bottom, LEFT_CLICK));
    let selected = workspace.selected_paper().unwrap().id.clone();
    assert!(render(&workspace, 56, 19).contains("Paper 18 is short"));

    press(&mut workspace, KeyCode::Tab);
    assert!(mouse_at(
        &mut workspace,
        &mut terminal,
        "☆   astro.GA",
        LEFT_CLICK
    ));
    assert!(mouse_at(
        &mut workspace,
        &mut terminal,
        "Favorites",
        LEFT_CLICK
    ));
    let favorites = render(&workspace, 56, 19);
    assert_galaxies_favorite(&favorites);
    assert!(!favorites.contains(['▐', '▕']), "{favorites}");
    assert!(workspace.take_discovery_update().is_none());

    press(&mut workspace, KeyCode::Tab);
    let (_, bottom) = scrollbar_endpoints(&workspace, &mut terminal);
    assert_eq!(terminal.backend().buffer()[bottom].symbol(), "▐");
    assert_eq!(workspace.selected_paper().unwrap().id, selected);

    assert!(mouse_at(
        &mut workspace,
        &mut terminal,
        "Recent",
        LEFT_CLICK
    ));
    let popular = workspace.take_discovery_update().unwrap();
    assert_eq!(parameter(&popular, "search_query"), "cat:astro-ph.GA");
    complete_numbered_results(&mut workspace, popular, 18, 10);
    let (top, _) = scrollbar_endpoints(&workspace, &mut terminal);
    assert_eq!(terminal.backend().buffer()[top].symbol(), "▐");
    assert!(terminal.backend().to_string().contains("(1/18)"));

    assert!(mouse_at(
        &mut workspace,
        &mut terminal,
        "Any date",
        LEFT_CLICK
    ));
    let week = workspace.take_discovery_update().unwrap();
    assert!(parameter(&week, "search_query").contains("submittedDate"));
    complete(&mut workspace, week, EMPTY);
    let filtered = render(&workspace, 56, 19);
    assert!(filtered.contains("No papers found"), "{filtered}");
    assert!(!filtered.contains(['▐', '▕']), "{filtered}");
}

#[test]
fn browse_hover_follows_visible_records_without_moving_selection() {
    let mut workspace = Workspace::default();
    let request = browse_galaxies(&mut workspace);
    complete_numbered_results(&mut workspace, request, 18, 0);
    let mut terminal = Terminal::new(TestBackend::new(132, 32)).unwrap();

    for (width, height) in [(132, 32), (61, 23)] {
        terminal.backend_mut().resize(width, height);
        press(&mut workspace, KeyCode::Home);
        terminal.draw(|frame| workspace.draw(frame)).unwrap();

        let baseline = terminal.backend().buffer().clone();
        let selected = workspace.selected_paper().unwrap().id.clone();
        let first = find_label(&baseline, "Author 1");
        let second = find_label(&baseline, "Author 2");
        let title = find_label(&baseline, "Paper 2 is short");
        let separator = Position::new(second.x, second.y - 2);

        assert!(send_mouse(
            &mut workspace,
            baseline.area,
            second,
            MouseEventKind::Moved
        ));
        terminal.draw(|frame| workspace.draw(frame)).unwrap();
        let hovered = terminal.backend().buffer();

        assert_ne!(hovered[second].bg, baseline[second].bg);
        assert_eq!(hovered[title].bg, hovered[second].bg);
        assert_eq!(hovered[first], baseline[first]);
        assert_eq!(workspace.selected_paper().unwrap().id, selected);

        assert!(send_mouse(
            &mut workspace,
            baseline.area,
            separator,
            MouseEventKind::Moved
        ));
        terminal.draw(|frame| workspace.draw(frame)).unwrap();
        assert_eq!(terminal.backend().buffer(), &baseline);
    }
}

#[test]
fn browse_subject_star_and_wrapped_row_have_separate_hover_feedback() {
    let mut workspace = Workspace::default();
    open_shortcut(&mut workspace);
    expand_computer_science(&mut workspace);
    let mut terminal = Terminal::new(TestBackend::new(110, 28)).unwrap();
    terminal.draw(|frame| workspace.draw(frame)).unwrap();

    let baseline = terminal.backend().buffer().clone();
    let star = find_label(&baseline, "☆   cs.AI");
    let title = find_label(&baseline, "Artificial");
    let continuation = find_label(&baseline, "Intelligence");

    assert!(send_mouse(
        &mut workspace,
        baseline.area,
        star,
        MouseEventKind::Moved
    ));
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    let star_hovered = terminal.backend().buffer();
    assert_ne!(star_hovered[star].fg, baseline[star].fg);
    assert_eq!(star_hovered[title], baseline[title]);

    assert!(send_mouse(
        &mut workspace,
        baseline.area,
        continuation,
        MouseEventKind::Moved
    ));
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    let row_hovered = terminal.backend().buffer();
    assert_eq!(row_hovered[star].bg, row_hovered[title].bg);
    assert_ne!(row_hovered[title].bg, baseline[title].bg);
    assert_eq!(row_hovered[title].bg, row_hovered[continuation].bg);
    assert!(workspace.take_discovery_update().is_none());
}

fn next_page(workspace: &mut Workspace, start: usize) -> Request {
    let request = workspace.take_discovery_update().unwrap();
    let endpoint = reqwest::Url::parse("http://localhost/query").unwrap();
    let url = Search::new(request.query.as_ref().unwrap())
        .unwrap()
        .url(&endpoint);
    let offset = url.query_pairs().find(|(key, _)| key == "start").unwrap();

    assert_eq!(offset.1, start.to_string());
    assert_eq!(parameter(&request, "max_results"), "25");
    request
}

#[test]
fn prefetch_timeout_waits_for_navigation_and_rejects_late_completions() {
    let mut workspace = Workspace::default();
    let first = browse_galaxies(&mut workspace);
    complete_numbered_results(&mut workspace, first, 25, 0);
    let page = next_page(&mut workspace, 25);
    press(&mut workspace, KeyCode::End);

    let mut terminal = Terminal::new(TestBackend::new(58, 18)).unwrap();
    let anchor = find_label_after_draw(&workspace, &mut terminal, "Paper 25");
    let before = render(&workspace, 58, 18);
    assert!(before.contains("Loading papers…"), "{before}");

    let timeout = Completion {
        generation: page.generation,
        result: Err("request timed out after 15 seconds".into()),
    };
    assert!(workspace.finish_discovery(timeout));
    workspace.poll();

    let stopped = render(&workspace, 58, 18);
    let position = find_label_after_draw(&workspace, &mut terminal, "Paper 25");
    assert_eq!(position, anchor, "{stopped}");
    assert!(stopped.contains("(25/25)"), "{stopped}");
    assert!(!stopped.contains("Loading papers…"), "{stopped}");
    assert!(workspace.take_discovery_update().is_none());

    press(&mut workspace, KeyCode::Down);
    let retry = next_page(&mut workspace, 25);
    press(&mut workspace, KeyCode::Down);
    assert!(workspace.take_discovery_update().is_none());

    complete(&mut workspace, page, EMPTY);
    complete(&mut workspace, retry, PAPERS);
    assert!(render(&workspace, 120, 26).contains("(25/27)"));
    assert!(workspace.take_discovery_update().is_none());
}

#[test]
fn prefetch_buffers_one_page_and_uses_raw_offsets_after_overlap() {
    let mut workspace = Workspace::default();
    let first = browse_galaxies(&mut workspace);
    complete_numbered_results(&mut workspace, first, 25, 0);
    let page = next_page(&mut workspace, 25);

    let original = parse_feed(PAPERS).unwrap().remove(0);
    let mut papers: Vec<_> = (26..=50)
        .map(|number| {
            let mut paper = original.clone();
            paper.id = PaperId::new(format!("2501.{number:05}"), NonZeroU32::MIN);
            paper
        })
        .collect();
    papers[0].id = workspace.selected_paper().unwrap().id.clone();
    workspace.finish_discovery(Completion {
        generation: page.generation,
        result: Ok(FeedResults::Papers(papers)),
    });
    assert!(render(&workspace, 120, 26).contains("(1/25)"));
    assert!(workspace.take_discovery_update().is_none());

    press(&mut workspace, KeyCode::End);
    assert!(render(&workspace, 120, 26).contains("(25/49)"));
    let third = next_page(&mut workspace, 50);

    type_text(&mut workspace, "/stars");
    press(&mut workspace, KeyCode::Enter);
    let search = workspace.take_discovery_update().unwrap();
    complete_numbered_results(&mut workspace, search, 25, 0);
    let text_page = next_page(&mut workspace, 25);
    assert_eq!(parameter(&text_page, "sortBy"), "relevance");

    complete(&mut workspace, third, PAPERS);
    press(&mut workspace, KeyCode::End);
    assert!(render(&workspace, 120, 26).contains("(25/25)"));
    complete(&mut workspace, text_page, EMPTY);
    press(&mut workspace, KeyCode::Down);
    assert!(workspace.take_discovery_update().is_none());
}

#[test]
fn wheel_appends_prefetched_results_without_moving_selection() {
    let mut workspace = Workspace::default();
    let first = browse_galaxies(&mut workspace);
    complete_numbered_results(&mut workspace, first, 25, 0);
    let page = next_page(&mut workspace, 25);
    complete(&mut workspace, page, PAPERS);

    let mut terminal = Terminal::new(TestBackend::new(54, 18)).unwrap();
    let (top, _) = scrollbar_endpoints(&workspace, &mut terminal);
    let area = terminal.backend().buffer().area;
    for _ in 0..100 {
        send_mouse(&mut workspace, area, top, MouseEventKind::ScrollDown);
    }

    assert!(render(&workspace, 54, 18).contains("(1/27)"));
}

#[test]
fn a_parent_disclosure_and_star_are_separate_from_its_paper_query() {
    for (width, height) in [(141, 35), (58, 18)] {
        let mut workspace = Workspace::default();
        open_shortcut(&mut workspace);
        expand_computer_science(&mut workspace);
        press(&mut workspace, KeyCode::Down);

        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        assert!(mouse_at(
            &mut workspace,
            &mut terminal,
            "▸ ☆   cs.AI",
            LEFT_CLICK
        ));
        assert!(workspace.take_discovery_update().is_none());

        press(&mut workspace, KeyCode::Down);
        let expanded = render(&workspace, width, height);
        assert!(expanded.contains("cs.LG"), "{expanded}");
        press(&mut workspace, KeyCode::Left);

        assert!(mouse_at(
            &mut workspace,
            &mut terminal,
            "☆   cs.AI",
            LEFT_CLICK
        ));
        assert!(workspace.take_discovery_update().is_none());
        assert!(mouse_at(&mut workspace, &mut terminal, "cs.AI", LEFT_CLICK));

        let query = workspace.take_discovery_update().unwrap().query.unwrap();
        assert_eq!(query.route(), Route::Arxiv(Some("cs.AI")));
    }
}

fn seed_historical_stars(profile: &std::path::Path, ids: &[&str]) {
    let library = profile.join("library");
    let settings = library.join("workspace");
    std::fs::create_dir_all(&settings).unwrap();

    let stars: serde_json::Map<_, _> = ids
        .iter()
        .map(|id| (id.to_string(), serde_json::Value::Null))
        .collect();
    let preferences = serde_json::json!({
        "stars": stars,
        "following": {},
    });
    std::fs::write(
        settings.join("discover-favorites.json"),
        preferences.to_string(),
    )
    .unwrap();
}

fn open_historical_favorites(profile: &std::path::Path, ids: &[&str]) -> Workspace {
    seed_historical_stars(profile, ids);
    let mut workspace =
        Workspace::with_profile(profile.join("library"), profile.join("pdf")).unwrap();
    open_shortcut(&mut workspace);
    press(&mut workspace, KeyCode::Char('v'));
    workspace
}

#[test]
fn mixed_favorites_keep_their_columns_when_following_and_scrolling() {
    let subjects = [
        ("cs.AI", "Artificial"),
        ("astro.CO", "Cosmology"),
        ("hep-ex", "High Energy"),
        ("cs.CTM", "Computational"),
        ("cs.CGCA", "Computer"),
    ];

    for (width, height, continuation) in [(141, 35, "Intelligence"), (58, 18, "Design")] {
        let mut workspace = Workspace::default();
        open_shortcut(&mut workspace);
        for (code, _) in subjects {
            filter_subjects(&mut workspace, code);
            press(&mut workspace, KeyCode::Char('s'));
        }

        filter_subjects(&mut workspace, "");
        press(&mut workspace, KeyCode::Char('v'));
        press(&mut workspace, KeyCode::Home);

        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let code_column = find_label_after_draw(&workspace, &mut terminal, "cs.AI").x;
        let name_column = find_label(terminal.backend().buffer(), "Artificial").x;
        assert!(name_column > code_column + "astro.CO".len() as u16);

        for (key, marker) in [
            (None, "★   cs.AI"),
            (Some('w'), "★ ✦ cs.AI"),
            (Some('w'), "★   cs.AI"),
        ] {
            if let Some(key) = key {
                press(&mut workspace, KeyCode::Char(key));
            }

            find_label_after_draw(&workspace, &mut terminal, marker);
            let buffer = terminal.backend().buffer();
            for (code, name) in subjects {
                let position = find_label(buffer, code);
                assert_eq!(position.x, code_column, "{code}");
                assert_eq!(
                    find_label(buffer, name),
                    Position::new(name_column, position.y)
                );
            }
            assert_eq!(find_label(buffer, continuation).x, name_column);
        }

        // Scroll the longest code out of view without changing the pane width.
        let mut short = Terminal::new(TestBackend::new(width, 12)).unwrap();
        let first = find_label_after_draw(&workspace, &mut short, "cs.AI");
        let first_name = find_label(short.backend().buffer(), "Artificial");

        press(&mut workspace, KeyCode::End);
        let last = find_label_after_draw(&workspace, &mut short, "cs.CGCA");
        let buffer = short.backend().buffer();
        assert!(!short.backend().to_string().contains("astro.CO"));
        assert_eq!(last.x, first.x);
        assert_eq!(find_label(buffer, "Computer").x, first_name.x);
    }
}

#[test]
fn narrow_favorites_stack_codes_to_keep_field_names_intact() {
    let mut workspace = Workspace::default();
    open_shortcut(&mut workspace);
    for subject in ["cs.LG", "Neuroscience"] {
        filter_subjects(&mut workspace, subject);
        press(&mut workspace, KeyCode::Char('s'));
    }

    filter_subjects(&mut workspace, "");
    press(&mut workspace, KeyCode::Char('v'));

    let mut terminal = Terminal::new(TestBackend::new(25, 18)).unwrap();
    let code = find_label_after_draw(&workspace, &mut terminal, "cs.LG");
    let buffer = terminal.backend().buffer();
    assert_eq!(find_label(buffer, "Machine").y, code.y + 1);
    assert_eq!(find_label(buffer, "Neuroscience").x, code.x);
}

#[test]
fn folded_topic_filter_in_favorites_keeps_the_exact_paper_scope() {
    let profile = tempfile::tempdir().unwrap();
    let mut workspace = open_historical_favorites(profile.path(), &["d422"]);

    for term in ["Dental Erosion and Treatment", "T11958", "topic:T11958"] {
        filter_subjects(&mut workspace, term);
        let results = render(&workspace, 58, 18);
        assert!(
            results.contains("Dental Erosion and Treatment"),
            "{results}"
        );
    }

    press(&mut workspace, KeyCode::Enter);
    let topic = Route::OpenAlex(Some(OpenAlexFilter::Topic("T11958")));
    let request = workspace.take_discovery_update().unwrap();
    assert_eq!(request.query.unwrap().route(), topic);

    filter_subjects(&mut workspace, "");
    let tree = render(&workspace, 58, 18);
    assert!(tree.contains("T11958"), "{tree}");
    assert!(workspace.take_discovery_update().is_none());

    press(&mut workspace, KeyCode::Char('/'));
    type_text(&mut workspace, "enamel");
    press(&mut workspace, KeyCode::Enter);
    let query = workspace.take_discovery_update().unwrap().query.unwrap();
    assert_eq!(query.route(), topic);
    assert_eq!(query.terms(), ["enamel"]);
}

#[test]
fn applied_subject_filter_marks_overflow_without_changing_the_native_code() {
    let mut workspace = Workspace::default();
    open_shortcut(&mut workspace);
    filter_subjects(&mut workspace, "physics.acc-ph");

    let wide = render(&workspace, 141, 35);
    let filter = wide.lines().find(|line| line.contains("Filter")).unwrap();
    assert!(filter.contains('…') && filter.contains("acc-ph"), "{wide}");
    assert!(wide.contains("phys.ACC"), "{wide}");

    press(&mut workspace, KeyCode::Char('f'));
    let editing = render(&workspace, 58, 18);
    assert!(editing.contains("physics.acc-ph▏"), "{editing}");

    press(&mut workspace, KeyCode::Enter);
    press(&mut workspace, KeyCode::Enter);
    let query = workspace.take_discovery_update().unwrap().query.unwrap();
    assert_eq!(query.route(), Route::Arxiv(Some("physics.acc-ph")));
}

#[test]
fn subject_identity_distinguishes_native_field_and_domain_headings() {
    let profile = tempfile::tempdir().unwrap();
    let mut workspace = open_historical_favorites(profile.path(), &["d218", "d260"]);

    for (key, title) in [
        ("field:33", "Social Science Disciplines"),
        ("domain:2", "Social Sciences"),
    ] {
        filter_subjects(&mut workspace, key);
        press(&mut workspace, KeyCode::Enter);

        let papers = render(&workspace, 58, 18);
        assert!(papers.contains(title), "{papers}");

        press(&mut workspace, KeyCode::Char('/'));
        let search = render(&workspace, 58, 18);
        assert!(search.contains(title), "{search}");
        press(&mut workspace, KeyCode::Esc);
    }
}

#[test]
fn display_codes_and_native_filters_share_a_row_but_request_distinct_scopes() {
    let mut workspace = Workspace::default();
    open_shortcut(&mut workspace);

    for (key, display, expected) in [
        (
            "field:33",
            "Social Science Disciplines",
            Route::OpenAlex(Some(OpenAlexFilter::Field("33"))),
        ),
        ("phys.BIO", "phys.BIO", Route::Arxiv(Some("physics.bio-ph"))),
        (
            "subfield:1304",
            "phys.BIO",
            Route::OpenAlex(Some(OpenAlexFilter::Subfield("1304"))),
        ),
        ("cs.AR", "cs.AR", Route::Arxiv(Some("cs.AR"))),
        (
            "subfield:1708",
            "cs.AR",
            Route::OpenAlex(Some(OpenAlexFilter::Subfield("1708"))),
        ),
        ("eess.SY", "eess.SY", Route::Arxiv(Some("eess.SY"))),
        (
            "subfield:2207",
            "eess.SY",
            Route::OpenAlex(Some(OpenAlexFilter::Subfield("2207"))),
        ),
        ("cs.SY", "eess.SY", Route::Arxiv(Some("cs.SY"))),
        ("stat.ML", "cs.LG", Route::Arxiv(Some("stat.ML"))),
        ("cs.LG", "cs.LG", Route::Arxiv(Some("cs.LG"))),
        (
            "Social Sciences",
            "Social Science Disciplines",
            Route::OpenAlex(Some(OpenAlexFilter::Field("33"))),
        ),
    ] {
        filter_subjects(&mut workspace, key);
        let rows = render(&workspace, 58, 18);
        assert!(rows.contains(display), "{rows}");

        press(&mut workspace, KeyCode::Enter);
        let query = workspace.take_discovery_update().unwrap().query.unwrap();
        assert_eq!(query.route(), expected, "{key}");
    }
}

#[test]
fn filtered_stars_on_parent_and_leaf_do_not_choose_or_follow_them() {
    for (width, height) in [(141, 35), (80, 24), (60, 18), (58, 18)] {
        let mut workspace = Workspace::default();
        open_shortcut(&mut workspace);
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();

        for code in ["cs.AI", "cs.LG"] {
            filter_subjects(&mut workspace, code);
            let outline = format!("☆   {code}");
            assert!(mouse_at(
                &mut workspace,
                &mut terminal,
                &outline,
                LEFT_CLICK
            ));

            let screen = render(&workspace, width, height);
            assert!(screen.contains(&format!("★   {code}")), "{screen}");
            assert!(!screen.contains("Unfollow"), "{screen}");
            assert!(workspace.take_discovery_update().is_none());
            assert!(workspace.take_inbox_request().is_none());
        }

        filter_subjects(&mut workspace, "");
        press(&mut workspace, KeyCode::Char('v'));
        let screen = render(&workspace, width, height);
        for code in ["cs.AI", "cs.LG"] {
            assert!(screen.contains(&format!("★   {code}")), "{screen}");
        }

        assert!(mouse_at(&mut workspace, &mut terminal, "cs.LG", LEFT_CLICK));
        let query = workspace.take_discovery_update().unwrap().query.unwrap();
        assert_eq!(query.route(), Route::Arxiv(Some("cs.LG")));

        press(&mut workspace, KeyCode::Tab);
        press(&mut workspace, KeyCode::Char('s'));
        let remaining = render(&workspace, width, height);
        assert!(!remaining.contains("★   cs.LG"), "{remaining}");
        assert!(remaining.contains("★   cs.AI"), "{remaining}");
    }
}

#[test]
fn follow_and_star_mouse_controls_change_only_the_named_membership() {
    for (width, height) in [(141, 35), (58, 18)] {
        let mut workspace = Workspace::default();
        open_shortcut(&mut workspace);
        filter_subjects(&mut workspace, "cs.AI");
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();

        assert!(mouse_at(
            &mut workspace,
            &mut terminal,
            "Follow",
            LEFT_CLICK
        ));
        let following = render(&workspace, width, height);
        assert!(following.contains("☆ ✦ cs.AI"), "{following}");
        assert!(
            screen_text(&following).contains("w Unfollow"),
            "{following}"
        );

        let star = find_label_after_draw(&workspace, &mut terminal, "☆ ✦ cs.AI");
        let screen = terminal.backend().buffer().area;
        let padding = Position::new(star.x + 1, star.y);
        for point in [star, padding, star] {
            assert!(send_mouse(&mut workspace, screen, point, LEFT_CLICK));
            let row = render(&workspace, width, height);
            let expected = if point == star {
                "★ ✦ cs.AI"
            } else {
                "☆ ✦ cs.AI"
            };
            assert!(row.contains(expected), "{row}");
            assert!(screen_text(&row).contains("w Unfollow"), "{row}");
        }

        assert!(mouse_at(
            &mut workspace,
            &mut terminal,
            "Unfollow",
            LEFT_CLICK
        ));
        let starred = render(&workspace, width, height);
        assert!(starred.contains("★   cs.AI"), "{starred}");
        assert!(screen_text(&starred).contains("w Follow"), "{starred}");
        assert!(workspace.take_discovery_update().is_none());
    }
}

#[test]
fn imported_stars_start_on_the_first_actual_subscription_in_sidebar_order() {
    for (codes, expected) in [
        (["cs.PL", "stat.ML"], "cs.PL"),
        (["cs.SY", "eess.SY"], "cs.SY"),
    ] {
        let profile = tempfile::tempdir().unwrap();
        let library = profile.path().join("library");
        let settings = library.join("workspace");
        std::fs::create_dir_all(&settings).unwrap();
        let file = settings.join("discover-favorites.json");
        std::fs::write(file, serde_json::to_vec(&codes).unwrap()).unwrap();

        let mut workspace = Workspace::with_profile(library, profile.path().join("pdf")).unwrap();
        wait_for_discovery_text(&mut workspace, "Loading papers");
        let request = workspace.take_discovery_update().unwrap();
        assert_eq!(request.query.unwrap().route(), Route::Arxiv(Some(expected)));
    }
}

#[test]
fn favorites_show_and_open_the_exact_saved_native_scope_after_restart() {
    for (key, name, expected) in [
        ("stat.ML", "Machine Learning", Route::Arxiv(Some("stat.ML"))),
        (
            "subfield:1708",
            "Hardware and Architecture",
            Route::OpenAlex(Some(OpenAlexFilter::Subfield("1708"))),
        ),
        (
            "T12618",
            "Botany and Plant Ecology Studies",
            Route::OpenAlex(Some(OpenAlexFilter::Topic("T12618"))),
        ),
    ] {
        let profile = tempfile::tempdir().unwrap();
        let reopen = || {
            Workspace::with_profile(profile.path().join("library"), profile.path().join("pdf"))
                .unwrap()
        };

        if key == "T12618" {
            seed_historical_stars(profile.path(), &["d1416"]);
        } else {
            let mut workspace = reopen();
            open_shortcut(&mut workspace);
            filter_subjects(&mut workspace, key);
            press(&mut workspace, KeyCode::Char('s'));
        }

        let mut restarted = reopen();
        wait_for_discovery_text(&mut restarted, "Loading papers");
        let startup = restarted.take_discovery_update().unwrap();
        assert_eq!(startup.query.unwrap().route(), expected);
        press(&mut restarted, KeyCode::Char('g'));
        restarted.take_discovery_update();
        press(&mut restarted, KeyCode::Char('v'));

        let screen = render(&restarted, 58, 18);
        assert!(screen.contains(key), "{screen}");
        assert!(screen_text(&screen).contains(name), "{screen}");
        assert!(screen_text(&screen).contains("v Lists"), "{screen}");

        press(&mut restarted, KeyCode::Enter);
        let request = restarted.take_discovery_update().unwrap();
        assert_eq!(request.query.unwrap().route(), expected);
        assert!(restarted.take_inbox_request().is_none());
    }
}

#[test]
fn compact_follow_action_names_the_filtered_alias_and_keeps_lists_visible() {
    let mut workspace = Workspace::default();
    open_shortcut(&mut workspace);
    filter_subjects(&mut workspace, "stat.ML");
    press(&mut workspace, KeyCode::Char('s'));

    for (key, action) in [
        ("stat.ML", "Follow"),
        ("cs.LG", "Follow"),
        ("stat.ML", "Unfollow"),
        ("cs.LG", "Unfollow"),
    ] {
        filter_subjects(&mut workspace, key);
        let compact = screen_text(&render(&workspace, 58, 18));
        assert!(compact.contains(&format!("w {action} {key}")), "{compact}");
        assert!(compact.contains("v Lists"), "{compact}");

        press(&mut workspace, KeyCode::Char('w'));
        assert!(workspace.take_discovery_update().is_none());
    }
}

#[test]
fn compact_retry_stays_with_papers_and_leaves_room_for_subject_controls() {
    let mut workspace = Workspace::default();
    open_shortcut(&mut workspace);
    filter_subjects(&mut workspace, "stat.ML");
    press(&mut workspace, KeyCode::Char('s'));
    press(&mut workspace, KeyCode::Char('w'));
    press(&mut workspace, KeyCode::Enter);

    let request = workspace.take_discovery_update().unwrap();
    complete(&mut workspace, request, API_ERROR);
    let papers = render(&workspace, 58, 18);
    assert!(screen_text(&papers).contains("r Retry"), "{papers}");

    press(&mut workspace, KeyCode::Tab);
    let subjects = screen_text(&render(&workspace, 58, 18));
    for control in ["s Unstar", "w Unfollow stat.ML", "f Filter", "v Lists"] {
        assert!(subjects.contains(control), "{subjects}");
    }

    press(&mut workspace, KeyCode::Tab);
    let papers = render(&workspace, 58, 18);
    assert!(screen_text(&papers).contains("r Retry"), "{papers}");
}

#[test]
fn browsable_branches_use_the_same_text_color_as_leaves() {
    for (width, height) in [(141, 35), (58, 18)] {
        let mut workspace = Workspace::default();
        open_shortcut(&mut workspace);
        expand_computer_science(&mut workspace);
        press(&mut workspace, KeyCode::Down);
        press(&mut workspace, KeyCode::Right);

        // Move past cs.CTM so the branch and its neighboring leaf are both unselected.
        for _ in 0..7 {
            press(&mut workspace, KeyCode::Down);
        }

        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| workspace.draw(frame)).unwrap();
        let buffer = terminal.backend().buffer();

        let disclosure = find_label(buffer, "▸ ☆   cs.CTM");
        let code = find_label(buffer, "cs.CTM");
        let branch = find_label(buffer, "Computational");
        let leaf = find_label(buffer, "Computation");

        let leaf_code = find_label(buffer, "cs.CL");
        assert_eq!(leaf.y, leaf_code.y);
        assert_eq!(branch.y, code.y + u16::from(width == 141));
        assert_ne!(leaf.y, branch.y);
        assert_eq!(buffer[code].fg, theme::ACCENT);
        assert_eq!(buffer[disclosure].fg, theme::TEXT);
        assert_eq!(buffer[branch].fg, theme::TEXT);
        assert_eq!(buffer[leaf].fg, theme::TEXT);
    }
}

#[test]
fn mathematics_disclosures_end_the_guide_before_the_star() {
    for (width, height) in [(141, 35), (58, 18)] {
        let mut workspace = Workspace::default();
        open_shortcut(&mut workspace);
        press(&mut workspace, KeyCode::End);

        // Mathematics is the ninth field from the end of the collapsed tree.
        for _ in 0..8 {
            press(&mut workspace, KeyCode::Up);
        }

        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        find_label_after_draw(&workspace, &mut terminal, "▸ ☆   Mathematics");
        press(&mut workspace, KeyCode::Right);
        press(&mut workspace, KeyCode::Down);

        let branch = find_label_after_draw(&workspace, &mut terminal, "├▸ ☆   math.ANT");
        assert!(mouse_at(
            &mut workspace,
            &mut terminal,
            "▸ ☆   math.ANT",
            LEFT_CLICK
        ));
        assert!(workspace.take_discovery_update().is_none());

        let expanded = find_label_after_draw(&workspace, &mut terminal, "├▾ ☆   math.ANT");
        assert_eq!(expanded.x, branch.x);
        press(&mut workspace, KeyCode::Down);
        find_label_after_draw(&workspace, &mut terminal, "│ ├─ ☆   math.AC");

        filter_subjects(&mut workspace, "math.AC");
        find_label_after_draw(&workspace, &mut terminal, "└▾ ☆   math.ANT");
        find_label(terminal.backend().buffer(), "  └─ ☆   math.AC");
    }
}

#[test]
fn sibling_branches_and_leaves_share_the_same_clickable_star_column() {
    for (width, height) in [(141, 35), (58, 18)] {
        let mut workspace = Workspace::default();
        open_shortcut(&mut workspace);
        expand_computer_science(&mut workspace);
        press(&mut workspace, KeyCode::Down);
        press(&mut workspace, KeyCode::Down);

        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let branch = find_label_after_draw(&workspace, &mut terminal, "☆   cs.AI");
        let leaf = find_label(terminal.backend().buffer(), "☆   cs.CL");
        assert_eq!(branch.x, leaf.x);

        for code in ["cs.CL", "cs.AI"] {
            let target = format!("☆   {code}");
            assert!(mouse_at(&mut workspace, &mut terminal, &target, LEFT_CLICK));
            let screen = render(&workspace, width, height);
            assert!(screen.contains(&format!("★   {code}")), "{screen}");
            assert!(workspace.take_discovery_update().is_none());
        }
    }
}

#[test]
fn filtered_paths_reveal_matches_and_restore_the_prior_tree() {
    for (width, height) in [(141, 35), (58, 18)] {
        let mut workspace = Workspace::default();
        open_shortcut(&mut workspace);
        press(&mut workspace, KeyCode::Right);
        press(&mut workspace, KeyCode::End);
        let original = render(&workspace, width, height);

        press(&mut workspace, KeyCode::Char('f'));
        type_text(&mut workspace, "Scie");
        let draft = render(&workspace, width, height);
        assert!(draft.contains("Agriculture & Biology"), "{draft}");
        press(&mut workspace, KeyCode::Esc);
        assert_eq!(render(&workspace, width, height), original);

        for term in ["Machine Learning", "cs.LG"] {
            filter_subjects(&mut workspace, term);
            let screen = render(&workspace, width, height);
            for label in ["Computer Science", "cs.AI", "cs.LG", "Machine", "Learning"] {
                assert!(screen.contains(label), "{screen}");
            }

            press(&mut workspace, KeyCode::Esc);
            assert_eq!(render(&workspace, width, height), original);
        }

        for clear_with_escape in [true, false] {
            filter_subjects(&mut workspace, "cs.LG");
            press(&mut workspace, KeyCode::Char('v'));
            if clear_with_escape {
                press(&mut workspace, KeyCode::Esc);
            } else {
                filter_subjects(&mut workspace, "");
            }

            press(&mut workspace, KeyCode::Char('v'));
            assert_eq!(render(&workspace, width, height), original);
        }

        for term in ["T13608", "domain:2", "zznothing"] {
            filter_subjects(&mut workspace, term);
            assert!(render(&workspace, width, height).contains("No matching categories"));
            press(&mut workspace, KeyCode::Enter);
            assert!(workspace.take_discovery_update().is_none());
        }

        filter_subjects(&mut workspace, "");
        assert_eq!(render(&workspace, width, height), original);
    }
}

#[test]
fn filtered_field_opens_when_clicking_the_reserved_disclosure_space() {
    for (width, height) in [(141, 35), (58, 18)] {
        let mut workspace = Workspace::default();
        open_shortcut(&mut workspace);
        filter_subjects(&mut workspace, "field:33");

        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        assert!(mouse_at(
            &mut workspace,
            &mut terminal,
            "  ☆   Social",
            LEFT_CLICK
        ));

        let query = workspace.take_discovery_update().unwrap().query.unwrap();
        assert_eq!(
            query.route(),
            Route::OpenAlex(Some(OpenAlexFilter::Field("33")))
        );
    }
}

#[test]
fn follow_openalex_from_browse_and_reopen_the_exact_scope_from_following() {
    for (key, subtitle, filter) in [
        ("field:17", "cs", OpenAlexFilter::Field("17")),
        ("med.ONC", "med.ONC", OpenAlexFilter::Subfield("2730")),
        (
            "subfield:2207",
            "OpenAlex",
            OpenAlexFilter::Subfield("2207"),
        ),
    ] {
        let profile = tempfile::tempdir().unwrap();
        let reopen = || {
            Workspace::with_profile(profile.path().join("library"), profile.path().join("pdf"))
                .unwrap()
        };

        let mut workspace = reopen();
        open_shortcut(&mut workspace);
        filter_subjects(&mut workspace, key);
        press(&mut workspace, KeyCode::Char('w'));
        wait_for_discovery_text(&mut workspace, "Unfollow");
        let compact = screen_text(&render(&workspace, 58, 18));
        assert!(compact.contains("w Unfollow"), "{compact}");
        assert!(compact.contains("v Lists"), "{compact}");
        assert!(workspace.take_inbox_request().is_none());
        drop(workspace);

        let mut restarted = reopen();
        let mut terminal = Terminal::new(TestBackend::new(141, 35)).unwrap();
        prefix(&mut restarted, 'r');
        assert!(mouse_at(
            &mut restarted,
            &mut terminal,
            "Following",
            LEFT_CLICK
        ));
        assert!(mouse_at(
            &mut restarted,
            &mut terminal,
            subtitle,
            LEFT_CLICK
        ));

        let expected = Route::OpenAlex(Some(filter));
        let request = restarted.take_discovery_update().unwrap();
        assert_eq!(request.query.unwrap().route(), expected);

        press(&mut restarted, KeyCode::Tab);
        let controls = screen_text(&render(&restarted, 58, 18));
        assert!(controls.contains("s Star"), "{controls}");
        assert!(controls.contains("w Unfollow"), "{controls}");

        // Selecting the same scope reuses its pending request. Cycling the
        // feed must stay on OpenAlex and skip the arXiv-only Hot feed.
        press(&mut restarted, KeyCode::Enter);
        assert!(restarted.take_discovery_update().is_none());

        for feed in ["Popular", "Recent"] {
            press(&mut restarted, KeyCode::Char('s'));
            let request = restarted.take_discovery_update().unwrap();
            assert_eq!(request.query.unwrap().route(), expected);

            let screen = render(&restarted, 141, 35);
            assert!(screen.contains(feed), "{screen}");
        }
    }
}

#[test]
fn subjects_show_independent_following_and_star_states_and_both_footer_actions() {
    for (width, height, sidebar_visible) in [(141, 35, true), (58, 18, false)] {
        for subject in [
            "Medicine", "cs.AI", "cs.CTM", "astro.CO", "med.CCM", "dec.GDS",
        ] {
            let mut workspace = Workspace::default();
            open_shortcut(&mut workspace);
            filter_subjects(&mut workspace, subject);

            for (key, starred, followed) in [
                (None, false, false),
                (Some('s'), true, false),
                (Some('w'), true, true),
                (Some('s'), false, true),
                (Some('w'), false, false),
            ] {
                if let Some(key) = key {
                    press(&mut workspace, KeyCode::Char(key));
                }

                let screen = render(&workspace, width, height);
                let marker = if starred { "★" } else { "☆" };
                let inbox = if followed { "✦" } else { " " };
                let row = format!("{marker} {inbox} {subject}");
                assert!(screen.contains(&row), "{screen}");
                assert_eq!(
                    screen.matches("Following").count(),
                    usize::from(followed && sidebar_visible),
                    "{screen}"
                );

                let controls = screen_text(&screen);
                let star = if starred { "s Unstar" } else { "s Star" };
                let follow = if followed { "w Unfollow" } else { "w Follow" };
                assert!(controls.contains(star), "{screen}");
                assert!(controls.contains(follow), "{screen}");
            }
        }
    }
}

#[test]
fn computer_science_siblings_keep_their_name_column_when_expanding_and_following() {
    for (width, height) in [(141, 35), (58, 18)] {
        let mut workspace = Workspace::default();
        open_shortcut(&mut workspace);
        expand_computer_science(&mut workspace);
        press(&mut workspace, KeyCode::Down);

        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let name = find_label_after_draw(&workspace, &mut terminal, "Artificial");
        press(&mut workspace, KeyCode::Right);
        let expanded = find_label_after_draw(&workspace, &mut terminal, "Artificial");
        assert_eq!(expanded.x, name.x);
        press(&mut workspace, KeyCode::Left);

        for code in [
            "cs.CL", "cs.CTM", "cs.CGCA", "cs.CNC", "cs.GT", "cs.CSA", "cs.CV", "cs.CR",
        ] {
            press(&mut workspace, KeyCode::Down);
            let position = find_label_after_draw(&workspace, &mut terminal, code);
            let buffer = terminal.backend().buffer();
            assert_eq!(buffer[position].bg, theme::SELECTION, "{code}");

            assert_eq!(buffer[(name.x, position.y)].bg, theme::SELECTION);
            if width == 58 && code == "cs.CV" {
                let title = find_label(buffer, "Computer Vision and Pattern");
                let continuation = find_label(buffer, "Recognition");
                assert_eq!(title, Position::new(name.x, position.y));
                assert_eq!(continuation, Position::new(name.x, position.y + 1));
            }

            // A long word can push just this name below its code.
            let stacked = buffer[(name.x, position.y)].symbol() == " ";
            let first_row = position.y + u16::from(stacked);
            let column = if stacked { position.x } else { name.x };
            assert_eq!(buffer[(column, first_row)].bg, theme::SELECTION, "{code}");

            for y in first_row..buffer.area.bottom() {
                if buffer[(column, y)].bg != theme::SELECTION {
                    break;
                }
                assert_eq!(buffer[(column - 1, y)].symbol(), " ", "{code}");
                assert_ne!(buffer[(column, y)].symbol(), " ", "{code}");
            }

            let before = buffer.clone();
            press(&mut workspace, KeyCode::Char('w'));
            let followed = find_label_after_draw(&workspace, &mut terminal, code);
            assert_eq!(followed, position, "{code}");
            let after = terminal.backend().buffer();
            let bell = &after[(position.x - 2, position.y)];
            assert!(["", "✦"].contains(&bell.symbol()));
            assert_eq!(after[(position.x - 1, position.y)].symbol(), " ", "{code}");

            let footer = find_label(after, "Unfollow");
            for y in position.y..footer.y {
                assert_eq!(before[(column, y)], after[(column, y)], "{code}");
            }
        }
    }
}

#[test]
fn medicine_stacks_only_the_name_that_needs_more_space() {
    for (width, height) in [(141, 35), (58, 18)] {
        let mut workspace = Workspace::default();
        open_shortcut(&mut workspace);
        filter_subjects(&mut workspace, "med.");

        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let anatomy = find_label_after_draw(&workspace, &mut terminal, "Anatomy");
        let buffer = terminal.backend().buffer();
        let anesthesia = find_label(buffer, "Anesthesiology");
        let short_code = find_label(buffer, "med.ANA");
        let long_code = find_label(buffer, "med.APM");
        assert_eq!(anatomy.y, short_code.y);

        if width == 141 {
            assert_eq!(anesthesia.x, long_code.x);
            assert_eq!(anesthesia.y, long_code.y + 1);
            assert_eq!(find_label(buffer, "Pain Medicine").x, anesthesia.x);
        } else {
            assert_eq!(anatomy.x, anesthesia.x);
            assert_eq!(anesthesia.y, long_code.y);
            find_label(buffer, "Anesthesiology and Pain Medicine");
        }
    }
}

#[test]
fn following_marker_tracks_the_exact_native_scope_in_favorites_and_after_restart() {
    let profile = tempfile::tempdir().unwrap();
    let reopen = || {
        Workspace::with_profile(profile.path().join("library"), profile.path().join("pdf")).unwrap()
    };

    let mut workspace = reopen();
    open_shortcut(&mut workspace);
    filter_subjects(&mut workspace, "stat.ML");
    press(&mut workspace, KeyCode::Char('w'));
    wait_for_discovery_text(&mut workspace, "Unfollow");
    press(&mut workspace, KeyCode::Char('s'));
    wait_for_discovery_text(&mut workspace, "Unstar");
    drop(workspace);

    let mut restarted = reopen();
    wait_for_discovery_text(&mut restarted, "Loading papers");
    filter_subjects(&mut restarted, "cs.LG");
    let primary = render(&restarted, 58, 18);
    assert!(!primary.contains("✦"), "{primary}");

    filter_subjects(&mut restarted, "stat.ML");
    press(&mut restarted, KeyCode::Char('v'));
    let favorite = render(&restarted, 58, 18);
    assert!(favorite.contains("★ ✦ stat.ML"), "{favorite}");
    assert!(
        screen_text(&favorite).contains("w Unfollow stat.ML"),
        "{favorite}"
    );
}

#[test]
fn blank_browse_clicks_switch_keyboard_focus_without_changing_either_selection() {
    for (width, height) in [(141, 35), (86, 18)] {
        let mut workspace = Workspace::default();
        open_shortcut(&mut workspace);
        filter_subjects(&mut workspace, "cs.LG");
        press(&mut workspace, KeyCode::Enter);
        let request = workspace.take_discovery_update().unwrap();
        complete(&mut workspace, request, PAPERS);

        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let subjects = find_label_after_draw(&workspace, &mut terminal, "Subjects");
        let buffer = terminal.backend().buffer();
        let papers = find_label(buffer, "Recent");
        let above_footer = find_label(buffer, "Open").y - 2;
        let tree_space = Position::new(subjects.x, above_footer);
        let paper_space = Position::new(papers.x, above_footer);
        let screen = buffer.area;
        assert_eq!(buffer[tree_space].symbol(), " ");
        assert_eq!(buffer[paper_space].symbol(), " ");

        assert!(send_mouse(&mut workspace, screen, tree_space, LEFT_CLICK));
        let focused = screen_text(&render(&workspace, width, height));
        assert!(focused.contains("w Follow cs.LG"), "{focused}");
        assert!(focused.contains("(1/2)"), "{focused}");

        press(&mut workspace, KeyCode::Up);
        let parent = find_label_after_draw(&workspace, &mut terminal, "cs.AI");
        assert_eq!(terminal.backend().buffer()[parent].bg, theme::SELECTION);

        assert!(send_mouse(&mut workspace, screen, paper_space, LEFT_CLICK));
        let focused = screen_text(&render(&workspace, width, height));
        assert!(focused.contains("Enter Open"), "{focused}");
        assert!(focused.contains("(1/2)"), "{focused}");

        press(&mut workspace, KeyCode::Down);
        let second = render(&workspace, width, height);
        assert!(second.contains("(2/2)"), "{second}");

        press(&mut workspace, KeyCode::Tab);
        let parent = find_label_after_draw(&workspace, &mut terminal, "cs.AI");
        assert_eq!(terminal.backend().buffer()[parent].bg, theme::SELECTION);
        assert!(workspace.take_discovery_update().is_none());
    }
}

#[test]
fn clicking_back_into_a_wheeled_pane_reveals_the_original_keyboard_target() {
    let mut workspace = Workspace::default();
    open_shortcut(&mut workspace);
    press(&mut workspace, KeyCode::Home);
    press(&mut workspace, KeyCode::Enter);
    let request = workspace.take_discovery_update().unwrap();

    const PAPER_COUNT: u32 = 18;
    complete_numbered_results(&mut workspace, request, PAPER_COUNT, PAPER_COUNT);

    let mut terminal = Terminal::new(TestBackend::new(141, 25)).unwrap();
    let first_subject = find_label_after_draw(&workspace, &mut terminal, "☆   Agriculture");
    let buffer = terminal.backend().buffer();
    let screen = buffer.area;
    let first_paper = find_label(buffer, "Author 1");
    let tabs = find_label(buffer, "Favorites");
    let feed = find_label(buffer, "Recent");
    let subjects = find_label(buffer, "Subjects");

    const WHEEL_STEPS: usize = 12;
    for point in [first_subject, first_paper] {
        for _ in 0..WHEEL_STEPS {
            send_mouse(&mut workspace, screen, point, MouseEventKind::ScrollDown);
        }
    }

    let scrolled = render(&workspace, 141, 25);
    assert!(!scrolled.contains("☆   Agriculture"), "{scrolled}");
    assert!(!scrolled.contains("Author 1 "), "{scrolled}");
    assert!(screen_text(&scrolled).contains("Enter Open"), "{scrolled}");

    let below_tabs = Position::new(subjects.x, tabs.y + 1);
    assert!(send_mouse(&mut workspace, screen, below_tabs, LEFT_CLICK));
    let restored = find_label_after_draw(&workspace, &mut terminal, "☆   Agriculture");
    assert_eq!(terminal.backend().buffer()[restored].bg, theme::SELECTION);

    press(&mut workspace, KeyCode::Char('w'));
    let followed = render(&workspace, 141, 25);
    assert!(screen_text(&followed).contains("w Unfollow"), "{followed}");

    let below_feed = Position::new(feed.x, feed.y + 1);
    assert!(send_mouse(&mut workspace, screen, below_feed, LEFT_CLICK));
    let paper = find_label_after_draw(&workspace, &mut terminal, "Paper 1 measures");
    assert_eq!(terminal.backend().buffer()[paper].bg, theme::SELECTION);

    press(&mut workspace, KeyCode::Down);
    assert!(
        workspace
            .selected_paper()
            .unwrap()
            .title
            .starts_with("Paper 2 ")
    );
}

#[test]
fn clicking_a_star_after_scrolling_stars_that_row_and_reveals_the_keyboard_cursor() {
    let mut workspace = Workspace::default();
    open_shortcut(&mut workspace);
    press(&mut workspace, KeyCode::Home);
    press(&mut workspace, KeyCode::Enter);
    let request = workspace.take_discovery_update().unwrap();
    complete(&mut workspace, request, PAPERS);

    let mut terminal = Terminal::new(TestBackend::new(141, 25)).unwrap();
    let point = find_label_after_draw(&workspace, &mut terminal, "☆   Agriculture");
    let screen = terminal.backend().buffer().area;
    for _ in 0..screen.height * 2 {
        send_mouse(&mut workspace, screen, point, MouseEventKind::ScrollDown);
    }

    let scrolled = render(&workspace, 141, 25);
    assert!(!scrolled.contains("☆   Agriculture"), "{scrolled}");
    assert!(screen_text(&scrolled).contains("Enter Open"), "{scrolled}");

    assert!(mouse_at(
        &mut workspace,
        &mut terminal,
        "☆   Veterinary",
        LEFT_CLICK
    ));
    let restored = find_label_after_draw(&workspace, &mut terminal, "☆   Agriculture");
    assert_eq!(terminal.backend().buffer()[restored].bg, theme::SELECTION);

    press(&mut workspace, KeyCode::Char('w'));
    let followed = render(&workspace, 141, 25);
    assert!(screen_text(&followed).contains("w Unfollow"), "{followed}");

    press(&mut workspace, KeyCode::Char('v'));
    let favorites = render(&workspace, 141, 25);
    assert!(favorites.contains("★   Veterinary"), "{favorites}");
}
