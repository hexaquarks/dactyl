use std::fs;
use std::num::NonZeroU32;
use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use dactyl::library::{Library, ReadingPosition};
use dactyl::paper::{Paper, PaperId};
use dactyl::workspace::Workspace;
use ratatui::{Terminal, backend::TestBackend};
use tempfile::TempDir;
use time::OffsetDateTime;

const PDF: &[u8] = include_bytes!("fixtures/physical-pages.pdf");
const PAGE_ONE: &str = "An original fixture for the Dactyl PDF reader.";
const WAIT_FOR_WORKER: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(5);
const SCREEN_WIDTH: u16 = 120;
const SCREEN_HEIGHT: u16 = 18;

#[test]
fn reader_keys_turn_pages_scroll_and_return_to_the_current_destination() {
    let profile = TestProfile::new();
    let mut workspace = profile.workspace();
    press(&mut workspace, KeyCode::Down);
    workspace.open(profile.paper("Galaxy paper", 1));

    wait_for_screen(&mut workspace, PAGE_ONE);

    press(&mut workspace, KeyCode::Down);
    assert_eq!(workspace.active_document().unwrap().2.line, 1);
    assert!(!render(&workspace).contains(PAGE_ONE));

    press(&mut workspace, KeyCode::Right);
    let screen = render(&workspace);
    assert!(screen.contains("Page 2 / 3"));
    assert!(screen.contains("no extractable text"));

    press(&mut workspace, KeyCode::PageDown);
    assert!(render(&workspace).contains("The third physical page"));

    press(&mut workspace, KeyCode::Esc);
    assert!(render(&workspace).contains("No results"));
}

#[test]
fn dashboard_reopens_the_saved_version_offline_with_page_and_scroll_position() {
    let profile = TestProfile::new();
    let first = profile.paper("Galaxy paper", 1);
    let mut workspace = profile.workspace();
    workspace.open(first.clone());
    wait_for_screen(&mut workspace, PAGE_ONE);

    press(&mut workspace, KeyCode::Char('s'));
    wait_for_screen(&mut workspace, "Saved");
    press(&mut workspace, KeyCode::Char('s'));
    press(&mut workspace, KeyCode::Down);
    press(&mut workspace, KeyCode::Down);
    press(&mut workspace, KeyCode::Esc);

    let dashboard = render(&workspace);
    assert!(dashboard.contains("astro-ph.GA"));
    assert!(dashboard.contains("astro-ph.CO"));
    assert_eq!(dashboard.matches("Galaxy paper").count(), 2);
    drop(workspace);

    let saved = Library::new(profile.library_dir()).load().unwrap();
    assert_eq!(saved.entries().len(), 1);
    assert_eq!(
        saved.position(&first.id),
        Some(ReadingPosition {
            page: 1,
            line: 2,
            wrapped_line: 0
        })
    );

    let mut restarted = profile.workspace();
    wait_for_screen(&mut restarted, "Galaxy paper");
    press(&mut restarted, KeyCode::Tab);
    press(&mut restarted, KeyCode::Down);
    press(&mut restarted, KeyCode::Enter);
    wait_for_screen(&mut restarted, "Reading-order body line 02.");

    let (paper, _, position) = restarted.active_document().unwrap();
    assert_eq!(paper.id, first.id);
    assert_eq!(
        position,
        ReadingPosition {
            page: 1,
            line: 2,
            wrapped_line: 0
        }
    );
    assert!(!render(&restarted).contains("Reading-order body line 01."));
}

#[test]
fn the_reader_can_retry_a_failed_open_and_displays_the_cached_path() {
    let profile = TestProfile::new();
    let mut workspace = profile.workspace();
    let mut paper = profile.paper("Unavailable paper", 1);
    paper.id = PaperId::new("2501.02345", NonZeroU32::MIN);
    workspace.open(paper);

    wait_for_screen(&mut workspace, "Download failed");
    fs::write(profile.cache_dir().join("2501.02345v1.pdf"), PDF).unwrap();
    press(&mut workspace, KeyCode::Char('r'));
    wait_for_screen(&mut workspace, PAGE_ONE);

    press(&mut workspace, KeyCode::Char('p'));
    let screen = render(&workspace);
    assert!(screen.contains("2501.02345v1.pdf"));
}

#[test]
fn compact_reader_keeps_page_controls_and_can_return_to_dashboard() {
    let profile = TestProfile::new();
    let mut workspace = profile.workspace();
    workspace.open(profile.paper("Galaxy paper", 1));
    wait_for_screen(&mut workspace, PAGE_ONE);

    press(&mut workspace, KeyCode::Right);
    let compact = render_at(&workspace, 40, 12);
    assert!(compact.contains("Page 2 / 3"));
    assert!(compact.contains("no extractable text"));

    press(&mut workspace, KeyCode::Esc);
    let dashboard = render_at(&workspace, 40, 12);
    assert!(dashboard.contains("No saved papers"));
}

#[test]
fn narrow_reader_scrolls_through_wrapped_text_before_advancing_a_source_line() {
    let profile = TestProfile::new();
    let mut workspace = profile.workspace();
    workspace.open(profile.paper("Galaxy paper", 1));
    wait_for_screen(&mut workspace, PAGE_ONE);

    let initial = render_at(&workspace, 16, 7);
    assert!(initial.contains("An original"));

    press(&mut workspace, KeyCode::Down);
    let scrolled = render_at(&workspace, 16, 7);
    assert!(!scrolled.contains("An original"));
    assert!(scrolled.contains("fixture for"));
    assert_eq!(workspace.active_document().unwrap().2.line, 0);
}

#[test]
fn compact_dashboard_distinguishes_versions_of_a_long_title() {
    let profile = TestProfile::new();
    let title = "Searching galaxies with a deliberately long paper title";
    let library = Library::new(profile.library_dir());
    for version in [1, 2] {
        library
            .save(profile.paper(title, version), ReadingPosition::default())
            .unwrap();
    }

    let mut workspace = profile.workspace();
    wait_for_screen(&mut workspace, "astro-ph.GA");
    press(&mut workspace, KeyCode::Tab);

    let screen = render_at(&workspace, 40, 12);
    assert!(screen.contains("2501.01234v1"));
    assert!(screen.contains("2501.01234v2"));
}

struct TestProfile(TempDir);

impl TestProfile {
    fn new() -> Self {
        let profile = Self(tempfile::tempdir().unwrap());
        fs::create_dir_all(profile.cache_dir()).unwrap();

        profile
    }

    fn paper(&self, title: &str, version: u32) -> Paper {
        let id = PaperId::new("2501.01234", NonZeroU32::new(version).unwrap());
        fs::write(self.cache_dir().join(format!("{id}.pdf")), PDF).unwrap();

        Paper {
            id,
            title: title.into(),
            authors: vec!["Fixture Author".into()],
            summary: "Only the abstract.".into(),
            categories: vec!["astro-ph.GA".into(), "astro-ph.CO".into()],
            pdf_url: "offline".into(),
            published_at: OffsetDateTime::UNIX_EPOCH,
        }
    }

    fn workspace(&self) -> Workspace {
        Workspace::with_profile(self.library_dir(), self.cache_dir()).unwrap()
    }

    fn cache_dir(&self) -> std::path::PathBuf {
        self.0.path().join("cache")
    }

    fn library_dir(&self) -> std::path::PathBuf {
        self.0.path().join("library")
    }
}

fn press(workspace: &mut Workspace, key: KeyCode) {
    let _ = workspace.handle_key(KeyEvent::new(key, KeyModifiers::NONE));
}

fn render(workspace: &Workspace) -> String {
    render_at(workspace, SCREEN_WIDTH, SCREEN_HEIGHT)
}

fn render_at(workspace: &Workspace, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| workspace.draw(frame)).unwrap();

    terminal.backend().to_string()
}

fn wait_for_screen(workspace: &mut Workspace, expected: &str) {
    let deadline = Instant::now() + WAIT_FOR_WORKER;

    loop {
        workspace.poll();
        let screen = render(workspace);
        if screen.contains(expected) {
            return;
        }

        assert!(
            Instant::now() < deadline,
            "Waiting for {expected:?}:\n{screen}"
        );
        thread::sleep(POLL_INTERVAL);
    }
}

#[test]
fn a_slow_download_cannot_replace_a_newer_open_paper() {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    let profile = TestProfile::new();
    let mut workspace = profile.workspace();

    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    server.set_nonblocking(true).unwrap();
    let mut slow = profile.paper("Slow paper", 1);
    let slow_cache = profile.cache_dir().join(format!("{}.pdf", slow.id));
    fs::remove_file(&slow_cache).unwrap();
    slow.pdf_url = format!("http://{}/pdf/{}", server.local_addr().unwrap(), slow.id);
    workspace.open(slow);
    assert!(render(&workspace).contains("Opening PDF"));

    let deadline = Instant::now() + WAIT_FOR_WORKER;
    let mut connection = loop {
        match server.accept() {
            Ok((connection, _)) => break connection,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(Instant::now() < deadline, "Slow download did not start");
                thread::sleep(POLL_INTERVAL);
            }
            Err(error) => panic!("Could not accept PDF request: {error}"),
        }
    };

    let fast = profile.paper("New paper", 2);
    workspace.open(fast.clone());
    wait_for_screen(&mut workspace, PAGE_ONE);

    connection.set_nonblocking(false).unwrap();
    connection.set_read_timeout(Some(WAIT_FOR_WORKER)).unwrap();
    for header in BufReader::new(&mut connection).lines() {
        if header.unwrap().is_empty() {
            break;
        }
    }

    write!(
        connection,
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        PDF.len(),
    )
    .unwrap();
    connection.write_all(PDF).unwrap();

    let text_cache = slow_cache.with_extension("text.json");
    let deadline = Instant::now() + WAIT_FOR_WORKER;
    while !text_cache.exists() {
        assert!(
            Instant::now() < deadline,
            "Closing the paper stalled the PDF download"
        );
        thread::sleep(POLL_INTERVAL);
    }

    // The worker posts the completion after publishing its text cache.
    let completion_window = Instant::now() + Duration::from_millis(50);
    while Instant::now() < completion_window {
        workspace.poll();
        assert_eq!(workspace.active_document().unwrap().0.id, fast.id);
        thread::sleep(POLL_INTERVAL);
    }

    assert!(!render(&workspace).contains("Slow paper"));
}
