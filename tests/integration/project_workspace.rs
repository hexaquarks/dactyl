use std::{
    fs,
    num::NonZeroU32,
    ops::ControlFlow,
    thread,
    time::{Duration, Instant},
};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use didakt::{
    discovery::{Completion, FeedResults},
    library::{Library, ReadingPosition},
    paper::{Paper, PaperId},
    projects::{ProjectCommand, Projects},
    theme,
    workspace::{
        Workspace,
        research::{QueueCommand, ResearchStore},
    },
};
use ratatui::{Terminal, backend::TestBackend};

const PDF: &[u8] = include_bytes!("../fixtures/raster-retention.pdf");
const NOTES: &str = "# Project paper notes\n";
const SCREEN_WAIT: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(5);
const WIDTH: u16 = 120;
const HEIGHT: u16 = 30;
const PROJECT_SIDEBAR_WIDTH: usize = 32;
const LONG_PROJECT_PREFIX: &str = concat!(
    "Replication of inference budgets and evaluation protocols for autonomous research agents ",
    "in multilingual benchmark settings with incomplete evidence for"
);
const PROJECT_COHORTS: [&str; 2] = ["North cohort", "South cohort"];

#[test]
fn project_manager_docks_controls_and_selects_both_lines_of_a_project() {
    let mut app = Fixture::with_projects(|store, id| {
        for (name, papers) in [
            ("Astrophysics news", Vec::new()),
            ("Agent harness design", vec![id.clone()]),
        ] {
            store
                .apply_project(ProjectCommand::Create {
                    name: name.into(),
                    papers,
                })
                .unwrap();
        }
    });
    app.wait("Agent harness design");
    app.wait("Budget Study");
    let saved = app.screen();
    app.click("Manage projects", 0);

    let screen = app.screen();
    let pane_start = PROJECT_SIDEBAR_WIDTH as u16;
    let saved_heading = click_position(&saved, "Saved papers", pane_start);
    let (saved_first, _) = click_position(&saved, "▌", pane_start);
    let manager_heading = click_position(&screen, "Manage projects", pane_start);
    let (create, _) = click_position(&screen, "New project", pane_start);
    let (first, _) = click_position(&screen, "Agent harness design", pane_start);
    let (second, _) = click_position(&screen, "Astrophysics news", pane_start);
    let (footer, _) = click_position(&screen, "Show archived", pane_start);

    assert_eq!(manager_heading, saved_heading, "{screen}");
    assert_eq!(
        first - manager_heading.0,
        saved_first - saved_heading.0,
        "{screen}"
    );
    assert_eq!(create, manager_heading.0, "{screen}");

    let (row, column) = click_position(&screen, "Open project", pane_start);
    let open = &app.terminal.backend().buffer()[(column, row)];
    assert_eq!(open.bg, theme::PRIMARY_ACTION, "{screen}");

    assert_eq!(second, first + 3, "{screen}");
    let gap = screen.lines().nth(usize::from(first + 2)).unwrap();
    let pane: String = gap.chars().skip(usize::from(pane_start)).collect();
    assert!(pane.trim_matches([' ', '│', '"']).is_empty(), "{gap}");
    assert!((HEIGHT - 4..HEIGHT - 1).contains(&footer), "{screen}");
    for row in [first, first + 1] {
        assert!(screen.lines().nth(usize::from(row)).unwrap().contains("▌"));
    }

    app.click("0 papers", pane_start);
    app.press(KeyCode::Enter);
    app.wait("Astrophysics news / Papers");

    app.terminal.backend_mut().resize(58, 18);
    app.press(KeyCode::Esc);
    let compact = app.screen();
    let (open_row, _) = click_position(&compact, "Open project", 0);
    let (actions_row, _) = click_position(&compact, "Actions", 0);
    assert_eq!(open_row, actions_row, "{compact}");

    app.terminal.backend_mut().resize(42, 20);
    let screen = app.screen();
    assert!(screen.contains(" f  Show archived"), "{screen}");
    assert!(screen.contains(" a  Actions"), "{screen}");
}

#[test]
fn compact_tree_keeps_focus_after_show_tree_release_from_project_papers() {
    let mut app = Fixture::with_projects(|store, id| {
        store
            .apply_project(ProjectCommand::Create {
                name: "Ecology".into(),
                papers: vec![id.clone()],
            })
            .unwrap();
    });
    app.wait("Ecology");
    app.click("Ecology", 0);
    app.wait("Ecology / Papers");
    app.terminal.backend_mut().resize(58, 18);

    let (row, column) = click_position(&app.screen(), "Show tree", 0);
    app.click("Show tree", 0);
    let release = MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };
    app.workspace
        .handle_mouse(release, app.terminal.get_frame().area());

    let tree = app.screen();
    assert!(tree.contains("Hide tree"), "{tree}");
    app.press(KeyCode::Home);
    app.press(KeyCode::Down);
    app.press(KeyCode::Enter);
    app.wait("No papers in the reading queue");

    app.click("Show tree", 0);
    let tree = app.screen();
    assert!(!tree.contains("Browse saved papers"), "{tree}");
    app.click("Ecology", 0);
    app.wait("Ecology / Papers");

    app.click("Show tree", 0);
    app.workspace
        .handle_mouse(release, app.terminal.get_frame().area());
    app.click("Reading queue", 0);
    app.wait("No papers in the reading queue");
}

#[test]
fn project_papers_align_with_saved_papers_at_wide_and_compact_sizes() {
    let mut app = Fixture::with_projects(|store, id| {
        store
            .apply_project(ProjectCommand::Create {
                name: "Agent evaluations".into(),
                papers: vec![id.clone()],
            })
            .unwrap();
    });
    app.wait("Agent evaluations");

    for (width, height, pane_start) in [(WIDTH, HEIGHT, PROJECT_SIDEBAR_WIDTH as u16), (61, 23, 0)]
    {
        app.terminal.backend_mut().resize(width, height);
        let _ = app
            .workspace
            .handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
        app.press(KeyCode::Char('r'));
        app.press(KeyCode::Home);
        if pane_start == 0 {
            let tree = app.screen();
            assert!(!tree.contains("Add papers"), "{tree}");
        }
        app.click("Saved papers", 0);
        app.wait("Budget Study");
        let saved = app.screen();

        let _ = app
            .workspace
            .handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
        app.press(KeyCode::Char('r'));
        app.click("Agent evaluations", 0);
        app.wait("Agent evaluations / Papers");
        let project = app.screen();
        assert!(project.contains("Papers  1 paper "), "{project}");

        for label in ["▌", "Budget Study"] {
            let (_, saved_column) = click_position(&saved, label, pane_start);
            let (_, project_column) = click_position(&project, label, pane_start);
            assert_eq!(saved_column, project_column, "{label} at {width}x{height}");
        }
        let (_, saved_heading) = click_position(&saved, "Saved papers", pane_start);
        let (_, project_heading) =
            click_position(&project, "Agent evaluations / Papers", pane_start);
        assert_eq!(saved_heading, project_heading, "Title at {width}x{height}");
    }

    app.terminal.backend_mut().resize(40, 18);
    let compact = app.screen();
    assert!(compact.contains("Agent evaluations"), "{compact}");
    assert!(compact.contains("Papers  "), "{compact}");
    assert!(!compact.contains("Papers  1"), "{compact}");
}

#[test]
fn project_papers_show_reading_status_and_resume_from_the_card_list() {
    let mut app = Fixture::with_projects(|store, id| {
        store
            .apply_project(ProjectCommand::Create {
                name: "Agent evaluations".into(),
                papers: vec![id.clone()],
            })
            .unwrap();
        store
            .apply_queue(QueueCommand::Add {
                id: id.clone(),
                queued_at: time::OffsetDateTime::UNIX_EPOCH,
                opened_at: None,
            })
            .unwrap();
    });
    app.wait("Agent evaluations");
    app.click("Agent evaluations", 0);

    app.wait("Last read p. 9");
    let screen = app.screen();
    assert!(screen.contains("Agent evaluations / Papers"), "{screen}");
    assert!(screen.contains("▌"), "{screen}");
    assert!(!screen.contains("In reading queue"), "{screen}");
    assert!(
        screen
            .lines()
            .any(|row| row.contains("o  Open queue") && row.contains("Actions")),
        "{screen}"
    );
    assert!(
        screen.contains("+  Add papers") && screen.contains("Remove"),
        "{screen}"
    );
    let card_row = screen
        .lines()
        .position(|line| line.contains("Last read p. 9"))
        .unwrap();
    let status_row = screen.lines().count() - 1;
    for label in [
        "Resume p. 9",
        "Add papers",
        "Remove",
        "Actions",
        "Open queue",
    ] {
        let shortcut_row = screen
            .lines()
            .position(|line| line.contains(label))
            .unwrap();
        assert!(
            card_row < shortcut_row && shortcut_row < status_row,
            "{label}: {screen}"
        );
    }

    app.click("Resume p. 9", 0);
    app.wait("9/9  100%");
    app.press(KeyCode::Esc);
    app.wait("Last read p. 9");

    app.press(KeyCode::Char('a'));
    app.wait("Add to project");
    app.press(KeyCode::Esc);

    app.click("+  Add papers", 0);
    app.wait("Add selected (0)");
    app.press(KeyCode::Esc);
}

#[test]
fn create_add_unlink_archive_and_restore_keep_saved_paper_and_other_project() {
    let mut app = Fixture::new();

    app.wait("Saved papers");
    app.click("Manage projects", 0);
    app.wait("No active projects");
    app.press(KeyCode::Char('n'));
    app.wait("Project name");
    assert!(app.workspace.handle_paste("Cancelled project".into()));
    app.press(KeyCode::Esc);
    assert!(app.store.load_projects().unwrap().records().is_empty());

    app.create_project("Agent evaluations");
    app.press(KeyCode::Char('n'));
    assert!(app.workspace.handle_paste("  agent EVALUATIONS ".into()));
    app.press(KeyCode::Enter);
    app.wait("Project name already exists");
    app.press(KeyCode::Esc);
    app.create_project("Replication");

    app.assert_sidebar_count("Agent evaluations", "0 papers");
    app.add_first_edition("Agent evaluations");
    app.add_first_edition("Replication");
    app.assert_sidebar_count("Agent evaluations", "1 paper");
    app.click("Agent evaluations", 25);
    app.press(KeyCode::Enter);
    app.wait("Agent evaluations / Papers");

    app.press(KeyCode::Delete);
    assert!(!app.screen().contains("Remove from project?"));

    app.click("x  Remove", 25);
    app.wait("Remove from project?");
    app.press(KeyCode::Enter);
    assert!(app.screen().contains("2611.34934v1"));
    app.press(KeyCode::Char('x'));
    app.press(KeyCode::Tab);
    app.press(KeyCode::Enter);
    app.wait("No papers in this project");
    app.wait("Papers  0 papers");
    app.assert_sidebar_count("Agent evaluations", "0 papers");
    app.assert_sidebar_count("Replication", "1 paper");

    app.click("Replication", 0);
    app.wait("Replication / Papers");
    app.press(KeyCode::Enter);
    app.wait("9/9  100%");
    app.press(KeyCode::Esc);
    app.wait("Replication / Papers");

    app.press(KeyCode::Esc);
    app.wait("Manage projects");
    app.click("Replication", 25);
    app.press(KeyCode::Char('a'));
    app.wait("Rename");
    app.press(KeyCode::Down);
    app.press(KeyCode::Enter);
    app.wait("Archive project?");
    app.press(KeyCode::Tab);
    app.press(KeyCode::Enter);
    app.wait("Archived Replication");
    app.press(KeyCode::Char('f'));
    app.press(KeyCode::Char('a'));
    app.wait("Restore");
    app.press(KeyCode::Enter);
    app.wait("Restored Replication");

    let projects = app.store.load_projects().unwrap();
    let records = projects.records();
    assert_eq!(records.len(), 2);
    assert!(records[0].papers().is_empty());
    assert!(records[1].papers().contains(&app.paper));
    assert!(!records[1].is_archived());
    assert_eq!(
        app.library
            .load()
            .unwrap()
            .position(&app.paper)
            .unwrap()
            .page,
        9
    );
    assert_eq!(fs::read_to_string(&app.notes_path).unwrap(), NOTES);
}

#[test]
fn saved_actions_can_cancel_or_create_a_destination_without_leaving_saved() {
    let mut app = Fixture::new();
    app.wait("Budget Study");
    app.click("Budget Study", 25);

    app.actions();
    app.wait("Add to project");
    app.click("Add to project", 0);
    app.wait("New project");
    app.press(KeyCode::Enter);
    app.wait("Project name");
    assert!(app.workspace.handle_paste("Cancelled from Saved".into()));
    app.press(KeyCode::Esc);
    app.press(KeyCode::Esc);
    assert!(app.store.load_projects().unwrap().records().is_empty());

    app.actions();
    app.click("Add to project", 0);
    app.press(KeyCode::Enter);
    assert!(app.workspace.handle_paste("Agent evaluations".into()));
    app.press(KeyCode::Enter);
    app.wait("Added to Agent evaluations");
    assert!(app.screen().contains("Budget Study"));
    let projects = app.store.load_projects().unwrap();
    assert_eq!(
        projects.records()[0].papers(),
        std::slice::from_ref(&app.paper)
    );
}

#[test]
fn compact_saved_names_the_destination_and_keeps_actions_clickable() {
    let mut app = Fixture::new();
    app.wait("Budget Study");
    app.click("Budget Study", 25);
    app.terminal.backend_mut().resize(55, 13);

    app.open_create_and_add("Compact replication");
    app.press(KeyCode::Enter);
    app.wait("Added to Compact replication");
    app.wait("Budget Study");

    app.click("Actions", 0);
    app.wait("Add to project");
    app.press(KeyCode::Esc);
    app.press(KeyCode::Enter);
    app.wait("Page 9 / 9");
}

#[test]
fn compact_saved_shows_what_distinguishes_long_project_names() {
    let mut app = Fixture::new();
    app.wait("Budget Study");
    app.click("Budget Study", 25);
    app.terminal.backend_mut().resize(55, 13);

    for cohort in PROJECT_COHORTS {
        let name = format!("{LONG_PROJECT_PREFIX} {cohort}");
        app.open_create_and_add(&name);
        app.press(KeyCode::Enter);
        app.wait_until(cohort, |screen| {
            screen.contains("Added to Replication") && screen.contains(cohort)
        });

        let screen = app.screen();
        assert!(screen.contains("Added to Replication"), "{screen}");
        assert!(screen.contains("2611.34934v1"), "{screen}");
        let footer = screen
            .lines()
            .rev()
            .skip(2)
            .take(2)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            footer.contains("Actions") && footer.contains("Resume"),
            "{screen}"
        );

        app.terminal.backend_mut().resize(36, 7);
        let tiny = app.screen();
        assert!(tiny.contains(cohort), "{tiny}");
        assert!(tiny.contains("2611.34934v1"), "{tiny}");
        app.terminal.backend_mut().resize(55, 13);
        app.wait(cohort);
    }

    app.click("Actions", 0);
    app.wait("Add to project");
    app.press(KeyCode::Esc);
    app.click("Resume", 0);
    app.wait("Page 9 / 9");
}

#[test]
fn tiny_saved_keeps_both_distinct_cohorts_visible_after_direct_add() {
    let mut app = Fixture::new();
    app.wait("Budget Study");
    app.click("Budget Study", 25);
    app.terminal.backend_mut().resize(36, 7);

    for cohort in PROJECT_COHORTS {
        app.open_create_and_add(&format!("{LONG_PROJECT_PREFIX} {cohort}"));
        app.press(KeyCode::Enter);
        app.wait("Added to");

        let screen = app.screen();
        assert!(screen.contains(cohort), "{screen}");
        assert!(screen.contains("2611.34934v1"), "{screen}");
        app.click("Actions", 0);
        app.wait("Add to project");
        app.press(KeyCode::Esc);
        app.click("Resume", 0);
        app.wait("Page 9 / 9");
        app.press(KeyCode::Esc);
        app.wait_until(
            "Saved row and controls after returning from the reader",
            |screen| {
                screen.contains("2611.34934v1")
                    && screen.contains("Resume")
                    && screen.contains("Actions")
            },
        );
    }
}

#[test]
fn compact_saved_marks_omitted_feedback_while_keeping_the_destination_tail() {
    let mut app = Fixture::new();
    app.wait("Budget Study");
    app.click("Budget Study", 25);
    app.terminal.backend_mut().resize(55, 13);

    let middle = "repeated evaluations of the rollout with multiple groups ".repeat(15);
    app.open_create_and_add(&format!("Replication {middle}Nordic cohort"));
    app.press(KeyCode::Enter);
    app.wait_until("success with the destination tail", |screen| {
        screen.contains("Added to Replication") && screen.contains("Nordic cohort")
    });

    let screen = app.screen();
    let first_feedback_row = screen.lines().find(|row| row.contains("Added to")).unwrap();
    assert!(first_feedback_row.contains('…'), "{screen}");
    assert!(screen.contains("2611.34934v1"), "{screen}");
    assert!(
        screen
            .lines()
            .rev()
            .skip(2)
            .take(2)
            .any(|line| line.contains("Actions")),
        "{screen}"
    );
}

#[test]
fn held_library_lock_leaves_create_and_add_retryable_and_safe_to_cancel() {
    let mut app = Fixture::new();
    app.wait("Budget Study");
    app.click("Budget Study", 25);
    app.open_create_and_add("Cancelled draft");

    let lock = app.lock_library();
    app.press(KeyCode::Enter);
    app.wait("Library is busy. Try again.");
    assert!(app.screen().contains("Cancelled draft"));
    app.press(KeyCode::Esc);
    app.wait("New project");
    app.press(KeyCode::Esc);
    lock.unlock().unwrap();
    assert!(app.store.load_projects().unwrap().records().is_empty());

    app.open_create_and_add("Kept draft");
    lock.lock().unwrap();
    app.press(KeyCode::Enter);
    app.wait("Library is busy. Try again.");
    assert!(app.screen().contains("Kept draft"));
    lock.unlock().unwrap();

    app.press(KeyCode::Enter);
    app.wait("Added to Kept draft");
    let projects = app.store.load_projects().unwrap();
    assert_eq!(projects.records().len(), 1);
    assert_eq!(projects.records()[0].name(), "Kept draft");
    assert_eq!(
        projects.records()[0].papers(),
        std::slice::from_ref(&app.paper)
    );
}

#[test]
fn duplicate_create_can_retry_the_same_draft_after_another_client_archives() {
    let mut app = Fixture::with_projects(|store, _| {
        store
            .apply_project(ProjectCommand::Create {
                name: "Shared name".into(),
                papers: Vec::new(),
            })
            .unwrap();
    });
    app.wait("Shared name");
    app.click("Manage projects", 0);
    app.press(KeyCode::Char('n'));
    app.wait("Project name");
    assert!(app.workspace.handle_paste("Shared name".into()));
    app.press(KeyCode::Enter);
    app.wait("Project name already exists");

    let other = ResearchStore::new(app._profile.path().join("library"));
    let original = other.load_projects().unwrap().records()[0].id();
    other
        .apply_project(ProjectCommand::Archive(original))
        .unwrap();

    app.press(KeyCode::Enter);
    app.wait("Created Shared name");
    let projects = other.load_projects().unwrap();
    assert!(projects.get(original).unwrap().is_archived());
    assert_eq!(
        projects
            .records()
            .iter()
            .filter(|project| !project.is_archived())
            .count(),
        1
    );
}

#[test]
fn duplicate_rename_can_retry_the_same_draft_after_another_client_archives() {
    let mut app = Fixture::with_projects(|store, _| {
        for name in ["My draft", "Shared name"] {
            store
                .apply_project(ProjectCommand::Create {
                    name: name.into(),
                    papers: Vec::new(),
                })
                .unwrap();
        }
    });
    app.wait("Shared name");
    app.click("Manage projects", 0);
    app.click("My draft", 25);
    app.press(KeyCode::Char('a'));
    app.wait("Rename");
    app.press(KeyCode::Enter);
    app.wait("Project name");
    for _ in 0.."My draft".len() {
        app.press(KeyCode::Backspace);
    }
    assert!(app.workspace.handle_paste("Shared name".into()));
    app.press(KeyCode::Enter);
    app.wait("Project name already exists");

    let other = ResearchStore::new(app._profile.path().join("library"));
    let original = other.load_projects().unwrap();
    let draft = original.records()[0].id();
    let conflicting = original.records()[1].id();
    other
        .apply_project(ProjectCommand::Archive(conflicting))
        .unwrap();

    app.press(KeyCode::Enter);
    app.wait("Renamed to Shared name");
    let projects = other.load_projects().unwrap();
    assert_eq!(projects.get(draft).unwrap().name(), "Shared name");
    assert!(projects.get(conflicting).unwrap().is_archived());
}

#[test]
fn saved_confirmation_counts_active_archived_and_queue_refs_and_clears_them_together() {
    let mut app = Fixture::with_projects(|store, paper| {
        store
            .apply_project(ProjectCommand::Create {
                name: "Agent evaluations".into(),
                papers: vec![paper.clone()],
            })
            .unwrap();
        let archived = store
            .apply_project(ProjectCommand::Create {
                name: "Replication".into(),
                papers: vec![paper.clone()],
            })
            .unwrap()
            .id;
        store
            .apply_project(ProjectCommand::Archive(archived))
            .unwrap();
        store
            .apply_queue(QueueCommand::Add {
                id: paper.clone(),
                queued_at: time::OffsetDateTime::UNIX_EPOCH,
                opened_at: None,
            })
            .unwrap();
    });

    app.wait("Agent evaluations");
    app.click("Budget Study", 25);
    app.press(KeyCode::Char('x'));
    app.wait("1 active, 1 archived, 1 queue");
    app.press(KeyCode::Tab);
    app.press(KeyCode::Enter);
    app.wait("No saved papers");

    let projects = app.store.load_projects().unwrap();
    assert!(
        projects
            .records()
            .iter()
            .all(|project| project.papers().is_empty())
    );
    assert!(app.store.load_queue().unwrap().up_next().is_empty());
    assert_eq!(fs::read_to_string(&app.notes_path).unwrap(), NOTES);
    assert_eq!(
        fs::read(app.notes_path.with_file_name(format!("{}.pdf", app.paper))).unwrap(),
        PDF
    );
}

#[test]
fn saved_removal_rechecks_membership_counts_before_deleting() {
    let mut app = Fixture::new();
    app.wait("Budget Study");
    app.click("Budget Study", 25);
    app.press(KeyCode::Char('x'));
    app.wait("0 active, 0 archived, 0 queue");

    app.store
        .apply_project(ProjectCommand::Create {
            name: "Agent evaluations".into(),
            papers: vec![app.paper.clone()],
        })
        .unwrap();
    app.press(KeyCode::Tab);
    app.press(KeyCode::Enter);
    app.wait("Memberships changed");
    assert!(app.library.load().unwrap().position(&app.paper).is_some());

    app.wait("Agent evaluations");
    app.press(KeyCode::Char('x'));
    app.wait("1 active, 0 archived, 0 queue");
}

#[test]
fn opening_projects_from_saved_search_moves_input_to_the_project_form() {
    let mut app = Fixture::new();
    app.wait("Budget Study");
    app.click("Budget Study", 25);
    app.press(KeyCode::Char('/'));
    app.wait("Search");
    app.click("Manage projects", 0);
    app.wait("No active projects");

    app.create_project("Agent evaluations");
    assert_eq!(app.store.load_projects().unwrap().records().len(), 1);
}

#[test]
fn tiny_saved_removal_shows_edition_and_all_counts_before_confirmation() {
    let mut app = Fixture::with_projects(|store, paper| {
        store
            .apply_project(ProjectCommand::Create {
                name: "Agent evaluations".into(),
                papers: vec![paper.clone()],
            })
            .unwrap();
    });
    app.wait("Agent evaluations");
    app.click("Budget Study", 25);
    let area = ratatui::layout::Rect::new(0, 0, 36, 7);
    app.terminal.backend_mut().resize(area.width, area.height);
    app.terminal.resize(area).unwrap();
    app.screen();
    app.press(KeyCode::Char('x'));

    let screen = app.screen();
    for visible in ["2611.34934v1", "1 active, 0 archived, 0 queue", "Cancel"] {
        assert!(screen.contains(visible), "Missing {visible} in:\n{screen}");
    }
}

#[test]
fn browse_reopening_the_current_project_edition_preserves_its_project_origin() {
    let mut app = Fixture::with_projects(|store, paper| {
        store
            .apply_project(ProjectCommand::Create {
                name: "Agent evaluations".into(),
                papers: vec![paper.clone()],
            })
            .unwrap();
    });
    app.wait("Agent evaluations");
    app.click("Agent evaluations", 0);
    app.wait("Agent evaluations / Papers");
    app.press(KeyCode::Enter);
    app.wait("9/9  100%");

    let _ = app
        .workspace
        .handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
    app.wait("Subjects");
    app.press(KeyCode::Char('/'));
    assert!(app.workspace.handle_paste("budget".into()));
    app.press(KeyCode::Enter);
    let request = app.workspace.take_discovery_update().unwrap();
    let saved = app.library.load().unwrap();
    let paper = saved.entries()[0].paper.clone();
    app.workspace.finish_discovery(Completion {
        generation: request.generation,
        result: Ok(FeedResults::Papers(vec![paper])),
    });

    app.wait("Budget Study");
    app.press(KeyCode::Enter);
    app.wait("9/9  100%");
    app.press(KeyCode::Esc);
    app.wait("Subjects");
    app.press(KeyCode::Esc);
    app.wait("9/9  100%");
    app.press(KeyCode::Esc);
    app.wait("Agent evaluations / Papers");
}

#[test]
fn project_reader_actions_ignore_a_suspended_saved_search() {
    let mut app = Fixture::with_projects(|store, paper| {
        store
            .apply_project(ProjectCommand::Create {
                name: "Agent evaluations".into(),
                papers: vec![paper.clone()],
            })
            .unwrap();
    });
    app.wait("Agent evaluations");
    app.click("Budget Study", 25);
    app.press(KeyCode::Char('/'));
    app.wait("Search");
    app.click("Agent evaluations", 0);
    app.wait("Agent evaluations / Papers");
    app.press(KeyCode::Enter);
    app.wait("9/9  100%");
    app.actions();
    app.wait("Add to project");
}

#[test]
fn reading_queue_can_add_a_paper_to_a_project_and_remain_in_queue() {
    let mut app = Fixture::with_projects(|store, paper| {
        store
            .apply_project(ProjectCommand::Create {
                name: "Agent evaluations".into(),
                papers: Vec::new(),
            })
            .unwrap();
        store
            .apply_queue(QueueCommand::Add {
                id: paper.clone(),
                queued_at: time::OffsetDateTime::UNIX_EPOCH,
                opened_at: None,
            })
            .unwrap();
    });

    app.wait("Agent evaluations");
    app.click("Reading queue", 0);
    app.wait("Up next");
    app.wait("Budget Study");
    app.actions();
    app.wait("Add to project");
    app.click("Add to project", 0);
    app.press(KeyCode::Enter);
    app.wait("Added to Agent evaluations");
    app.wait("Up next");

    let projects = app.store.load_projects().unwrap();
    assert_eq!(
        projects.records()[0].papers(),
        std::slice::from_ref(&app.paper)
    );
    assert_eq!(app.store.load_queue().unwrap().up_next()[0].id, app.paper);
}

#[test]
fn unsaved_browse_selection_is_saved_only_when_project_add_is_confirmed() {
    let mut app = Fixture::new();
    app.wait("Budget Study");
    app.click("Browse", 0);
    app.wait("Subjects");
    app.press(KeyCode::Char('/'));
    assert!(app.workspace.handle_paste("replication".into()));
    app.press(KeyCode::Enter);

    let request = app.workspace.take_discovery_update().unwrap();
    let saved = app.library.load().unwrap();
    let initial = &saved.entries()[0].paper;
    let edition = PaperId::new(initial.id.work_id(), NonZeroU32::new(2).unwrap());
    let result = Paper {
        id: edition.clone(),
        title: "Replication evidence".into(),
        ..initial.clone()
    };
    app.workspace.finish_discovery(Completion {
        generation: request.generation,
        result: Ok(FeedResults::Papers(vec![result])),
    });
    app.wait("Replication evidence");

    app.actions();
    app.click("Bookmark & add to project", 0);
    app.press(KeyCode::Enter);
    app.wait("Project name");
    assert!(app.workspace.handle_paste("Cancelled".into()));
    app.press(KeyCode::Esc);
    app.press(KeyCode::Esc);
    assert!(app.store.load_projects().unwrap().records().is_empty());
    assert!(app.library.load().unwrap().position(&edition).is_none());

    app.actions();
    app.click("Bookmark & add to project", 0);
    app.press(KeyCode::Enter);
    assert!(app.workspace.handle_paste("Agent evaluations".into()));
    app.press(KeyCode::Enter);
    app.wait("Added to Agent evaluations");
    app.wait("Replication evidence");

    let projects = app.store.load_projects().unwrap();
    assert_eq!(
        projects.records()[0].papers(),
        std::slice::from_ref(&edition)
    );
    assert_eq!(
        app.library.load().unwrap().position(&edition),
        Some(ReadingPosition::default())
    );
    assert!(app.workspace.active_document().is_none());
}

#[test]
fn retrying_a_stale_destination_requires_selecting_another_project() {
    let mut app = Fixture::with_projects(|store, _| {
        for name in ["Agent evaluations", "Replication"] {
            store
                .apply_project(ProjectCommand::Create {
                    name: name.into(),
                    papers: Vec::new(),
                })
                .unwrap();
        }
    });
    let initial = app.store.load_projects().unwrap();
    let first = initial.records()[0].id();
    let second = initial.records()[1].id();

    app.wait("Agent evaluations");
    app.click("Budget Study", 25);
    app.actions();
    app.click("Add to project", 0);
    app.wait("New project");

    app.store
        .apply_project(ProjectCommand::Archive(first))
        .unwrap();
    app.press(KeyCode::Enter);
    app.wait_until("archived destination refresh", |screen| {
        screen.contains("New project") && !screen.contains("Agent evaluations")
    });

    app.press(KeyCode::Enter);
    let screen = app.screen();
    assert!(screen.contains("Project is archived."), "{screen}");

    // Inspect the atomic snapshot without competing for the lock before the next input.
    let state_path = app._profile.path().join("library/workspace/research.json");
    let state: serde_json::Value = serde_json::from_slice(&fs::read(state_path).unwrap()).unwrap();
    let projects: Projects = serde_json::from_value(state["projects"].clone()).unwrap();
    assert!(projects.get(second).unwrap().papers().is_empty());

    app.press(KeyCode::Home);
    app.press(KeyCode::Enter);
    app.wait("Added to Replication");
    let updated = app.store.load_projects().unwrap();
    assert_eq!(
        updated.get(second).unwrap().papers(),
        std::slice::from_ref(&app.paper)
    );
}

#[test]
fn project_add_from_unsaved_reader_keeps_the_resume_page() {
    let mut app = Fixture::new();
    let paper = app.cached_unsaved_paper("Unsaved reader");
    app.wait("Budget Study");
    app.workspace.open(paper.clone());
    app.wait("Page 1 / 9");
    for page in 2..=9 {
        app.press(KeyCode::Right);
        app.wait(&format!("Page {page} / 9"));
    }

    app.actions();
    app.click("Bookmark & add to project", 0);
    app.press(KeyCode::Enter);
    assert!(app.workspace.handle_paste("Replication".into()));
    app.press(KeyCode::Enter);
    app.wait("Added to Replication");
    assert_eq!(
        app.library
            .load()
            .unwrap()
            .position(&paper.id)
            .unwrap()
            .page,
        9
    );

    app.press(KeyCode::Esc);
    app.click("Replication", 0);
    app.wait("Replication / Papers");
    app.press(KeyCode::Enter);
    app.wait("9/9  100%");
}

#[test]
fn returning_from_browse_reindexes_project_rows_after_a_new_save() {
    let mut app = Fixture::with_projects(|store, paper| {
        store
            .apply_project(ProjectCommand::Create {
                name: "Agent evaluations".into(),
                papers: vec![paper.clone()],
            })
            .unwrap();
    });
    app.wait("Agent evaluations");
    app.click("Agent evaluations", 0);
    app.wait("Budget Study");
    let _ = app
        .workspace
        .handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
    app.wait("Subjects");
    app.press(KeyCode::Char('/'));
    assert!(app.workspace.handle_paste("aardvark".into()));
    app.press(KeyCode::Enter);
    let request = app.workspace.take_discovery_update().unwrap();
    let paper = app.cached_unsaved_paper("Aardvark replication");
    app.workspace.finish_discovery(Completion {
        generation: request.generation,
        result: Ok(FeedResults::Papers(vec![paper])),
    });
    app.wait("Aardvark replication");
    app.actions();
    app.click("Bookmark", 0);
    app.assert_sidebar_count("Saved papers", "2 papers");

    app.press(KeyCode::Esc);
    let screen = app.render();
    assert!(screen.contains("Agent evaluations / Papers"), "{screen}");
    assert!(screen.contains("Budget Study"), "{screen}");
    assert!(!screen.contains("Aardvark replication"), "{screen}");
}

#[cfg(unix)]
#[test]
fn failed_project_write_reports_when_the_source_was_saved_and_allows_retry() {
    let mut app = Fixture::with_projects(|store, _| {
        store
            .apply_project(ProjectCommand::Create {
                name: "Agent evaluations".into(),
                papers: Vec::new(),
            })
            .unwrap();
    });
    let paper = app.cached_unsaved_paper("Unsaved reader");
    app.wait("Agent evaluations");
    app.workspace.open(paper.clone());
    app.wait("Page 1 / 9");

    app.actions();
    app.click("Bookmark & add to project", 0);
    let directory = app._profile.path().join("library/workspace");
    let original = fs::metadata(&directory).unwrap().permissions();
    let mut read_only = original.clone();
    read_only.set_readonly(true);
    fs::set_permissions(&directory, read_only).unwrap();

    app.press(KeyCode::Enter);
    app.wait_until("rejected project write", |screen| {
        screen.contains("Permission denied") || screen.contains("Project add failed.")
    });
    fs::set_permissions(directory, original).unwrap();
    app.wait("Bookmarked. Project add failed.");

    assert!(app.library.load().unwrap().position(&paper.id).is_some());
    assert!(
        app.store.load_projects().unwrap().records()[0]
            .papers()
            .is_empty()
    );
    let screen = app.screen();
    assert!(!screen.contains("Bookmark & add to project"), "{screen}");

    app.press(KeyCode::Enter);
    app.wait("Added to Agent evaluations");
    assert_eq!(
        app.store.load_projects().unwrap().records()[0].papers(),
        &[paper.id]
    );
}

#[test]
fn rename_updates_project_breadcrumb_without_changing_id_or_membership() {
    let mut app = Fixture::with_projects(|store, paper| {
        store
            .apply_project(ProjectCommand::Create {
                name: "Agent evaluations".into(),
                papers: vec![paper.clone()],
            })
            .unwrap();
    });
    let initial_id = app.store.load_projects().unwrap().records()[0].id();
    app.wait("Agent evaluations");
    app.click("Manage projects", 0);
    app.press(KeyCode::Char('a'));
    app.wait("Rename");
    app.press(KeyCode::Enter);
    app.wait("Project name");
    for _ in 0.."Agent evaluations".len() {
        app.press(KeyCode::Backspace);
    }
    assert!(app.workspace.handle_paste("Research synthesis".into()));
    app.press(KeyCode::Enter);
    app.wait("Renamed to Research synthesis");
    app.press(KeyCode::Enter);
    app.wait("Research synthesis / Papers");

    let projects = app.store.load_projects().unwrap();
    assert_eq!(
        projects.get(initial_id).unwrap().name(),
        "Research synthesis"
    );
    assert_eq!(
        projects.get(initial_id).unwrap().papers(),
        std::slice::from_ref(&app.paper)
    );
}

struct Fixture {
    workspace: Workspace,
    terminal: Terminal<TestBackend>,
    store: ResearchStore,
    library: Library,
    paper: PaperId,
    notes_path: std::path::PathBuf,
    _profile: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        Self::with_projects(|_, _| {})
    }

    fn with_projects(seed: impl FnOnce(&ResearchStore, &PaperId)) -> Self {
        let profile = tempfile::tempdir().unwrap();
        let library_dir = profile.path().join("library");
        let pdf_dir = profile.path().join("pdf");
        fs::create_dir(&pdf_dir).unwrap();

        let paper = PaperId::new("2611.34934", NonZeroU32::MIN);
        let pdf_path = pdf_dir.join(format!("{paper}.pdf"));
        let notes_path = pdf_path.with_extension("notes.md");
        fs::write(&pdf_path, PDF).unwrap();
        fs::write(&notes_path, NOTES).unwrap();

        let library = Library::new(library_dir.clone());
        library
            .save(
                Paper {
                    id: paper.clone(),
                    title: "Budget Study".into(),
                    authors: vec!["Fixture Author".into()],
                    summary: String::new(),
                    categories: vec!["cs.AI".into()],
                    pdf_url: "offline".into(),
                    published_at: None,
                },
                ReadingPosition {
                    page: 9,
                    ..ReadingPosition::default()
                },
            )
            .unwrap();

        let store = ResearchStore::new(library_dir.clone());
        seed(&store, &paper);
        let workspace_settings = library_dir.join("workspace");
        fs::create_dir_all(&workspace_settings).unwrap();
        fs::write(
            workspace_settings.join("pane-sizes.json"),
            format!(r#"{{"sidebar":{PROJECT_SIDEBAR_WIDTH}}}"#),
        )
        .unwrap();
        let workspace = Workspace::with_profile(library_dir, pdf_dir).unwrap();
        let terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).unwrap();

        Self {
            workspace,
            terminal,
            store,
            library,
            paper,
            notes_path,
            _profile: profile,
        }
    }

    fn cached_unsaved_paper(&self, title: &str) -> Paper {
        let saved = self.library.load().unwrap();
        let initial = &saved.entries()[0].paper;
        let paper = Paper {
            id: PaperId::new(initial.id.work_id(), NonZeroU32::new(2).unwrap()),
            title: title.to_owned(),
            ..initial.clone()
        };
        let path = self
            ._profile
            .path()
            .join("pdf")
            .join(format!("{}.pdf", paper.id));
        fs::write(path, PDF).unwrap();
        paper
    }

    fn press(&mut self, code: KeyCode) {
        let _ = self.workspace.handle_key(KeyEvent::from(code));
    }

    fn actions(&mut self) {
        self.press(KeyCode::Char('a'));
    }

    fn open_create_and_add(&mut self, name: &str) {
        self.actions();
        self.click("Add to project", 0);
        self.press(KeyCode::End);
        self.click("New project", 0);
        self.wait("Project name");
        assert!(self.workspace.handle_paste(name.into()));
    }

    fn lock_library(&self) -> fs::File {
        let lock = fs::File::options()
            .write(true)
            .open(self._profile.path().join("library/.lock"))
            .unwrap();
        lock.lock().unwrap();
        lock
    }

    fn screen(&mut self) -> String {
        self.workspace.poll();
        self.render()
    }

    fn render(&mut self) -> String {
        self.terminal
            .draw(|frame| self.workspace.draw(frame))
            .unwrap();
        self.terminal.backend().to_string()
    }

    fn wait(&mut self, expected: &str) {
        self.wait_until(expected, |screen| screen.contains(expected));
    }

    fn assert_sidebar_count(&mut self, title: &str, count: &str) {
        self.wait_until(count, |screen| {
            let sidebar = screen
                .lines()
                .map(|row| row.chars().take(PROJECT_SIDEBAR_WIDTH).collect::<String>());
            let mut rows = sidebar.peekable();
            while let Some(row) = rows.next() {
                if let Some((prefix, _)) = row.split_once(title)
                    && let Some(subtitle) = rows.peek()
                {
                    let title_column = prefix.chars().count();
                    let text: String = subtitle.chars().skip(title_column).collect();
                    if text.trim_end() == count {
                        return true;
                    }
                }
            }

            false
        });
    }

    fn wait_until(&mut self, expected: &str, matches: impl Fn(&str) -> bool) {
        let deadline = Instant::now() + SCREEN_WAIT;
        loop {
            let screen = self.screen();
            if matches(&screen) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "Missing {expected} in:\n{screen}"
            );
            thread::sleep(POLL_INTERVAL);
        }
    }

    fn click(&mut self, label: &str, min_column: u16) {
        let screen = self.screen();
        let (row, column) = click_position(&screen, label, min_column);
        let _ = self.workspace.handle_mouse(
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column,
                row,
                modifiers: KeyModifiers::NONE,
            },
            self.terminal.get_frame().area(),
        );
    }

    fn create_project(&mut self, name: &str) {
        self.press(KeyCode::Char('n'));
        self.wait("Project name");
        assert!(self.workspace.handle_paste(name.into()));
        self.press(KeyCode::Enter);
        self.wait(&format!("Created {name}"));
    }

    fn add_first_edition(&mut self, name: &str) {
        self.click(name, 25);
        self.press(KeyCode::Enter);
        self.wait(&format!("{name} / Papers"));
        let add = KeyEvent::new(KeyCode::Char('+'), KeyModifiers::SHIFT);
        assert_eq!(self.workspace.handle_key(add), ControlFlow::Continue(()));
        self.wait("Add selected (0)");
        self.press(KeyCode::Char(' '));
        self.wait("Add selected (1)");
        self.press(KeyCode::Enter);
        self.wait(&format!("Added to {name}"));
        self.press(KeyCode::Esc);
        self.wait("Show archived");
    }
}

fn click_position(screen: &str, label: &str, min_column: u16) -> (u16, u16) {
    for (row, line) in screen.lines().enumerate() {
        for (index, _) in line.match_indices(label) {
            let column = line[..index].chars().count() as u16;
            if column >= min_column {
                return (row as u16, column);
            }
        }
    }

    panic!("Missing clickable {label} in:\n{screen}");
}
