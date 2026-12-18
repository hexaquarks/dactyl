use std::fs;
use std::num::NonZeroU32;
use std::ops::ControlFlow;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use didakt::{
    library::Library,
    paper::{Paper, PaperId},
    theme,
    workspace::{EditorInputMode, Workspace},
};
use ratatui::{Terminal, backend::TestBackend, buffer::Buffer, layout::Rect, style::Modifier};
use time::OffsetDateTime;

const COLUMNS: u16 = 120;
const ROWS: u16 = 28;
const COMPACT_COLUMNS: u16 = 58;
const SIDEBAR_WIDTH: u16 = 24;
const CHAT_LEFT: u16 = 75;
const WAIT_FOR_WORKER: Duration = Duration::from_secs(5);
const WORKER_POLL_INTERVAL: Duration = Duration::from_millis(5);

#[test]
fn saved_heading_reuses_the_sidebar_glyph_at_wide_and_compact_widths() {
    let mut workspace = Workspace::default();
    for width in [COLUMNS, COMPACT_COLUMNS] {
        prefix(&mut workspace, 'r');
        let sidebar = draw(&workspace, width, ROWS);
        let screen = text(&sidebar);
        let glyph = ["", "⚑"]
            .into_iter()
            .find(|glyph| screen.contains(&format!("{glyph}  Saved papers")))
            .expect("Saved papers has a sidebar glyph");

        let (column, row) = label_location(&sidebar, &format!("{glyph}  Saved papers"));
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };
        assert!(workspace.handle_mouse(click, sidebar.area));

        let saved = draw(&workspace, width, ROWS);
        let (icon, title_row) = label_location(&saved, &format!("{glyph} Saved papers"));

        assert_eq!(sidebar[(column, row)].fg, theme::ACCENT);
        assert_eq!(saved[(icon, title_row)].fg, theme::ACCENT);
        assert_eq!(saved[(icon + 2, title_row)].fg, theme::ACCENT);
    }
}

#[test]
fn sidebar_glyphs_keep_labels_aligned_in_normal_and_narrow_layouts() {
    let mut workspace = Workspace::default();
    for (width, height) in [(COLUMNS, ROWS), (COMPACT_COLUMNS, 18)] {
        prefix(&mut workspace, 'r');
        let sidebar = draw(&workspace, width, height);
        let screen = text(&sidebar);
        assert!(
            screen.contains("⚑  Saved papers") || screen.contains("  Saved papers"),
            "{screen}"
        );
        assert!(
            screen.contains("⚒  Manage projects") || screen.contains("  Manage projects"),
            "{screen}"
        );

        let discover_icon = sidebar
            .area
            .positions()
            .find(|&point| point.x < SIDEBAR_WIDTH && matches!(sidebar[point].symbol(), "⚲" | ""))
            .unwrap();
        let saved_icon = sidebar
            .area
            .positions()
            .find(|&point| point.x < SIDEBAR_WIDTH && matches!(sidebar[point].symbol(), "⚑" | ""))
            .unwrap();
        let queue_icon = sidebar
            .area
            .positions()
            .find(|&point| matches!(sidebar[point].symbol(), "≡" | ""))
            .unwrap();
        assert_eq!(saved_icon.x, discover_icon.x);
        assert_eq!(queue_icon.x, saved_icon.x);
        assert!(saved_icon.y < queue_icon.y && queue_icon.y < discover_icon.y);

        for (position, initial) in [(saved_icon, "S"), (queue_icon, "R"), (discover_icon, "B")] {
            assert_eq!(sidebar[(position.x + 3, position.y)].symbol(), initial);
        }

        assert!(sidebar[queue_icon].modifier.contains(Modifier::BOLD));
        assert!(
            !sidebar[(queue_icon.x + 3, queue_icon.y)]
                .modifier
                .contains(Modifier::BOLD)
        );

        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: discover_icon.x + 1,
            row: discover_icon.y,
            modifiers: KeyModifiers::NONE,
        };

        assert!(workspace.handle_mouse(click, sidebar.area));
        assert!(text(&draw(&workspace, width, height)).contains("Subjects"));
    }

    prefix(&mut workspace, 'r');
    let narrow = text(&draw(&workspace, 12, 15));
    assert!(
        (narrow.contains("⚑  Saved…") || narrow.contains("  Saved…")) && narrow.contains("0 pap…"),
        "{narrow}"
    );
    assert!(!narrow.contains("Follo…"), "{narrow}");
}

#[test]
fn library_and_dashboard_reclaim_the_side_pane_and_reject_its_shortcuts() {
    for (width, height) in [(COLUMNS, ROWS), (COMPACT_COLUMNS, ROWS), (42, 12)] {
        let mut workspace = Workspace::default();
        for pane in ['r', 'p'] {
            prefix(&mut workspace, pane);
            let original = draw(&workspace, width, height);
            assert!(!text(&original).contains("AI Chat"));
            if pane == 'p' || width == COLUMNS {
                assert_eq!(original[(width - 1, height - 2)].symbol(), "┘");
            }

            let _ = workspace.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL));
            prefix(&mut workspace, 'm');
            assert_eq!(draw(&workspace, width, height), original);
        }
    }
}

#[test]
fn reopening_the_paper_preserves_its_notes_chat_draft_and_split() {
    for (width, height) in [(COLUMNS, ROWS), (COMPACT_COLUMNS, ROWS), (36, 15)] {
        let profile = tempfile::tempdir().unwrap();
        let mut workspace = offline_workspace(profile.path());
        let (paper, _, _) = workspace.active_document().unwrap();
        let paper = paper.clone();
        let note = didakt::paper_notes::PaperNotes::new(&profile.path().join("library"))
            .path(&paper.id)
            .unwrap();
        draw(&workspace, width, height);
        prefix(&mut workspace, if width == COLUMNS { 'H' } else { 'K' });
        let focus_chat = KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL);
        let _ = workspace.handle_key(focus_chat);

        assert!(workspace.handle_paste("A draft question".into()));
        let chat = draw(&workspace, width, height);
        assert_mode_header(&chat, "AI Chat");

        prefix(&mut workspace, 'm');
        let notes = draw(&workspace, width, height);
        assert_mode_header(&notes, "Notes");
        assert!(workspace.handle_paste("# Observation\n".into()));

        let (chat_title_column, chat_title_row) = label_location(&chat, "AI Chat  |  Notes");
        let (notes_title_column, notes_title_row) = label_location(&notes, "AI Chat  |  Notes");
        assert_eq!(
            (chat_title_column, chat_title_row),
            (notes_title_column, notes_title_row)
        );
        assert!(!text(&chat).contains("Ctrl-x m"));
        assert!(!text(&notes).contains("Ctrl-x m"));

        let edited = draw(&workspace, width, height);
        let (_, document_row) = label_location(&edited, "Observation");
        assert_eq!(document_row, notes_title_row + 2);
        assert!(!text(&edited).contains("Ctrl+L"));

        press(&mut workspace, KeyCode::Esc);
        let dashboard = draw(&workspace, width, height);
        assert!(text(&dashboard).contains("No saved papers"));
        assert!(!text(&dashboard).contains("Observation"));

        workspace.open(paper);
        wait_for_worker(&mut workspace, |workspace| {
            workspace.active_document().is_some()
        });
        let _ = workspace.handle_key(focus_chat);
        let reopened = draw(&workspace, width, height);
        assert_mode_header(&reopened, "Notes");

        assert!(text(&reopened).contains("# Observation"));
        press(&mut workspace, KeyCode::Down);
        let rendered = text(&draw(&workspace, width, height));
        assert!(rendered.contains("Observation"));
        assert!(!rendered.contains("# Observation"));
        assert_eq!(fs::read_to_string(&note).unwrap(), "# Observation\n");

        prefix(&mut workspace, 'm');
        let restored = draw(&workspace, width, height);
        assert!(text(&restored).contains("A draft question"));
        assert_mode_header(&restored, "AI Chat");

        if width == COLUMNS {
            let divider = (SIDEBAR_WIDTH + 1..width)
                .rfind(|&column| chat[(column, 0)].symbol() == "┌")
                .expect("chat beside the paper");
            assert_ne!(divider, CHAT_LEFT);
            assert_eq!(restored[(divider, 0)].symbol(), "┌");
        } else if width == COMPACT_COLUMNS {
            assert_eq!(upper_pane_height(&restored), upper_pane_height(&chat));
        }
    }
}

#[test]
fn the_segments_stay_clickable_at_the_minimum_pane_width() {
    let profile = tempfile::tempdir().unwrap();
    let mut workspace = offline_workspace(profile.path());
    draw(&workspace, COLUMNS, ROWS);

    for _ in 0..4 {
        prefix(&mut workspace, 'L');
    }

    let narrow = draw(&workspace, COLUMNS, ROWS);
    assert!(!text(&narrow).contains("Ctrl-x m"));
    click_label(&mut workspace, &narrow, "Notes");
    let notes = draw(&workspace, COLUMNS, ROWS);
    assert_mode_header(&notes, "Notes");
    assert!(!text(&notes).contains("Ctrl-x m"));

    let (start, row) = label_location(&notes, " | ");
    for column in start..start + 3 {
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };
        assert!(workspace.handle_mouse(click, notes.area));
        assert_mode_header(&draw(&workspace, COLUMNS, ROWS), "Notes");
    }

    click_label(&mut workspace, &notes, "AI Chat");
    assert_mode_header(&draw(&workspace, COLUMNS, ROWS), "AI Chat");
}

#[test]
fn paper_modes_share_the_header_and_preserve_drafts_and_notes_scroll() {
    for (width, height) in [(132, 34), (58, 24), (36, 12), (24, 7)] {
        let profile = tempfile::tempdir().unwrap();
        let mut workspace = offline_workspace(profile.path());
        draw(&workspace, width, height);
        press(&mut workspace, KeyCode::Right);
        let focus_chat = KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL);
        let _ = workspace.handle_key(focus_chat);

        assert!(workspace.handle_paste("Draft question".into()));
        press(&mut workspace, KeyCode::Left);
        let chat = draw(&workspace, width, height);
        let header = assert_mode_header(&chat, "AI Chat");
        click_label(&mut workspace, &chat, "AI Chat");
        press(&mut workspace, KeyCode::Char('!'));
        assert!(text(&draw(&workspace, width, height)).contains("Draft questio!n"));

        click_label(&mut workspace, &chat, "Notes");
        let notes = draw(&workspace, width, height);
        assert_eq!(assert_mode_header(&notes, "Notes"), header);
        assert!(!text(&notes).contains("Draft questio!n"));

        assert_eq!(
            text(&chat).contains("PDF 2"),
            width >= 36,
            "{width}x{height}"
        );
        assert_eq!(
            text(&notes).contains("PDF 2"),
            width >= 36,
            "{width}x{height}"
        );

        let mut markdown = String::from("# Observations\n\n");

        // Give Notes enough rows to scroll in the widest layout.
        for _ in 0..30 {
            markdown.push_str("One more line.\n\n");
        }
        markdown.push_str("Last observation");

        assert!(workspace.handle_paste(markdown));
        press(&mut workspace, KeyCode::Home);
        let edit = draw(&workspace, width, height);
        click_label(&mut workspace, &edit, "Notes");
        press(&mut workspace, KeyCode::Char('!'));
        assert!(text(&draw(&workspace, width, height)).contains("!Last observation"));

        let notes = draw(&workspace, width, height);
        click_label(&mut workspace, &notes, "Notes");
        assert_same_notes_viewport(&draw(&workspace, width, height), &notes, header);

        click_label(&mut workspace, &notes, "AI Chat");
        let restored_chat = draw(&workspace, width, height);
        assert_eq!(assert_mode_header(&restored_chat, "AI Chat"), header);
        assert!(text(&restored_chat).contains("Draft questio!n"));

        prefix(&mut workspace, 'm');
        let restored = draw(&workspace, width, height);
        assert_eq!(assert_mode_header(&restored, "Notes"), header);
        assert_same_notes_viewport(&restored, &notes, header);
        assert_eq!(workspace.active_document().unwrap().2.page, 2);
    }
}

fn assert_same_notes_viewport(actual: &Buffer, expected: &Buffer, header: (u16, u16)) {
    // The PDF loading animation is independent of the Notes viewport.
    let (column, row) = header;
    let viewport = Rect::new(
        column,
        row,
        actual.area.width - column,
        actual.area.height - row - 1,
    );
    for point in viewport.positions() {
        assert_eq!(actual[point], expected[point], "{point:?}");
    }
}

fn assert_mode_header(screen: &Buffer, active: &str) -> (u16, u16) {
    use didakt::theme::{BACKGROUND, MUTED, TEXT};

    let title = "AI Chat  |  Notes";
    let screenshot = text(screen);
    assert_eq!(screenshot.matches(title).count(), 1, "{screenshot}");
    let (column, row) = label_location(screen, title);

    for label in ["AI Chat", "Notes"] {
        let start = column + title.find(label).unwrap() as u16;
        let end = start + label.len() as u16;
        let is_active = label == active;
        let foreground = if is_active { TEXT } else { MUTED };

        for x in start..end {
            let cell = &screen[(x, row)];
            assert_eq!(cell.fg, foreground, "{label} at {x}");
            assert_eq!(cell.bg != BACKGROUND, is_active, "{label} at {x}");
            assert_eq!(
                cell.modifier.contains(Modifier::BOLD),
                is_active,
                "{label} at {x}"
            );
            assert!(
                !cell.modifier.contains(Modifier::UNDERLINED),
                "{label} at {x}"
            );
        }
    }

    (column, row)
}

fn click_label(workspace: &mut Workspace, screen: &Buffer, label: &str) {
    let (column, row) = label_location(screen, label);
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };
    assert!(workspace.handle_mouse(click, screen.area));
}

#[test]
fn dashboard_zoom_does_not_hide_chat_when_opening_a_saved_paper() {
    let profile = tempfile::tempdir().unwrap();
    let mut workspace = offline_workspace(profile.path());
    let paper = workspace.active_document().unwrap().0.clone();
    Library::new(profile.path().join("library"))
        .save(paper, Default::default())
        .unwrap();

    drop(workspace);
    workspace = Workspace::with_profile(profile.path().join("library"), profile.path().join("pdf"))
        .unwrap();
    wait_for_worker(&mut workspace, |workspace| {
        text(&draw(workspace, COLUMNS, ROWS)).contains("Parity fixture")
    });

    prefix(&mut workspace, 'p');
    prefix(&mut workspace, 'z');
    press(&mut workspace, KeyCode::Enter);
    wait_for_worker(&mut workspace, |workspace| {
        workspace.active_document().is_some()
    });

    assert_mode_header(&draw(&workspace, COLUMNS, ROWS), "AI Chat");
}

#[test]
fn dashboard_sidebar_resize_shows_its_saved_width_at_the_limit() {
    let mut workspace = Workspace::default();
    draw(&workspace, COLUMNS, ROWS);

    for _ in 0..9 {
        prefix(&mut workspace, 'L');
    }

    let dashboard = draw(&workspace, COLUMNS, ROWS);
    assert_eq!(dashboard[(COLUMNS - 8, 0)].symbol(), "┌");
    let widened = draw(&workspace, COLUMNS + 10, ROWS);
    assert_eq!(widened[(COLUMNS - 8, 0)].symbol(), "┌");
}

fn label_location(screen: &Buffer, label: &str) -> (u16, u16) {
    let screenshot = text(screen);
    screenshot
        .lines()
        .enumerate()
        .find_map(|(row, line)| {
            let byte = line.find(label)?;
            Some((line[..byte].chars().count() as u16, row as u16))
        })
        .unwrap_or_else(|| panic!("Missing {label:?}\n{screenshot}"))
}

#[test]
fn prefix_selects_adjacent_panes_and_zooms_only_the_work_area() {
    let profile = tempfile::tempdir().unwrap();
    let mut workspace = offline_workspace(profile.path());
    prefix(&mut workspace, 'r');
    let initial = draw(&workspace, COLUMNS, ROWS);
    assert_eq!(initial[(SIDEBAR_WIDTH, 0)].symbol(), "┌");
    assert_eq!(initial[(CHAT_LEFT, 0)].symbol(), "┌");
    assert!(text(&initial).contains("Hide tree"));

    prefix(&mut workspace, 'l');
    assert_eq!(
        draw(&workspace, COLUMNS, ROWS)[(SIDEBAR_WIDTH, 0)].fg,
        didakt::theme::ACCENT
    );
    prefix(&mut workspace, 'l');
    assert_eq!(
        draw(&workspace, COLUMNS, ROWS)[(CHAT_LEFT, 0)].fg,
        didakt::theme::ACCENT
    );

    prefix(&mut workspace, 'z');
    let zoomed = draw(&workspace, COLUMNS, ROWS);
    assert!(text(&zoomed).contains("Browse"));
    assert_eq!(zoomed[(SIDEBAR_WIDTH, 0)].symbol(), "┌");
    assert_eq!(zoomed[(CHAT_LEFT, 0)].symbol(), "─");

    prefix(&mut workspace, 'z');
    assert_eq!(
        draw(&workspace, COLUMNS, ROWS)[(CHAT_LEFT, 0)].symbol(),
        "┌"
    );
    prefix(&mut workspace, 't');
    let hidden = text(&draw(&workspace, COLUMNS, ROWS));
    assert!(!hidden.contains("Browse"));
    assert!(hidden.contains("Show tree"));

    prefix(&mut workspace, 'r');
    assert!(text(&draw(&workspace, COLUMNS, ROWS)).contains("Hide tree"));
}

#[test]
fn compact_tree_escape_preserves_the_hidden_browse_query() {
    let mut workspace = Workspace::default();
    prefix(&mut workspace, 'n');
    draw(&workspace, COMPACT_COLUMNS, ROWS);
    press(&mut workspace, KeyCode::Char('/'));
    assert!(workspace.handle_paste("orbital motion".into()));

    prefix(&mut workspace, 't');
    let tree = text(&draw(&workspace, COMPACT_COLUMNS, ROWS));
    assert!(tree.contains("Hide tree"), "{tree}");
    press(&mut workspace, KeyCode::Esc);

    prefix(&mut workspace, 't');
    let browse = text(&draw(&workspace, COMPACT_COLUMNS, ROWS));
    assert!(browse.contains("orbital motion"), "{browse}");
}

#[test]
fn compact_tree_toggle_returns_to_the_open_page_and_preserves_the_wide_sidebar() {
    for wide_tree_visible in [true, false] {
        let profile = tempfile::tempdir().unwrap();
        let mut workspace = offline_workspace(profile.path());
        draw(&workspace, COLUMNS, ROWS);
        if !wide_tree_visible {
            prefix(&mut workspace, 't');
        }

        for (width, height) in [(72, 24), (72, 20)] {
            let paper = text(&draw(&workspace, width, height));
            assert!(paper.contains("Parity fixture"));
            assert!(paper.contains("Show tree"), "{paper}");
            assert!(!paper.contains("Browse"));

            press(&mut workspace, KeyCode::PageDown);
            let (paper, _, position) = workspace.active_document().unwrap();
            let paper_id = paper.id.clone();
            assert_eq!(position.page, 2);

            prefix(&mut workspace, 't');
            let tree = text(&draw(&workspace, width, height));
            assert!(tree.contains("Browse"), "{tree}");

            press(&mut workspace, KeyCode::Esc);
            click_tree_action(&mut workspace, width, height, "Hide tree");

            let restored = text(&draw(&workspace, width, height));
            assert!(restored.contains("Parity fixture") && restored.contains("Show tree"));

            let (paper, _, restored_position) = workspace.active_document().unwrap();
            assert_eq!(paper.id, paper_id);
            assert_eq!(restored_position, position);

            click_tree_action(&mut workspace, width, height, "Show tree");
            let tree = text(&draw(&workspace, width, height));
            assert!(tree.contains("Browse") && tree.contains("Hide tree"));
            prefix(&mut workspace, 't');

            let wide = text(&draw(&workspace, COLUMNS, ROWS));
            assert_eq!(wide.contains("Browse"), wide_tree_visible);
            press(&mut workspace, KeyCode::PageUp);
        }
    }
}

#[test]
fn tiny_chat_keeps_escape_clickable_for_slash_suggestions() {
    let profile = tempfile::tempdir().unwrap();
    let mut workspace = offline_workspace(profile.path());
    prefix(&mut workspace, 'c');
    press(&mut workspace, KeyCode::Char('/'));

    let menu = draw(&workspace, 31, 8);
    assert!(text(&menu).contains("/login"));
    click_label(&mut workspace, &menu, "Esc");

    let dismissed = text(&draw(&workspace, 31, 8));
    assert!(!dismissed.contains("/login"), "{dismissed}");
}

#[test]
fn compact_tree_returns_to_chat_even_when_the_footer_does_not_fit() {
    let profile = tempfile::tempdir().unwrap();
    let mut workspace = offline_workspace(profile.path());
    prefix(&mut workspace, 'r');
    draw(&workspace, COLUMNS, ROWS);
    prefix(&mut workspace, 't');
    prefix(&mut workspace, 'c');

    for (width, height) in [(72, 24), (44, 12), (1, 1)] {
        let chat = draw(&workspace, width, height);
        let toggle = KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL);
        let _ = workspace.handle_key(toggle);
        let tree = draw(&workspace, width, height);
        assert_ne!(tree, chat);

        prefix(&mut workspace, 't');
        assert_eq!(draw(&workspace, width, height), chat);
    }

    // Widen while Library still has compact focus and check that the restored chat still owns plain keys.
    prefix(&mut workspace, 't');
    let wide = text(&draw(&workspace, COLUMNS, ROWS));
    assert!(!wide.contains("Browse"));
    assert_eq!(
        workspace.handle_key(KeyEvent::from(KeyCode::Char('q'))),
        ControlFlow::Continue(())
    );
}

#[test]
fn resize_moves_the_adjacent_divider_in_normal_and_compact_workspaces() {
    let profile = tempfile::tempdir().unwrap();
    let mut workspace = offline_workspace(profile.path());
    prefix(&mut workspace, 'r');
    draw(&workspace, COLUMNS, ROWS);
    prefix(&mut workspace, 'L');
    let resized = draw(&workspace, COLUMNS, ROWS);
    assert_eq!(resized[(SIDEBAR_WIDTH + 10, 0)].symbol(), "┌");
    assert_eq!(resized[(CHAT_LEFT, 0)].symbol(), "┌");

    prefix(&mut workspace, 'p');
    let compact = draw(&workspace, COMPACT_COLUMNS, ROWS);
    assert_eq!(compact[(0, 15)].symbol(), "┌");
    prefix(&mut workspace, 'K');
    let resized = draw(&workspace, COMPACT_COLUMNS, ROWS);
    assert!(upper_pane_height(&resized) < upper_pane_height(&compact));
    prefix(&mut workspace, 'c');
    prefix(&mut workspace, 'p');
    let focused = draw(&workspace, COMPACT_COLUMNS, ROWS);
    assert_eq!(focused[(0, 0)].fg, didakt::theme::ACCENT);
    assert!(text(&focused).contains("Parity fixture"));
}

#[test]
fn profile_restores_wide_and_compact_dividers_and_resets_both() {
    let profile = tempfile::tempdir().unwrap();
    let open = || {
        let mut workspace = offline_workspace(profile.path());
        prefix(&mut workspace, 'r');
        workspace
    };
    let compact = Rect::new(0, 0, COMPACT_COLUMNS, ROWS);
    let mut workspace = open();

    draw(&workspace, COLUMNS, ROWS);
    prefix(&mut workspace, 'L');
    prefix(&mut workspace, 'p');
    prefix(&mut workspace, 'H');
    let upper = upper_pane_height(&draw(&workspace, compact.width, compact.height));
    drag_divider(&mut workspace, compact, upper, upper - 4);

    let preference_file = profile.path().join("library/workspace/pane-sizes.json");
    wait_for_worker(&mut workspace, |_| preference_file.is_file());

    let mut restored = open();
    let wide = draw(&restored, COLUMNS, ROWS);
    assert_eq!(wide[(SIDEBAR_WIDTH + 10, 0)].symbol(), "┌");
    assert_eq!(wide[(CHAT_LEFT - 10, 0)].symbol(), "┌");
    prefix(&mut restored, 'p');
    assert_eq!(
        upper_pane_height(&draw(&restored, compact.width, compact.height)),
        upper - 4
    );

    prefix(&mut restored, '=');
    drop(restored);

    let mut reset = open();
    prefix(&mut reset, 'p');
    let wide = draw(&reset, COLUMNS, ROWS);
    assert_eq!(wide[(SIDEBAR_WIDTH, 0)].symbol(), "┌");
    assert_eq!(wide[(CHAT_LEFT, 0)].symbol(), "┌");
    assert_eq!(
        upper_pane_height(&draw(&reset, compact.width, compact.height)),
        upper
    );
}

#[test]
fn shutdown_retries_the_latest_divider_after_a_temporary_save_failure() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let cache = profile.path().join("pdf");
    std::fs::create_dir(&library).unwrap();

    // A file where the preferences directory belongs makes the first save fail.
    let blocker = library.join("workspace");
    std::fs::write(&blocker, "").unwrap();
    let mut workspace = offline_workspace(profile.path());

    draw(&workspace, COLUMNS, ROWS);
    prefix(&mut workspace, 'r');
    prefix(&mut workspace, 'L');
    wait_for_worker(&mut workspace, |workspace| {
        text(&draw(workspace, COLUMNS, ROWS)).contains("Could not save pane sizes")
    });

    std::fs::remove_file(blocker).unwrap();
    drop(workspace);

    let restored = Workspace::with_profile(library, cache).unwrap();
    let wide = draw(&restored, COLUMNS, ROWS);
    assert_eq!(wide[(SIDEBAR_WIDTH + 10, 0)].symbol(), "┌");
}

#[test]
fn compact_paper_resize_keeps_the_page_indicator_and_three_raster_rows() {
    let profile = tempfile::tempdir().unwrap();
    let title =
        "A coastal survey of tide stations along the northern and southern shores of the Atlantic";
    let mut workspace = offline_workspace_with_title(profile.path(), title);
    let compact = Rect::new(0, 0, 72, 24);

    wait_for_worker(&mut workspace, |workspace| {
        text(&draw(workspace, compact.width, compact.height)).contains("Page 1 / 2")
    });
    prefix(&mut workspace, 'p');
    prefix(&mut workspace, 'K');
    let minimum = draw(&workspace, compact.width, compact.height);
    assert_readable_paper(&minimum);
    assert!(text(&minimum).contains("Atlantic"));

    prefix(&mut workspace, 'J');
    let expanded = draw(&workspace, compact.width, compact.height);
    assert!(upper_pane_height(&expanded) > upper_pane_height(&minimum));

    drag_divider(&mut workspace, compact, upper_pane_height(&expanded), 0);
    assert_eq!(draw(&workspace, compact.width, compact.height), minimum);

    drag_divider(
        &mut workspace,
        compact,
        upper_pane_height(&minimum),
        compact.height - 1,
    );
    assert_eq!(draw(&workspace, compact.width, compact.height), expanded);

    // The shortest stacked workspace still has room for chat and a three-row PDF.
    let tight = draw(&workspace, compact.width, 21);
    assert_readable_paper(&tight);
    assert_eq!(upper_pane_height(&tight), 10);
}

#[test]
fn compact_library_uses_the_full_height_and_restores_the_paper_split() {
    let profile = tempfile::tempdir().unwrap();
    let mut workspace = offline_workspace(profile.path());
    let (width, height) = (72, 24);
    draw(&workspace, width, height);
    prefix(&mut workspace, 'K');
    let upper = upper_pane_height(&draw(&workspace, width, height));

    prefix(&mut workspace, 't');
    let library = draw(&workspace, width, height);
    assert!(text(&library).contains("Browse"));
    assert!(!text(&library).contains("AI Chat"));
    assert!(!text(&library).contains("┌"));

    prefix(&mut workspace, 'K');
    prefix(&mut workspace, 't');
    assert_eq!(upper_pane_height(&draw(&workspace, width, height)), upper);
}

fn upper_pane_height(screen: &Buffer) -> u16 {
    (1..screen.area.height)
        .find(|&row| screen[(0, row)].symbol() == "┌")
        .expect("chat below the upper pane")
}

fn assert_readable_paper(screen: &Buffer) {
    assert!(text(screen).contains("Page 1 / 2"), "{}", text(screen));

    // The fixture's white page margin extends through every rendered PDF row.
    let white = ratatui::style::Color::Rgb(255, 255, 255);
    let raster_rows = (1..upper_pane_height(screen))
        .filter(|&row| screen[(1, row)].bg == white)
        .count();
    assert!(raster_rows >= 3, "only {raster_rows} rendered PDF rows");
}

fn drag_divider(workspace: &mut Workspace, screen: Rect, start: u16, end: u16) {
    for (kind, row) in [
        (MouseEventKind::Down(MouseButton::Left), start),
        (MouseEventKind::Drag(MouseButton::Left), end),
        (MouseEventKind::Up(MouseButton::Left), end),
    ] {
        let event = MouseEvent {
            kind,
            column: screen.width / 2,
            row,
            modifiers: KeyModifiers::NONE,
        };
        assert!(workspace.handle_mouse(event, screen));
    }
}

#[test]
fn armed_prefix_adds_a_highlight_at_the_left_of_the_existing_status() {
    for width in [COLUMNS, 28] {
        let mut workspace = Workspace::default();
        let idle = draw(&workspace, width, ROWS);
        let idle_text = text(&idle);
        assert!(!idle_text.lines().last().unwrap().contains("PREFIX"));

        let arm = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL);
        let _ = workspace.handle_key(arm);
        let armed = draw(&workspace, width, ROWS);
        let armed_text = text(&armed);
        let status = armed_text.lines().last().unwrap();

        assert!(status.starts_with(" PREFIX "), "{status}");
        assert!(status.contains("Ctrl-x s  Settings"), "{status}");
        if width == COLUMNS {
            assert!(status.contains("Ctrl-x t  Hide tree"), "{status}");
        }
        assert_eq!(armed[(1, ROWS - 1)].bg, didakt::theme::ACCENT);

        press(&mut workspace, KeyCode::Esc);
        assert_eq!(draw(&workspace, width, ROWS), idle);
    }
}

#[test]
fn the_tree_control_remains_clickable_with_prefix_visible() {
    let mut workspace = Workspace::default();
    draw(&workspace, COLUMNS, ROWS);

    let arm = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL);
    let _ = workspace.handle_key(arm);
    click_tree_action(&mut workspace, COLUMNS, ROWS, "Hide tree");

    let after = text(&draw(&workspace, COLUMNS, ROWS));
    let status = after.lines().last().unwrap();
    assert!(status.contains("Ctrl-x t  Show tree"), "{status}");
    assert!(!status.contains("PREFIX"), "{status}");
}

#[test]
fn short_keybindings_opens_with_the_first_binding_visible() {
    let mut workspace = Workspace::default();
    prefix(&mut workspace, '?');

    let help = draw(&workspace, 76, 9);
    let (_, group_row) = label_location(&help, "General");
    let (_, binding_row) = label_location(&help, "Ctrl-x ?");
    assert_eq!(binding_row, group_row + 1);
}

#[test]
fn prefix_feedback_and_searchable_help_keep_the_workspace_underneath() {
    let mut workspace = Workspace::default();
    let initial = draw(&workspace, COLUMNS, ROWS);
    assert!(text(&initial).contains("Prefix"));

    let _ = workspace.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
    let armed = draw(&workspace, COLUMNS, ROWS);
    assert_ne!(initial, armed);

    press(&mut workspace, KeyCode::Char('?'));
    let help = text(&draw(&workspace, COLUMNS, ROWS));
    assert!(help.contains("Keybindings"));
    assert!(help.contains("didakt"));

    press(&mut workspace, KeyCode::Char('/'));
    for letter in "resize".chars() {
        press(&mut workspace, KeyCode::Char(letter));
    }
    let filtered = text(&draw(&workspace, COLUMNS, ROWS));
    assert!(filtered.contains("Resize pane"));
    assert!(!filtered.contains("Cycle pane"));

    press(&mut workspace, KeyCode::Esc);
    press(&mut workspace, KeyCode::Esc);
    assert_eq!(draw(&workspace, COLUMNS, ROWS), initial);

    press(&mut workspace, KeyCode::Char('j'));
    press(&mut workspace, KeyCode::Char('j'));
    press(&mut workspace, KeyCode::Char('j'));
    press(&mut workspace, KeyCode::Enter);
    let browse = text(&draw(&workspace, COLUMNS, ROWS));
    assert!(browse.contains("Subjects"), "{browse}");
    assert!(!browse.contains("No saved papers"), "{browse}");
}

#[test]
fn editor_settings_apply_to_one_profile_and_survive_reopening() {
    let profile = tempfile::tempdir().unwrap();
    let other_profile = tempfile::tempdir().unwrap();
    let open_profile =
        |root: &Path| Workspace::with_profile(root.join("library"), root.join("pdf")).unwrap();

    let mut workspace = open_profile(profile.path());
    let before = draw(&workspace, COLUMNS, ROWS);
    assert_eq!(workspace.editor_input_mode(), EditorInputMode::Standard);

    prefix(&mut workspace, 's');
    let settings = draw(&workspace, COLUMNS, ROWS);
    let status = label_location(&before, "Settings");
    assert_ne!(settings[status].fg, before[status].fg);
    assert!(text(&settings).contains("[Standard]"));

    press(&mut workspace, KeyCode::Right);
    assert!(text(&draw(&workspace, COLUMNS, ROWS)).contains("[Vim]"));
    assert_eq!(workspace.editor_input_mode(), EditorInputMode::Standard);
    press(&mut workspace, KeyCode::Esc);
    assert_eq!(draw(&workspace, COLUMNS, ROWS), before);

    prefix(&mut workspace, 's');
    press(&mut workspace, KeyCode::Right);
    press(&mut workspace, KeyCode::Tab);
    press(&mut workspace, KeyCode::Tab);
    press(&mut workspace, KeyCode::Enter);
    assert_eq!(workspace.editor_input_mode(), EditorInputMode::Vim);
    drop(workspace);

    let mut workspace = open_profile(profile.path());
    let other = open_profile(other_profile.path());
    assert_eq!(workspace.editor_input_mode(), EditorInputMode::Vim);
    assert_eq!(other.editor_input_mode(), EditorInputMode::Standard);

    prefix(&mut workspace, 's');
    press(&mut workspace, KeyCode::Left);
    press(&mut workspace, KeyCode::Tab);
    press(&mut workspace, KeyCode::Tab);
    press(&mut workspace, KeyCode::Enter);
    assert_eq!(
        open_profile(profile.path()).editor_input_mode(),
        EditorInputMode::Standard
    );
}

#[test]
fn compact_settings_support_mouse_apply_and_searchable_keybindings() {
    let mut workspace = Workspace::default();
    let before = draw(&workspace, COMPACT_COLUMNS, 12);

    click_label(&mut workspace, &before, "Settings");
    let settings = draw(&workspace, COMPACT_COLUMNS, 12);
    assert!(text(&settings).contains("Input mode"));
    let (_, baseline) = label_location(&settings, "Apply");
    for action in ["Cancel", "Keybindings"] {
        assert_eq!(label_location(&settings, action).1, baseline);
    }

    click_label(&mut workspace, &settings, "Vim");

    let staged = draw(&workspace, COMPACT_COLUMNS, 12);
    assert!(text(&staged).contains("[Vim]"));
    click_label(&mut workspace, &staged, "Keybindings");

    press(&mut workspace, KeyCode::Char('/'));
    assert!(workspace.handle_paste("setting".into()));
    press(&mut workspace, KeyCode::Char('s'));

    let results = text(&draw(&workspace, COMPACT_COLUMNS, 12));
    assert!(results.contains("/ settings"), "{results}");
    assert!(results.contains("Open Settings"), "{results}");

    press(&mut workspace, KeyCode::Esc);
    press(&mut workspace, KeyCode::Esc);
    let settings = draw(&workspace, COMPACT_COLUMNS, 12);
    assert!(text(&settings).contains("[Vim]"));
    assert_eq!(workspace.editor_input_mode(), EditorInputMode::Standard);
    click_label(&mut workspace, &settings, "Apply");

    assert_eq!(workspace.editor_input_mode(), EditorInputMode::Vim);
    assert_eq!(draw(&workspace, COMPACT_COLUMNS, 12), before);
}

#[test]
fn failed_editor_settings_save_leaves_the_active_mode_and_allows_retry() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let cache = profile.path().join("pdf");
    let mut workspace = Workspace::with_profile(library.clone(), cache).unwrap();

    let settings_path = library.join("workspace").join("editor-settings.json");
    fs::create_dir_all(&settings_path).unwrap();

    prefix(&mut workspace, 's');
    press(&mut workspace, KeyCode::Right);
    press(&mut workspace, KeyCode::Tab);
    press(&mut workspace, KeyCode::Tab);
    press(&mut workspace, KeyCode::Enter);

    let failed = text(&draw(&workspace, 36, 7));
    for label in [
        "Could not save settings",
        "Input mode",
        "[Vim]",
        "Cancel",
        "Apply",
        "Keybindings",
    ] {
        assert!(failed.contains(label), "{failed}");
    }
    assert_eq!(workspace.editor_input_mode(), EditorInputMode::Standard);

    fs::remove_dir(settings_path).unwrap();
    press(&mut workspace, KeyCode::Enter);
    assert_eq!(workspace.editor_input_mode(), EditorInputMode::Vim);
    assert!(!text(&draw(&workspace, COLUMNS, ROWS)).contains("Could not save settings"));
}

#[test]
fn status_bar_opens_keybindings_directly_in_wide_and_compact_terminals() {
    for (width, label) in [
        (COLUMNS, "Keybindings"),
        (COMPACT_COLUMNS, "Help"),
        (55, "Ctrl-x ?"),
        (34, "Ctrl-x ?"),
    ] {
        let mut workspace = Workspace::default();
        let before = draw(&workspace, width, ROWS);
        let initial = text(&before);
        let status = initial.lines().last().unwrap();
        assert!(status.contains("Ctrl-x s"), "{status}");
        assert!(status.contains(label), "{status}");
        if width == 55 {
            assert!(status.contains("Hide tree"), "{status}");
        }
        click_label(&mut workspace, &before, label);

        press(&mut workspace, KeyCode::Char('/'));
        for letter in "resize".chars() {
            press(&mut workspace, KeyCode::Char(letter));
        }
        let help = text(&draw(&workspace, width, ROWS));
        assert!(help.contains("Keybindings"), "{help}");
        assert!(
            help.contains("Ctrl-x H/J/K/L") && help.contains("Resize pan"),
            "{help}"
        );
        assert!(!help.contains("Input mode"), "{help}");

        press(&mut workspace, KeyCode::Esc);
        press(&mut workspace, KeyCode::Esc);
        assert_eq!(draw(&workspace, width, ROWS), before);
    }
}

#[test]
fn keybindings_paste_edits_only_the_active_search() {
    let mut workspace = Workspace::default();
    let screen = draw(&workspace, COLUMNS, ROWS);
    click_label(&mut workspace, &screen, "Keybindings");

    assert!(workspace.accepts_paste());
    assert!(!workspace.handle_paste("ignored".into()));

    press(&mut workspace, KeyCode::Char('/'));
    press(&mut workspace, KeyCode::Char('r'));
    assert!(workspace.handle_paste("esize\n  pa\0n".into()));

    let help = text(&draw(&workspace, COLUMNS, ROWS));
    assert!(help.contains("/ resize pan"), "{help}");
    assert!(help.contains("Ctrl-x H/J/K/L"), "{help}");
    assert!(!help.contains("Input mode"), "{help}");
}

#[test]
fn keybindings_wrap_quit_scope_and_scroll_to_the_last_description() {
    let mut workspace = Workspace::default();
    prefix(&mut workspace, '?');

    let compact = text(&draw(&workspace, 57, 16));
    let mut rows = compact.lines();
    let quit = rows.find(|row| row.contains("Ctrl-x q / Ctrl+Q")).unwrap();
    let continuation = rows.next().unwrap();

    assert!(quit.contains("Quit (q or Ctrl+C in"), "{compact}");
    assert_eq!(
        continuation.find("tree/PDF)"),
        quit.find("Quit"),
        "{compact}"
    );
    assert!(rows.next().unwrap().contains("Open Browse"), "{compact}");

    press(&mut workspace, KeyCode::End);
    let end = text(&draw(&workspace, 57, 16));
    assert!(end.contains("Open reader / go back"), "{end}");

    press(&mut workspace, KeyCode::Home);
    assert_eq!(text(&draw(&workspace, 57, 16)), compact);

    let wide = text(&draw(&workspace, 138, 30));
    assert!(wide.contains("Quit (q or Ctrl+C in tree/PDF)"), "{wide}");
}

#[test]
fn narrow_status_bar_keeps_both_settings_and_keybindings_clickable() {
    let mut workspace = Workspace::default();
    let before = draw(&workspace, 28, ROWS);

    click_label(&mut workspace, &before, "Ctrl-x ?");
    let help = text(&draw(&workspace, 28, ROWS));
    assert!(help.contains("Keybindings"), "{help}");
    press(&mut workspace, KeyCode::Esc);

    click_label(&mut workspace, &before, "Ctrl-x s");
    let settings = text(&draw(&workspace, 28, ROWS));
    assert!(settings.contains("Input mode"), "{settings}");
}

#[test]
fn keybindings_show_chat_level_and_transcript_controls() {
    let mut workspace = Workspace::default();
    draw(&workspace, COLUMNS, ROWS);
    prefix(&mut workspace, '?');
    press(&mut workspace, KeyCode::Char('/'));

    for letter in "chat".chars() {
        press(&mut workspace, KeyCode::Char(letter));
    }
    let help = text(&draw(&workspace, COLUMNS, ROWS));

    for (keys, action) in [
        ("Ctrl+J", "Focus chat or notes"),
        ("Ctrl-x m", "Switch between AI Chat and Notes"),
        ("←/→", "Change level with empty draft"),
        ("Shift+←/→", "Change level while typing"),
        ("↑/↓", "Scroll transcript"),
        ("Enter", "Send question"),
        ("Ctrl+E", "Explain current PDF page"),
    ] {
        assert!(
            help.lines()
                .any(|line| line.contains(keys) && line.contains(action)),
            "{keys} {action}: {help}"
        );
    }
}

#[test]
fn paper_heading_centers_wrapped_lines_and_keeps_controls_on_one_row() {
    let profile = tempfile::tempdir().unwrap();
    let title = "Measuring ocean tides from a moving observatory at sea";
    let mut workspace = offline_workspace_with_title(profile.path(), title);
    wait_for_worker(&mut workspace, |workspace| {
        text(&draw(workspace, COLUMNS, ROWS)).contains("Page 1 / 2")
    });

    let screen = draw(&workspace, COLUMNS, ROWS);
    let paper_row = |row| {
        (SIDEBAR_WIDTH + 1..CHAT_LEFT - 1)
            .map(|column| screen[(column, row)].symbol())
            .collect::<String>()
    };

    let first = paper_row(1);
    let second = paper_row(2);
    assert_eq!(format!("{} {}", first.trim(), second.trim()), title);
    for line in [first, second] {
        let left_padding = line.len() - line.trim_start().len();
        let right_padding = line.len() - line.trim_end().len();
        assert!(left_padding >= 2 && right_padding >= 2, "{line:?}");
        assert!(left_padding.abs_diff(right_padding) <= 1, "{line:?}");
    }

    assert!(paper_row(3).trim().is_empty());
    let controls = paper_row(4);
    for expected in ["Page 1 / 2", "%", "Bookmark"] {
        assert!(controls.contains(expected), "{controls}");
    }
}

#[test]
fn narrow_reader_preserves_zoom_and_the_bookmark_target_before_padding() {
    let profile = tempfile::tempdir().unwrap();
    let mut workspace = offline_workspace(profile.path());
    let columns = 20;
    wait_for_worker(&mut workspace, |workspace| {
        text(&draw(workspace, columns, ROWS)).contains("1/2  100%")
    });

    let screen = text(&draw(&workspace, columns, ROWS));
    let (row, controls) = screen
        .lines()
        .enumerate()
        .find(|(_, line)| line.contains("1/2  100%"))
        .unwrap();
    let bookmark = controls
        .find("Bookmark")
        .expect("narrow reader shows Bookmark");
    let column = controls[..bookmark].chars().count() as u16;
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row: row as u16,
        modifiers: KeyModifiers::NONE,
    };
    assert!(workspace.handle_mouse(click, Rect::new(0, 0, columns, ROWS)));

    wait_for_worker(&mut workspace, |workspace| {
        text(&draw(workspace, columns, ROWS))
            .lines()
            .any(|line| line.contains("1/2  100%") && line.contains(['', '⚑']))
    });
}

#[test]
fn reader_footers_stay_aligned_as_focus_moves() {
    let profile = tempfile::tempdir().unwrap();
    let mut workspace = offline_workspace(profile.path());
    prefix(&mut workspace, 'p');

    let pdf = draw(&workspace, COLUMNS, ROWS);
    let pdf_key = label_location(&pdf, "a  Actions");
    let side_key = label_location(&pdf, "Ctrl-g  Actions");
    assert_eq!(pdf_key.1, side_key.1);
    assert!(pdf_key.0 < CHAT_LEFT && side_key.0 > CHAT_LEFT);

    for (command, pdf_active, side_active) in [
        ('p', true, false),
        ('c', false, true),
        ('m', false, true),
        ('r', false, false),
        ('p', true, false),
    ] {
        prefix(&mut workspace, command);
        let screen = draw(&workspace, COLUMNS, ROWS);

        for (key, focused) in [(pdf_key, pdf_active), (side_key, side_active)] {
            assert_eq!(screen[(key.0, key.1 - 1)].symbol(), "─");
            assert_eq!(screen[key].bg, theme::KEYCAP);
            assert_eq!(screen[key].modifier.contains(Modifier::DIM), !focused);
        }

        assert_eq!(label_location(&screen, "a  Actions"), pdf_key);
        assert_eq!(label_location(&screen, "Ctrl-g  Actions"), side_key);
    }
}

#[test]
fn local_shortcuts_align_with_one_inset_rule_in_the_reader_and_help() {
    let profile = tempfile::tempdir().unwrap();
    let mut workspace = offline_workspace(profile.path());

    for (width, height) in [(COLUMNS, ROWS), (COMPACT_COLUMNS, 18)] {
        let reader = draw(&workspace, width, height);
        assert_shortcut_rule(&reader, "Esc  Back");

        prefix(&mut workspace, '?');
        let help = draw(&workspace, width, height);
        assert_shortcut_rule(&help, "/  Search");

        press(&mut workspace, KeyCode::Esc);
    }
}

fn assert_shortcut_rule(screen: &Buffer, label: &str) {
    let (key, row) = label_location(screen, label);
    let left = key - 1;
    let border = left - theme::PANEL_PADDING - 1;
    assert_eq!(screen[(border, row)].symbol(), "│");

    let right = (key..screen.area.right())
        .find(|&column| screen[(column, row)].symbol() == "│")
        .expect("right border of shortcut row");
    let end = right - theme::PANEL_PADDING;

    assert_eq!(screen[(left - 1, row - 1)].symbol(), " ");
    assert_eq!(screen[(end, row - 1)].symbol(), " ");
    for column in left..end {
        let cell = &screen[(column, row - 1)];
        assert_eq!(cell.symbol(), "─");
        assert_eq!(cell.fg, theme::DIVIDER);
    }

    assert_ne!(screen[(left, row - 2)].symbol(), "─");
}

#[test]
fn roomy_reader_separates_the_title_controls_and_raster() {
    let profile = tempfile::tempdir().unwrap();
    let title = "Coastal survey";
    let mut workspace = offline_workspace_with_title(profile.path(), title);
    let white = ratatui::style::Color::Rgb(255, 255, 255);

    for (width, height) in [(COLUMNS, ROWS), (COMPACT_COLUMNS, 32)] {
        let paper_left = if width == COLUMNS { SIDEBAR_WIDTH } else { 0 };
        let raster_column = paper_left + 1;

        wait_for_worker(&mut workspace, |workspace| {
            let screen = draw(workspace, width, height);
            (1..height).any(|row| screen[(raster_column, row)].bg == white)
        });

        let screen = draw(&workspace, width, height);
        let (_, title_row) = label_location(&screen, title);
        let (_, controls_row) = label_location(&screen, "Page 1 / 2");
        let first_pdf_row = (1..height)
            .find(|&row| screen[(raster_column, row)].bg == white)
            .expect("fixture PDF has a white page margin");

        assert_eq!(controls_row, title_row + 2);
        assert_eq!(first_pdf_row, controls_row + 2);
    }
}

#[test]
fn mouse_activates_the_pdf_toolbar_in_the_same_interior_as_rendering() {
    let profile = tempfile::tempdir().unwrap();
    let mut workspace = offline_workspace(profile.path());
    let screen = Rect::new(0, 0, COLUMNS, ROWS);
    let initial = text(&draw(&workspace, COLUMNS, ROWS));
    let (row, column) = initial
        .lines()
        .enumerate()
        .find_map(|(row, line)| {
            let index = line.find(" Bookmark  s ")?;
            let shortcut = index + " Bookmark  ".len();
            Some((row, line[..shortcut].chars().count()))
        })
        .expect("PDF toolbar includes a Bookmark button and its shortcut");

    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: column as u16,
        row: row as u16,
        modifiers: KeyModifiers::NONE,
    };
    assert!(workspace.handle_mouse(click, screen));

    let saving = text(&draw(&workspace, COLUMNS, ROWS));
    assert!(saving.contains("Saving…"), "{saving}");
    wait_for_worker(&mut workspace, |workspace| {
        text(&draw(workspace, COLUMNS, ROWS)).contains("Bookmarked")
    });

    let saved = draw(&workspace, COLUMNS, ROWS);
    let saved_screen = text(&saved);
    assert!(!saved_screen.contains(" Bookmark  s "), "{saved_screen}");

    let glyph = ["", "⚑"]
        .into_iter()
        .find(|glyph| saved_screen.contains(&format!("{glyph}  Saved papers")))
        .expect("Saved papers has a sidebar glyph");
    let (icon, row) = label_location(&saved, &format!("{glyph} Bookmarked"));
    assert_eq!(saved[(icon, row)].fg, theme::PRIMARY_ACTION);
    assert_eq!(saved[(icon + 2, row)].fg, theme::PRIMARY_ACTION);

    let library = Library::new(profile.path().join("library"));
    let first_save = library.load().unwrap();
    assert_eq!(first_save.entries().len(), 1);

    press(&mut workspace, KeyCode::Char('s'));
    let resaving = text(&draw(&workspace, COLUMNS, ROWS));
    assert!(resaving.contains("Saving…"), "{resaving}");
    wait_for_worker(&mut workspace, |workspace| {
        text(&draw(workspace, COLUMNS, ROWS)).contains("Bookmarked")
    });

    let second_save = library.load().unwrap();
    assert_eq!(second_save.entries(), first_save.entries());
}

#[test]
fn quit_warns_before_discarding_a_chat_draft() {
    let profile = tempfile::tempdir().unwrap();
    let mut workspace = offline_workspace(profile.path());

    draw(&workspace, COLUMNS, ROWS);
    prefix(&mut workspace, 'c');
    for letter in "draft".chars() {
        press(&mut workspace, KeyCode::Char(letter));
    }
    let quit = KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL);
    assert_eq!(workspace.handle_key(quit), ControlFlow::Continue(()));
    assert!(text(&draw(&workspace, COLUMNS, ROWS)).contains("Quit Didakt?"));
    press(&mut workspace, KeyCode::Enter);
    assert!(text(&draw(&workspace, COLUMNS, ROWS)).contains("draft"));

    assert_eq!(workspace.handle_key(quit), ControlFlow::Continue(()));
    press(&mut workspace, KeyCode::Right);
    assert_eq!(
        workspace.handle_key(KeyEvent::from(KeyCode::Enter)),
        ControlFlow::Break(())
    );
}

#[test]
fn nested_confirmation_dims_help_and_workspace_once_across_resize() {
    let profile = tempfile::tempdir().unwrap();
    let mut workspace = offline_workspace(profile.path());

    draw(&workspace, COLUMNS, ROWS);
    prefix(&mut workspace, 'c');
    press(&mut workspace, KeyCode::Char('x'));
    let reader = draw(&workspace, COLUMNS, ROWS);
    let status = label_location(&reader, "Settings");

    prefix(&mut workspace, '?');
    let help = draw(&workspace, COLUMNS, ROWS);
    let title = label_location(&help, "Keybindings");
    assert_eq!(help[title].fg, theme::TEXT);
    assert_eq!(help[status].symbol(), reader[status].symbol());
    assert_ne!(help[status].fg, reader[status].fg);

    let quit = KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL);
    assert_eq!(workspace.handle_key(quit), ControlFlow::Continue(()));
    let nested = draw(&workspace, COLUMNS, ROWS);
    let confirmation = label_location(&nested, "Quit Didakt?");
    assert_eq!(nested[confirmation].fg, theme::TEXT);
    assert_eq!(nested[title].symbol(), help[title].symbol());
    assert_ne!(nested[title].fg, help[title].fg);
    assert_eq!(nested[status], help[status]);

    let compact = draw(&workspace, COMPACT_COLUMNS, ROWS);
    let compact_confirmation = label_location(&compact, "Quit Didakt?");
    assert_eq!(compact[compact_confirmation].fg, theme::TEXT);

    press(&mut workspace, KeyCode::Esc);
    assert_eq!(draw(&workspace, COLUMNS, ROWS), help);
    press(&mut workspace, KeyCode::Esc);
    assert_eq!(draw(&workspace, COLUMNS, ROWS), reader);
}

fn click_tree_action(workspace: &mut Workspace, width: u16, height: u16, label: &str) {
    let screen = text(&draw(workspace, width, height));
    let footer = screen.lines().last().unwrap();
    let index = footer.find(label).expect("tree action in the footer");

    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: footer[..index].chars().count() as u16,
        row: height - 1,
        modifiers: KeyModifiers::NONE,
    };
    assert!(workspace.handle_mouse(click, Rect::new(0, 0, width, height)));
}

fn offline_workspace(profile: &Path) -> Workspace {
    offline_workspace_with_title(profile, "Parity fixture")
}

fn offline_workspace_with_title(profile: &Path, title: &str) -> Workspace {
    let pdf = profile.join("pdf");
    std::fs::create_dir_all(&pdf).unwrap();
    let id = PaperId::new("2501.01234", NonZeroU32::MIN);
    std::fs::write(
        pdf.join(format!("{id}.pdf")),
        include_bytes!("fixtures/graphics-pages.pdf"),
    )
    .unwrap();

    let paper = Paper {
        id,
        title: title.to_owned(),
        authors: vec![],
        summary: String::new(),
        categories: vec!["astro-ph.GA".to_owned()],
        pdf_url: "offline".to_owned(),
        published_at: Some(OffsetDateTime::UNIX_EPOCH),
    };
    let mut workspace = Workspace::with_profile(profile.join("library"), pdf).unwrap();
    workspace.open(paper);
    wait_for_worker(&mut workspace, |workspace| {
        workspace.active_document().is_some()
    });

    workspace
}

fn wait_for_worker(workspace: &mut Workspace, ready: impl Fn(&Workspace) -> bool) {
    let deadline = Instant::now() + WAIT_FOR_WORKER;
    while !ready(workspace) {
        workspace.poll();
        assert!(
            Instant::now() < deadline,
            "Offline paper work did not finish"
        );
        thread::sleep(WORKER_POLL_INTERVAL);
    }
}

fn prefix(workspace: &mut Workspace, action: char) {
    assert_eq!(
        workspace.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL)),
        ControlFlow::Continue(())
    );
    press(workspace, KeyCode::Char(action));
}

fn press(workspace: &mut Workspace, key: KeyCode) {
    assert_eq!(
        workspace.handle_key(KeyEvent::new(key, KeyModifiers::NONE)),
        ControlFlow::Continue(())
    );
}

fn draw(workspace: &Workspace, width: u16, height: u16) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    terminal.backend().buffer().clone()
}

fn text(buffer: &Buffer) -> String {
    buffer
        .content()
        .chunks(usize::from(buffer.area.width))
        .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn mouse_focus_divider_and_browse_routing_follow_the_rendered_workspace() {
    let profile = tempfile::tempdir().unwrap();
    let mut workspace = offline_workspace(profile.path());
    prefix(&mut workspace, 'r');
    let screen = Rect::new(0, 0, COLUMNS, ROWS);
    let click = |kind, column, row| MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };
    draw(&workspace, COLUMNS, ROWS);

    workspace.handle_mouse(
        click(MouseEventKind::Down(MouseButton::Left), 80, 5),
        screen,
    );
    let chat = draw(&workspace, COLUMNS, ROWS);
    assert_eq!(chat[(CHAT_LEFT, 0)].fg, didakt::theme::ACCENT);

    workspace.handle_mouse(
        click(MouseEventKind::Down(MouseButton::Left), CHAT_LEFT, 8),
        screen,
    );
    workspace.handle_mouse(
        click(MouseEventKind::Drag(MouseButton::Left), CHAT_LEFT + 6, 8),
        screen,
    );
    workspace.handle_mouse(
        click(MouseEventKind::Up(MouseButton::Left), CHAT_LEFT + 6, 8),
        screen,
    );
    let resized = draw(&workspace, COLUMNS, ROWS);
    assert_eq!(resized[(CHAT_LEFT + 6, 0)].symbol(), "┌");

    prefix(&mut workspace, 'n');
    let browse = draw(&workspace, COLUMNS, ROWS);
    assert!(text(&browse).contains("Subjects"));

    click_label(&mut workspace, &browse, "DISCOVER");
    assert!(text(&draw(&workspace, COLUMNS, ROWS)).contains("Subjects"));

    press(&mut workspace, KeyCode::Esc);
    let restored = draw(&workspace, COLUMNS, ROWS);
    assert_eq!(restored[(CHAT_LEFT + 6, 0)].symbol(), "┌");

    let (column, row) = label_location(&restored, "Saved papers");
    // This list fits in the sidebar, and the reader still owns focus.
    for _ in 0..2 {
        assert!(workspace.handle_mouse(click(MouseEventKind::ScrollDown, column, row), screen));
    }
    assert_eq!(draw(&workspace, COLUMNS, ROWS), restored);

    prefix(&mut workspace, 'r');
    press(&mut workspace, KeyCode::Char('j'));
    press(&mut workspace, KeyCode::Char('j'));
    press(&mut workspace, KeyCode::Char('j'));
    press(&mut workspace, KeyCode::Enter);
    let destination = text(&draw(&workspace, COLUMNS, ROWS));
    assert!(destination.contains("Subjects"), "{destination}");

    press(&mut workspace, KeyCode::Esc);
    assert_eq!(text(&draw(&workspace, COLUMNS, ROWS)), destination);
}

#[test]
fn prefix_right_replaces_the_library_with_paper_at_compact_sizes() {
    for (width, height) in [(58, 28), (44, 12)] {
        let mut workspace = Workspace::default();
        prefix(&mut workspace, 'r');
        let tree = text(&draw(&workspace, width, height));
        assert!(tree.contains("Browse"), "{width}x{height}: {tree}");

        prefix(&mut workspace, 'l');
        let paper = text(&draw(&workspace, width, height));
        assert!(paper.contains("Saved papers"), "{width}x{height}: {paper}");
        assert!(
            paper.contains("No saved papers"),
            "{width}x{height}: {paper}"
        );
        assert!(paper.contains("Browse"), "{width}x{height}: {paper}");
    }
}

#[test]
fn compact_browse_aligns_the_heading_and_subjects_with_the_footer() {
    let mut workspace = Workspace::default();
    prefix(&mut workspace, 'n');

    for width in [40, 41, 42, 64] {
        let browse = draw(&workspace, width, 19);
        let (enter, _) = label_location(&browse, "Enter");
        let (subjects, _) = label_location(&browse, "+ ");
        let (title, row) = label_location(&browse, "Browse");

        // The heading can drop its icon. Find its first visible cell inside the frame.
        let heading = (1..=title)
            .find(|&column| browse[(column, row)].symbol() != " ")
            .unwrap();
        let keycap = enter - 1;

        assert_eq!(heading, keycap, "width {width}");
        assert_eq!(subjects, keycap, "width {width}");
    }
}

#[test]
fn prefix_n_opens_browse_and_escape_restores_chat_focus() {
    for (width, height) in [(128, 38), (58, 28)] {
        let profile = tempfile::tempdir().unwrap();
        let mut workspace = offline_workspace(profile.path());
        prefix(&mut workspace, 'p');
        prefix(&mut workspace, 'c');
        assert!(workspace.handle_paste("Unsent question".into()));
        let chat = draw(&workspace, width, height);

        prefix(&mut workspace, 'n');
        let browse = text(&draw(&workspace, width, height));
        assert!(browse.contains("Subjects"), "{width}x{height}: {browse}");
        prefix(&mut workspace, 'n');

        press(&mut workspace, KeyCode::Esc);
        assert_eq!(draw(&workspace, width, height), chat);
    }
}

#[test]
fn browse_replaces_the_reader_and_the_sidebar_can_open_saved_directly() {
    for (width, height, compact) in [(160, 44, false), (58, 24, true)] {
        let profile = tempfile::tempdir().unwrap();
        let mut workspace = offline_workspace(profile.path());
        prefix(&mut workspace, 'p');
        prefix(&mut workspace, 'c');
        assert!(workspace.handle_paste("Unsent question".into()));

        prefix(&mut workspace, 'n');
        let browse = text(&draw(&workspace, width, height));
        assert!(browse.contains("Browse"), "{browse}");
        assert!(!browse.contains("Unsent question"), "{browse}");
        assert!(!browse.contains("AI Chat  |  Notes"), "{browse}");
        assert!(!browse.contains("Cancel"), "{browse}");

        press(&mut workspace, KeyCode::Tab);
        if compact {
            prefix(&mut workspace, 'r');
        }
        let tree = draw(&workspace, width, height);
        click_label(&mut workspace, &tree, "Saved papers");

        let saved = text(&draw(&workspace, width, height));
        assert!(saved.contains("Saved papers"), "{saved}");
        assert!(
            !saved.contains("Choose a subject or search papers"),
            "{saved}"
        );
        assert!(workspace.active_document().is_none());
    }
}

#[test]
fn sidebar_focus_moves_without_activating_another_saved_destination() {
    let mut workspace = Workspace::default();
    let initial = draw(&workspace, COLUMNS, ROWS);
    let active = initial
        .area
        .positions()
        .find(|&point| initial[point].symbol() == "▏")
        .unwrap();
    assert!(matches!(
        initial[(active.x + 1, active.y)].symbol(),
        "⚑" | ""
    ));

    press(&mut workspace, KeyCode::Down);
    let moved = draw(&workspace, COLUMNS, ROWS);
    let queue = moved
        .area
        .positions()
        .find(|&point| matches!(moved[point].symbol(), "≡" | ""))
        .unwrap();
    assert_eq!(moved[active].symbol(), "▏");
    for row in queue.y..queue.y + 2 {
        assert_eq!(moved[(active.x, row)].symbol(), "▏");
        assert_eq!(moved[(active.x, row)].fg, didakt::theme::FOCUS);
    }
    assert_eq!(moved[active].fg, didakt::theme::MUTED);
    assert_eq!(moved[active].bg, didakt::theme::SELECTION);
    assert_eq!(moved[queue].bg, didakt::theme::SELECTION);
    assert!(text(&moved).contains("No saved papers"));
}
