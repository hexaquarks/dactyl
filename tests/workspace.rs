use std::ops::ControlFlow;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use dactyl::workspace::Workspace;
use ratatui::{Terminal, backend::TestBackend};

const WIDE_COLUMNS: u16 = 120;
const WIDE_ROWS: u16 = 24;
const COMPACT_COLUMNS: u16 = 42;
const ROWS: u16 = 12;

#[test]
fn launch_displays_dashboard_with_all_three_panes() {
    let workspace = Workspace::default();

    let screen = render(&workspace, WIDE_COLUMNS, WIDE_ROWS);

    assert!(screen.contains("dactyl"));
    assert!(screen.contains("Dashboard"));
    assert!(screen.contains("Discover"));
    assert!(screen.contains("Saved papers"));
    assert!(screen.contains("No saved papers"));
    assert!(screen.contains("dactyl / chat"));
    assert!(!screen.contains("No results"));
}

#[test]
fn navigation_highlights_discover_and_enter_opens_the_picker() {
    const TALL_ROWS: u16 = 38;

    let mut workspace = Workspace::default();

    press(&mut workspace, KeyCode::Down);
    let navigation = render(&workspace, WIDE_COLUMNS, TALL_ROWS);
    assert!(navigation.contains("Discover"), "{navigation}");
    assert!(navigation.contains("No saved papers"), "{navigation}");
    assert!(navigation.contains("Shortcuts"), "{navigation}");

    press(&mut workspace, KeyCode::Enter);
    let picker = render(&workspace, WIDE_COLUMNS, TALL_ROWS);
    assert!(picker.contains("Discover"), "{picker}");
    assert!(picker.contains("Categories"), "{picker}");
    assert!(picker.contains("Papers"), "{picker}");
    assert!(picker.contains("Hide tree"), "{picker}");

    press(&mut workspace, KeyCode::Esc);
    let navigation = render(&workspace, WIDE_COLUMNS, TALL_ROWS);
    assert!(navigation.contains("Discover"), "{navigation}");
    assert!(navigation.contains("No saved papers"), "{navigation}");
}

#[test]
fn compact_layout_shows_each_focused_workspace_pane_in_order() {
    let mut workspace = Workspace::default();

    let navigation = render(&workspace, COMPACT_COLUMNS, ROWS);
    assert!(navigation.contains("Dashboard"));
    assert!(navigation.contains("Discover"));
    assert!(!navigation.contains("dactyl / chat"));

    press(&mut workspace, KeyCode::Tab);
    let dashboard = render(&workspace, COMPACT_COLUMNS, ROWS);
    assert!(dashboard.contains("No saved papers"));
    assert!(!dashboard.contains("Discover"));
    assert!(!dashboard.contains("dactyl / chat"));

    press(&mut workspace, KeyCode::Tab);
    let assistant = render(&workspace, COMPACT_COLUMNS, ROWS);
    assert!(assistant.contains("dactyl / chat"));

    press(&mut workspace, KeyCode::Tab);
    let navigation = render(&workspace, COMPACT_COLUMNS, ROWS);
    assert!(navigation.contains("Dashboard"));
}

#[test]
fn shift_tab_reverses_workspace_focus() {
    let mut workspace = Workspace::default();
    let back_tab = KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT);
    assert_eq!(workspace.handle_key(back_tab), ControlFlow::Continue(()));
    assert!(render(&workspace, COMPACT_COLUMNS, ROWS).contains("dactyl / chat"));

    assert_eq!(workspace.handle_key(back_tab), ControlFlow::Continue(()));
    assert!(render(&workspace, COMPACT_COLUMNS, ROWS).contains("No saved papers"));
}

#[test]
fn three_rows_keep_the_picker_dismissible_and_allow_switching_sides() {
    const SHORT_ROWS: u16 = 3;

    let mut workspace = Workspace::default();
    let navigation = render(&workspace, COMPACT_COLUMNS, SHORT_ROWS);
    assert!(navigation.contains("Dashboard"), "{navigation}");
    assert!(navigation.contains("Discover"), "{navigation}");

    press(&mut workspace, KeyCode::Down);
    press(&mut workspace, KeyCode::Enter);
    let categories = render(&workspace, COMPACT_COLUMNS, SHORT_ROWS);
    assert!(categories.contains("Categories"), "{categories}");
    assert!(
        categories.contains("Tab") && categories.contains("Esc"),
        "{categories}"
    );

    press(&mut workspace, KeyCode::Tab);
    let papers = render(&workspace, COMPACT_COLUMNS, SHORT_ROWS);
    assert!(papers.contains("Papers"), "{papers}");

    press(&mut workspace, KeyCode::Esc);
    let navigation = render(&workspace, COMPACT_COLUMNS, SHORT_ROWS);
    assert!(navigation.contains("Discover"), "{navigation}");
}

#[test]
fn key_release_does_not_move_focus() {
    let mut workspace = Workspace::default();
    let release = KeyEvent::new_with_kind(KeyCode::Tab, KeyModifiers::NONE, KeyEventKind::Release);

    let _ = workspace.handle_key(release);
    let screen = render(&workspace, COMPACT_COLUMNS, ROWS);

    assert!(screen.contains("Dashboard"));
}

#[test]
fn resizing_the_picker_keeps_its_active_side() {
    let mut workspace = Workspace::default();
    press(&mut workspace, KeyCode::Down);
    press(&mut workspace, KeyCode::Enter);
    press(&mut workspace, KeyCode::Tab);

    let wide = render(&workspace, WIDE_COLUMNS, WIDE_ROWS);
    assert!(
        wide.contains("Categories") && wide.contains("Papers"),
        "{wide}"
    );

    let compact = render(&workspace, COMPACT_COLUMNS, ROWS);
    assert!(compact.contains("Papers"), "{compact}");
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

    assert!(screen.contains("dactyl"));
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
