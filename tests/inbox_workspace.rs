use std::{
    fs, io,
    net::TcpListener,
    path::Path,
    thread,
    time::{Duration, Instant},
};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use dactyl::{
    arxiv::{CoverageCompletion, CoverageRequest, CoverageResult, parse_feed},
    paper::{Paper, PaperId},
    workspace::{Workspace, inbox::store::InboxStore},
};
use ratatui::{Terminal, backend::TestBackend};
use time::{Duration as Span, OffsetDateTime};

#[test]
fn inbox_keeps_a_selected_paper_through_refresh_and_toggles_read_independently() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let pdf = profile.path().join("pdf");
    seed(&library);

    let mut workspace = Workspace::with_profile(library.clone(), pdf.clone()).unwrap();
    open_inbox(&mut workspace);

    wait(&mut workspace, |workspace| {
        render(workspace, 80, 24).contains("Galaxies")
    });
    let initial = render(&workspace, 80, 24);
    assert!(initial.contains("What's new"), "{initial}");
    assert!(initial.contains("NEW"), "{initial}");
    assert!(initial.contains("astro-ph.GA"), "{initial}");

    press(&mut workspace, KeyCode::Char('r'), KeyModifiers::NONE);
    let request = next_request(&mut workspace);
    let mut arrival = sample_paper();
    arrival.id = PaperId::new("2501.99999", 1.try_into().unwrap());
    arrival.title = "Nearby transient".into();
    arrival.published_at = Some(OffsetDateTime::now_utc() - Span::minutes(10));
    let pdf_requests = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    pdf_requests.set_nonblocking(true).unwrap();
    arrival.pdf_url = format!(
        "http://{}/pdf/{}",
        pdf_requests.local_addr().unwrap(),
        arrival.id
    );

    assert!(workspace.finish_inbox_coverage(CoverageCompletion {
        request,
        result: CoverageResult::Complete(vec![arrival]),
    }));
    wait(&mut workspace, |workspace| {
        render(workspace, 160, 44).contains("Nearby transient")
    });

    press(&mut workspace, KeyCode::Char('m'), KeyModifiers::NONE);
    wait(&mut workspace, |workspace| {
        render(workspace, 55, 13).contains("Read  Galaxies")
    });
    let state = InboxStore::new(&library).load().unwrap();
    assert!(state.events()["2501.01234"].is_read());

    let short = render(&workspace, 36, 7);
    assert!(short.contains("Galaxies"), "{short}");
    click_label(&mut workspace, 160, 44, "Nearby transient");
    assert!(render(&workspace, 160, 44).contains("❯ NEW   Nearby transient"));
    assert_no_pdf_requests(&mut workspace, &pdf_requests);
    assert!(!pdf.exists());
}

#[test]
fn only_a_ready_pdf_marks_read_and_unread_filter_removes_it_after_back() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let pdf = profile.path().join("pdf");
    seed(&library);

    let mut workspace = Workspace::with_profile(library.clone(), pdf.clone()).unwrap();
    open_inbox(&mut workspace);
    wait(&mut workspace, |workspace| {
        render(workspace, 80, 24).contains("Galaxies")
    });
    press(&mut workspace, KeyCode::Char('f'), KeyModifiers::NONE);
    press(&mut workspace, KeyCode::Enter, KeyModifiers::NONE);
    wait(&mut workspace, |workspace| {
        render(workspace, 80, 24).contains("Retry")
    });

    let store = InboxStore::new(&library);
    assert!(!store.load().unwrap().events()["2501.01234"].is_read());
    press(&mut workspace, KeyCode::Esc, KeyModifiers::NONE);
    assert!(render(&workspace, 80, 24).contains("NEW   Galaxies"));

    fs::create_dir_all(&pdf).unwrap();
    fs::write(
        pdf.join("2501.01234v3.pdf"),
        include_bytes!("fixtures/graphics-pages.pdf"),
    )
    .unwrap();
    press(&mut workspace, KeyCode::Enter, KeyModifiers::NONE);
    wait(&mut workspace, |workspace| {
        workspace.active_document().is_some()
    });
    wait(&mut workspace, |_| {
        store.load().unwrap().events()["2501.01234"].is_read()
    });

    assert!(workspace.active_document().is_some());
    press(&mut workspace, KeyCode::Esc, KeyModifiers::NONE);
    wait(&mut workspace, |workspace| {
        render(workspace, 80, 24).contains("Marked read")
    });
    let filtered = render(&workspace, 80, 24);
    assert!(filtered.contains("Marked read"), "{filtered}");
    assert!(!filtered.contains("Galaxies"), "{filtered}");

    click_label(&mut workspace, 80, 24, "Show all");
    assert!(render(&workspace, 80, 24).contains("Read  Galaxies"));
}

#[test]
fn restart_during_offline_retry_keeps_cached_results_and_checkpoint() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let pdf = profile.path().join("pdf");
    seed(&library);
    let store = InboxStore::new(&library);
    let previous = store.load().unwrap().checkpoint("astro-ph.GA");

    let mut workspace = Workspace::with_profile(library, pdf.clone()).unwrap();
    open_inbox(&mut workspace);
    press(&mut workspace, KeyCode::Char('r'), KeyModifiers::NONE);
    let request = next_request(&mut workspace);
    assert!(workspace.finish_inbox_coverage(CoverageCompletion {
        request,
        result: CoverageResult::Offline("Connection refused".into()),
    }));

    let offline = render(&workspace, 55, 13);
    assert!(
        offline.contains("Offline, showing cached papers"),
        "{offline}"
    );
    assert!(offline.contains("Galaxies"), "{offline}");
    assert!(offline.contains("Last success"), "{offline}");
    assert_eq!(store.load().unwrap().checkpoint("astro-ph.GA"), previous);
    assert!(!pdf.exists());
}

#[test]
fn following_a_subject_queues_a_baseline_before_the_reader_visits_the_inbox() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let pdf = profile.path().join("pdf");
    let mut workspace = Workspace::with_profile(library.clone(), pdf.clone()).unwrap();

    press(&mut workspace, KeyCode::Char('d'), KeyModifiers::CONTROL);
    press(&mut workspace, KeyCode::Char('f'), KeyModifiers::NONE);
    for letter in "astro-ph.GA".chars() {
        press(&mut workspace, KeyCode::Char(letter), KeyModifiers::NONE);
    }
    press(&mut workspace, KeyCode::Enter, KeyModifiers::NONE);
    press(&mut workspace, KeyCode::Char('s'), KeyModifiers::NONE);

    let request = next_request(&mut workspace);
    assert_eq!(request.subject(), "astro-ph.GA");
    assert!(workspace.finish_inbox_coverage(CoverageCompletion {
        request,
        result: CoverageResult::Offline("Connection refused".into()),
    }));
    press(&mut workspace, KeyCode::Esc, KeyModifiers::NONE);
    open_inbox(&mut workspace);
    wait(&mut workspace, |workspace| {
        render(workspace, 36, 7).contains("Waiting for first check")
    });

    let persisted = InboxStore::new(&library).load().unwrap();
    assert!(
        persisted
            .refresh_request("astro-ph.GA", OffsetDateTime::now_utc())
            .is_some()
    );
    assert_eq!(persisted.checkpoint("astro-ph.GA"), None);
    assert!(!pdf.exists());
}

#[test]
fn existing_favorites_begin_tracking_on_the_first_inbox_visit() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let pdf = profile.path().join("pdf");
    write_followed_subjects(&library);
    let mut workspace = Workspace::with_profile(library.clone(), pdf).unwrap();
    workspace.poll();
    assert!(workspace.take_inbox_request().is_none());

    open_inbox(&mut workspace);
    let request = next_request(&mut workspace);
    assert_eq!(request.subject(), "astro-ph.GA");
    let screen = render(&workspace, 160, 44);
    assert!(
        screen.contains("Existing follows are tracked from this check"),
        "{screen}"
    );
}

#[test]
fn a_held_response_cannot_commit_after_another_workspace_unfollows() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let pdf = profile.path().join("pdf");
    seed(&library);

    let mut workspace = Workspace::with_profile(library.clone(), pdf).unwrap();
    open_inbox(&mut workspace);
    press(&mut workspace, KeyCode::Char('r'), KeyModifiers::NONE);
    let request = next_request(&mut workspace);

    let favorites = library.join("workspace/discover-favorites.json");
    fs::write(favorites, "[]").unwrap();
    let mut new = sample_paper();
    new.id = PaperId::new("2501.99999", 1.try_into().unwrap());
    assert!(workspace.finish_inbox_coverage(CoverageCompletion {
        request,
        result: CoverageResult::Complete(vec![new]),
    }));

    wait(&mut workspace, |workspace| {
        render(workspace, 80, 24).contains("No followed subjects")
    });
    let state = InboxStore::new(&library).load().unwrap();
    assert_eq!(state.events().len(), 1);
    assert_eq!(state.checkpoint("astro-ph.GA"), None);
}

#[test]
fn consecutive_mark_keys_toggle_twice_even_before_the_first_write_completes() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let pdf = profile.path().join("pdf");
    seed(&library);

    let mut workspace = Workspace::with_profile(library.clone(), pdf).unwrap();
    open_inbox(&mut workspace);
    wait(&mut workspace, |workspace| {
        render(workspace, 80, 24).contains("Galaxies")
    });

    press(&mut workspace, KeyCode::Char('m'), KeyModifiers::NONE);
    press(&mut workspace, KeyCode::Char('m'), KeyModifiers::NONE);
    // Joining the local worker proves both queued writes were applied.
    drop(workspace);

    let state = InboxStore::new(&library).load().unwrap();
    let event = &state.events()["2501.01234"];
    assert!(!event.is_read());
    assert!(matches!(
        event.read_state,
        dactyl::workspace::inbox::ReadState::Unread
    ));
}

fn open_inbox(workspace: &mut Workspace) {
    press(workspace, KeyCode::Char('x'), KeyModifiers::CONTROL);
    press(workspace, KeyCode::Char('r'), KeyModifiers::NONE);
    press(workspace, KeyCode::Home, KeyModifiers::NONE);
    press(workspace, KeyCode::Down, KeyModifiers::NONE);
    press(workspace, KeyCode::Down, KeyModifiers::NONE);
    press(workspace, KeyCode::Enter, KeyModifiers::NONE);
}

fn next_request(workspace: &mut Workspace) -> CoverageRequest {
    let started = Instant::now();
    loop {
        workspace.poll();
        if let Some(request) = workspace.take_inbox_request() {
            return request;
        }
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "No inbox refresh was queued"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

fn click_label(workspace: &mut Workspace, width: u16, height: u16, label: &str) {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    let buffer = terminal.backend().buffer();
    let label_width = label.chars().count() as u16;
    let point = buffer
        .area
        .positions()
        .find(|point| {
            if point.x + label_width > width {
                return false;
            }
            let text: String = (point.x..point.x + label_width)
                .map(|column| buffer[(column, point.y)].symbol())
                .collect();
            text == label
        })
        .unwrap_or_else(|| panic!("Missing clickable label {label}"));

    assert!(workspace.handle_mouse(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: point.x,
            row: point.y,
            modifiers: KeyModifiers::NONE,
        },
        buffer.area
    ));
}

fn sample_paper() -> Paper {
    let mut paper = parse_feed(include_str!("fixtures/arxiv/papers.xml"))
        .unwrap()
        .remove(0);
    paper.pdf_url = "offline fixture".into();
    paper
}

fn seed(library: &Path) {
    let store = InboxStore::new(library);
    let now = OffsetDateTime::now_utc();
    let followed_at = now - Span::days(1);
    let mut paper = sample_paper();
    paper.published_at = Some(now - Span::hours(1));

    write_followed_subjects(library);
    store
        .update(|state| {
            state.follow("astro-ph.GA", followed_at);
            let completion = CoverageCompletion {
                request: state.refresh_request("astro-ph.GA", now).unwrap(),
                result: CoverageResult::Complete(vec![paper]),
            };
            state.apply(completion, now)
        })
        .unwrap();
}

fn write_followed_subjects(library: &Path) {
    fs::create_dir_all(library.join("workspace")).unwrap();
    fs::write(
        library.join("workspace/discover-favorites.json"),
        r#"["astro-ph.GA"]"#,
    )
    .unwrap();
}

fn wait(workspace: &mut Workspace, condition: impl Fn(&Workspace) -> bool) {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(2) {
        workspace.poll();
        if condition(workspace) {
            return;
        }
        thread::sleep(Duration::from_millis(5));
    }
    panic!("Inbox did not update:\n{}", render(workspace, 80, 24));
}

fn assert_no_pdf_requests(workspace: &mut Workspace, listener: &TcpListener) {
    let started = Instant::now();
    let preview_observation = Duration::from_millis(400);
    while started.elapsed() < preview_observation {
        workspace.poll();
        match listener.accept() {
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Ok(_) => panic!("Inbox selection requested a PDF"),
            Err(error) => panic!("PDF fixture endpoint failed: {error}"),
        }
        thread::sleep(Duration::from_millis(5));
    }
}

fn press(workspace: &mut Workspace, code: KeyCode, modifiers: KeyModifiers) {
    assert!(
        workspace
            .handle_key(KeyEvent::new(code, modifiers))
            .is_continue()
    );
}

fn render(workspace: &Workspace, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    terminal.backend().to_string()
}
