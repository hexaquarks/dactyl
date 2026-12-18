use std::{
    fs,
    num::NonZeroU32,
    thread,
    time::{Duration, Instant},
};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Terminal,
    backend::TestBackend,
    buffer::Cell,
    layout::{Position, Rect},
};
use time::OffsetDateTime;

use super::Workspace;
use crate::{
    arxiv::{Completion, FeedResults},
    library::{Library, ReadingPosition},
    page_graphics::PageGraphics,
    paper::{Paper, PaperId},
};

const PDF: &[u8] = include_bytes!("../../tests/fixtures/graphics-pages.pdf");
// Kitty's placeholders address pixels in the uploaded page image.
const IMAGE_CELL: char = '\u{10eeee}';
const WIDTH: u16 = 120;
const HEIGHT: u16 = 22;
const WAIT_FOR_WORKER: Duration = Duration::from_secs(5);
const WORKER_POLL_INTERVAL: Duration = Duration::from_millis(5);

#[test]
fn settings_dims_saved_covers_once_and_restores_the_original_image() {
    let profile = tempfile::tempdir().unwrap();
    let pdf_dir = profile.path().join("pdf");
    let library_dir = profile.path().join("library");
    let id = PaperId::new("2501.01234", NonZeroU32::MIN);

    fs::create_dir(&pdf_dir).unwrap();
    fs::write(pdf_dir.join(format!("{id}.pdf")), PDF).unwrap();
    Library::new(library_dir.clone())
        .save(test_paper(id), ReadingPosition::default())
        .unwrap();

    let mut workspace = Workspace::with_profile(library_dir, pdf_dir).unwrap();
    let renderer = PageGraphics::for_test().thumbnail_renderer();
    workspace
        .dashboard
        .thumbnails
        .get_mut()
        .set_renderer(renderer);
    press(&mut workspace, KeyCode::Tab);
    wait_for_pdf(&mut workspace);

    let original = saved_cover_cells(&workspace);
    assert!(!original.is_empty());

    let prefix = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL);
    let _ = workspace.handle_key(prefix);
    press(&mut workspace, KeyCode::Char('s'));

    let dimmed = saved_cover_cells(&workspace);
    assert_eq!(dimmed.len(), original.len());
    assert_ne!(dimmed[0].fg, original[0].fg);

    let mut uploads = Vec::new();
    workspace.flush_pdf_graphics(&mut uploads).unwrap();
    assert!(!uploads.is_empty());

    assert_eq!(saved_cover_cells(&workspace), dimmed);
    uploads.clear();
    workspace.flush_pdf_graphics(&mut uploads).unwrap();
    assert!(uploads.is_empty());

    press(&mut workspace, KeyCode::Esc);
    assert_eq!(saved_cover_cells(&workspace), original);
}

fn saved_cover_cells(workspace: &Workspace) -> Vec<Cell> {
    let mut terminal = Terminal::new(TestBackend::new(138, 30)).unwrap();
    terminal.draw(|frame| workspace.draw(frame)).unwrap();

    terminal
        .backend()
        .buffer()
        .content
        .iter()
        .filter(|cell| cell.symbol().contains(IMAGE_CELL))
        .cloned()
        .collect()
}

#[test]
fn reading_progress_requires_one_continuous_foreground_visit() {
    let (profile, mut workspace, id) = open_graphics_fixture();
    wait_for_pdf(&mut workspace);
    let mut now = Instant::now();
    let mut advance = |workspace: &mut Workspace, seconds: u64| {
        workspace.poll_reading_progress(now);
        for _ in 0..seconds {
            now += Duration::from_secs(1);
            workspace.poll_reading_progress(now);
        }
    };

    advance(&mut workspace, 7);
    workspace
        .dashboard
        .save(test_paper(id.clone()), ReadingPosition::default());
    wait_for_frame(&mut workspace, |frame| frame.contains("Bookmarked"));

    advance(&mut workspace, 4);
    workspace.focus_pane(super::Focus::Assistant);
    advance(&mut workspace, 10);
    workspace.focus_pane(super::Focus::Content);
    advance(&mut workspace, 4);

    workspace.set_terminal_focus(false);
    advance(&mut workspace, 10);
    workspace.set_terminal_focus(true);
    advance(&mut workspace, 4);

    press(&mut workspace, KeyCode::Char('a'));
    assert!(render(&workspace).contains("Actions"));
    advance(&mut workspace, 10);
    press(&mut workspace, KeyCode::Esc);
    wait_for_pdf(&mut workspace);
    advance(&mut workspace, 4);

    press(&mut workspace, KeyCode::Right);
    wait_for_frame(&mut workspace, |frame| frame.contains("Page 2 / 2"));
    advance(&mut workspace, 6);
    drop(workspace);

    let library = Library::new(profile.path().join("library"));
    let saved = library.load().unwrap();
    let progress = &saved.entries()[0].progress;
    assert_eq!(progress.page_count, 2);
    assert_eq!(progress.viewed, [2].into());
}

#[test]
fn discovery_opens_pdf_graphics_and_restores_the_selected_result() {
    let (_profile, mut workspace, id) = open_graphics_fixture();
    let first = wait_for_pdf(&mut workspace);
    assert!(first.contains("Page 1 / 2"));

    press(&mut workspace, KeyCode::Right);
    let second = wait_for_frame(&mut workspace, |frame| {
        frame.contains(IMAGE_CELL) && frame.contains("Page 2 / 2")
    });
    assert!(!second.contains("Landscape page"));

    let shortcut = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL);
    let _ = workspace.handle_key(shortcut);
    let picker = render(&workspace);
    assert!(
        picker.contains("Browse arXiv") && picker.contains("Subjects"),
        "{picker}"
    );
    assert!(!picker.contains("Page 2 / 2"));
    let mut terminal_commands = Vec::new();
    workspace
        .flush_pdf_graphics(&mut terminal_commands)
        .unwrap();
    assert!(terminal_commands.is_empty());
    assert_eq!(workspace.active_document().unwrap().2.page, 2);

    press(&mut workspace, KeyCode::Tab);
    press(&mut workspace, KeyCode::Left);
    press(&mut workspace, KeyCode::Char('v'));
    let isolated = render(&workspace);
    assert!(isolated.contains("Browse arXiv"));
    assert_eq!(workspace.active_document().unwrap().2.page, 2);

    press(&mut workspace, KeyCode::Esc);
    assert!(wait_for_pdf(&mut workspace).contains("Page 2 / 2"));

    for key in ['v', 'p'] {
        press(&mut workspace, KeyCode::Char(key));
        let frame = render(&workspace);
        assert!(frame.contains(IMAGE_CELL));
        assert!(!frame.contains("Landscape page"));
        assert!(!frame.contains("PDF/Text"));
        assert!(!frame.contains("Cached PDF"));
    }

    press(&mut workspace, KeyCode::Esc);
    let results = render(&workspace);
    assert!(!results.contains(IMAGE_CELL));
    assert!(results.contains("Page graphics fixture"));
    assert_eq!(workspace.selected_paper().unwrap().id, id);
}

#[test]
fn paper_zoom_steps_keep_the_current_page_and_fit_returns_to_its_top() {
    let (_profile, mut workspace, _) = open_graphics_fixture();
    assert!(wait_for_pdf(&mut workspace).contains("100%"));

    let shifted_plus = KeyEvent::new(KeyCode::Char('+'), KeyModifiers::SHIFT);
    let _ = workspace.handle_key(shifted_plus);
    press(&mut workspace, KeyCode::Char('='));
    wait_for_frame(&mut workspace, |frame| frame.contains("140%"));

    press(&mut workspace, KeyCode::Char('-'));
    wait_for_frame(&mut workspace, |frame| frame.contains("120%"));
    press(&mut workspace, KeyCode::Right);
    wait_for_frame(&mut workspace, |frame| frame.contains("Page 2 / 2  120%"));

    press(&mut workspace, KeyCode::Down);
    press(&mut workspace, KeyCode::Char('0'));
    let position = workspace.active_document().unwrap().2;
    assert_eq!(position.page, 2);
    assert_eq!(position.pdf_scroll_row, 0);
}

#[test]
fn nested_browse_back_restores_the_same_zoomed_pdf_pixels() {
    let profile = tempfile::tempdir().unwrap();
    let pdf_dir = profile.path().join("pdf");
    fs::create_dir(&pdf_dir).unwrap();
    let library_dir = profile.path().join("library");

    let saved_id = PaperId::new("2501.01234", NonZeroU32::MIN);
    let other_id = PaperId::new("2501.02345", NonZeroU32::MIN);
    for id in [&saved_id, &other_id] {
        fs::write(pdf_dir.join(format!("{id}.pdf")), PDF).unwrap();
    }
    Library::new(library_dir.clone())
        .save(test_paper(saved_id.clone()), ReadingPosition::default())
        .unwrap();

    let mut workspace = Workspace::with_profile(library_dir, pdf_dir).unwrap();
    render(&workspace);
    press(&mut workspace, KeyCode::Enter);
    wait_for_frame(&mut workspace, |frame| frame.contains("Enter  Open"));
    press(&mut workspace, KeyCode::Enter);
    wait_for_frame(&mut workspace, |frame| frame.contains("Page 1 / 2  100%"));
    let initial = raster_cells(&workspace);

    for _ in 0..3 {
        press(&mut workspace, KeyCode::Char('='));
    }
    wait_for_frame(&mut workspace, |frame| frame.contains("Page 1 / 2  160%"));
    for _ in 0..3 {
        press(&mut workspace, KeyCode::Down);
    }
    let before_pan = raster_cells(&workspace);
    press(&mut workspace, KeyCode::Char(']'));
    let zoomed = raster_cells(&workspace);
    assert!(!zoomed.is_empty());
    assert!(
        zoomed != initial && zoomed != before_pan,
        "The fixture must show the pan"
    );

    open_browse_detour(&mut workspace, "comparison", test_paper(other_id.clone()));
    wait_for_frame(&mut workspace, |frame| frame.contains("Page 1 / 2  100%"));
    assert_eq!(workspace.active_document().unwrap().0.id, other_id);

    press(&mut workspace, KeyCode::Esc);
    press(&mut workspace, KeyCode::Esc);
    let restored = wait_for_frame(&mut workspace, |frame| frame.contains("Page 1 / 2"));
    assert_eq!(workspace.active_document().unwrap().0.id, saved_id);
    assert!(
        raster_cells(&workspace) == zoomed,
        "The rendered PDF crop changed.\n{restored}"
    );
    assert!(restored.contains("160%"), "{restored}");

    open_browse_detour(&mut workspace, "compare again", test_paper(other_id));
    wait_for_frame(&mut workspace, |frame| frame.contains("Page 1 / 2  100%"));
    open_browse_detour(
        &mut workspace,
        "return to original",
        test_paper(saved_id.clone()),
    );

    let reselected = wait_for_frame(&mut workspace, |frame| frame.contains("Page 1 / 2"));
    assert_eq!(workspace.active_document().unwrap().0.id, saved_id);
    assert!(
        raster_cells(&workspace) == zoomed,
        "The reselected PDF crop changed.\n{reselected}"
    );
}

#[test]
fn wheel_pans_the_zoomed_pdf_in_both_directions() {
    let (_profile, mut workspace, _) = open_graphics_fixture();
    wait_for_pdf(&mut workspace);

    press(&mut workspace, KeyCode::Char('='));
    wait_for_frame(&mut workspace, |frame| {
        frame.contains("120%") && frame.contains(IMAGE_CELL)
    });

    let pane = workspace.reader_pane.get();
    let point = Position::new(pane.x + pane.width / 2, pane.y + pane.height / 2);
    let wheel = |workspace: &mut Workspace, kind| {
        mouse(workspace, point, kind, KeyModifiers::NONE);
    };

    let original = raster_cells(&workspace);
    press(&mut workspace, KeyCode::Char(']'));
    let shifted = raster_cells(&workspace);
    assert!(
        shifted != original,
        "The fixture must show a horizontal pan"
    );

    press(&mut workspace, KeyCode::Char('['));
    assert!(raster_cells(&workspace) == original);

    wheel(&mut workspace, MouseEventKind::ScrollRight);
    assert!(
        raster_cells(&workspace) == shifted,
        "Wheel and keyboard must pan right equally"
    );

    wheel(&mut workspace, MouseEventKind::ScrollLeft);
    assert!(
        raster_cells(&workspace) == original,
        "Scrolling left must restore the original crop"
    );

    wheel(&mut workspace, MouseEventKind::ScrollDown);
    assert_eq!(workspace.active_document().unwrap().2.pdf_scroll_row, 1);

    wheel(&mut workspace, MouseEventKind::ScrollUp);
    assert!(
        raster_cells(&workspace) == original,
        "Scrolling up must restore the original crop"
    );
}

#[test]
fn pointer_zoom_and_drag_start_only_on_displayed_pdf_cells() {
    let (_profile, mut workspace, _) = open_graphics_fixture();
    wait_for_pdf(&mut workspace);

    let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).unwrap();
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    let buffer = terminal.backend().buffer();
    let first_image = buffer
        .area
        .positions()
        .find(|&point| buffer[point].symbol().contains(IMAGE_CELL))
        .unwrap();
    let point = Position::new(first_image.x + 12, first_image.y + 5);
    let header = Position::new(point.x, first_image.y - 1);

    let wheel = MouseEventKind::ScrollUp;
    mouse(&mut workspace, header, wheel, KeyModifiers::CONTROL);
    assert!(render(&workspace).contains("100%"));

    mouse(&mut workspace, point, wheel, KeyModifiers::CONTROL);
    wait_for_frame(&mut workspace, |frame| frame.contains("120%"));
    let anchored = workspace.active_document().unwrap().2;
    assert!(anchored.pdf_scroll_row > 0);

    let press = MouseEventKind::Down(MouseButton::Left);
    let drag = MouseEventKind::Drag(MouseButton::Left);
    let release = MouseEventKind::Up(MouseButton::Left);
    let moved = Position::new(point.x - 2, point.y - 2);

    mouse(&mut workspace, header, press, KeyModifiers::NONE);
    mouse(&mut workspace, moved, drag, KeyModifiers::NONE);
    assert_eq!(workspace.active_document().unwrap().2, anchored);

    mouse(&mut workspace, point, press, KeyModifiers::NONE);
    mouse(&mut workspace, moved, release, KeyModifiers::NONE);
    let panned = workspace.active_document().unwrap().2;
    assert_eq!(panned.pdf_scroll_row, anchored.pdf_scroll_row + 2);

    mouse(&mut workspace, point, drag, KeyModifiers::NONE);
    assert_eq!(workspace.active_document().unwrap().2, panned);
}

fn mouse(
    workspace: &mut Workspace,
    point: Position,
    kind: MouseEventKind,
    modifiers: KeyModifiers,
) {
    let event = MouseEvent {
        kind,
        column: point.x,
        row: point.y,
        modifiers,
    };
    workspace.handle_mouse(event, Rect::new(0, 0, WIDTH, HEIGHT));
}

fn open_graphics_fixture() -> (tempfile::TempDir, Workspace, PaperId) {
    let profile = tempfile::tempdir().unwrap();
    let pdf_dir = profile.path().join("pdf");
    fs::create_dir_all(&pdf_dir).unwrap();

    let id = PaperId::new("2501.01234", NonZeroU32::MIN);
    let cached_pdf = pdf_dir.join(format!("{id}.pdf"));
    fs::write(&cached_pdf, PDF).unwrap();
    let mut workspace = Workspace::with_profile(profile.path().join("library"), pdf_dir).unwrap();
    *workspace.graphics.get_mut() = PageGraphics::for_test();
    open_discovery_result(&mut workspace, test_paper(id.clone()));

    (profile, workspace, id)
}

fn open_discovery_result(workspace: &mut Workspace, paper: Paper) {
    let browse = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL);
    let _ = workspace.handle_key(browse);
    press(workspace, KeyCode::Char('/'));

    for letter in "galaxy".chars() {
        press(workspace, KeyCode::Char(letter));
    }

    press(workspace, KeyCode::Enter);
    let request = workspace.take_discovery_update().unwrap();
    workspace.finish_discovery(Completion {
        generation: request.generation,
        result: Ok(FeedResults::Papers(vec![paper])),
    });

    press(workspace, KeyCode::Enter);
}

fn open_browse_detour(workspace: &mut Workspace, query: &str, paper: Paper) {
    let prefix = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL);
    let _ = workspace.handle_key(prefix);
    press(workspace, KeyCode::Char('n'));
    press(workspace, KeyCode::Char('/'));

    let clear = KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL);
    let _ = workspace.handle_key(clear);
    assert!(workspace.handle_paste(query.into()));
    press(workspace, KeyCode::Enter);

    let request = workspace.take_discovery_update().unwrap();
    workspace.finish_discovery(Completion {
        generation: request.generation,
        result: Ok(FeedResults::Papers(vec![paper])),
    });
    press(workspace, KeyCode::Enter);
}

fn test_paper(id: PaperId) -> Paper {
    Paper {
        id,
        title: "Page graphics fixture".into(),
        authors: vec!["Fixture author".into()],
        summary: "A test paper with two colored figures.".into(),
        categories: vec!["astro-ph.GA".into()],
        pdf_url: "offline".into(),
        published_at: Some(OffsetDateTime::UNIX_EPOCH),
    }
}

fn press(workspace: &mut Workspace, code: KeyCode) {
    let _ = workspace.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
}

fn render(workspace: &Workspace) -> String {
    let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).unwrap();
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    terminal.backend().to_string()
}

fn raster_cells(workspace: &Workspace) -> Vec<Cell> {
    let layout = workspace.workspace_layout(Rect::new(0, 0, WIDTH, HEIGHT));
    // The fixture reader has one title row and one page-controls row above the raster.
    let pdf = super::view::below_header(super::view::pane_content(layout.paper), 2);
    let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).unwrap();
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    let buffer = terminal.backend().buffer();

    pdf.positions().map(|point| buffer[point].clone()).collect()
}

fn wait_for_pdf(workspace: &mut Workspace) -> String {
    wait_for_frame(workspace, |frame| frame.contains(IMAGE_CELL))
}

fn wait_for_frame(workspace: &mut Workspace, ready: impl Fn(&str) -> bool) -> String {
    let deadline = Instant::now() + WAIT_FOR_WORKER;

    loop {
        workspace.poll();

        let frame = render(workspace);
        if ready(&frame) {
            return frame;
        }

        assert!(
            Instant::now() < deadline,
            "Reader view did not appear.\n{frame}"
        );
        thread::sleep(WORKER_POLL_INTERVAL);
    }
}
