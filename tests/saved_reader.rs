use std::fs;
use std::num::NonZeroU32;
use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use dactyl::library::{Library, ReadingPosition};
use dactyl::paper::{Paper, PaperId};
use dactyl::workspace::Workspace;
use ratatui::{
    Terminal,
    backend::TestBackend,
    layout::{Position, Rect},
};
use tempfile::TempDir;
use time::OffsetDateTime;

const PDF: &[u8] = include_bytes!("fixtures/physical-pages.pdf");
const PAGE_ONE: &str = "Page 1 / 3";
const WAIT_FOR_WORKER: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(5);
const SCREEN_WIDTH: u16 = 120;
const SCREEN_HEIGHT: u16 = 18;

#[test]
fn reader_keys_turn_pages_scroll_and_return_to_the_dashboard() {
    let profile = TestProfile::new();
    let mut workspace = profile.workspace();
    workspace.open(profile.paper("Galaxy paper", 1));

    wait_for_screen(&mut workspace, PAGE_ONE);
    let ready = render(&workspace);
    assert!(ready.contains("2501.01234v1"));
    assert!(ready.contains(" Save  s "));
    assert!(!ready.contains(" PDF path  p "));

    press(&mut workspace, KeyCode::Down);
    assert_eq!(workspace.active_document().unwrap().2.pdf_scroll_row, 1);
    assert!(render(&workspace).contains(PAGE_ONE));

    press(&mut workspace, KeyCode::Right);
    wait_for_screen(&mut workspace, "Page 2 / 3");
    let screen = render(&workspace);
    assert!(!screen.contains("extractable text"));

    press(&mut workspace, KeyCode::PageDown);
    wait_for_screen(&mut workspace, "Page 3 / 3");

    press(&mut workspace, KeyCode::Esc);
    assert!(render(&workspace).contains("No saved papers"));
}

#[test]
fn vim_reader_keys_turn_pages_and_scroll_at_document_bounds() {
    let profile = TestProfile::new();
    let mut workspace = profile.workspace();
    workspace.open(profile.paper("Galaxy paper", 1));
    wait_for_screen(&mut workspace, PAGE_ONE);
    render_at(&workspace, 40, 12);

    let position = |workspace: &Workspace| workspace.active_document().unwrap().2;
    press(&mut workspace, KeyCode::Char('h'));
    press(&mut workspace, KeyCode::Char('k'));
    let first = position(&workspace);
    assert_eq!((first.page, first.pdf_scroll_row), (1, 0));

    press(&mut workspace, KeyCode::Char('j'));
    assert_eq!(position(&workspace).pdf_scroll_row, 1);
    press(&mut workspace, KeyCode::Char('k'));
    assert_eq!(position(&workspace).pdf_scroll_row, 0);

    press(&mut workspace, KeyCode::Char('l'));
    assert_eq!(position(&workspace).page, 2);
    press(&mut workspace, KeyCode::PageDown);
    let last = position(&workspace);
    assert_eq!(last.page, 3);
    press(&mut workspace, KeyCode::Char('l'));
    assert_eq!(position(&workspace), last);

    press(&mut workspace, KeyCode::Char('h'));
    assert_eq!(position(&workspace).page, 2);
    press(&mut workspace, KeyCode::Left);
    assert_eq!(position(&workspace).page, 1);
}

#[test]
fn vim_library_keys_collapse_and_expand_the_focused_subject() {
    let profile = TestProfile::new();
    let paper = profile.paper("Galaxy paper", 1);
    Library::new(profile.library_dir())
        .save(paper, ReadingPosition::default())
        .unwrap();
    let mut workspace = profile.workspace();
    wait_for_screen(&mut workspace, "Galaxy paper");

    press(&mut workspace, KeyCode::Char('j'));
    press(&mut workspace, KeyCode::Char('j'));
    let expanded = render_at(&workspace, 40, 12);
    assert!(expanded.contains("▾ astro-ph.CO"), "{expanded}");

    press(&mut workspace, KeyCode::Char('h'));
    let collapsed = render_at(&workspace, 40, 12);
    assert!(collapsed.contains("▸ astro-ph.CO"), "{collapsed}");

    press(&mut workspace, KeyCode::Char('l'));
    assert_eq!(render_at(&workspace, 40, 12), expanded);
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
    assert!(render(&workspace).contains(PAGE_ONE));
    workspace.record_pdf_presentation();
    press(&mut workspace, KeyCode::Esc);

    let dashboard = render(&workspace);
    assert!(dashboard.contains("astro-ph.GA"));
    assert!(dashboard.contains("astro-ph.CO"));
    assert_eq!(dashboard.matches("Galaxy paper").count(), 2);
    drop(workspace);

    let saved = Library::new(profile.library_dir()).load().unwrap();
    assert_eq!(saved.entries().len(), 1);
    let position = saved.position(&first.id).unwrap();
    assert_eq!(position.page, 1);
    assert_eq!(position.pdf_scroll_row, 2);
    assert!(position.pdf_scroll_page_rows > position.pdf_scroll_row);

    let mut restarted = profile.workspace();
    wait_for_screen(&mut restarted, "Galaxy paper");
    press(&mut restarted, KeyCode::Tab);
    press(&mut restarted, KeyCode::Down);
    press(&mut restarted, KeyCode::Enter);
    wait_for_screen(&mut restarted, PAGE_ONE);

    let (paper, _, restored) = restarted.active_document().unwrap();
    assert_eq!(paper.id, first.id);
    assert_eq!(restored, position);
}

#[test]
fn the_reader_can_retry_a_failed_open_with_the_cached_pdf() {
    let profile = TestProfile::new();
    let mut workspace = profile.workspace();
    let mut paper = profile.paper("Unavailable paper", 1);
    paper.id = PaperId::new("2501.02345", NonZeroU32::MIN);
    workspace.open(paper);

    wait_for_screen(&mut workspace, "Download failed");
    fs::write(profile.cache_dir().join("2501.02345v1.pdf"), PDF).unwrap();
    press(&mut workspace, KeyCode::Char('r'));
    wait_for_screen(&mut workspace, PAGE_ONE);
    assert_eq!(
        workspace.active_document().unwrap().0.id,
        PaperId::new("2501.02345", NonZeroU32::MIN)
    );
}

#[test]
fn vertical_scroll_crosses_physical_pages_and_reverses_at_the_document_edges() {
    let profile = TestProfile::new();
    let mut workspace = profile.workspace();
    workspace.open(profile.paper("Galaxy paper", 1));
    wait_for_screen(&mut workspace, PAGE_ONE);

    for _ in 0..200 {
        press(&mut workspace, KeyCode::Down);
    }
    assert_eq!(workspace.active_document().unwrap().2.page, 3);

    for _ in 0..200 {
        press(&mut workspace, KeyCode::Up);
    }
    let position = workspace.active_document().unwrap().2;
    assert_eq!(position.page, 1);
    assert_eq!(position.pdf_scroll_row, 0);
}

#[test]
fn compact_reader_keeps_page_controls_and_can_return_to_dashboard() {
    let profile = TestProfile::new();
    let mut workspace = profile.workspace();
    workspace.open(profile.paper("Galaxy paper", 1));
    wait_for_screen(&mut workspace, PAGE_ONE);

    press(&mut workspace, KeyCode::Right);
    wait_for_screen(&mut workspace, "Page 2 / 3");
    let compact = render_at(&workspace, 40, 12);
    assert!(compact.contains("Page 2 / 3"));
    assert!(!compact.contains("extractable text"));
    assert!(compact.contains("Save"));

    press(&mut workspace, KeyCode::Esc);
    let dashboard = render_at(&workspace, 40, 12);
    assert!(dashboard.contains("No saved papers"));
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

#[test]
fn saved_paper_math_survives_offline_reopen_and_removal_preview() {
    let profile = TestProfile::new();
    let title = r"Bounds for $x_1$";
    let rendered_title = "Bounds for x₁";
    let mut workspace = saved_dashboard(&profile, &[title]);
    press(&mut workspace, KeyCode::Enter);

    let wide = Rect::new(0, 0, 132, 42);
    let dashboard_label_text = "2501.01234v1  Bounds for x₁";
    let dashboard = render_at(&workspace, wide.width, wide.height);
    assert!(dashboard.contains(dashboard_label_text), "{dashboard}");
    assert!(dashboard.contains("    Bounds for x₁"), "{dashboard}");
    assert!(!dashboard.contains(title), "{dashboard}");

    let saved_row = dashboard_label(&workspace, wide, dashboard_label_text);
    click(&mut workspace, wide, saved_row);
    press(&mut workspace, KeyCode::Delete);
    let confirmation = render_at(&workspace, 72, 28);
    assert!(
        confirmation.contains("Remove from Library?"),
        "{confirmation}"
    );
    assert!(confirmation.contains(rendered_title), "{confirmation}");

    press(&mut workspace, KeyCode::Esc);
    press(&mut workspace, KeyCode::Enter);
    wait_for_screen(&mut workspace, PAGE_ONE);

    let reader = render_at(&workspace, 72, 28);
    assert!(reader.contains(rendered_title), "{reader}");
    assert!(!reader.contains(title), "{reader}");
    assert_eq!(workspace.active_document().unwrap().0.title, title);
}

#[test]
fn dashboard_click_selects_the_visible_paper_for_enter() {
    let profile = TestProfile::new();
    let mut workspace = saved_dashboard(&profile, &["Atlas", "Binary stars"]);
    let screen = Rect::new(0, 0, 132, 42);
    let second = dashboard_label(&workspace, screen, "2501.01234v2  Binary stars");

    click(&mut workspace, screen, second);
    let selected = "▸ 2501.01234v2  Binary stars";
    assert!(render_at(&workspace, screen.width, screen.height).contains(selected));

    let heading = dashboard_label(&workspace, screen, "astro-ph.CO");
    let blank = Position::new(second.x, screen.bottom() / 2);
    let chat = Position::new(screen.right() - 2, second.y);

    for point in [heading, blank, chat] {
        click(&mut workspace, screen, point);
        assert!(render_at(&workspace, screen.width, screen.height).contains(selected));
    }

    // Clicking the list title restores paper focus and preserves the selection.
    let title = dashboard_label(&workspace, screen, "Saved papers");
    click(&mut workspace, screen, title);
    press(&mut workspace, KeyCode::Enter);
    wait_for_screen(&mut workspace, PAGE_ONE);
    assert_eq!(workspace.active_document().unwrap().0.title, "Binary stars");
}

#[test]
fn resized_dashboard_click_uses_the_scrolled_subject_group() {
    let profile = TestProfile::new();
    let mut workspace = saved_dashboard(&profile, &["Atlas", "Binary stars"]);
    press(&mut workspace, KeyCode::Enter);
    let wide = Rect::new(0, 0, 132, 42);
    let first = dashboard_label(&workspace, wide, "2501.01234v1  Atlas");

    for _ in 0..3 {
        press(&mut workspace, KeyCode::Down);
    }

    // Only the second subject and its two cross-listed papers fit after resizing.
    let compact = Rect::new(0, 0, 48, 7);
    let scrolled = render_at(&workspace, compact.width, compact.height);
    assert!(scrolled.contains("astro-ph.GA"));
    assert!(!scrolled.contains("astro-ph.CO"));
    assert!(scrolled.contains("▸ 2501.01234v2"));

    let visible = dashboard_label(&workspace, compact, "2501.01234v1  Atlas");
    assert_ne!(visible, first);
    click(&mut workspace, compact, visible);

    let group = dashboard_label(&workspace, wide, "astro-ph.GA");
    let selected = dashboard_label(&workspace, wide, "▸ 2501.01234v1");
    assert!(selected.y > group.y, "Expected Atlas under astro-ph.GA");
}

#[test]
fn dashboard_click_tracks_multiline_titles_and_the_gap_below_them() {
    let profile = TestProfile::new();
    let titles = [
        "Atlas\nof nearby\ngalaxies",
        "Binary stars\nin motion",
        "Comet",
    ];
    let mut workspace = saved_dashboard(&profile, &titles);
    let wide = Rect::new(0, 0, 132, 42);
    let continuation = dashboard_label(&workspace, wide, "in motion");
    click(&mut workspace, wide, continuation);

    // The three-line Atlas scrolls out, leaving room below Binary stars.
    let compact = Rect::new(0, 0, 48, 8);
    let selected = "▸ 2501.01234v2";
    let scrolled = render_at(&workspace, compact.width, compact.height);
    assert!(scrolled.contains(selected));
    assert!(!scrolled.contains("Comet"));

    let continuation = dashboard_label(&workspace, compact, "in motion");
    let blank = Position::new(continuation.x, continuation.y + 1);
    click(&mut workspace, compact, blank);
    assert!(render_at(&workspace, compact.width, compact.height).contains(selected));
}

#[test]
fn compact_library_marks_the_current_row_as_selection_scrolls() {
    let profile = TestProfile::new();
    let mut workspace = saved_dashboard(&profile, &["Atlas", "Binary stars"]);

    for _ in 0..3 {
        press(&mut workspace, KeyCode::Down);
    }
    let first = render_at(&workspace, 44, 12);
    assert!(first.contains("›  Atlas"), "{first}");

    press(&mut workspace, KeyCode::Down);
    let second = render_at(&workspace, 44, 12);
    assert!(second.contains("   Atlas"), "{second}");
    assert!(second.contains("›  Binary stars"), "{second}");
}

#[test]
fn compact_library_removal_shows_complete_keyboard_actions() {
    let profile = TestProfile::new();
    let mut workspace = saved_dashboard(&profile, &["Atlas"]);

    for _ in 0..3 {
        press(&mut workspace, KeyCode::Down);
    }
    press(&mut workspace, KeyCode::Delete);

    let dialog = render_at(&workspace, 44, 12);
    assert!(dialog.contains("› Cancel"), "{dialog}");
    assert!(dialog.contains("←/→  move"), "{dialog}");
    assert!(dialog.contains("Enter  select"), "{dialog}");
    assert!(dialog.contains("Esc  cancel"), "{dialog}");
}

#[test]
fn remove_from_library_confirms_the_selected_version_and_preserves_the_other_version() {
    let profile = TestProfile::new();
    let mut workspace = saved_dashboard(&profile, &["Galaxy survey", "Galaxy survey"]);
    let wide = Rect::new(0, 0, 132, 42);
    let second = dashboard_label(&workspace, wide, "2501.01234v2  Galaxy survey");
    click(&mut workspace, wide, second);

    for cancel in [KeyCode::Enter, KeyCode::Esc] {
        press(&mut workspace, KeyCode::Delete);
        let dialog = render(&workspace);
        assert!(dialog.contains("Remove from Library?"), "{dialog}");
        assert!(dialog.contains("│ 2501.01234v2  Galaxy survey"));
        assert!(dialog.contains("› Cancel"));

        if cancel == KeyCode::Esc {
            press(&mut workspace, KeyCode::Right);
        }
        press(&mut workspace, cancel);
        assert!(render(&workspace).contains("▸ 2501.01234v2"));
    }

    drop(workspace);
    let mut workspace = profile.workspace();
    wait_for_screen(&mut workspace, "astro-ph.GA");
    let second = dashboard_label(&workspace, wide, "2501.01234v2  Galaxy survey");
    click(&mut workspace, wide, second);

    press(&mut workspace, KeyCode::Delete);
    press(&mut workspace, KeyCode::Right);
    press(&mut workspace, KeyCode::Enter);
    drop(workspace);

    let mut restarted = profile.workspace();
    wait_for_screen(&mut restarted, "astro-ph.GA");
    press(&mut restarted, KeyCode::Tab);
    let list = render(&restarted);
    assert!(!list.contains("2501.01234v2"));
    assert_eq!(list.matches("2501.01234v1").count(), 2);
}

#[test]
fn turning_a_page_reconciles_an_externally_removed_version() {
    let profile = TestProfile::new();
    let mut workspace = saved_dashboard(&profile, &["Atlas", "Binary stars"]);
    let wide = Rect::new(0, 0, 132, 42);
    let second = dashboard_label(&workspace, wide, "2501.01234v2  Binary stars");
    click(&mut workspace, wide, second);
    press(&mut workspace, KeyCode::Enter);
    wait_for_screen(&mut workspace, PAGE_ONE);
    assert!(render(&workspace).contains("Saved"));

    let library = Library::new(profile.library_dir());
    let id = workspace.active_document().unwrap().0.id.clone();
    library.remove(&id).unwrap();

    press(&mut workspace, KeyCode::Right);
    wait_for_screen(&mut workspace, "Page 2 / 3");
    workspace.record_pdf_presentation();
    let deadline = Instant::now() + WAIT_FOR_WORKER;
    while render(&workspace).contains("Saved") {
        assert!(
            Instant::now() < deadline,
            "Removed version still shows Saved"
        );
        thread::sleep(POLL_INTERVAL);
        workspace.poll();
    }

    let (paper, _, position) = workspace.active_document().unwrap();
    assert_eq!(paper.id, id);
    assert_eq!(position.page, 2);

    press(&mut workspace, KeyCode::Esc);
    let dashboard = render(&workspace);
    assert!(dashboard.contains("Atlas"));
    assert!(!dashboard.contains("Binary stars"));
}

#[test]
fn failed_removal_preserves_the_selection_and_retries_against_current_membership() {
    let profile = TestProfile::new();
    let mut workspace = saved_dashboard(&profile, &["Atlas", "Binary stars"]);
    let wide = Rect::new(0, 0, 132, 42);
    let selected = dashboard_label(&workspace, wide, "2501.01234v2  Binary stars");
    click(&mut workspace, wide, selected);

    let lock = profile.library_dir().join(".lock");
    fs::remove_file(&lock).unwrap();
    fs::create_dir(&lock).unwrap();
    press(&mut workspace, KeyCode::Delete);
    press(&mut workspace, KeyCode::Right);
    press(&mut workspace, KeyCode::Enter);
    wait_for_screen(&mut workspace, "Could not remove 2501.01234v2");
    assert!(render(&workspace).contains("▸ 2501.01234v2"));

    // The same version was removed by a second session before this user retried.
    fs::remove_dir(lock).unwrap();
    fs::remove_file(profile.library_dir().join("2501.01234v2.json")).unwrap();
    press(&mut workspace, KeyCode::Delete);
    press(&mut workspace, KeyCode::Right);
    press(&mut workspace, KeyCode::Enter);

    wait_for_screen(&mut workspace, "▸ 2501.01234v1");
    let list = render(&workspace);
    assert!(!list.contains("2501.01234v2") && !list.contains("Could not remove"));
    press(&mut workspace, KeyCode::Enter);
    wait_for_screen(&mut workspace, PAGE_ONE);
    assert_eq!(workspace.active_document().unwrap().0.title, "Atlas");
}

fn saved_dashboard(profile: &TestProfile, titles: &[&str]) -> Workspace {
    let library = Library::new(profile.library_dir());
    for (version, title) in (1..).zip(titles) {
        library
            .save(profile.paper(title, version), ReadingPosition::default())
            .unwrap();
    }

    let mut workspace = profile.workspace();
    wait_for_screen(&mut workspace, "astro-ph.GA");
    workspace
}

fn dashboard_label(workspace: &Workspace, screen: Rect, label: &str) -> Position {
    let mut terminal = Terminal::new(TestBackend::new(screen.width, screen.height)).unwrap();
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    let buffer = terminal.backend().buffer();

    for row in screen.rows() {
        let line: String = row
            .positions()
            .map(|point| buffer[point].symbol())
            .collect();
        if let Some(index) = line.find(label) {
            return Position::new(line[..index].chars().count() as u16, row.y);
        }
    }

    panic!("Missing {label:?} in {}", terminal.backend());
}

fn click(workspace: &mut Workspace, screen: Rect, point: Position) {
    let event = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: point.x,
        row: point.y,
        modifiers: KeyModifiers::NONE,
    };
    workspace.handle_mouse(event, screen);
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
fn a_held_download_shows_progress_until_original_pixels_arrive() {
    let profile = TestProfile::new();
    let server = PdfServer::new();
    let mut workspace = profile.workspace();
    let paper = seed_uncached_paper(&profile, &server, 1);

    workspace.open(paper);
    let (_, connection) = server.accept();
    wait_for_screen(&mut workspace, "Downloading PDF");

    respond_pdf(connection, PDF);
    wait_for_screen(&mut workspace, PAGE_ONE);
    assert!(!render(&workspace).contains("Downloading PDF"));
}

#[test]
fn a_slow_download_cannot_replace_a_newer_open_paper() {
    let profile = TestProfile::new();
    let mut workspace = profile.workspace();
    let server = PdfServer::new();
    let slow = seed_uncached_paper(&profile, &server, 1);
    let slow_cache = profile.cache_dir().join(format!("{}.pdf", slow.id));
    workspace.open(slow);
    assert!(render(&workspace).contains("Opening PDF"));
    let (_, connection) = server.accept();

    let fast = profile.paper("New paper", 2);
    workspace.open(fast.clone());
    wait_for_screen(&mut workspace, PAGE_ONE);

    respond_pdf(connection, PDF);

    let deadline = Instant::now() + WAIT_FOR_WORKER;
    while !slow_cache.exists() {
        assert!(
            Instant::now() < deadline,
            "Closing the paper stalled the PDF download"
        );
        thread::sleep(POLL_INTERVAL);
    }

    // Give the superseded worker time to finish opening its cached PDF.
    let completion_window = Instant::now() + Duration::from_millis(50);
    while Instant::now() < completion_window {
        workspace.poll();
        assert_eq!(workspace.active_document().unwrap().0.id, fast.id);
        thread::sleep(POLL_INTERVAL);
    }

    assert!(!render(&workspace).contains("Slow paper"));
}

#[test]
fn retry_replaces_a_corrupt_cached_pdf_only_after_validating_the_download() {
    let profile = TestProfile::new();
    let mut workspace = profile.workspace();
    let server = PdfServer::new();
    let mut paper = profile.paper("A cached paper", 1);
    paper.pdf_url = server.url(&paper.id);
    let original = profile.cache_dir().join(format!("{}.pdf", paper.id));
    let corrupt = b"This PDF was truncated";
    fs::write(&original, corrupt).unwrap();

    workspace.open(paper);
    wait_for_screen(&mut workspace, "Could not open PDF");
    server.assert_no_request();

    press(&mut workspace, KeyCode::Char('r'));
    let (_, connection) = server.accept();
    respond_pdf(connection, b"This replacement is invalid");
    wait_for_screen(&mut workspace, "Could not open PDF");
    assert_eq!(fs::read(&original).unwrap(), corrupt);

    press(&mut workspace, KeyCode::Char('r'));
    let (_, connection) = server.accept();
    respond_pdf(connection, PDF);
    wait_for_screen(&mut workspace, PAGE_ONE);

    assert_eq!(fs::read(original).unwrap(), PDF);
}

#[test]
fn a_pending_repair_preserves_a_valid_copy_published_in_the_meantime() {
    let profile = TestProfile::new();
    let mut workspace = profile.workspace();
    let server = PdfServer::new();
    let mut paper = profile.paper("A cached paper", 1);
    paper.pdf_url = server.url(&paper.id);
    let original = profile.cache_dir().join(format!("{}.pdf", paper.id));
    fs::write(&original, b"Corrupt PDF").unwrap();

    workspace.open(paper);
    wait_for_screen(&mut workspace, "Could not open PDF");
    press(&mut workspace, KeyCode::Char('r'));
    let (_, connection) = server.accept();

    fs::write(&original, PDF).unwrap();
    let mut replacement = PDF.to_vec();
    replacement.push(b'\n');
    respond_pdf(connection, &replacement);

    wait_for_screen(&mut workspace, PAGE_ONE);
    assert_eq!(fs::read(original).unwrap(), PDF);
}

#[test]
fn repeated_dashboard_opens_share_one_in_flight_pdf_request() {
    let profile = TestProfile::new();
    let server = PdfServer::new();
    let paper = seed_uncached_paper(&profile, &server, 1);
    Library::new(profile.library_dir())
        .save(paper, ReadingPosition::default())
        .unwrap();
    let mut workspace = profile.workspace();
    wait_for_screen(&mut workspace, "Held PDF");

    press(&mut workspace, KeyCode::Tab);
    press(&mut workspace, KeyCode::Enter);
    let (_, first) = server.accept();

    for _ in 1..12 {
        press(&mut workspace, KeyCode::Esc);
        press(&mut workspace, KeyCode::Enter);
        workspace.poll();
    }

    server.assert_no_request();
    respond_pdf(first, PDF);
    wait_for_screen(&mut workspace, PAGE_ONE);
}

#[test]
fn a_cached_paper_opens_while_both_download_responses_are_held() {
    let profile = TestProfile::new();
    let server = PdfServer::new();
    let mut workspace = profile.workspace();

    workspace.open(seed_uncached_paper(&profile, &server, 1));
    let (_, first) = server.accept();
    press(&mut workspace, KeyCode::Esc);
    workspace.open(seed_uncached_paper(&profile, &server, 2));
    let (_, second) = server.accept();
    press(&mut workspace, KeyCode::Esc);

    let cached = profile.paper("Cached paper", 3);
    workspace.open(cached.clone());
    wait_for_screen(&mut workspace, PAGE_ONE);
    assert_eq!(workspace.active_document().unwrap().0.id, cached.id);
    server.assert_no_request();

    drop((first, second));
}

#[test]
fn distinct_opens_queue_only_the_latest_paper_when_workers_are_busy() {
    let profile = TestProfile::new();
    let server = PdfServer::new();
    let mut workspace = profile.workspace();
    let papers: Vec<_> = (1..=5)
        .map(|version| seed_uncached_paper(&profile, &server, version))
        .collect();

    workspace.open(papers[0].clone());
    let (_, first) = server.accept();
    workspace.open(papers[1].clone());
    let (_, second) = server.accept();

    for paper in &papers[2..] {
        workspace.open(paper.clone());
        workspace.poll();
    }

    server.assert_no_request_while(|| {
        workspace.poll();
    });
    respond_pdf(first, PDF);
    let (request, latest) = server.accept_while(|| {
        workspace.poll();
    });
    assert_eq!(request, format!("GET /pdf/{} HTTP/1.1", papers[4].id));

    respond_pdf(latest, PDF);
    respond_pdf(second, PDF);
    wait_for_screen(&mut workspace, PAGE_ONE);
    assert_eq!(workspace.active_document().unwrap().0.id, papers[4].id);
    server.assert_no_request();
}

#[test]
fn a_six_row_reader_keeps_space_for_body_and_open_errors() {
    let profile = TestProfile::new();
    let mut workspace = profile.workspace();
    let long_title = "A deliberately long title that wraps across two rows in the reader";
    workspace.open(profile.paper(long_title, 1));
    wait_for_screen(&mut workspace, PAGE_ONE);

    let ready = render_at(&workspace, 42, 6);
    assert!(ready.contains("Page 1 / 3"));
    assert!(!ready.contains("An original fixture"));

    let unavailable = profile.paper(long_title, 2);
    fs::remove_file(profile.cache_dir().join(format!("{}.pdf", unavailable.id))).unwrap();
    workspace.open(unavailable);
    wait_for_screen(&mut workspace, "Download failed");

    let failed = render_at(&workspace, 42, 6);
    assert!(failed.contains("Download failed"));
    assert!(failed.contains("Retry"));
}

fn seed_uncached_paper(profile: &TestProfile, server: &PdfServer, version: u32) -> Paper {
    let mut paper = profile.paper("Held PDF", version);
    fs::remove_file(profile.cache_dir().join(format!("{}.pdf", paper.id))).unwrap();
    paper.pdf_url = server.url(&paper.id);

    paper
}

struct PdfServer {
    listener: std::net::TcpListener,
}

impl PdfServer {
    fn new() -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();

        Self { listener }
    }

    fn url(&self, id: &PaperId) -> String {
        format!("http://{}/pdf/{id}", self.listener.local_addr().unwrap())
    }

    fn accept(&self) -> (String, std::net::TcpStream) {
        self.accept_while(|| {})
    }

    fn accept_while(&self, mut poll: impl FnMut()) -> (String, std::net::TcpStream) {
        let deadline = Instant::now() + WAIT_FOR_WORKER;

        loop {
            poll();
            if let Some(request) = self.try_accept() {
                return request;
            }

            assert!(Instant::now() < deadline, "The PDF request did not arrive");
            thread::sleep(POLL_INTERVAL);
        }
    }

    fn try_accept(&self) -> Option<(String, std::net::TcpStream)> {
        use std::io::{BufRead, BufReader};

        let mut connection = match self.listener.accept() {
            Ok((connection, _)) => connection,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return None,
            Err(error) => panic!("Could not accept PDF request: {error}"),
        };
        connection.set_nonblocking(false).unwrap();
        connection.set_read_timeout(Some(WAIT_FOR_WORKER)).unwrap();

        let mut headers = BufReader::new(&mut connection).lines();
        let request = headers.next().unwrap().unwrap();
        for header in headers {
            if header.unwrap().is_empty() {
                break;
            }
        }

        Some((request, connection))
    }

    fn assert_no_request(&self) {
        self.assert_no_request_while(|| {});
    }

    fn assert_no_request_while(&self, mut poll: impl FnMut()) {
        const NO_REQUEST_WINDOW: Duration = Duration::from_millis(100);
        let deadline = Instant::now() + NO_REQUEST_WINDOW;

        while Instant::now() < deadline {
            poll();
            assert!(self.try_accept().is_none(), "Unexpected PDF request");
            thread::sleep(POLL_INTERVAL);
        }
    }
}

fn respond_pdf(mut connection: std::net::TcpStream, bytes: &[u8]) {
    use std::io::Write;

    write!(
        connection,
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        bytes.len(),
    )
    .unwrap();
    connection.write_all(bytes).unwrap();
}
