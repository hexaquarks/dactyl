use std::{
    path::Path,
    thread,
    time::{Duration, Instant},
};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use dactyl::{
    arxiv::{CoverageCompletion, CoverageResult, parse_feed},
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
    press(&mut workspace, KeyCode::Char('x'), KeyModifiers::CONTROL);
    press(&mut workspace, KeyCode::Char('r'), KeyModifiers::NONE);
    press(&mut workspace, KeyCode::Home, KeyModifiers::NONE);
    press(&mut workspace, KeyCode::Down, KeyModifiers::NONE);
    press(&mut workspace, KeyCode::Down, KeyModifiers::NONE);
    press(&mut workspace, KeyCode::Enter, KeyModifiers::NONE);

    wait(&mut workspace, |workspace| {
        render(workspace, 80, 24).contains("Galaxies")
    });
    let initial = render(&workspace, 80, 24);
    assert!(initial.contains("What's new"), "{initial}");
    assert!(initial.contains("NEW"), "{initial}");
    assert!(initial.contains("astro-ph.GA"), "{initial}");

    press(&mut workspace, KeyCode::Char('m'), KeyModifiers::NONE);
    wait(&mut workspace, |workspace| {
        render(workspace, 55, 13).contains("Read  Galaxies")
    });
    let state = InboxStore::new(&library).load().unwrap();
    assert!(state.events()["2501.01234"].is_read());

    let short = render(&workspace, 36, 7);
    assert!(short.contains("Galaxies"), "{short}");
    assert!(!pdf.exists());
}

fn seed(library: &Path) {
    let store = InboxStore::new(library);
    let now = OffsetDateTime::now_utc();
    let followed_at = now - Span::days(1);
    let mut paper = parse_feed(include_str!("fixtures/arxiv/papers.xml"))
        .unwrap()
        .remove(0);
    paper.published_at = Some(now - Span::hours(1));

    std::fs::create_dir_all(library.join("workspace")).unwrap();
    std::fs::write(
        library.join("workspace/discover-favorites.json"),
        r#"["astro-ph.GA"]"#,
    )
    .unwrap();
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
