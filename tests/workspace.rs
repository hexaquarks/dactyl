use std::ops::ControlFlow;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use dactyl::workspace::Workspace;
use ratatui::{Terminal, backend::TestBackend};

const WIDE_COLUMNS: u16 = 96;
const COMPACT_COLUMNS: u16 = 42;
const ROWS: u16 = 12;

#[test]
fn launch_displays_dashboard_with_all_three_panes() {
    let workspace = Workspace::default();

    let screen = render(&workspace, WIDE_COLUMNS, ROWS);

    assert!(screen.contains("Dactyl"));
    assert!(screen.contains("Dashboard"));
    assert!(screen.contains("Discover"));
    assert!(screen.contains("Saved papers"));
    assert!(screen.contains("No saved papers"));
    assert!(screen.contains("Assistant"));
    assert!(!screen.contains("No results"));
}

#[test]
fn arrows_switch_destinations_through_workspace_key_routing() {
    let mut workspace = Workspace::default();

    press(&mut workspace, KeyCode::Down);
    let screen = render(&workspace, WIDE_COLUMNS, ROWS);

    assert!(screen.contains("Results"));
    assert!(screen.contains("No results"));
    assert!(!screen.contains("No saved papers"));

    press(&mut workspace, KeyCode::Up);
    let screen = render(&workspace, WIDE_COLUMNS, ROWS);

    assert!(screen.contains("No saved papers"));
}

#[test]
fn compact_layout_shows_each_focused_pane_in_order() {
    let mut workspace = Workspace::default();

    let navigation = render(&workspace, COMPACT_COLUMNS, ROWS);

    assert!(navigation.contains("Dashboard"));
    assert!(navigation.contains("Discover"));
    assert!(navigation.contains("↑↓"));
    assert!(!navigation.contains("Saved papers"));
    assert!(!navigation.contains("Assistant"));

    press(&mut workspace, KeyCode::Down);
    press(&mut workspace, KeyCode::Tab);
    let results = render(&workspace, COMPACT_COLUMNS, ROWS);

    assert!(results.contains("No results"));
    assert!(!results.contains("Dashboard"));
    assert!(!results.contains("Assistant"));

    press(&mut workspace, KeyCode::Tab);
    let assistant = render(&workspace, COMPACT_COLUMNS, ROWS);

    assert!(assistant.contains("Assistant"));
    assert!(!assistant.contains("Results"));

    press(&mut workspace, KeyCode::Tab);
    let navigation = render(&workspace, COMPACT_COLUMNS, ROWS);

    assert!(navigation.contains("Discover"));
    assert!(!navigation.contains("Assistant"));
}

#[test]
fn shift_tab_reverses_focus_without_changing_the_destination() {
    let mut workspace = Workspace::default();
    press(&mut workspace, KeyCode::Down);

    let back_tab = KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT);
    let _ = workspace.handle_key(back_tab);
    let screen = render(&workspace, COMPACT_COLUMNS, ROWS);

    assert!(screen.contains("Assistant"));

    press(&mut workspace, KeyCode::Up);
    let _ = workspace.handle_key(back_tab);
    let screen = render(&workspace, COMPACT_COLUMNS, ROWS);

    assert!(screen.contains("No results"));
}

#[test]
fn three_rows_keep_destinations_and_keyboard_hints_visible() {
    const SHORT_ROWS: u16 = 3;

    let mut workspace = Workspace::default();
    let navigation = render(&workspace, COMPACT_COLUMNS, SHORT_ROWS);

    assert!(navigation.contains("▸ Dashboard"), "{navigation}");
    assert!(navigation.contains("Discover"), "{navigation}");
    assert!(navigation.contains("↑↓"), "{navigation}");
    assert!(navigation.contains("Tab"), "{navigation}");
    assert!(navigation.contains("Quit"), "{navigation}");

    press(&mut workspace, KeyCode::Down);
    let navigation = render(&workspace, COMPACT_COLUMNS, SHORT_ROWS);

    assert!(navigation.contains("▸ Discover"), "{navigation}");

    press(&mut workspace, KeyCode::Tab);
    let results = render(&workspace, COMPACT_COLUMNS, SHORT_ROWS);

    assert!(results.contains("Results"), "{results}");
    assert!(results.contains("Shift+Tab"), "{results}");

    let back_tab = KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT);
    assert_eq!(workspace.handle_key(back_tab), ControlFlow::Continue(()));
    let navigation = render(&workspace, COMPACT_COLUMNS, SHORT_ROWS);

    assert!(navigation.contains("▸ Discover"), "{navigation}");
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
fn resizing_preserves_focus_and_selected_destination() {
    let mut workspace = Workspace::default();
    press(&mut workspace, KeyCode::Down);
    press(&mut workspace, KeyCode::Tab);

    let wide = render(&workspace, WIDE_COLUMNS, ROWS);

    assert!(wide.contains("No results"));
    assert!(wide.contains("Assistant"));

    let compact = render(&workspace, COMPACT_COLUMNS, ROWS);

    assert!(compact.contains("No results"));
    assert!(!compact.contains("Assistant"));
}

#[test]
fn tiny_terminal_still_shows_the_focused_pane() {
    let mut workspace = Workspace::default();
    press(&mut workspace, KeyCode::Tab);
    press(&mut workspace, KeyCode::Tab);

    let screen = render(&workspace, 12, 1);

    assert!(screen.contains("Assistant"));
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
