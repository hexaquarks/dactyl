use std::{
    fs,
    num::NonZeroU32,
    thread,
    time::{Duration, Instant},
};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};
use time::OffsetDateTime;

use super::Workspace;
use crate::{
    arxiv::Completion,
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
fn discovery_opens_pdf_graphics_and_restores_the_selected_result() {
    let profile = tempfile::tempdir().unwrap();
    let pdf_dir = profile.path().join("pdf");
    fs::create_dir_all(&pdf_dir).unwrap();

    let id = PaperId::new("2501.01234", NonZeroU32::MIN);
    let cached_pdf = pdf_dir.join(format!("{id}.pdf"));
    fs::write(&cached_pdf, PDF).unwrap();
    let mut workspace = Workspace::with_profile(profile.path().join("library"), pdf_dir).unwrap();
    *workspace.graphics.get_mut() = PageGraphics::for_test();
    open_discovery_result(&mut workspace, test_paper(id.clone()));

    let first = wait_for_pdf(&mut workspace);
    assert!(first.contains("Page 1 / 2"));

    press(&mut workspace, KeyCode::Right);
    let flipped = render(&workspace);
    assert!(flipped.contains("Page 2 / 2"));
    assert!(!flipped.contains(IMAGE_CELL));

    let second = wait_for_pdf(&mut workspace);
    assert!(second.contains("Page 2 / 2"));

    let shortcut = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL);
    let _ = workspace.handle_key(shortcut);
    let picker = render(&workspace);
    assert!(
        picker.contains("Discover") && picker.contains("Categories"),
        "{picker}"
    );
    assert!(!picker.contains(IMAGE_CELL));
    assert!(!picker.contains("Assistant"));
    let mut terminal_commands = Vec::new();
    workspace
        .flush_pdf_graphics(&mut terminal_commands)
        .unwrap();
    assert!(
        String::from_utf8(terminal_commands)
            .unwrap()
            .contains("a=d")
    );
    assert_eq!(workspace.active_document().unwrap().2.page, 2);

    press(&mut workspace, KeyCode::Tab);
    press(&mut workspace, KeyCode::Left);
    press(&mut workspace, KeyCode::Char('v'));
    let isolated = render(&workspace);
    assert!(!isolated.contains(IMAGE_CELL));
    assert_eq!(workspace.active_document().unwrap().2.page, 2);

    press(&mut workspace, KeyCode::Esc);
    assert!(wait_for_pdf(&mut workspace).contains("Page 2 / 2"));

    press(&mut workspace, KeyCode::Char('v'));
    let text = render(&workspace);
    assert!(text.contains("Landscape page"));
    assert!(!text.contains(IMAGE_CELL));

    press(&mut workspace, KeyCode::Char('v'));
    assert!(wait_for_pdf(&mut workspace).contains("Page 2 / 2"));

    press(&mut workspace, KeyCode::Char('v'));
    fs::remove_file(cached_pdf).unwrap();
    press(&mut workspace, KeyCode::Char('v'));

    let fallback = wait_for_frame(&mut workspace, |frame| {
        frame.contains("PDF view unavailable")
    });
    assert!(fallback.contains("Landscape page"));
    assert!(!fallback.contains(IMAGE_CELL));

    press(&mut workspace, KeyCode::Esc);
    let results = render(&workspace);
    assert!(!results.contains(IMAGE_CELL));
    assert!(results.contains("Page graphics fixture"));
    assert_eq!(workspace.selected_paper().unwrap().id, id);
}

fn open_discovery_result(workspace: &mut Workspace, paper: Paper) {
    press(workspace, KeyCode::Down);
    press(workspace, KeyCode::Enter);
    press(workspace, KeyCode::Char('/'));

    for letter in "galaxy".chars() {
        press(workspace, KeyCode::Char(letter));
    }

    press(workspace, KeyCode::Enter);
    let request = workspace.take_discovery_update().unwrap();
    workspace.finish_discovery(Completion {
        generation: request.generation,
        result: Ok(vec![paper]),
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
        published_at: OffsetDateTime::UNIX_EPOCH,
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
