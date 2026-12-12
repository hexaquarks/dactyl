use std::ops::ControlFlow;

use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use dactyl::{theme, workspace::Workspace};
use ratatui::{
    Terminal,
    backend::TestBackend,
    layout::{Position, Rect},
};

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
    press(&mut workspace, KeyCode::Down);
    press(&mut workspace, KeyCode::Enter);
    let loading = render(&workspace, COMPACT_COLUMNS, SHORT_ROWS);
    assert!(loading.contains("Loading papers"), "{loading}");

    press(&mut workspace, KeyCode::Tab);
    let categories = render(&workspace, COMPACT_COLUMNS, SHORT_ROWS);
    assert!(categories.contains("Subjects"), "{categories}");

    press(&mut workspace, KeyCode::Tab);
    let papers = render(&workspace, COMPACT_COLUMNS, SHORT_ROWS);
    assert!(papers.contains("Loading papers"), "{papers}");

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
    press(&mut workspace, KeyCode::Down);
    press(&mut workspace, KeyCode::Enter);

    let wide = render(&workspace, WIDE_COLUMNS, WIDE_ROWS);
    assert!(
        wide.contains("Subjects") && wide.contains("Any date"),
        "{wide}"
    );

    let compact = render(&workspace, COMPACT_COLUMNS, ROWS);
    assert!(compact.contains("Loading papers"), "{compact}");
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

    assert!(screen.contains("Save…"), "{screen}");
    press(&mut workspace, KeyCode::Down);
    press(&mut workspace, KeyCode::Down);
    press(&mut workspace, KeyCode::Down);
    assert!(render(&workspace, 12, 1).contains("Brow…"));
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

#[test]
fn hovering_either_span_of_a_global_action_preserves_the_label_background() {
    let mut workspace = Workspace::default();
    let mut terminal = Terminal::new(TestBackend::new(WIDE_COLUMNS, WIDE_ROWS)).unwrap();
    let screen = Rect::new(0, 0, WIDE_COLUMNS, WIDE_ROWS);
    let status = screen.bottom() - 1;
    let key = Position::new(1, status);
    let label = Position::new(11, status);

    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    let baseline = terminal.backend().buffer().clone();
    assert_eq!(baseline[key].bg, theme::KEYCAP);
    assert_eq!(baseline[label].symbol(), "H");

    for point in [key, label] {
        workspace.handle_mouse(mouse_at(point, MouseEventKind::Moved), screen);
        terminal.draw(|frame| workspace.draw(frame)).unwrap();

        let buffer = terminal.backend().buffer();
        assert_ne!(buffer[key].bg, baseline[key].bg);
        assert_eq!(buffer[key].fg, baseline[key].fg);
        assert_ne!(buffer[label].fg, baseline[label].fg);
        assert_eq!(buffer[label].bg, baseline[label].bg);
        assert_eq!(buffer[label].symbol(), baseline[label].symbol());
    }

    let blank = Position::new(WIDE_COLUMNS / 2, status);
    assert!(workspace.handle_mouse(mouse_at(blank, MouseEventKind::Moved), screen));
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    assert_eq!(terminal.backend().buffer(), &baseline);

    workspace.handle_mouse(
        mouse_at(label, MouseEventKind::Down(MouseButton::Left)),
        screen,
    );
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    assert!(terminal.backend().to_string().contains("Show tree"));
}

fn mouse_at(point: Position, kind: MouseEventKind) -> MouseEvent {
    MouseEvent {
        kind,
        column: point.x,
        row: point.y,
        modifiers: KeyModifiers::NONE,
    }
}

#[test]
fn modal_focus_and_layout_changes_do_not_leave_stale_footer_hover() {
    let mut workspace = Workspace::default();
    let mut terminal = Terminal::new(TestBackend::new(WIDE_COLUMNS, WIDE_ROWS)).unwrap();
    let screen = Rect::new(0, 0, WIDE_COLUMNS, WIDE_ROWS);
    let key = Position::new(1, screen.bottom() - 1);
    let status = Position::new(WIDE_COLUMNS - 2, key.y);

    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    assert!(workspace.handle_mouse(mouse_at(key, MouseEventKind::Moved), screen));
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    let hovered_background = terminal.backend().buffer()[key].bg;
    assert_ne!(hovered_background, theme::KEYCAP);

    press(&mut workspace, KeyCode::Char('?'));
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    assert_ne!(terminal.backend().buffer()[key].bg, hovered_background);
    assert!(!workspace.handle_mouse(mouse_at(status, MouseEventKind::Moved), screen));

    workspace.handle_mouse(
        mouse_at(key, MouseEventKind::Down(MouseButton::Left)),
        screen,
    );
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    let text = terminal.backend().to_string();
    assert!(text.contains("Hide tree"));
    assert!(text.lines().last().unwrap().contains("Keybindings"));
    assert!(!text.contains("Search commands or shortcuts"));

    assert!(workspace.handle_mouse(mouse_at(status, MouseEventKind::Moved), screen));
    let narrow = Rect::new(0, 0, 8, WIDE_ROWS);
    let mut terminal = Terminal::new(TestBackend::new(narrow.width, narrow.height)).unwrap();
    let compact_key = Position::new(narrow.x, narrow.bottom() - 1);

    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    assert_eq!(terminal.backend().buffer()[compact_key].bg, theme::KEYCAP);

    assert!(workspace.handle_mouse(mouse_at(compact_key, MouseEventKind::Moved), narrow));
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    assert_ne!(terminal.backend().buffer()[compact_key].bg, theme::KEYCAP);
    let empty = Position::new(narrow.x, narrow.y);

    assert!(workspace.handle_mouse(
        mouse_at(empty, MouseEventKind::Drag(MouseButton::Left)),
        narrow
    ));
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    assert_eq!(terminal.backend().buffer()[compact_key].bg, theme::KEYCAP);

    assert!(workspace.handle_mouse(mouse_at(compact_key, MouseEventKind::Moved), narrow));
    workspace.cancel_pending_input();
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    assert_eq!(terminal.backend().buffer()[compact_key].bg, theme::KEYCAP);
}
