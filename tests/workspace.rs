use std::ops::ControlFlow;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use dactyl::workspace::Workspace;
use ratatui::{Terminal, backend::TestBackend};

const WIDE_COLUMNS: u16 = 120;
const WIDE_ROWS: u16 = 24;
const COMPACT_COLUMNS: u16 = 42;
const ROWS: u16 = 12;

#[test]
fn launch_displays_the_library_and_dashboard_without_chat() {
    let workspace = Workspace::default();

    let screen = render(&workspace, WIDE_COLUMNS, WIDE_ROWS);

    assert!(screen.contains("dactyl"));
    assert!(screen.contains("LIBRARY"));
    assert!(screen.contains("Browse arXiv"));
    assert!(screen.contains("Saved papers"));
    assert!(screen.contains("No saved papers"));
    assert!(!screen.contains("AI Chat"));
    assert!(!screen.contains("No results"));
}

#[test]
fn navigation_enter_opens_browse_in_place_of_saved_papers() {
    const TALL_ROWS: u16 = 38;

    let mut workspace = Workspace::default();

    press(&mut workspace, KeyCode::Down);
    press(&mut workspace, KeyCode::Down);
    let navigation = render(&workspace, WIDE_COLUMNS, TALL_ROWS);
    assert!(navigation.contains("Browse arXiv"), "{navigation}");
    assert!(navigation.contains("No saved papers"), "{navigation}");
    assert!(navigation.contains("Settings"), "{navigation}");

    press(&mut workspace, KeyCode::Enter);
    let browse = render(&workspace, WIDE_COLUMNS, TALL_ROWS);
    assert!(browse.contains("Browse arXiv"), "{browse}");
    assert!(browse.contains("Subjects"), "{browse}");
    assert!(browse.contains("Any date"), "{browse}");
    assert!(browse.contains("Hide tree"), "{browse}");
    assert!(!browse.contains("No saved papers"), "{browse}");

    press(&mut workspace, KeyCode::Esc);
    assert_eq!(render(&workspace, WIDE_COLUMNS, TALL_ROWS), browse);
}

#[test]
fn compact_layout_shows_each_focused_workspace_pane_in_order() {
    let mut workspace = Workspace::default();

    let navigation = render(&workspace, COMPACT_COLUMNS, ROWS);
    assert!(navigation.contains("Saved papers"));
    assert!(navigation.contains("Browse arXiv"));
    assert!(!navigation.contains("AI Chat"));

    press(&mut workspace, KeyCode::Tab);
    let dashboard = render(&workspace, COMPACT_COLUMNS, ROWS);
    assert!(dashboard.contains("No saved papers"));
    assert!(dashboard.contains("Browse arXiv"));
    assert!(!dashboard.contains("AI Chat"));

    press(&mut workspace, KeyCode::Tab);
    let navigation = render(&workspace, COMPACT_COLUMNS, ROWS);
    assert!(navigation.contains("Browse arXiv"));
}

#[test]
fn shift_tab_reverses_workspace_focus() {
    let mut workspace = Workspace::default();
    let back_tab = KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT);
    assert_eq!(workspace.handle_key(back_tab), ControlFlow::Continue(()));
    assert!(render(&workspace, COMPACT_COLUMNS, ROWS).contains("No saved papers"));

    assert_eq!(workspace.handle_key(back_tab), ControlFlow::Continue(()));
    assert!(render(&workspace, COMPACT_COLUMNS, ROWS).contains("Browse arXiv"));
}

#[test]
fn three_rows_allow_switching_browse_sides_and_returning_with_the_tree() {
    const SHORT_ROWS: u16 = 3;

    let mut workspace = Workspace::default();
    let navigation = render(&workspace, COMPACT_COLUMNS, SHORT_ROWS);
    assert!(navigation.contains("Saved papers"), "{navigation}");
    assert!(navigation.contains("0 papers"), "{navigation}");

    press(&mut workspace, KeyCode::Down);
    let queue = render(&workspace, COMPACT_COLUMNS, SHORT_ROWS);
    assert!(
        queue.contains("Reading queue") && queue.contains("0 to read"),
        "{queue}"
    );

    press(&mut workspace, KeyCode::Down);
    press(&mut workspace, KeyCode::Enter);
    let categories = render(&workspace, COMPACT_COLUMNS, SHORT_ROWS);
    assert!(categories.contains("Subjects"), "{categories}");

    press(&mut workspace, KeyCode::Tab);
    let papers = render(&workspace, COMPACT_COLUMNS, SHORT_ROWS);
    assert!(papers.contains("Choose a subject"), "{papers}");

    press(&mut workspace, KeyCode::Esc);
    assert_eq!(render(&workspace, COMPACT_COLUMNS, SHORT_ROWS), papers);

    let prefix = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL);
    assert_eq!(workspace.handle_key(prefix), ControlFlow::Continue(()));
    press(&mut workspace, KeyCode::Char('r'));
    let navigation = render(&workspace, COMPACT_COLUMNS, SHORT_ROWS);
    assert!(
        navigation.contains("▏⚲  Browse arXiv") || navigation.contains("▏  Browse arXiv"),
        "{navigation}"
    );

    press(&mut workspace, KeyCode::Home);
    let navigation = render(&workspace, COMPACT_COLUMNS, SHORT_ROWS);
    assert!(navigation.contains("Saved papers"), "{navigation}");
}

#[test]
fn key_release_does_not_move_focus() {
    let mut workspace = Workspace::default();
    let release = KeyEvent::new_with_kind(KeyCode::Tab, KeyModifiers::NONE, KeyEventKind::Release);

    let _ = workspace.handle_key(release);
    let screen = render(&workspace, COMPACT_COLUMNS, ROWS);

    assert!(screen.contains("Browse arXiv"));
}

#[test]
fn resizing_browse_keeps_its_active_side() {
    let mut workspace = Workspace::default();
    press(&mut workspace, KeyCode::Down);
    press(&mut workspace, KeyCode::Down);
    press(&mut workspace, KeyCode::Enter);
    press(&mut workspace, KeyCode::Tab);

    let wide = render(&workspace, WIDE_COLUMNS, WIDE_ROWS);
    assert!(
        wide.contains("Subjects") && wide.contains("Any date"),
        "{wide}"
    );

    let compact = render(&workspace, COMPACT_COLUMNS, ROWS);
    assert!(compact.contains("Choose a subject"), "{compact}");
    assert!(!compact.contains("Computer Science"), "{compact}");

    press(&mut workspace, KeyCode::BackTab);
    let categories = render(&workspace, COMPACT_COLUMNS, ROWS);
    assert!(categories.contains("Computer Science"), "{categories}");
}

#[test]
fn tiny_terminal_still_shows_the_focused_pane() {
    let mut workspace = Workspace::default();
    press(&mut workspace, KeyCode::Tab);
    press(&mut workspace, KeyCode::Tab);

    let screen = render(&workspace, 12, 1);

    assert!(screen.contains("Sa..."), "{screen}");
    press(&mut workspace, KeyCode::Down);
    press(&mut workspace, KeyCode::Down);
    assert!(render(&workspace, 12, 1).contains("Br..."));
    let _ = render(&workspace, 1, 1);
}

#[test]
fn quit_keys_exit_the_event_loop() {
    let mut workspace = Workspace::default();

    assert_eq!(
        workspace.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)),
        ControlFlow::Break(())
    );
    assert_eq!(
        workspace.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
        ControlFlow::Break(()),
    );
}

fn press(workspace: &mut Workspace, key: KeyCode) {
    let flow = workspace.handle_key(KeyEvent::new(key, KeyModifiers::NONE));
    assert_eq!(flow, ControlFlow::Continue(()));
}

fn render(workspace: &Workspace, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();

    terminal.draw(|frame| workspace.draw(frame)).unwrap();

    terminal.backend().to_string()
}
