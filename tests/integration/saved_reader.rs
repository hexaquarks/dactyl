use std::fs;
use std::num::NonZeroU32;
use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use didakt::arxiv::Search;
use didakt::library::{Library, ReadingPosition};
use didakt::paper::{Paper, PaperId};
use didakt::theme;
use didakt::workspace::Workspace;
use ratatui::{
    Terminal,
    backend::TestBackend,
    layout::{Position, Rect},
    style::Color,
};
use tempfile::TempDir;
use time::OffsetDateTime;

const PDF: &[u8] = include_bytes!("../fixtures/physical-pages.pdf");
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
    assert!(ready.contains(" Bookmark  s "));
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
fn vim_library_keys_filter_and_clear_unstarred_saved_subjects() {
    let profile = TestProfile::new();
    let mut workspace = saved_dashboard(&profile, &["Galaxy paper"]);
    let screen = Rect::new(0, 0, 40, 12);
    let clear_control = "f  All subjects ▾";
    let unfiltered = render_at(&workspace, screen.width, screen.height);
    assert!(unfiltered.contains(clear_control), "{unfiltered}");

    press(&mut workspace, KeyCode::Char('f'));
    let picker = render_at(&workspace, screen.width, screen.height);
    assert!(picker.contains("Filter saved papers"), "{picker}");
    for label in [
        "All subjects",
        "Space  Toggle",
        "Enter  Apply",
        "Esc  Cancel",
    ] {
        assert!(picker.contains(label), "{picker}");
    }

    press(&mut workspace, KeyCode::Char('j'));
    press(&mut workspace, KeyCode::Char(' '));
    press(&mut workspace, KeyCode::Enter);
    let filtered = render_at(&workspace, screen.width, screen.height);
    let compact_subject = "astro-ph.CO";
    assert!(
        filtered.contains(&format!("f  {compact_subject}")),
        "{filtered}"
    );
    assert!(filtered.contains("Galaxy paper"), "{filtered}");

    let wide = render_at(&workspace, 120, 24);
    let subject = "Cosmology and Nongalactic Astrophysics";
    assert!(wide.contains(&format!("f  {subject}")), "{wide}");
    let scope = wide.lines().find(|line| line.contains("1 of 1")).unwrap();
    assert!(!scope.contains(subject), "{wide}");

    let control = dashboard_label(&workspace, screen, compact_subject);
    click(&mut workspace, screen, control);
    let reopened = render_at(&workspace, screen.width, screen.height);
    assert!(reopened.contains("Filter saved papers"), "{reopened}");

    press(&mut workspace, KeyCode::Esc);
    let _ = workspace.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
    press(&mut workspace, KeyCode::Char('r'));
    press(&mut workspace, KeyCode::Char('x'));
    let tree_focused = render_at(&workspace, 120, 24);
    assert!(tree_focused.contains(subject), "{tree_focused}");
    assert!(
        !tree_focused.contains("Remove from Library?"),
        "{tree_focused}"
    );

    press(&mut workspace, KeyCode::Char('c'));
    let cleared = render_at(&workspace, 120, 24);
    assert!(cleared.contains(clear_control), "{cleared}");
    assert!(cleared.contains("Galaxy paper"), "{cleared}");
}

#[test]
fn saved_subject_checklist_combines_subjects_with_search_and_cancels_draft_changes() {
    let profile = TestProfile::new();
    let library = Library::new(profile.library_dir());
    let papers = [
        ("Survey of clusters", vec!["astro-ph.CO"]),
        ("Survey of models", vec!["astro-ph.CO", "cs.AI"]),
        ("Survey of algorithms", vec!["cs.CC"]),
        ("Learning notes", vec!["cs.AI"]),
    ];

    for (index, (title, categories)) in papers.into_iter().enumerate() {
        let mut paper = profile.paper(title, index as u32 + 1);
        paper.categories = categories.into_iter().map(str::to_owned).collect();
        library.save(paper, ReadingPosition::default()).unwrap();
    }

    let mut workspace = profile.workspace();
    press(&mut workspace, KeyCode::Tab);
    wait_for_screen(&mut workspace, "Learning notes");
    let screen = Rect::new(0, 0, 160, 44);

    press(&mut workspace, KeyCode::Char('/'));
    assert!(workspace.handle_paste("Survey".into()));
    press(&mut workspace, KeyCode::Enter);
    press(&mut workspace, KeyCode::Char('f'));
    press(&mut workspace, KeyCode::Down);
    press(&mut workspace, KeyCode::Char(' '));
    let ai = dashboard_label(&workspace, screen, "Artificial Intelligence");
    click(&mut workspace, screen, ai);

    let checklist = render_at(&workspace, screen.width, screen.height);
    assert!(
        checklist.contains("[x] Cosmology and Nongalactic Astrophysics"),
        "{checklist}"
    );
    assert!(
        checklist.contains("[x] Artificial Intelligence"),
        "{checklist}"
    );
    assert!(checklist.contains("[ ] All subjects"), "{checklist}");

    let apply = dashboard_label(&workspace, screen, "Apply");
    click(&mut workspace, screen, apply);
    let filtered = render_at(&workspace, screen.width, screen.height);
    assert!(
        filtered.contains("f  2 subjects ▾") && filtered.contains("2 of 4"),
        "{filtered}"
    );
    assert!(filtered.contains("Survey of clusters"), "{filtered}");
    assert_eq!(
        filtered.matches("Survey of models").count(),
        1,
        "{filtered}"
    );
    assert!(!filtered.contains("Survey of algorithms"), "{filtered}");
    assert!(!filtered.contains("Learning notes"), "{filtered}");

    drop(workspace);
    let mut workspace = profile.workspace();
    press(&mut workspace, KeyCode::Tab);
    wait_until_screen_at(&mut workspace, screen.width, screen.height, |view| {
        view.contains("f  2 subjects") && view.contains("2 of 4")
    });

    press(&mut workspace, KeyCode::Char('f'));
    let all = dashboard_label(&workspace, screen, "All subjects");
    click(&mut workspace, screen, all);
    press(&mut workspace, KeyCode::Esc);
    let unchanged = render_at(&workspace, screen.width, screen.height);
    assert!(
        unchanged.contains("f  2 subjects") && unchanged.contains("2 of 4"),
        "{unchanged}"
    );

    press(&mut workspace, KeyCode::Char('f'));
    let all = dashboard_label(&workspace, screen, "All subjects");
    click(&mut workspace, screen, all);
    press(&mut workspace, KeyCode::Enter);
    let cleared = render_at(&workspace, screen.width, screen.height);
    assert!(
        cleared.contains("f  All subjects") && cleared.contains("3 of 4"),
        "{cleared}"
    );
    assert!(cleared.contains("Survey of algorithms"), "{cleared}");
    assert!(!cleared.contains("Learning notes"), "{cleared}");
}

#[test]
fn subject_identity_keeps_a_readable_topic_in_the_compact_saved_filter() {
    let profile = TestProfile::new();
    let library = Library::new(profile.library_dir());
    let mut paper = profile.paper("Plant survey", 1);
    paper.categories = vec!["topic:T12618".into()];
    library.save(paper, ReadingPosition::default()).unwrap();

    let mut workspace = profile.workspace();
    press(&mut workspace, KeyCode::Tab);
    wait_for_screen(&mut workspace, "Plant survey");

    press(&mut workspace, KeyCode::Char('f'));
    press(&mut workspace, KeyCode::Down);
    press(&mut workspace, KeyCode::Char(' '));
    press(&mut workspace, KeyCode::Enter);

    let compact = render_at(&workspace, 58, 18);
    assert!(compact.contains("f  Botany and Plant"), "{compact}");
    assert!(!compact.contains("topic:T12618"), "{compact}");

    let wide = render_at(&workspace, 141, 35);
    assert!(
        wide.contains("f  Botany and Plant Ecology Studies"),
        "{wide}"
    );
}

#[test]
fn saved_topics_show_catalog_tags_and_keep_the_original_paper_and_filter_keys() {
    let profile = TestProfile::new();
    let library = Library::new(profile.library_dir());
    let mut paper = profile.paper("Enamel study", 1);
    let id = paper.id.clone();
    paper.categories = vec!["topic:T11958".into(), "topic:unknown".into()];
    library.save(paper, ReadingPosition::default()).unwrap();

    let mut workspace = profile.workspace();
    press(&mut workspace, KeyCode::Tab);
    wait_for_screen(&mut workspace, "Enamel study");

    for (width, height) in [(141, 35), (58, 18)] {
        let cards = render_at(&workspace, width, height);
        assert!(cards.contains("dent.GD"), "{cards}");
        assert!(!cards.contains("Dental Erosion and Treatment"), "{cards}");
        assert!(!cards.contains("topic:"), "{cards}");
    }

    press(&mut workspace, KeyCode::Char('f'));
    let checklist = render_at(&workspace, 58, 18);
    assert!(
        checklist.contains("Dental Erosion and Treatment"),
        "{checklist}"
    );
    assert!(checklist.contains("topic:unknown"), "{checklist}");

    let saved = library.load().unwrap();
    let stored = &saved.entries()[0].paper;
    assert_eq!(stored.id, id);
    assert_eq!(stored.categories, ["topic:T11958", "topic:unknown"]);
}

#[test]
fn saved_paper_tags_fold_related_topics_once_and_omit_ambiguous_scopes() {
    let profile = TestProfile::new();
    let library = Library::new(profile.library_dir());
    let mut paper = profile.paper("Graph theory", 1);
    paper.id = PaperId::OpenAlex {
        openalex_id: "W1703".into(),
        pdf_digest: blake3::hash(PDF).to_string(),
    };
    paper.categories = vec![
        "topic:T11727".into(),
        "topic:T10374".into(),
        "subfield:1708".into(),
        "topic:T10540".into(),
    ];
    library.save(paper, ReadingPosition::default()).unwrap();

    let mut workspace = profile.workspace();
    press(&mut workspace, KeyCode::Tab);
    wait_for_screen(&mut workspace, "Graph theory");

    for (width, height) in [(141, 35), (58, 18)] {
        let cards = render_at(&workspace, width, height);
        assert_eq!(cards.matches("cs.CTM").count(), 1, "{cards}");
        for invalid in ["cs.AR", "phys.BIO", "topic:", "subfield:"] {
            assert!(!cards.contains(invalid), "{cards}");
        }
    }
}

#[test]
fn saved_cards_accent_known_codes_and_filters_retain_unlisted_keys() {
    let profile = TestProfile::new();
    let library = Library::new(profile.library_dir());
    let mut paper = profile.paper("Cross-listed paper", 1);
    let unlisted_code = "cs.Fixture";
    paper.categories = vec!["cs.AI".into(), unlisted_code.into()];
    library.save(paper, ReadingPosition::default()).unwrap();

    let mut workspace = profile.workspace();
    press(&mut workspace, KeyCode::Tab);
    wait_for_screen(&mut workspace, "Cross-listed paper");

    let screen = Rect::new(0, 0, 48, 18);
    let mut terminal = Terminal::new(TestBackend::new(screen.width, screen.height)).unwrap();

    let mut check = |workspace: &Workspace, label, color| {
        let position = dashboard_label(workspace, screen, label);
        terminal.draw(|frame| workspace.draw(frame)).unwrap();
        assert_eq!(terminal.backend().buffer()[position].fg, color, "{label}");
    };

    assert!(!render_at(&workspace, 48, 18).contains(unlisted_code));
    check(&workspace, "cs.AI", theme::ACCENT);

    press(&mut workspace, KeyCode::Char('f'));
    check(&workspace, unlisted_code, theme::ACCENT);

    let code = dashboard_label(&workspace, screen, unlisted_code);
    click(&mut workspace, screen, code);
    press(&mut workspace, KeyCode::Enter);
    check(&workspace, unlisted_code, theme::ACCENT);
}

#[test]
fn compact_saved_scope_shows_the_code_and_preserves_mouse_clear() {
    let profile = TestProfile::new();
    let mut workspace = saved_dashboard(&profile, &["Galaxy paper"]);
    let compact = Rect::new(0, 0, 48, 18);

    press(&mut workspace, KeyCode::Char('f'));
    for screen in [Rect::new(0, 0, 120, 30), compact] {
        let text = render_at(&workspace, screen.width, screen.height);
        let heading = ["⚑", ""]
            .iter()
            .map(|icon| format!("{icon} Filter saved papers"))
            .find(|label| text.contains(label))
            .expect("Saved subject heading has its destination icon");
        let heading = dashboard_label(&workspace, screen, &heading);
        let checkbox = dashboard_label(&workspace, screen, "[x] All subjects");
        assert_eq!(checkbox.x, heading.x);
    }

    let subject = dashboard_label(&workspace, compact, "Astrophysics of Galaxies");
    click(&mut workspace, compact, subject);
    press(&mut workspace, KeyCode::Enter);

    let filtered = render_at(&workspace, compact.width, compact.height);
    assert!(filtered.contains("f  astro-ph.GA"), "{filtered}");
    let clear = dashboard_label(&workspace, compact, "Clear");
    click(&mut workspace, compact, clear);
    assert!(!render_at(&workspace, compact.width, compact.height).contains(" c  Clear"));
}

#[test]
fn saved_search_previews_and_cancels_without_losing_the_selected_edition() {
    for (width, height) in [(160, 44), (100, 24), (80, 24), (55, 13), (36, 7)] {
        let profile = TestProfile::new();
        let mut workspace = saved_dashboard(&profile, &["Atlas", "Binary stars", "Comet"]);
        let screen = Rect::new(0, 0, width, height);
        press(&mut workspace, KeyCode::Down);
        render_at(&workspace, width, height);

        press(&mut workspace, KeyCode::Char('/'));
        assert!(workspace.accepts_paste());
        assert!(workspace.handle_paste("Fixture Author\n".into()));
        press(&mut workspace, KeyCode::Enter);
        assert_selected(&workspace, screen, "2501.01234v2");

        press(&mut workspace, KeyCode::Char('/'));
        for _ in "Fixture Author ".chars() {
            press(&mut workspace, KeyCode::Backspace);
        }
        assert!(workspace.handle_paste("2501.01234v3".into()));
        let preview = render_at(&workspace, width, height);
        assert!(preview.contains("1 of 3"), "{preview}");
        assert_selected(&workspace, screen, "Comet");
        press(&mut workspace, KeyCode::Char('x'));
        assert!(!render_at(&workspace, width, height).contains("Remove from Library?"));

        press(&mut workspace, KeyCode::Esc);
        assert!(workspace.accepts_paste());
        assert_selected(&workspace, screen, "2501.01234v2");
    }
}

#[test]
fn search_preview_scrolls_with_the_mouse_and_cancel_restores_the_old_viewport() {
    let profile = TestProfile::new();
    let titles: Vec<_> = (1..=14)
        .map(|index| format!("Fixture paper {index:02}"))
        .collect();
    let names: Vec<_> = titles.iter().map(String::as_str).collect();
    let mut workspace = saved_dashboard(&profile, &names);
    let screen = Rect::new(0, 0, 55, 13);
    let initial = dashboard_label(&workspace, screen, "Fixture paper 01");
    assert_selected(&workspace, screen, "Fixture paper 01");

    press(&mut workspace, KeyCode::Char('/'));
    assert!(workspace.handle_paste("fixture".into()));
    let before = dashboard_label(&workspace, screen, "arXiv 2501.01234v1");
    mouse(&mut workspace, screen, before, MouseEventKind::ScrollDown);
    let shifted = dashboard_label(&workspace, screen, "arXiv 2501.01234v1");
    assert_eq!(shifted.y + 1, before.y);
    assert_selected(&workspace, screen, "arXiv 2501.01234v1");
    assert!(workspace.accepts_paste());

    let track = label_in(&workspace, screen, screen, "▕");
    let bottom = Position::new(track.x, screen.height - 3);
    click(&mut workspace, screen, bottom);
    assert!(!render_at(&workspace, screen.width, screen.height).contains("Fixture paper 02"));

    press(&mut workspace, KeyCode::Esc);
    assert_selected(&workspace, screen, "Fixture paper 01");
    assert_eq!(
        dashboard_label(&workspace, screen, "Fixture paper 01"),
        initial
    );
}

#[test]
fn searching_a_legacy_id_ignores_case_and_the_caret_follows_focus() {
    let profile = TestProfile::new();
    let library = Library::new(profile.library_dir());
    let mut paper = profile.paper("Legacy archive", 2);
    let id = PaperId::new("Hep-Th/9901234", paper.id.version().unwrap());
    paper.id = id.clone();
    library.save(paper, ReadingPosition::default()).unwrap();

    let mut workspace = profile.workspace();
    press(&mut workspace, KeyCode::Tab);
    wait_for_screen(&mut workspace, "Legacy archive");
    let screen = Rect::new(0, 0, 100, 24);
    let query = "hep-th/9901234V2";
    press(&mut workspace, KeyCode::Char('/'));
    assert!(workspace.handle_paste(query.into()));
    assert_selected(&workspace, screen, "Legacy archive");

    let field = label_in(&workspace, screen, screen, query);
    let caret = Position::new(field.x + query.len() as u16, field.y);
    let mut terminal = Terminal::new(TestBackend::new(screen.width, screen.height)).unwrap();
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    assert_eq!(terminal.backend().buffer()[caret].bg, didakt::theme::ACCENT);

    let _ = workspace.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
    press(&mut workspace, KeyCode::Char('r'));
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    assert_ne!(terminal.backend().buffer()[caret].bg, didakt::theme::ACCENT);
    assert!(!workspace.accepts_paste());
    assert!(library.load().unwrap().position(&id).is_some());
}

#[test]
fn search_caret_movement_and_delete_edit_the_preview_without_removing_a_paper() {
    let profile = TestProfile::new();
    let mut workspace = saved_dashboard(&profile, &["Galaxy paper"]);
    let size = Rect::new(0, 0, 55, 13);
    press(&mut workspace, KeyCode::Char('/'));
    assert!(workspace.handle_paste("galaxz".into()));
    press(&mut workspace, KeyCode::Home);
    press(&mut workspace, KeyCode::Char('x'));
    for key in [
        KeyCode::Home,
        KeyCode::Delete,
        KeyCode::End,
        KeyCode::Left,
        KeyCode::Delete,
        KeyCode::Char('y'),
    ] {
        press(&mut workspace, key);
    }

    let preview = render_at(&workspace, size.width, size.height);
    assert!(preview.contains("Search galaxy"), "{preview}");
    assert!(preview.contains("1 of 1"), "{preview}");
    assert!(!preview.contains("Remove from Library?"), "{preview}");
    assert_selected(&workspace, size, "Galaxy paper");
}

#[test]
fn saved_selection_and_viewport_survive_reader_return_and_restart() {
    let profile = TestProfile::new();
    let titles: Vec<_> = (1..=14)
        .map(|index| format!("Saved fixture {index:02}"))
        .collect();
    let names: Vec<_> = titles.iter().map(String::as_str).collect();
    let mut workspace = saved_dashboard(&profile, &names);
    let screen = Rect::new(0, 0, 55, 13);

    press(&mut workspace, KeyCode::Char('/'));
    assert!(workspace.handle_paste("saved fixture".into()));
    press(&mut workspace, KeyCode::Enter);
    press(&mut workspace, KeyCode::End);
    let selected = "Saved fixture 14";
    assert_selected(&workspace, screen, selected);
    let before = render_at(&workspace, screen.width, screen.height);
    assert!(!before.contains("Saved fixture 01"), "{before}");

    press(&mut workspace, KeyCode::Enter);
    wait_for_screen(&mut workspace, PAGE_ONE);
    press(&mut workspace, KeyCode::Esc);
    wait_until_screen_at(&mut workspace, screen.width, screen.height, |view| {
        view.contains(selected) && !view.contains("Refreshing")
    });
    assert_selected(&workspace, screen, selected);
    let selected_position = dashboard_label(&workspace, screen, selected);

    drop(workspace);
    let mut restarted = profile.workspace();
    press(&mut restarted, KeyCode::Tab);
    let restored = wait_until_screen_at(&mut restarted, screen.width, screen.height, |view| {
        view.contains("14 of 14")
    });
    assert!(!restored.contains("Saved fixture 01"), "{restored}");
    assert_selected(&restarted, screen, selected);
    assert_eq!(
        dashboard_label(&restarted, screen, selected),
        selected_position
    );
}

#[test]
fn saved_resume_and_actions_live_above_the_global_status_bar() {
    let profile = TestProfile::new();
    let position = ReadingPosition {
        page: 2,
        ..ReadingPosition::default()
    };
    Library::new(profile.library_dir())
        .save(profile.paper("Resume fixture", 1), position)
        .unwrap();
    let mut workspace = profile.workspace();
    press(&mut workspace, KeyCode::Tab);
    wait_for_screen(&mut workspace, "Resume fixture");
    let screen = Rect::new(0, 0, 120, 24);

    for label in ["Resume p. 2", "x  Remove", "Actions"] {
        assert!(dashboard_label(&workspace, screen, label).y < screen.bottom() - 1);
    }
    assert_eq!(
        dashboard_label(&workspace, screen, "Hide tree").y,
        screen.bottom() - 1
    );
    assert_eq!(
        dashboard_label(&workspace, screen, "Settings").y,
        screen.bottom() - 1
    );

    let resume = dashboard_label(&workspace, screen, "Resume p. 2");
    click(&mut workspace, screen, resume);
    wait_for_screen(&mut workspace, "Page 2 / 3");
}

#[test]
fn returning_to_a_filtered_saved_list_prefers_a_surviving_neighbor_over_an_inserted_revision() {
    let profile = TestProfile::new();
    let library = Library::new(profile.library_dir());
    let screen = Rect::new(0, 0, 55, 13);
    let mut cross_list = profile.paper("Shared architecture", 1);
    cross_list.categories = vec!["cs.AI".into(), "cs.LG".into()];
    let removed_id = cross_list.id.clone();

    let mut neighbor = profile.paper("After the architecture", 3);
    neighbor.categories = vec!["cs.AI".into()];
    for paper in [cross_list, neighbor] {
        library.save(paper, ReadingPosition::default()).unwrap();
    }
    library
        .save(
            profile.paper("Other subject", 4),
            ReadingPosition::default(),
        )
        .unwrap();

    let mut workspace = profile.workspace();
    press(&mut workspace, KeyCode::Tab);
    wait_for_screen(&mut workspace, "After the architecture");
    press(&mut workspace, KeyCode::Char('/'));
    assert!(workspace.handle_paste("fixture author".into()));
    press(&mut workspace, KeyCode::Enter);
    press(&mut workspace, KeyCode::Char('f'));
    let subject = dashboard_label(&workspace, screen, "Artificial Intelligence");
    click(&mut workspace, screen, subject);
    press(&mut workspace, KeyCode::Enter);
    press(&mut workspace, KeyCode::End);
    assert_selected(&workspace, screen, "Shared architecture");
    press(&mut workspace, KeyCode::Enter);
    wait_for_screen(&mut workspace, PAGE_ONE);
    assert_eq!(workspace.active_document().unwrap().0.id, removed_id);

    let mut other = profile.workspace();
    press(&mut other, KeyCode::Tab);
    wait_for_screen(&mut other, "Enter  Open");
    press(&mut other, KeyCode::Char('c'));
    press(&mut other, KeyCode::End);
    assert_selected(&other, screen, "Shared architecture");
    for key in [KeyCode::Char('x'), KeyCode::Right, KeyCode::Enter] {
        press(&mut other, key);
    }
    wait_until_screen(&mut other, |screen| {
        screen.contains("Other subject") && !screen.contains("Shared architecture")
    });
    assert!(library.load().unwrap().position(&removed_id).is_none());

    let mut revision = profile.paper("Shared architecture", 2);
    revision.categories = vec!["cs.AI".into()];
    library.save(revision, ReadingPosition::default()).unwrap();

    press(&mut workspace, KeyCode::Esc);
    let back = wait_until_screen_at(&mut workspace, 160, 44, |screen| {
        screen.contains("2501.01234v2") && screen.contains("2 of 3")
    });
    assert!(!back.contains("2501.01234v1"), "{back}");
    assert!(back.contains("fixture author"), "{back}");
    assert_selected(&workspace, screen, "2501.01234v3");
}

#[test]
fn saved_open_waits_for_the_return_refresh_before_using_a_cached_edition() {
    let profile = TestProfile::new();
    let mut workspace = saved_dashboard(&profile, &["Atlas", "Binary stars"]);
    let library = Library::new(profile.library_dir());
    let wide = Rect::new(0, 0, 160, 44);
    let open = dashboard_label(&workspace, wide, "Open");

    press(&mut workspace, KeyCode::Enter);
    wait_for_screen(&mut workspace, PAGE_ONE);
    let removed = workspace.active_document().unwrap().0.id.clone();
    library.remove(&removed).unwrap();

    // No worker replies are applied between these input events.
    press(&mut workspace, KeyCode::Esc);
    let refreshing = render_at(&workspace, wide.width, wide.height);
    click(&mut workspace, wide, open);
    press(&mut workspace, KeyCode::Enter);
    let blocked = render_at(&workspace, wide.width, wide.height);
    assert!(blocked.contains("Saved papers"));
    assert!(refreshing.contains("Refreshing"), "{refreshing}");
    assert!(!blocked.contains("Enter  Open"), "{blocked}");

    let surviving = wait_until_screen_at(&mut workspace, wide.width, wide.height, |screen| {
        screen.contains("Binary stars") && !screen.contains("Atlas")
    });
    assert!(surviving.contains("Enter  Open"), "{surviving}");
    assert_selected(&workspace, wide, "Binary stars");
    press(&mut workspace, KeyCode::Enter);
    wait_for_screen(&mut workspace, PAGE_ONE);
    assert_eq!(workspace.active_document().unwrap().0.title, "Binary stars");
    assert!(profile.cache_dir().join(format!("{removed}.pdf")).is_file());
}

#[test]
fn a_failed_return_refresh_keeps_open_disabled_until_retry_succeeds() {
    let profile = TestProfile::new();
    let mut workspace = saved_dashboard(&profile, &["Atlas"]);
    press(&mut workspace, KeyCode::Char('/'));
    assert!(workspace.handle_paste("Atlas".into()));
    press(&mut workspace, KeyCode::Enter);
    press(&mut workspace, KeyCode::Enter);
    wait_for_screen(&mut workspace, PAGE_ONE);

    let root = profile.library_dir();
    let backup = root.with_extension("backup");
    fs::rename(&root, &backup).unwrap();
    fs::write(&root, "library path is unavailable").unwrap();
    press(&mut workspace, KeyCode::Esc);
    wait_for_screen(&mut workspace, "Could not load saved papers");

    press(&mut workspace, KeyCode::Enter);
    let failed = render(&workspace);
    assert!(
        failed.contains("Atlas") && failed.contains("Retry"),
        "{failed}"
    );
    assert!(!failed.contains("Enter  Open"), "{failed}");

    let screen = Rect::new(0, 0, 36, 7);
    let tiny = render_at(&workspace, screen.width, screen.height);
    assert!(tiny.contains("Load failed"), "{tiny}");
    assert!(
        tiny.contains("Retry") && tiny.contains("2501.01234v1"),
        "{tiny}"
    );
    assert!(!tiny.contains("Enter  Open"), "{tiny}");

    press(&mut workspace, KeyCode::Char('/'));
    let clear_draft = KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL);
    let _ = workspace.handle_key(clear_draft);
    assert!(workspace.handle_paste("unmatched".into()));
    press(&mut workspace, KeyCode::Enter);
    let no_matches = render_at(&workspace, screen.width, screen.height);
    assert!(no_matches.contains("Load failed"), "{no_matches}");
    assert!(no_matches.contains("0 of 1"), "{no_matches}");
    assert!(
        no_matches.contains("No matching saved papers"),
        "{no_matches}"
    );
    assert_eq!(no_matches.matches("Retry").count(), 1, "{no_matches}");

    fs::remove_file(&root).unwrap();
    fs::rename(&backup, &root).unwrap();
    let retry = dashboard_label(&workspace, screen, "Retry");
    click(&mut workspace, screen, retry);
    wait_until_screen_at(&mut workspace, screen.width, screen.height, |screen| {
        screen.contains("0 of 1") && !screen.contains("Load failed") && !screen.contains("Retry")
    });
    press(&mut workspace, KeyCode::Char('c'));
    wait_for_screen(&mut workspace, "Enter  Open");
    press(&mut workspace, KeyCode::Enter);
    wait_for_screen(&mut workspace, PAGE_ONE);
}

#[test]
fn sidebar_divider_drag_keeps_the_saved_filter_and_its_focus() {
    let screen = Rect::new(0, 0, 100, 24);
    let divider = Position::new(24, 8);
    let wider = Position::new(31, divider.y);

    for field_key in ['/', 'f'] {
        let profile = TestProfile::new();
        let mut workspace = saved_dashboard(&profile, &["Atlas", "Binary stars"]);
        press(&mut workspace, KeyCode::Char(field_key));
        let field_heading = if field_key == '/' {
            assert!(workspace.handle_paste("Atla".into()));
            "Search saved papers"
        } else {
            press(&mut workspace, KeyCode::Down);
            "Filter saved papers"
        };
        assert!(render_at(&workspace, screen.width, screen.height).contains(field_heading));

        click(&mut workspace, screen, divider);
        mouse(
            &mut workspace,
            screen,
            wider,
            MouseEventKind::Drag(MouseButton::Left),
        );
        mouse(
            &mut workspace,
            screen,
            wider,
            MouseEventKind::Up(MouseButton::Left),
        );

        let after = render_at(&workspace, screen.width, screen.height);
        assert!(after.contains(field_heading), "{after}");
        assert_eq!(label_in(&workspace, screen, screen, "┌").x, wider.x);

        if field_key == '/' {
            assert!(workspace.handle_paste("s".into()));
            let draft = render_at(&workspace, screen.width, screen.height);
            assert!(
                draft.contains("Search Atlas") && draft.contains("1 of 2"),
                "{draft}"
            );
            press(&mut workspace, KeyCode::Esc);
            assert_selected(&workspace, screen, "Atlas");
        } else {
            press(&mut workspace, KeyCode::Char(' '));
            press(&mut workspace, KeyCode::Enter);
            let filtered = render_at(&workspace, screen.width, screen.height);
            assert!(
                filtered.contains("Cosmology and Nongalactic Astrophysics"),
                "{filtered}"
            );
        }
    }
}

#[test]
fn a_failed_removal_keeps_retry_clickable_alongside_the_error() {
    for (width, height) in [(100, 24), (36, 7)] {
        let profile = TestProfile::new();
        let mut workspace = saved_dashboard(&profile, &["Atlas"]);
        let screen = Rect::new(0, 0, width, height);
        let root = profile.library_dir();
        let backup = root.with_extension("backup");
        let record = "2501.01234v1.json";
        let original = fs::read(root.join(record)).unwrap();

        press(&mut workspace, KeyCode::Char('x'));
        assert!(render_at(&workspace, width, height).contains("Remove from Library?"));
        fs::rename(&root, &backup).unwrap();
        fs::write(&root, "library path is unavailable").unwrap();
        press(&mut workspace, KeyCode::Right);
        press(&mut workspace, KeyCode::Enter);

        let failed = wait_until_screen_at(&mut workspace, width, height, |screen| {
            screen.contains("Could not remove")
        });
        assert!(failed.contains("Retry"), "{failed}");
        assert!(!failed.contains("Enter  Open"), "{failed}");

        fs::remove_file(&root).unwrap();
        fs::rename(&backup, &root).unwrap();
        let retry = saved_footer_label(&workspace, screen, "Retry");
        click(&mut workspace, screen, retry);
        wait_until_screen_at(&mut workspace, width, height, |screen| {
            screen.contains("Enter  Open") && !screen.contains("Could not load saved papers")
        });
        assert_selected(&workspace, screen, "Atlas");
        assert_eq!(fs::read(root.join(record)).unwrap(), original);
    }
}

#[test]
fn open_and_retry_remain_clickable_at_36_columns_with_an_unreadable_record() {
    let profile = TestProfile::new();
    let mut workspace = saved_dashboard(&profile, &["Atlas"]);
    let malformed = profile.library_dir().join("broken.json");
    fs::write(&malformed, "{").unwrap();
    let screen = Rect::new(0, 0, 36, 7);
    let _ = workspace.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
    press(&mut workspace, KeyCode::Char('r'));
    press(&mut workspace, KeyCode::Enter);

    let warning = wait_until_screen_at(&mut workspace, screen.width, screen.height, |screen| {
        screen.contains("Unreadable saved records")
    });
    assert!(
        warning.contains("Enter  Open") && warning.contains("Retry"),
        "{warning}"
    );
    let open = saved_footer_label(&workspace, screen, "Open");
    let leading = Position::new(open.x - 1, open.y);
    let trailing = Position::new(open.x + "Open".len() as u16, open.y);
    let key = Position::new(leading.x - 2, open.y);
    let gap = Position::new(trailing.x + 1, open.y);
    let mut terminal = Terminal::new(TestBackend::new(screen.width, screen.height)).unwrap();
    terminal.draw(|frame| workspace.draw(frame)).unwrap();

    let baseline = terminal.backend().buffer().clone();
    assert_eq!(baseline[key].bg, theme::KEYCAP);
    for padding in [leading, trailing] {
        assert_eq!(baseline[padding].symbol(), " ");
        assert_eq!(baseline[padding].bg, theme::PRIMARY_ACTION);
    }
    assert_ne!(baseline[gap].bg, theme::PRIMARY_ACTION);

    mouse(&mut workspace, screen, trailing, MouseEventKind::Moved);
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    let hovered = terminal.backend().buffer();
    assert_ne!(hovered[key].bg, baseline[key].bg);
    assert_eq!(hovered[trailing].bg, baseline[trailing].bg);
    assert_eq!(hovered[gap], baseline[gap]);

    click(&mut workspace, screen, trailing);
    wait_for_screen(&mut workspace, PAGE_ONE);

    press(&mut workspace, KeyCode::Esc);
    wait_until_screen_at(&mut workspace, screen.width, screen.height, |screen| {
        screen.contains("Enter  Open") && screen.contains("Retry")
    });
    fs::remove_file(malformed).unwrap();
    let retry = saved_footer_label(&workspace, screen, "Retry");
    click(&mut workspace, screen, retry);
    wait_until_screen_at(&mut workspace, screen.width, screen.height, |screen| {
        screen.contains("Enter  Open") && !screen.contains("Retry")
    });
    assert_selected(&workspace, screen, "Atlas");
}

#[test]
fn a_filtered_result_keeps_the_unreadable_warning_and_actions_at_36_columns() {
    let profile = TestProfile::new();
    let mut workspace = saved_dashboard(&profile, &["Atlas", "Binary stars"]);
    let malformed = profile.library_dir().join("broken.json");
    fs::write(&malformed, "{").unwrap();
    let screen = Rect::new(0, 0, 36, 7);
    let edition = "2501.01234v2";

    let _ = workspace.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
    press(&mut workspace, KeyCode::Char('r'));
    press(&mut workspace, KeyCode::Enter);
    wait_for_screen(&mut workspace, "Unreadable saved records");

    press(&mut workspace, KeyCode::Char('/'));
    assert!(workspace.handle_paste(edition.into()));
    press(&mut workspace, KeyCode::Enter);
    press(&mut workspace, KeyCode::Char('f'));
    press(&mut workspace, KeyCode::Down);
    press(&mut workspace, KeyCode::Char(' '));
    press(&mut workspace, KeyCode::Enter);

    let warning = "Bad records";
    let filtered = render_at(&workspace, screen.width, screen.height);
    for label in ["1 of 2", "f  Cosmol…", edition, "Enter  Open", warning] {
        assert!(filtered.contains(label), "{filtered}");
    }
    assert_eq!(filtered.matches("Retry").count(), 1, "{filtered}");

    let open = saved_footer_label(&workspace, screen, "Open");
    click(&mut workspace, screen, open);
    wait_for_screen(&mut workspace, PAGE_ONE);
    assert_eq!(
        workspace.active_document().unwrap().0.id.to_string(),
        edition
    );

    press(&mut workspace, KeyCode::Esc);
    wait_until_screen_at(&mut workspace, screen.width, screen.height, |screen| {
        screen.contains("1 of 2") && screen.contains(warning) && screen.contains("Retry")
    });

    fs::remove_file(malformed).unwrap();
    let retry = saved_footer_label(&workspace, screen, "Retry");
    click(&mut workspace, screen, retry);
    wait_until_screen_at(&mut workspace, screen.width, screen.height, |screen| {
        screen.contains("1 of 2") && screen.contains("Enter  Open") && !screen.contains(warning)
    });
    assert_selected(&workspace, screen, "Binary");
}

#[test]
fn filtered_empty_library_shows_the_unreadable_warning_and_one_retry() {
    for (width, height) in [(160, 44), (55, 13), (36, 7)] {
        let profile = TestProfile::new();
        let mut workspace = saved_dashboard(&profile, &["Atlas", "Binary stars"]);
        let malformed = profile.library_dir().join("broken.json");
        fs::write(&malformed, "{").unwrap();

        let _ = workspace.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
        press(&mut workspace, KeyCode::Char('r'));
        press(&mut workspace, KeyCode::Enter);
        let warning = "Unreadable saved records";
        wait_for_screen(&mut workspace, warning);

        press(&mut workspace, KeyCode::Char('/'));
        assert!(workspace.handle_paste("unmatched".into()));
        press(&mut workspace, KeyCode::Enter);

        let filtered = render_at(&workspace, width, height);
        assert!(filtered.contains("0 of 2"), "{filtered}");
        assert!(filtered.contains(warning), "{filtered}");
        assert!(filtered.contains("No matching saved papers"), "{filtered}");
        assert_eq!(filtered.matches("Retry").count(), 1, "{filtered}");

        fs::remove_file(&malformed).unwrap();
        let screen = Rect::new(0, 0, width, height);
        let retry = dashboard_label(&workspace, screen, "Retry");
        click(&mut workspace, screen, retry);
        wait_until_screen_at(&mut workspace, width, height, |screen| {
            screen.contains("0 of 2") && !screen.contains("Retry")
        });

        press(&mut workspace, KeyCode::Char('c'));
        assert_selected(&workspace, screen, "Atlas");
    }
}

#[test]
fn tree_retry_by_key_or_mouse_preserves_a_suspended_search() {
    let wide = Rect::new(0, 0, 100, 24);
    for use_mouse in [false, true] {
        let profile = TestProfile::new();
        let mut workspace = saved_dashboard(&profile, &["Archive atlas"]);
        press(&mut workspace, KeyCode::Enter);
        wait_for_screen(&mut workspace, PAGE_ONE);

        let root = profile.library_dir();
        let backup = root.with_extension("backup");
        fs::rename(&root, &backup).unwrap();
        fs::write(&root, "library path is unavailable").unwrap();
        press(&mut workspace, KeyCode::Esc);
        wait_for_screen(&mut workspace, "Could not load saved papers");

        press(&mut workspace, KeyCode::Char('/'));
        assert!(workspace.handle_paste("a".into()));
        press(&mut workspace, KeyCode::Char('r'));
        assert!(render_at(&workspace, wide.width, wide.height).contains("Search ar"));
        press(&mut workspace, KeyCode::Char('z'));
        let no_matches = render_at(&workspace, wide.width, wide.height);
        assert!(
            no_matches.contains("0 of 1") && no_matches.contains("Could not load saved papers")
        );
        assert!(!no_matches.contains("Retry"), "{no_matches}");
        press(&mut workspace, KeyCode::Backspace);

        let _ = workspace.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
        press(&mut workspace, KeyCode::Char('r'));
        assert!(!workspace.accepts_paste());

        fs::remove_file(&root).unwrap();
        fs::rename(&backup, &root).unwrap();
        let retry = saved_footer_label(&workspace, wide, "Retry");
        if use_mouse {
            click(&mut workspace, wide, retry);
        } else {
            press(&mut workspace, KeyCode::Char('r'));
        }
        let recovered = wait_until_screen_at(&mut workspace, wide.width, wide.height, |screen| {
            screen.contains("Search ar") && !screen.contains("Could not load saved papers")
        });
        assert!(!recovered.contains("Retry"), "{recovered}");

        let _ = workspace.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
        press(&mut workspace, KeyCode::Char('p'));
        assert!(workspace.handle_paste("chive".into()));
        assert!(render_at(&workspace, wide.width, wide.height).contains("Search archive"));
        assert_selected(&workspace, wide, "Archive atlas");
    }
}

#[test]
fn browse_controls_suspend_saved_search_and_restore_its_draft() {
    let profile = TestProfile::new();
    let wide = Rect::new(0, 0, 100, 24);
    let sidebar = Rect::new(0, 0, 24, wide.height);

    for use_mouse in [false, true] {
        let mut workspace = saved_dashboard(&profile, &["Atlas", "Binary stars"]);
        press(&mut workspace, KeyCode::Char('/'));
        assert!(workspace.handle_paste("Atla".into()));

        if use_mouse {
            let browse = label_in(&workspace, wide, sidebar, "Browse");
            click(&mut workspace, wide, browse);
        } else {
            let _ = workspace.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
        }
        let browsing = render_at(&workspace, wide.width, wide.height);
        assert!(browsing.contains("Subjects"), "{browsing}");

        press(&mut workspace, KeyCode::Esc);
        if use_mouse {
            assert_eq!(render_at(&workspace, wide.width, wide.height), browsing);
            let saved = label_in(&workspace, wide, sidebar, "Saved papers");
            click(&mut workspace, wide, saved);
        }
        press(&mut workspace, KeyCode::Char('s'));
        let resumed = render_at(&workspace, wide.width, wide.height);
        assert!(workspace.accepts_paste());
        assert!(
            resumed.contains("Search Atlas") && resumed.contains("1 of 2"),
            "{resumed}"
        );
        assert_selected(&workspace, wide, "2501.01234v1");
    }
}

#[test]
fn an_empty_library_starts_browse_without_fetching_or_leaving_on_escape() {
    for (width, height) in [(128, 28), (58, 18), (36, 7)] {
        let profile = TestProfile::new();
        let mut workspace = profile.workspace();

        let idle = wait_until_screen_at(&mut workspace, width, height, |screen| {
            screen.contains("Subjects") && screen.contains("Choose a subject or search papers")
        });
        assert!(idle.contains("Browse"), "{idle}");
        assert!(workspace.take_discovery_update().is_none());

        press(&mut workspace, KeyCode::Esc);
        assert_eq!(render_at(&workspace, width, height), idle);
        assert!(workspace.take_discovery_update().is_none());
    }
}

#[test]
fn a_failed_initial_load_stays_on_saved_papers_until_retry_succeeds() {
    let profile = TestProfile::new();
    let library = profile.library_dir();
    fs::write(&library, "unreadable directory").unwrap();
    let mut workspace = profile.workspace();
    let compact = Rect::new(0, 0, 55, 13);
    press(&mut workspace, KeyCode::Tab);
    let failed = wait_until_screen_at(&mut workspace, compact.width, compact.height, |screen| {
        screen.contains("Could not load saved papers") && screen.contains("Retry")
    });
    assert!(failed.contains("Saved papers"), "{failed}");
    assert!(!failed.contains("No saved papers"), "{failed}");
    assert!(!failed.contains("Browse"), "{failed}");
    assert!(workspace.take_discovery_update().is_none());

    press(&mut workspace, KeyCode::Enter);
    assert_eq!(render_at(&workspace, compact.width, compact.height), failed);

    fs::remove_file(&library).unwrap();
    fs::create_dir(&library).unwrap();
    let retry = dashboard_label(&workspace, compact, "Retry");
    click(&mut workspace, compact, retry);
    let browsing = wait_until_screen_at(&mut workspace, compact.width, compact.height, |screen| {
        screen.contains("Browse") && screen.contains("Choose a subject or search papers")
    });
    assert!(!browsing.contains("Retry"), "{browsing}");
    assert!(workspace.take_discovery_update().is_none());
}

#[test]
fn uncategorized_can_be_combined_with_search_and_cleared_from_the_empty_results() {
    let profile = TestProfile::new();
    let library = Library::new(profile.library_dir());
    let mut uncategorized = profile.paper("Unclassified archive", 1);
    uncategorized.categories.clear();
    library
        .save(uncategorized, ReadingPosition::default())
        .unwrap();

    let mut workspace = profile.workspace();
    press(&mut workspace, KeyCode::Tab);
    wait_for_screen(&mut workspace, "Unclassified archive");
    let compact = Rect::new(0, 0, 55, 13);
    press(&mut workspace, KeyCode::Char('f'));
    let subject = dashboard_label(&workspace, compact, "Uncategorized");
    click(&mut workspace, compact, subject);
    press(&mut workspace, KeyCode::Enter);
    press(&mut workspace, KeyCode::Char('/'));
    assert!(workspace.handle_paste("other title".into()));
    press(&mut workspace, KeyCode::Enter);

    let empty = render_at(&workspace, compact.width, compact.height);
    assert!(
        empty.contains("Uncategorized") && empty.contains("0 of 1"),
        "{empty}"
    );
    assert!(empty.contains("No matching saved papers"), "{empty}");
    let clear = dashboard_label(&workspace, compact, "Clear filters");
    click(&mut workspace, compact, clear);
    let cleared = render_at(&workspace, compact.width, compact.height);
    assert!(cleared.contains("Unclassified archive"), "{cleared}");
    assert!(!cleared.contains("0 of 1"), "{cleared}");
}

#[test]
fn removing_the_only_saved_edition_offers_browse_even_with_an_active_query() {
    let profile = TestProfile::new();
    let mut workspace = saved_dashboard(&profile, &["Fixture architecture"]);
    let screen = Rect::new(0, 0, 55, 13);
    press(&mut workspace, KeyCode::Char('/'));
    assert!(workspace.handle_paste("architecture".into()));
    press(&mut workspace, KeyCode::Enter);
    assert_selected(&workspace, screen, "Fixture architecture");

    for key in [KeyCode::Char('x'), KeyCode::Right, KeyCode::Enter] {
        press(&mut workspace, key);
    }
    let empty = wait_until_screen_at(&mut workspace, screen.width, screen.height, |screen| {
        !screen.contains("Fixture architecture") && !screen.contains("Remove from Library?")
    });
    assert!(empty.contains("No saved papers"), "{empty}");
    assert!(!empty.contains("Clear filters"), "{empty}");
    press(&mut workspace, KeyCode::Enter);
    assert!(render_at(&workspace, screen.width, screen.height).contains("Subjects"));
}

#[test]
fn an_empty_library_filter_does_not_close_an_unsaved_reader() {
    let profile = TestProfile::new();
    let mut workspace = profile.workspace();
    workspace.open(profile.paper("Unsaved paper", 1));
    wait_for_screen(&mut workspace, PAGE_ONE);

    let _ = workspace.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
    press(&mut workspace, KeyCode::Char('r'));
    press(&mut workspace, KeyCode::Char('f'));

    assert_eq!(
        workspace.active_document().unwrap().0.title,
        "Unsaved paper"
    );
}

#[test]
fn dashboard_reopens_the_saved_version_offline_with_page_and_scroll_position() {
    let profile = TestProfile::new();
    let first = profile.paper("Galaxy paper", 1);
    let mut workspace = profile.workspace();
    workspace.open(first.clone());
    wait_for_screen(&mut workspace, PAGE_ONE);

    press(&mut workspace, KeyCode::Char('s'));
    wait_for_screen(&mut workspace, "Bookmarked");

    let wide = render(&workspace);
    let marker = [" Bookmarked", "⚑ Bookmarked"]
        .into_iter()
        .find(|marker| wide.contains(marker))
        .expect("reader shows the Saved papers icon");

    let narrow = render_at(&workspace, 24, 12);
    assert!(narrow.contains("1/3  100% Bookmarked"), "{narrow}");

    let version = first.id.to_string();
    let compact = render_at(&workspace, 42, 12);
    let metadata = format!("1/3  100%  {version} {marker}");
    assert!(compact.contains(&metadata), "{compact}");

    let version_before_icon = (25..=54).any(|width| {
        let tight = render_at(&workspace, width, 12);
        let roomier = render_at(&workspace, width + 1, 12);

        tight.contains(&version)
            && tight.contains("Bookmarked")
            && !tight.contains(marker)
            && roomier.contains(&version)
            && roomier.contains(marker)
    });
    assert!(
        version_before_icon,
        "The paper version takes priority over the marker"
    );

    render(&workspace);
    press(&mut workspace, KeyCode::Char('s'));
    press(&mut workspace, KeyCode::Down);
    press(&mut workspace, KeyCode::Down);
    assert!(render(&workspace).contains(PAGE_ONE));
    workspace.record_pdf_presentation();
    press(&mut workspace, KeyCode::Esc);

    let dashboard = render(&workspace);
    assert!(dashboard.contains("astro.GA"));
    assert!(dashboard.contains("astro.CO"));
    assert_eq!(dashboard.matches("Galaxy paper").count(), 1);
    drop(workspace);

    let saved = Library::new(profile.library_dir()).load().unwrap();
    assert_eq!(saved.entries().len(), 1);
    let position = saved.position(&first.id).unwrap();
    assert_eq!(position.page, 1);
    assert_eq!(position.pdf_scroll_row, 2);
    assert!(position.pdf_scroll_page_rows > position.pdf_scroll_row);

    let mut restarted = profile.workspace();
    press(&mut restarted, KeyCode::Tab);
    wait_for_screen(&mut restarted, "Galaxy paper");
    press(&mut restarted, KeyCode::Enter);
    wait_for_screen(&mut restarted, PAGE_ONE);

    let (paper, _, restored) = restarted.active_document().unwrap();
    assert_eq!(paper.id, first.id);
    assert_eq!(restored, position);
}

#[test]
fn a_saved_refresh_reopens_at_the_other_sessions_latest_position() {
    let profile = TestProfile::new();
    let mut first = saved_dashboard(&profile, &["Atlas"]);
    let id = profile.paper("Atlas", 1).id;
    let library = Library::new(profile.library_dir());

    press(&mut first, KeyCode::Enter);
    wait_for_screen(&mut first, PAGE_ONE);
    first.record_pdf_presentation();
    press(&mut first, KeyCode::Right);
    wait_for_screen(&mut first, "Page 2 / 3");
    first.record_pdf_presentation();
    press(&mut first, KeyCode::Esc);
    wait_for_screen(&mut first, "Resume p. 2");
    assert_eq!(library.load().unwrap().position(&id).unwrap().page, 2);

    let mut second = profile.workspace();
    press(&mut second, KeyCode::Tab);
    wait_for_screen(&mut second, "Resume p. 2");
    press(&mut second, KeyCode::Enter);
    wait_for_screen(&mut second, "Page 2 / 3");
    press(&mut second, KeyCode::Right);
    wait_for_screen(&mut second, "Page 3 / 3");
    second.record_pdf_presentation();
    drop(second);
    let latest = library.load().unwrap().position(&id).unwrap();
    assert_eq!(latest.page, 3);

    let _ = first.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
    press(&mut first, KeyCode::Char('r'));
    press(&mut first, KeyCode::Enter);
    wait_for_screen(&mut first, "Resume p. 3");
    press(&mut first, KeyCode::Enter);
    wait_for_screen(&mut first, "Page 3 / 3");
    assert_eq!(first.active_document().unwrap().2, latest);
}

#[test]
fn refresh_and_resize_do_not_save_without_reader_movement() {
    let profile = TestProfile::new();
    let mut workspace = saved_dashboard(&profile, &["Atlas"]);
    let id = profile.paper("Atlas", 1).id;
    let library = Library::new(profile.library_dir());
    let wide = Rect::new(0, 0, 160, 44);
    let malformed = profile.library_dir().join("broken.json");
    fs::write(&malformed, "{").unwrap();

    let _ = workspace.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
    press(&mut workspace, KeyCode::Char('r'));
    press(&mut workspace, KeyCode::Enter);
    wait_until_screen_at(&mut workspace, wide.width, wide.height, |screen| {
        screen.contains("Enter  Open") && screen.contains("Unreadable saved records")
    });

    press(&mut workspace, KeyCode::Enter);
    wait_until_screen_at(&mut workspace, wide.width, wide.height, |screen| {
        screen.contains(PAGE_ONE)
    });
    workspace.record_pdf_presentation();
    press(&mut workspace, KeyCode::Right);
    wait_until_screen_at(&mut workspace, wide.width, wide.height, |screen| {
        screen.contains("Page 2 / 3")
    });
    workspace.record_pdf_presentation();

    // Reopen from Saved once to wait for the local write's acknowledgement.
    press(&mut workspace, KeyCode::Esc);
    wait_until_screen_at(&mut workspace, wide.width, wide.height, |screen| {
        screen.contains("Resume p. 2")
    });
    press(&mut workspace, KeyCode::Enter);
    wait_until_screen_at(&mut workspace, wide.width, wide.height, |screen| {
        screen.contains("Page 2 / 3")
    });
    workspace.record_pdf_presentation();

    let latest = ReadingPosition {
        page: 3,
        ..ReadingPosition::default()
    };
    library.update_position(&id, latest).unwrap();

    let _ = workspace.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
    press(&mut workspace, KeyCode::Char('r'));
    assert!(render_at(&workspace, wide.width, wide.height).contains("Retry"));
    press(&mut workspace, KeyCode::Char('r'));
    wait_until_screen_at(&mut workspace, wide.width, wide.height, |screen| {
        screen.contains("Page 2 / 3") && screen.contains("Retry")
    });
    workspace.record_pdf_presentation();

    let compact = Rect::new(0, 0, 110, 32);
    render_at(&workspace, compact.width, compact.height);
    let deadline = Instant::now() + WAIT_FOR_WORKER;
    while workspace.pdf_graphics_pending() {
        assert!(Instant::now() < deadline, "The resized PDF did not finish");
        thread::sleep(POLL_INTERVAL);
        workspace.poll();
        render_at(&workspace, compact.width, compact.height);
    }
    workspace.record_pdf_presentation();
    drop(workspace);

    assert_eq!(library.load().unwrap().position(&id), Some(latest));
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
    assert!(compact.contains("Bookmark"), "{compact}");

    let narrow = render_at(&workspace, 20, 12);
    assert!(narrow.contains("Galaxy paper"), "{narrow}");
    assert!(narrow.contains("2/3  100%"), "{narrow}");
    assert!(narrow.contains("Bookmark"), "{narrow}");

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
    press(&mut workspace, KeyCode::Tab);
    wait_for_screen(&mut workspace, "astro.GA");

    let first = render_at(&workspace, 40, 12);
    assert!(first.contains("2501.01234v1"), "{first}");
    press(&mut workspace, KeyCode::Down);
    let second = render_at(&workspace, 40, 12);
    assert!(second.contains("2501.01234v2"), "{second}");
}

#[test]
fn dashboard_lists_each_version_once_and_filters_cross_listed_categories() {
    let profile = TestProfile::new();
    let library = Library::new(profile.library_dir());
    let atlas = profile.paper("Atlas of nearby galaxies", 1);
    for _ in 0..2 {
        library
            .save(atlas.clone(), ReadingPosition::default())
            .unwrap();
    }
    let mut second = profile.paper("Binary stars", 2);
    second.categories = vec!["astro-ph.CO".into()];
    library.save(second, ReadingPosition::default()).unwrap();

    let mut workspace = profile.workspace();
    let wide = Rect::new(0, 0, 112, 24);
    let until = Instant::now() + WAIT_FOR_WORKER;
    loop {
        workspace.poll();
        if render_at(&workspace, wide.width, wide.height).contains("Atlas of nearby galaxies") {
            break;
        }
        assert!(Instant::now() < until);
        thread::sleep(POLL_INTERVAL);
    }

    let full = render_at(&workspace, wide.width, wide.height);
    assert_eq!(
        full.matches("Atlas of nearby galaxies").count(),
        1,
        "{full}"
    );
    assert_eq!(full.matches("Binary stars").count(), 1, "{full}");

    let filter = dashboard_label(&workspace, wide, "All subjects ▾");
    click(&mut workspace, wide, filter);
    let topic = dashboard_label(&workspace, wide, "Astrophysics of Galaxies");
    click(&mut workspace, wide, topic);
    press(&mut workspace, KeyCode::Enter);
    let filtered = render_at(&workspace, wide.width, wide.height);
    assert_eq!(filtered.matches("Atlas of nearby galaxies").count(), 1);
    assert!(!filtered.contains("Binary stars"));

    let all = dashboard_label(&workspace, wide, "Clear");
    click(&mut workspace, wide, all);
    assert!(render_at(&workspace, wide.width, wide.height).contains("Binary stars"));
}

#[test]
fn dashboard_refreshes_a_warm_thumbnail_after_the_local_pdf_is_replaced() {
    let profile = TestProfile::new();
    let mut workspace = saved_dashboard(&profile, &["Atlas"]);
    let original = wait_for_thumbnail(&mut workspace, &thumbnail_path(&profile, PDF), None);

    let pdf = profile.cache_dir().join("2501.01234v1.pdf");
    let replacement = include_bytes!("../fixtures/graphics-pages.pdf");
    fs::write(&pdf, replacement).unwrap();

    let updated = wait_for_thumbnail(
        &mut workspace,
        &thumbnail_path(&profile, replacement),
        Some(&original),
    );
    assert_ne!(original, updated);
}

#[test]
fn dashboard_disregards_an_older_cover_after_restarting_with_a_replaced_pdf() {
    let profile = TestProfile::new();
    let replacement = profile.cache_dir().join("replacement.pdf");
    let contents = include_bytes!("../fixtures/graphics-pages.pdf");
    fs::write(&replacement, contents).unwrap();
    fs::File::open(&replacement)
        .unwrap()
        .set_modified(std::time::SystemTime::UNIX_EPOCH)
        .unwrap();

    let mut workspace = saved_dashboard(&profile, &["Atlas"]);
    let original = wait_for_thumbnail(&mut workspace, &thumbnail_path(&profile, PDF), None);
    drop(workspace);

    let pdf = profile.cache_dir().join("2501.01234v1.pdf");
    fs::rename(replacement, pdf).unwrap();
    let mut restarted = profile.workspace();
    press(&mut restarted, KeyCode::Tab);

    let updated = wait_for_thumbnail(
        &mut restarted,
        &thumbnail_path(&profile, contents),
        Some(&original),
    );
    assert_ne!(original, updated);
}

fn thumbnail_path(profile: &TestProfile, pdf: &[u8]) -> std::path::PathBuf {
    let filename = format!("2501.01234v1-{}.png", pdf.len());
    profile.cache_dir().join("thumbnails").join(filename)
}

fn wait_for_thumbnail(
    workspace: &mut Workspace,
    path: &std::path::Path,
    previous: Option<&[u8]>,
) -> Vec<u8> {
    let deadline = Instant::now() + WAIT_FOR_WORKER;
    loop {
        workspace.poll();
        let _ = render_at(workspace, 112, 24);

        if let Ok(image) = fs::read(path)
            && previous != Some(image.as_slice())
        {
            return image;
        }
        assert!(
            Instant::now() < deadline,
            "Thumbnail did not update at {path:?}"
        );
        thread::sleep(POLL_INTERVAL);
    }
}

#[test]
fn saved_paper_math_survives_offline_reopen_and_removal_preview() {
    let profile = TestProfile::new();
    let title = r"Bounds for $x_1$";
    let rendered_title = "Bounds for x₁";
    let mut workspace = saved_dashboard(&profile, &[title]);
    let wide = Rect::new(0, 0, 132, 42);
    press(&mut workspace, KeyCode::Char('f'));
    let category = dashboard_label(&workspace, wide, "Astrophysics of Galaxies");
    click(&mut workspace, wide, category);
    press(&mut workspace, KeyCode::Enter);

    let dashboard = render_at(&workspace, wide.width, wide.height);
    assert!(
        dashboard.contains("Astrophysics of Galaxies"),
        "{dashboard}"
    );
    assert!(dashboard.contains(rendered_title), "{dashboard}");
    assert!(!dashboard.contains(title), "{dashboard}");

    let saved_row = dashboard_label(&workspace, wide, rendered_title);
    click(&mut workspace, wide, saved_row);
    press(&mut workspace, KeyCode::Char('x'));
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
    let second = dashboard_label(&workspace, screen, "Binary stars");

    click(&mut workspace, screen, second);
    assert_selected(&workspace, screen, "Binary stars");

    let heading = dashboard_label(&workspace, screen, "Saved papers");
    let blank = Position::new(second.x, screen.bottom() / 2);
    let chat = Position::new(screen.right() - 2, second.y);

    for point in [heading, blank, chat] {
        click(&mut workspace, screen, point);
        assert_selected(&workspace, screen, "Binary stars");
    }

    // Clicking the list title restores paper focus and preserves the selection.
    let title = dashboard_label(&workspace, screen, "Saved papers");
    click(&mut workspace, screen, title);
    press(&mut workspace, KeyCode::Enter);
    wait_for_screen(&mut workspace, PAGE_ONE);
    assert_eq!(workspace.active_document().unwrap().0.title, "Binary stars");
}

#[test]
fn resized_dashboard_click_uses_the_scrolled_paper_rows() {
    let profile = TestProfile::new();
    let mut workspace = saved_dashboard(
        &profile,
        &["Atlas", "Binary stars", "Comet", "Distant stars"],
    );
    let wide = Rect::new(0, 0, 132, 42);
    let first = dashboard_label(&workspace, wide, "Comet");

    press(&mut workspace, KeyCode::End);
    let compact = Rect::new(0, 0, 34, 13);
    let scrolled = render_at(&workspace, compact.width, compact.height);
    assert!(!scrolled.contains("Atlas"), "{scrolled}");
    assert_selected(&workspace, compact, "Distant stars");

    let last = dashboard_label(&workspace, compact, "Distant stars");
    let mut rendered = scrolled;
    while !rendered.contains("Comet") {
        mouse(&mut workspace, compact, last, MouseEventKind::ScrollUp);
        let next = render_at(&workspace, compact.width, compact.height);
        assert_ne!(next, rendered, "Reached the top without revealing Comet");
        rendered = next;
    }
    let visible = dashboard_label(&workspace, compact, "Comet");
    assert_ne!(visible, first);
    click(&mut workspace, compact, visible);
    assert_selected(&workspace, wide, "Comet");
}

#[test]
fn dashboard_scrollbar_drag_and_wheel_use_the_drawn_viewport() {
    let profile = TestProfile::new();
    let titles = [
        "Atlas",
        "Binary stars",
        "Comet",
        "Distant stars",
        "Earth",
        "Flares",
    ];
    let mut workspace = saved_dashboard(&profile, &titles);
    let wide = Rect::new(0, 0, 112, 24);
    let thumb = dashboard_label(&workspace, wide, "▐");
    click(&mut workspace, wide, thumb);
    assert_selected(&workspace, wide, "Atlas");

    let bottom = Position::new(thumb.x, wide.height - 2);
    mouse(
        &mut workspace,
        wide,
        bottom,
        MouseEventKind::Drag(MouseButton::Left),
    );
    let end = render_at(&workspace, wide.width, wide.height);
    assert!(!end.contains("Comet"), "{end}");
    assert!(end.contains("Flares"), "{end}");
    assert_selected(&workspace, wide, "Earth");

    mouse(
        &mut workspace,
        wide,
        bottom,
        MouseEventKind::Up(MouseButton::Left),
    );
    let paper = dashboard_label(&workspace, wide, "Earth");
    mouse(&mut workspace, wide, paper, MouseEventKind::ScrollUp);
    assert_selected(&workspace, wide, "Earth");
    press(&mut workspace, KeyCode::Char('k'));
    assert_selected(&workspace, wide, "Distant stars");
}

#[test]
fn following_scrollbar_accepts_track_click_drag_wheel_and_resize() {
    let profile = TestProfile::new();
    let taxonomy = didakt::taxonomy::Taxonomy::official();
    let subjects = taxonomy
        .nodes()
        .iter()
        .filter(|node| node.kind == didakt::taxonomy::Kind::Subject && node.code.starts_with("cs."))
        .map(|node| node.code)
        .collect::<Vec<_>>();
    profile.star_subjects(&subjects);
    let mut workspace = profile.workspace();

    let wide = Rect::new(0, 0, 112, 24);
    let sidebar = Rect::new(0, 0, 24, 23);
    let branch = label_in(&workspace, wide, sidebar, "Following");
    click(&mut workspace, wide, branch);
    let thumb = navigation_thumb(&workspace, wide, sidebar);
    press(&mut workspace, KeyCode::Tab);
    assert_eq!(navigation_thumb(&workspace, wide, sidebar), thumb);

    let bottom = Position::new(thumb.x, sidebar.bottom() - 2);
    click(&mut workspace, wide, bottom);
    let end = render_at(&workspace, wide.width, wide.height);
    assert!(!end.contains("Artificial"), "{end}");

    let thumb = navigation_thumb(&workspace, wide, sidebar);
    click(&mut workspace, wide, thumb);
    let taller = Rect::new(0, 0, 112, 30);
    let _ = render_at(&workspace, taller.width, taller.height);
    let top = Position::new(thumb.x, 0);
    mouse(
        &mut workspace,
        taller,
        top,
        MouseEventKind::Drag(MouseButton::Left),
    );
    mouse(
        &mut workspace,
        taller,
        top,
        MouseEventKind::Up(MouseButton::Left),
    );
    let artificial = label_in(&workspace, taller, sidebar, "Artificial");

    for _ in 0..18 {
        mouse(
            &mut workspace,
            taller,
            artificial,
            MouseEventKind::ScrollDown,
        );
    }
    let scrolled = render_at(&workspace, taller.width, taller.height);
    assert!(!scrolled.contains("Artificial"), "{scrolled}");
    assert!(workspace.take_discovery_update().is_none());

    for _ in 0..18 {
        mouse(&mut workspace, taller, artificial, MouseEventKind::ScrollUp);
    }
    let visible = label_in(&workspace, taller, sidebar, "Artificial");
    click(&mut workspace, taller, visible);
    let query = workspace.take_discovery_update().unwrap().query.unwrap();
    assert_eq!(
        Search::new(&query).unwrap().parameters()[0],
        ("search_query", "cat:cs.AI".to_owned())
    );
}

fn navigation_thumb(workspace: &Workspace, screen: Rect, sidebar: Rect) -> Position {
    const THUMB_FOREGROUND: Color = Color::Rgb(108, 112, 134);

    let mut terminal = Terminal::new(TestBackend::new(screen.width, screen.height)).unwrap();
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    let buffer = terminal.backend().buffer();

    sidebar
        .positions()
        .find(|&point| {
            let cell = &buffer[point];
            cell.symbol() == "▕" && cell.fg == THUMB_FOREGROUND
        })
        .expect("Library uses the thin Herdr navigation thumb")
}

#[test]
fn opening_a_dialog_during_a_scrollbar_drag_releases_the_dashboard() {
    let profile = TestProfile::new();
    let titles = [
        "Atlas",
        "Binary stars",
        "Comet",
        "Distant stars",
        "Earth",
        "Flares",
    ];
    let mut workspace = saved_dashboard(&profile, &titles);
    let wide = Rect::new(0, 0, 112, 24);
    let thumb = dashboard_label(&workspace, wide, "▐");
    click(&mut workspace, wide, thumb);

    let _ = workspace.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
    let bottom = Position::new(thumb.x, wide.height - 2);
    mouse(
        &mut workspace,
        wide,
        bottom,
        MouseEventKind::Up(MouseButton::Left),
    );
    press(&mut workspace, KeyCode::Esc);

    let sidebar = Rect::new(0, 0, 24, wide.height - 1);
    let projects = label_in(&workspace, wide, sidebar, "PROJECTS");
    let sidebar_blank = Position::new(projects.x, projects.y + 1);
    click(&mut workspace, wide, sidebar_blank);
    mouse(
        &mut workspace,
        wide,
        bottom,
        MouseEventKind::Drag(MouseButton::Left),
    );
    assert_selected(&workspace, wide, "Atlas");
}

#[test]
fn saved_and_reading_queue_headings_share_the_pane_style() {
    let profile = TestProfile::new();
    let mut workspace = saved_dashboard(&profile, &["Atlas"]);
    let screen = Rect::new(0, 0, 120, 26);
    let saved = dashboard_label(&workspace, screen, "Saved papers");
    let search = dashboard_label(&workspace, screen, "Search");
    let mut terminal = Terminal::new(TestBackend::new(screen.width, screen.height)).unwrap();
    terminal.draw(|frame| workspace.draw(frame)).unwrap();

    let buffer = terminal.backend().buffer();
    let saved_color = buffer[saved].fg;
    assert_eq!(search.y, saved.y);
    assert_eq!(buffer[Position::new(saved.x, saved.y + 1)].symbol(), " ");

    let sidebar = Rect::new(0, 0, 24, screen.height);
    let queue = label_in(&workspace, screen, sidebar, "Reading queue");
    click(&mut workspace, screen, queue);
    let paper_pane = Rect::new(
        sidebar.width,
        0,
        screen.width - sidebar.width,
        screen.height,
    );
    let queue = label_in(&workspace, screen, paper_pane, "Reading queue");
    terminal.draw(|frame| workspace.draw(frame)).unwrap();

    assert_eq!(saved, queue);
    assert_eq!(saved_color, terminal.backend().buffer()[queue].fg);
}

#[test]
fn blank_library_note_hides_the_cached_excerpt_for_that_edition() {
    let profile = TestProfile::new();
    let store =
        didakt::paper_notes::PaperNotes::with_profile(&profile.library_dir(), &profile.cache_dir());

    let paper = profile.paper("Field survey", 1);
    let path = store.path(&paper.id).unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, "  \n").unwrap();

    let cached = profile.cache_dir().join(format!("{}.notes.md", paper.id));
    fs::write(cached, "Older copy").unwrap();
    assert!(!store.ids().unwrap().contains(&paper.id));
}

#[test]
fn compact_saved_cards_show_zero_progress_alongside_the_edition_and_note() {
    let profile = TestProfile::new();
    let paper = profile.paper("Field survey", 1);
    let id = paper.id.clone();
    let position = ReadingPosition {
        page: 2,
        ..ReadingPosition::default()
    };
    Library::new(profile.library_dir())
        .save(paper, position)
        .unwrap();

    let note = profile.cache_dir().join(format!("{id}.notes.md"));
    fs::write(note, "Compare estimates").unwrap();
    let mut workspace = profile.workspace();
    press(&mut workspace, KeyCode::Tab);
    wait_for_screen(&mut workspace, " Notes");

    for columns in [30, 34, 42] {
        let narrow = render_at(&workspace, columns, 12);
        assert!(narrow.contains("2501.01234v1"), "{narrow}");
        assert!(narrow.contains("━   0%"), "{narrow}");

        let mut rows = narrow.lines();
        let notes = rows.find(|row| row.contains("Notes  2 words")).unwrap();
        let progress = rows.next().unwrap();
        assert!(progress.contains("0%"), "{narrow}");
        assert_eq!(
            progress.find('━'),
            notes.find('').or_else(|| notes.find('▤'))
        );
    }
}

#[test]
fn saved_cards_show_note_word_count_above_completion() {
    use didakt::workspace::research::{QueueCommand, ResearchStore};

    let profile = TestProfile::new();
    let paper = profile.paper("Field survey", 1);
    let id = paper.id.clone();
    let position = ReadingPosition {
        page: 2,
        ..ReadingPosition::default()
    };
    Library::new(profile.library_dir())
        .save(paper, position)
        .unwrap();

    let research = ResearchStore::new(profile.library_dir());
    research
        .apply_queue(QueueCommand::Add {
            id: id.clone(),
            queued_at: OffsetDateTime::UNIX_EPOCH,
            opened_at: None,
        })
        .unwrap();
    research
        .apply_queue(QueueCommand::Finish(id.clone()))
        .unwrap();

    let note = profile.cache_dir().join(format!("{id}.notes.md"));
    fs::write(note, "\n> Compare estimates\nSecond line").unwrap();
    let mut workspace = profile.workspace();
    press(&mut workspace, KeyCode::Tab);
    wait_until_screen(&mut workspace, |screen| {
        screen.contains(" Notes") && screen.contains("Finished")
    });

    let area = Rect::new(0, 0, 120, 28);
    let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    let buffer = terminal.backend().buffer();
    let finished = dashboard_label(&workspace, area, "✓ Finished");
    assert_eq!(buffer[finished].fg, theme::READING_FILL);
    assert!(!render(&workspace).contains("Last read"));

    let note = dashboard_label(&workspace, area, "Notes  4 words");
    assert_eq!(note.y + 1, finished.y);
    assert_eq!(note.x, finished.x + 2);
    assert_eq!(buffer[note].fg, theme::METADATA);
    assert!(!render(&workspace).contains("Compare estimates"));
    assert!(!render(&workspace).contains("Second line"));
}

#[test]
fn dashboard_insets_card_text_and_draws_the_selection_rail_at_full_height() {
    let profile = TestProfile::new();
    let workspace = saved_dashboard(&profile, &["Atlas", "Binary stars"]);
    let wide = Rect::new(0, 0, 112, 24);
    let first_title = dashboard_label(&workspace, wide, "Atlas");
    let second_title = dashboard_label(&workspace, wide, "Binary stars");
    let rail = dashboard_label(&workspace, wide, "▌");
    let mut terminal = Terminal::new(TestBackend::new(wide.width, wide.height)).unwrap();
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    let buffer = terminal.backend().buffer();

    assert_eq!(first_title.y, rail.y + 1);
    assert_eq!(second_title.x, first_title.x);
    let author = dashboard_label(&workspace, wide, "Fixture Author");
    let published = dashboard_label(&workspace, wide, "1970-01-01");
    assert_eq!(author, Position::new(first_title.x, first_title.y + 1));
    assert_eq!(published.y, author.y);

    let edition = dashboard_label(&workspace, wide, "arXiv 2501.01234v1");
    assert_eq!(edition.y, author.y);
    assert!(author.x < edition.x && edition.x < published.x);
    assert_eq!(buffer[edition].fg, theme::MUTED);
    assert_eq!(buffer[author].fg, didakt::theme::LAVENDER);
    assert_eq!(buffer[published].fg, didakt::theme::METADATA);

    for y in rail.y..second_title.y - 1 {
        let cell = &buffer[Position::new(rail.x, y)];
        assert_eq!(cell.symbol(), "▌");
        assert_eq!(cell.fg, didakt::theme::ACCENT);
        assert_eq!(cell.bg, didakt::theme::SELECTION);
    }
    assert_eq!(buffer[Position::new(rail.x, second_title.y)].symbol(), " ");
    let rendered = render_at(&workspace, wide.width, wide.height);
    assert!(rendered.contains("astro.GA  |  astro.CO"), "{rendered}");
}

#[test]
fn paper_dates_keep_one_blank_cell_inside_selection_and_hover() {
    let date = "1970-01-01";

    // Keep the first card visible when selection moves to the second.
    for (width, height) in [(120, 28), (58, 24)] {
        let profile = TestProfile::new();
        let mut workspace = saved_dashboard(&profile, &["Atlas", "Binary stars", "Cosmos"]);
        let screen = Rect::new(0, 0, width, height);
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();

        let published = dashboard_label(&workspace, screen, date);
        let padding = Position::new(published.x + date.len() as u16, published.y);
        let outside = Position::new(padding.x + 1, padding.y);

        terminal.draw(|frame| workspace.draw(frame)).unwrap();
        let selected = terminal.backend().buffer();
        assert_eq!(selected[padding].symbol(), " ");
        assert_eq!(selected[padding].bg, theme::SELECTION);
        assert_ne!(selected[outside].bg, theme::SELECTION);

        press(&mut workspace, KeyCode::Down);
        assert_eq!(dashboard_label(&workspace, screen, date), published);

        mouse(&mut workspace, screen, padding, MouseEventKind::Moved);
        assert_eq!(dashboard_label(&workspace, screen, date), published);

        terminal.draw(|frame| workspace.draw(frame)).unwrap();
        let hovered = terminal.backend().buffer();
        assert_eq!(hovered[padding].symbol(), " ");
        assert_eq!(hovered[padding].bg, hovered[published].bg);
        assert_ne!(hovered[padding].bg, hovered[outside].bg);
        assert_ne!(hovered[padding].bg, theme::SELECTION);
    }
}

#[test]
fn dashboard_keeps_the_first_paper_actionable_in_short_terminals() {
    let profile = TestProfile::new();
    let mut workspace = saved_dashboard(&profile, &["Atlas", "Binary stars"]);

    for height in [4, 7, 12] {
        let compact = Rect::new(0, 0, 44, height);
        let title = dashboard_label(&workspace, compact, "Atlas");
        click(&mut workspace, compact, title);
        assert_selected(&workspace, compact, "Atlas");

        press(&mut workspace, KeyCode::Down);
        assert_selected(&workspace, compact, "Binary stars");
        press(&mut workspace, KeyCode::Up);
    }
}

#[test]
fn library_navigation_uses_equal_icon_space_for_sidebar_labels() {
    let profile = TestProfile::new();
    profile.star_subjects(&["astro-ph.GA"]);
    let workspace = saved_dashboard(&profile, &["Atlas"]);
    let screen = Rect::new(0, 0, 112, 24);
    let sidebar = Rect::new(0, 0, 24, 23);
    let mut terminal = Terminal::new(TestBackend::new(screen.width, screen.height)).unwrap();
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    let buffer = terminal.backend().buffer();

    let saved_title = label_in(&workspace, screen, sidebar, "Saved papers");
    let icon_column = saved_title.x - 3;

    for (label, icons) in [
        ("Saved papers", ["⚑", ""]),
        ("Reading queue", ["≡", ""]),
        ("Browse", ["⚲", ""]),
        ("What's new", ["✦", ""]),
        ("Following", ["◉", "󰈈"]),
        ("Manage projects", ["⚒", ""]),
    ] {
        let label_point = label_in(&workspace, screen, sidebar, label);
        let icon = buffer[(icon_column, label_point.y)].symbol();
        assert!(icons.contains(&icon), "Unexpected {label} icon {icon:?}");
        assert_eq!(ratatui::text::Span::raw(icon).width(), 1);

        assert_eq!(label_point.x, icon_column + 3);
        for column in icon_column + 1..label_point.x {
            assert_eq!(buffer[(column, label_point.y)].symbol(), " ");
        }
    }
}

#[test]
fn cross_listed_subjects_keep_names_and_click_targets_in_a_compact_library() {
    let profile = TestProfile::new();
    let mut paper = profile.paper("Cross-listed paper", 1);
    paper.categories = vec![
        "cs.CE".into(),
        "cs.LG".into(),
        "stat.ML".into(),
        "future.XY".into(),
    ];

    let library = Library::new(profile.library_dir());
    library.save(paper, ReadingPosition::default()).unwrap();
    let mut workspace = profile.workspace();
    press(&mut workspace, KeyCode::Tab);
    wait_for_screen(&mut workspace, "Cross-listed paper");
    press(&mut workspace, KeyCode::Char('f'));
    let wide = render_at(&workspace, 200, 28);
    assert!(
        wide.contains("Computational Engineering, Finance, and Science"),
        "{wide}"
    );
    assert!(
        wide.contains("Machine Learning (Computer Science)"),
        "{wide}"
    );
    assert!(wide.contains("Machine Learning (Statistics)"), "{wide}");
    assert!(wide.contains("future.XY"), "{wide}");
    assert!(!wide.contains("cs.CE"), "{wide}");

    let compact = Rect::new(0, 0, 36, 18);
    let start = label_in(&workspace, compact, compact, "Computational Engineering,");
    let continuation = label_in(&workspace, compact, compact, "Finance, and Science");
    assert_eq!(continuation.x, start.x);
    assert!(continuation.y > start.y);
    click(&mut workspace, compact, continuation);
    let checked = render_at(&workspace, compact.width, compact.height);
    assert!(
        checked.contains("[x] Computational Engineering,"),
        "{checked}"
    );
    press(&mut workspace, KeyCode::Enter);

    let filtered = render_at(&workspace, compact.width, compact.height);
    assert!(filtered.contains("f  cs.CE"), "{filtered}");
    assert_eq!(
        filtered.matches("Cross-listed paper").count(),
        1,
        "{filtered}"
    );
    assert_eq!(
        library.load().unwrap().entries()[0].paper.categories,
        ["cs.CE", "cs.LG", "stat.ML", "future.XY"]
    );
}

#[test]
fn sidebar_group_headings_and_gaps_do_not_activate_destinations() {
    let profile = TestProfile::new();
    for (width, height) in [(112, 24), (48, 22)] {
        let mut workspace = saved_dashboard(&profile, &["Atlas"]);
        press(&mut workspace, KeyCode::Tab);

        let screen = Rect::new(0, 0, width, height);
        let sidebar = Rect::new(0, 0, 24, height - 1);
        let library = label_in(&workspace, screen, sidebar, "LIBRARY");
        let saved = label_in(&workspace, screen, sidebar, "Saved papers");
        let discover = label_in(&workspace, screen, sidebar, "DISCOVER");
        let browse = label_in(&workspace, screen, sidebar, "Browse");
        let inbox = label_in(&workspace, screen, sidebar, "What's new");

        assert_eq!(saved.y, library.y + 2);
        assert_eq!(browse.y, discover.y + 2);
        assert_eq!(inbox.y, browse.y + 2);
        assert!(discover.y > saved.y + 1);
        let menu = render_at(&workspace, width, height);
        assert!(!menu.contains("Following"), "{menu}");

        for point in [discover, Position::new(browse.x, browse.y - 1)] {
            click(&mut workspace, screen, point);
            assert_eq!(render_at(&workspace, width, height), menu);
        }

        click(
            &mut workspace,
            screen,
            Position::new(browse.x, browse.y + 1),
        );
        assert!(render_at(&workspace, width, height).contains("Loading papers"));
    }
}

#[test]
fn short_sidebar_expansion_leaves_room_for_the_first_subject() {
    let profile = TestProfile::new();
    profile.star_subjects(&["astro-ph.GA"]);
    for (width, height) in [(48, 16), (12, 16), (12, 17)] {
        let mut workspace = saved_dashboard(&profile, &["Atlas"]);
        press(&mut workspace, KeyCode::Tab);

        let screen = Rect::new(0, 0, width, height);
        let (saved, following, subject) = if width == 12 {
            let narrow = render_at(&workspace, width, height);
            let eye = if narrow.contains("󰈈") {
                "󰈈"
            } else {
                "◉"
            };
            let saved = if narrow.contains("") { "" } else { "⚑" };
            (saved, eye, "└─")
        } else {
            ("Saved", "Following", "astro-ph.GA")
        };
        let following = label_in(&workspace, screen, screen, following);
        click(&mut workspace, screen, following);

        let visible = render_at(&workspace, width, screen.height);
        assert!(visible.contains(saved), "{visible}");
        let first_subject = label_in(&workspace, screen, screen, subject);
        click(&mut workspace, screen, first_subject);

        let query = workspace.take_discovery_update().unwrap().query.unwrap();
        assert_eq!(
            Search::new(&query).unwrap().parameters()[0],
            ("search_query", "cat:astro-ph.GA".to_owned())
        );
    }
}

#[test]
fn short_library_scrolls_complete_destinations_at_mixed_row_heights() {
    let profile = TestProfile::new();
    profile.star_subjects(&["astro-ph.GA"]);
    let mut workspace = saved_dashboard(&profile, &["Atlas"]);
    let screen = Rect::new(0, 0, 48, 4);
    press(&mut workspace, KeyCode::Tab);

    let menu = render_at(&workspace, screen.width, screen.height);
    assert!(menu.contains("Saved") && menu.contains("1 paper"), "{menu}");

    press(&mut workspace, KeyCode::Char('j'));
    let queue = render_at(&workspace, screen.width, screen.height);
    assert!(
        queue.contains("Reading queue") && queue.contains("0 to read"),
        "{queue}"
    );

    press(&mut workspace, KeyCode::Char('j'));
    let notes = render_at(&workspace, screen.width, screen.height);
    assert!(notes.contains("All notes"), "{notes}");

    press(&mut workspace, KeyCode::Char('j'));
    let browse = render_at(&workspace, screen.width, screen.height);
    assert!(
        browse.contains("Browse") && !browse.contains("Topics"),
        "{browse}"
    );
    press(&mut workspace, KeyCode::Enter);
    assert!(render_at(&workspace, screen.width, screen.height).contains("Loading papers"));

    let _ = workspace.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
    press(&mut workspace, KeyCode::Char('r'));
    press(&mut workspace, KeyCode::Down);
    press(&mut workspace, KeyCode::Enter);
    assert!(render_at(&workspace, screen.width, screen.height).contains("What's new"));

    let _ = workspace.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
    press(&mut workspace, KeyCode::Char('r'));
    press(&mut workspace, KeyCode::Down);
    press(&mut workspace, KeyCode::Right);
    press(&mut workspace, KeyCode::Down);
    let expanded = render_at(&workspace, screen.width, screen.height);
    assert!(expanded.contains("astro-ph.GA"), "{expanded}");
}

#[test]
fn resized_sidebar_shows_the_complete_following_label() {
    let profile = TestProfile::new();
    profile.star_subjects(&["astro-ph.GA"]);
    let mut workspace = saved_dashboard(&profile, &["Atlas"]);
    let screen = Rect::new(0, 0, 112, 24);
    let initial_divider = Position::new(24, 8);
    let narrow_divider = Position::new(15, initial_divider.y);
    let _ = render_at(&workspace, screen.width, screen.height);

    click(&mut workspace, screen, initial_divider);
    mouse(
        &mut workspace,
        screen,
        narrow_divider,
        MouseEventKind::Drag(MouseButton::Left),
    );
    mouse(
        &mut workspace,
        screen,
        narrow_divider,
        MouseEventKind::Up(MouseButton::Left),
    );

    let sidebar = Rect::new(0, 0, narrow_divider.x, screen.height - 1);
    let category = label_in(&workspace, screen, sidebar, "Following");
    click(&mut workspace, screen, category);
    assert!(render_at(&workspace, screen.width, screen.height).contains("Astro…"));
}

#[test]
fn dashboard_click_tracks_multiline_titles_and_card_edges() {
    let profile = TestProfile::new();
    let mut workspace = saved_dashboard(&profile, &["Atlas", "Binary stars\nin motion", "Comet"]);
    let wide = Rect::new(0, 0, 132, 42);
    let continuation = dashboard_label(&workspace, wide, "in motion");
    click(&mut workspace, wide, continuation);
    assert_selected(&workspace, wide, "Binary stars");

    let third = dashboard_label(&workspace, wide, "Comet");
    click(&mut workspace, wide, Position::new(third.x, third.y - 1));
    assert_selected(&workspace, wide, "Comet");
}

#[test]
fn compact_dashboard_keeps_the_selected_entry_visible_with_arrow_keys() {
    let profile = TestProfile::new();
    let mut workspace = saved_dashboard(&profile, &["Atlas", "Binary stars"]);
    let screen = Rect::new(0, 0, 44, 12);
    assert_selected(&workspace, screen, "Atlas");

    press(&mut workspace, KeyCode::Down);
    assert_selected(&workspace, screen, "Binary stars");
}

#[test]
fn compact_library_removal_shows_complete_keyboard_actions() {
    let profile = TestProfile::new();
    let mut workspace = saved_dashboard(&profile, &["Atlas"]);

    press(&mut workspace, KeyCode::Delete);
    assert!(!render_at(&workspace, 44, 12).contains("Remove from Library?"));

    let wide = Rect::new(0, 0, 120, 24);
    let remove = saved_footer_label(&workspace, wide, "x  Remove");
    click(&mut workspace, wide, remove);

    let narrow = render_at(&workspace, 37, 13);
    assert!(narrow.contains("chat are"), "{narrow}");
    assert!(narrow.contains("kept."), "{narrow}");

    press(&mut workspace, KeyCode::Tab);
    let short = render_at(&workspace, 76, 10);
    assert!(short.contains("Atlas"), "{short}");
    assert!(short.contains("› Remove"), "{short}");
    press(&mut workspace, KeyCode::Tab);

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
    let second = dashboard_label(&workspace, wide, "2501.01234v2");
    click(&mut workspace, wide, second);

    for cancel in [KeyCode::Enter, KeyCode::Esc] {
        press(&mut workspace, KeyCode::Char('x'));
        let dialog = render(&workspace);
        assert!(dialog.contains("Remove from Library?"), "{dialog}");
        assert!(dialog.contains("│ 2501.01234v2"), "{dialog}");
        assert!(dialog.contains("│ Galaxy survey"), "{dialog}");
        assert!(
            dialog.contains("│ 0 active, 0 archived, 0 queue"),
            "{dialog}"
        );
        assert!(dialog.contains("› Cancel"));

        if cancel == KeyCode::Esc {
            press(&mut workspace, KeyCode::Right);
        }
        press(&mut workspace, cancel);
        assert_selected(&workspace, wide, "2501.01234v2");
    }

    drop(workspace);
    let mut workspace = profile.workspace();
    press(&mut workspace, KeyCode::Tab);
    wait_for_screen(&mut workspace, "astro.GA");
    let second = dashboard_label(&workspace, wide, "2501.01234v2");
    click(&mut workspace, wide, second);

    press(&mut workspace, KeyCode::Char('x'));
    press(&mut workspace, KeyCode::Right);
    press(&mut workspace, KeyCode::Enter);
    drop(workspace);

    let mut restarted = profile.workspace();
    press(&mut restarted, KeyCode::Tab);
    wait_for_screen(&mut restarted, "astro.GA");
    let list = render(&restarted);
    assert!(!list.contains("2501.01234v2"));
    assert_eq!(list.matches("2501.01234v1").count(), 1);
}

#[test]
fn turning_a_page_reconciles_an_externally_removed_version() {
    let profile = TestProfile::new();
    let mut workspace = saved_dashboard(&profile, &["Atlas", "Binary stars"]);
    let wide = Rect::new(0, 0, 132, 42);
    let second = dashboard_label(&workspace, wide, "Binary stars");
    click(&mut workspace, wide, second);
    press(&mut workspace, KeyCode::Enter);
    wait_for_screen(&mut workspace, PAGE_ONE);
    assert!(render(&workspace).contains("Bookmarked"));

    let library = Library::new(profile.library_dir());
    let id = workspace.active_document().unwrap().0.id.clone();
    library.remove(&id).unwrap();

    press(&mut workspace, KeyCode::Right);
    wait_for_screen(&mut workspace, "Page 2 / 3");
    workspace.record_pdf_presentation();
    let deadline = Instant::now() + WAIT_FOR_WORKER;
    while render(&workspace).contains("Bookmarked") {
        assert!(
            Instant::now() < deadline,
            "Removed version still shows Bookmarked"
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
    let selected = dashboard_label(&workspace, wide, "Binary stars");
    click(&mut workspace, wide, selected);

    let lock = profile.library_dir().join(".lock");
    fs::remove_file(&lock).unwrap();
    fs::create_dir(&lock).unwrap();
    press(&mut workspace, KeyCode::Char('x'));
    press(&mut workspace, KeyCode::Right);
    press(&mut workspace, KeyCode::Enter);
    wait_for_screen(&mut workspace, "Could not remove 2501.01234v2");
    assert_selected(&workspace, wide, "2501.01234v2");

    // The same version was removed by a second session before this user retried.
    fs::remove_dir(lock).unwrap();
    fs::remove_file(profile.library_dir().join("2501.01234v2.json")).unwrap();
    press(&mut workspace, KeyCode::Char('x'));
    press(&mut workspace, KeyCode::Right);
    press(&mut workspace, KeyCode::Enter);

    wait_until_screen(&mut workspace, |screen| {
        screen.contains("2501.01234v1") && !screen.contains("2501.01234v2")
    });
    assert_selected(&workspace, wide, "Atlas");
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
    press(&mut workspace, KeyCode::Tab);
    wait_for_screen(&mut workspace, "astro.GA");
    workspace
}

fn assert_selected(workspace: &Workspace, screen: Rect, label: &str) {
    let point = dashboard_label(workspace, screen, label);
    let mut terminal = Terminal::new(TestBackend::new(screen.width, screen.height)).unwrap();
    terminal.draw(|frame| workspace.draw(frame)).unwrap();

    assert_eq!(
        terminal.backend().buffer()[point].bg,
        didakt::theme::SELECTION
    );
}

fn saved_footer_label(workspace: &Workspace, screen: Rect, label: &str) -> Position {
    let footer = Rect::new(0, screen.height - 4, screen.width, 2);
    label_in(workspace, screen, footer, label)
}

fn dashboard_label(workspace: &Workspace, screen: Rect, label: &str) -> Position {
    let content = if label == "Saved papers" && screen.width >= 100 && screen.height >= 20 {
        Rect::new(24, 0, screen.width - 24, screen.height)
    } else {
        screen
    };

    label_in(workspace, screen, content, label)
}

fn label_in(workspace: &Workspace, screen: Rect, region: Rect, label: &str) -> Position {
    let mut terminal = Terminal::new(TestBackend::new(screen.width, screen.height)).unwrap();
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    let buffer = terminal.backend().buffer();

    for row in region.rows() {
        let line: String = row
            .positions()
            .map(|point| buffer[point].symbol())
            .collect();
        if let Some(index) = line.find(label) {
            return Position::new(row.x + line[..index].chars().count() as u16, row.y);
        }
    }

    panic!("Missing {label:?} in {}", terminal.backend());
}

fn click(workspace: &mut Workspace, screen: Rect, point: Position) {
    mouse(
        workspace,
        screen,
        point,
        MouseEventKind::Down(MouseButton::Left),
    );
}

fn mouse(workspace: &mut Workspace, screen: Rect, point: Position, kind: MouseEventKind) {
    let event = MouseEvent {
        kind,
        column: point.x,
        row: point.y,
        modifiers: KeyModifiers::NONE,
    };
    workspace.handle_mouse(event, screen);
}

struct TestProfile(TempDir);

impl TestProfile {
    fn star_subjects(&self, codes: &[&str]) {
        let settings = self.library_dir().join("workspace");
        fs::create_dir_all(&settings).unwrap();
        fs::write(
            settings.join("discover-favorites.json"),
            serde_json::to_vec(codes).unwrap(),
        )
        .unwrap();
    }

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
            published_at: Some(OffsetDateTime::UNIX_EPOCH),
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
    wait_until_screen(workspace, |screen| screen.contains(expected));
}

fn wait_until_screen(workspace: &mut Workspace, ready: impl Fn(&str) -> bool) {
    wait_until_screen_at(workspace, SCREEN_WIDTH, SCREEN_HEIGHT, ready);
}

fn wait_until_screen_at(
    workspace: &mut Workspace,
    width: u16,
    height: u16,
    ready: impl Fn(&str) -> bool,
) -> String {
    let deadline = Instant::now() + WAIT_FOR_WORKER;

    loop {
        workspace.poll();
        let screen = render_at(workspace, width, height);
        if ready(&screen) {
            return screen;
        }

        assert!(Instant::now() < deadline, "Unexpected screen:\n{screen}");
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

    let screen = wait_until_screen_at(&mut workspace, 124, 28, |screen| {
        screen.chars().any(is_pdf_spinner)
    });
    let rows: Vec<_> = screen.lines().collect();
    let spinner = rows
        .iter()
        .enumerate()
        .find_map(|(row, cells)| {
            cells
                .chars()
                .position(is_pdf_spinner)
                .map(|column| (row, column))
        })
        .expect("visible PDF spinner");
    let label_row = rows[spinner.0 + 1];
    let label = label_row.find("Downloading PDF").unwrap();
    let label_center = label_row[..label].chars().count() + "Downloading PDF…".chars().count() / 2;
    assert!(spinner.1.abs_diff(label_center) <= 1);

    respond_pdf(connection, PDF);
    wait_for_screen(&mut workspace, PAGE_ONE);
    let ready = render(&workspace);
    assert!(!ready.contains("Downloading PDF"));
    assert!(!ready.chars().any(is_pdf_spinner));
}

fn is_pdf_spinner(glyph: char) -> bool {
    "◐◓◑◒".contains(glyph)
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
    press(&mut workspace, KeyCode::Tab);
    wait_for_screen(&mut workspace, "Held PDF");
    press(&mut workspace, KeyCode::Enter);
    let (_, first) = server.accept();

    for _ in 1..12 {
        press(&mut workspace, KeyCode::Esc);
        wait_for_screen(&mut workspace, "Enter  Open");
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
