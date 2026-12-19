use std::{
    fs,
    net::TcpListener,
    num::NonZeroU32,
    ops::ControlFlow,
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use didakt::{
    discovery::{Completion, FeedResults},
    library::{Library, ReadingPosition},
    paper::{Paper, PaperId},
    projects::{ProjectCommand, ProjectId},
    workspace::{Workspace, research::ResearchStore},
};
#[cfg(feature = "project-questions")]
use didakt::{project_questions::QuestionState, projects::Projects};
use ratatui::{Terminal, backend::TestBackend, layout::Rect, text::Line};
use tempfile::TempDir;

const CASE_TIMEOUT: Duration = Duration::from_secs(5);
const PROFILE_PDF: &[u8] = include_bytes!("../fixtures/physical-pages.pdf");
const PROJECT: &str = "Agent evaluations";
const QUESTION: &str = "Did both studies use the same inference budget?";
const SIDEBAR_WIDTH: usize = 32;
const WIDE: Rect = Rect::new(0, 0, 160, 44);

#[test]
fn project_counts_and_reader_actions_follow_the_questions_feature() {
    let enabled = cfg!(feature = "project-questions");
    let fixture = Fixture::new();
    fixture.seed_question();

    let mut workspace = fixture.workspace();
    wait_for_text(&mut workspace, PROJECT);
    click(&mut workspace, "Manage projects");
    let manager = wait_for_text(&mut workspace, "New project");
    assert_eq!(manager.contains("1 open"), enabled, "{manager}");

    click(&mut workspace, "Saved papers");
    expand_project(&mut workspace);
    let tree = wait_for_text(&mut workspace, "Notebook");
    assert_eq!(tree.contains("Open questions"), enabled, "{tree}");
    assert!(tree.contains("Agent evaluations / Papers"));

    key(&mut workspace, KeyCode::Down);
    key(&mut workspace, KeyCode::Enter);
    wait_for_text(&mut workspace, &fixture.a.title);
    key(&mut workspace, KeyCode::Enter);
    wait_for_page(&mut workspace, 2);

    key(&mut workspace, KeyCode::Char('a'));
    let menu = wait_for_text(&mut workspace, "Send this page to notebook");
    assert_eq!(menu.contains("Capture project question"), enabled);
    assert_eq!(menu.contains("Add this page to a question"), enabled);
}

#[test]
fn keybindings_only_show_project_commands_when_questions_are_enabled() {
    let enabled = cfg!(feature = "project-questions");
    let mut workspace = Workspace::default();
    draw(&workspace, WIDE);

    prefix(&mut workspace, '?');
    for character in "/question".chars() {
        key(&mut workspace, KeyCode::Char(character));
    }

    let help = wait_for_text(&mut workspace, "Send question");
    assert_eq!(help.contains("New project question"), enabled);
    assert_eq!(help.contains("Attach the displayed evidence page"), enabled);
}

#[test]
fn notebook_links_keep_their_question_evidence_after_unlinking_a_saved_paper() {
    use didakt::{paper_source::PaperSource, workspace::questions::QuestionMutation};

    let fixture = Fixture::new();
    fixture.seed_question();

    let seeded = fixture.store.load_projects().unwrap();
    let question = &seeded.get(fixture.project).unwrap().questions()[0];
    let evidence = PaperSource::new(fixture.b.clone(), std::num::NonZeroUsize::new(3).unwrap());
    let before = fixture
        .store
        .apply_question(QuestionMutation::Attach {
            project: fixture.project,
            question: question.id(),
            source: evidence,
        })
        .unwrap()
        .projects;

    // The notebook must still resolve a citation backed only by question evidence.
    fixture.store.unlink_saved(&fixture.b.id).unwrap();
    fixture.write_notebook("[Replication notes](didakt://arxiv/2610.90002/v1?p=3)");

    let mut workspace = fixture.workspace();
    open_notebook(&mut workspace);
    click(&mut workspace, "Replication notes");
    wait_for_page(&mut workspace, 3);
    assert_eq!(workspace.active_document().unwrap().0.id, fixture.b.id);
    key(&mut workspace, KeyCode::Esc);
    wait_for_text(&mut workspace, "Replication notes");
    key(&mut workspace, KeyCode::Esc);
    wait_for_text(&mut workspace, "Agent evaluations / Papers");
    drop(workspace);

    let after = fixture.store.load_projects().unwrap();
    assert_eq!(
        before.get(fixture.project).unwrap().questions(),
        after.get(fixture.project).unwrap().questions()
    );
}

#[test]
fn reader_actions_capture_the_displayed_page_and_restore_the_reader_after_opening_notebook() {
    let fixture = Fixture::new();
    let mut workspace = fixture.workspace();
    workspace.open(fixture.a.clone());
    wait_for_page(&mut workspace, 2);
    open_reader_action(&mut workspace, "Send this page to notebook");

    wait_for_text(&mut workspace, "Excerpt from p. 2");
    assert!(workspace.handle_paste("Both trials used the same budget.".into()));
    key(&mut workspace, KeyCode::Tab);
    key(&mut workspace, KeyCode::Enter);
    key(&mut workspace, KeyCode::Enter);
    wait_for_text(&mut workspace, "To Agent evaluations");
    click(&mut workspace, "Append");
    wait_for_text(&mut workspace, "Open notebook");
    assert_eq!(workspace.active_document().unwrap().2.page, 2);

    control(&mut workspace, 'o');
    wait_for_text(&mut workspace, "Both trials used the same budget.");
    let path = fixture
        .library
        .join("workspace/projects")
        .join(fixture.project.to_string())
        .join("notebook.md");
    assert!(
        fs::read_to_string(path)
            .unwrap()
            .contains("didakt://arxiv/2610.90001/v1?p=2")
    );
    key(&mut workspace, KeyCode::Esc);
    wait_for_page(&mut workspace, 2);
    assert_eq!(workspace.active_document().unwrap().0.id, fixture.a.id);
}

#[test]
fn paper_only_notebook_link_uses_the_saved_position_and_keeps_preview_offset() {
    let fixture = Fixture::new();
    let path = fixture
        .library
        .join("workspace/projects")
        .join(fixture.project.to_string())
        .join("notebook.md");
    fs::create_dir_all(path.parent().unwrap()).unwrap();

    let mut markdown = String::from("# Beginning of notebook\n\n");
    for index in 1..=48 {
        markdown.push_str(&format!("Finding {index}\n\n"));
    }
    markdown.push_str("[Continue reading B](didakt://arxiv/2610.90002/v1)\n");
    fs::write(path, markdown).unwrap();

    let mut workspace = fixture.workspace();
    open_notebook(&mut workspace);
    wait_for_text(&mut workspace, "Beginning of notebook");
    key(&mut workspace, KeyCode::End);
    let scrolled = wait_for_text(&mut workspace, "Continue reading B");
    assert!(!scrolled.contains("Beginning of notebook"));

    click(&mut workspace, "Continue reading B");
    wait_for_page(&mut workspace, 3);
    assert_eq!(workspace.active_document().unwrap().0.id, fixture.b.id);
    key(&mut workspace, KeyCode::Esc);

    let restored = wait_for_text(&mut workspace, "Continue reading B");
    assert!(!restored.contains("Beginning of notebook"));
}

#[cfg(feature = "project-questions")]
#[test]
fn question_to_notebook_uses_the_shared_reader_and_restores_its_sources() {
    let fixture = Fixture::new();
    fixture.seed_question_at(1);
    let mut workspace = fixture.workspace();
    open_questions(&mut workspace);

    open_reader_action(&mut workspace, "Send to notebook");
    key(&mut workspace, KeyCode::Enter);
    key(&mut workspace, KeyCode::Enter);
    wait_for_text(&mut workspace, "To Agent evaluations");
    click(&mut workspace, "Append");
    wait_for_text(&mut workspace, "Open notebook");
    assert!(draw(&workspace, WIDE).contains(QUESTION));

    let path = fixture
        .library
        .join("workspace/projects")
        .join(fixture.project.to_string())
        .join("notebook.md");
    let captured = fs::read_to_string(&path).unwrap();
    fs::write(
        &path,
        format!("[Another paper](didakt://arxiv/2610.90002/v1)\n\n{captured}"),
    )
    .unwrap();
    fixture.store.unlink_saved(&fixture.a.id).unwrap();

    control(&mut workspace, 'o');
    wait_for_text(&mut workspace, "e  Edit");
    key(&mut workspace, KeyCode::Char('g'));
    wait_for_text(&mut workspace, "2610.90001v1  p. 1");
    key(&mut workspace, KeyCode::Down);
    key(&mut workspace, KeyCode::Enter);
    wait_for_page(&mut workspace, 1);
    assert_eq!(workspace.active_document().unwrap().0.id, fixture.a.id);
    assert!(draw(&workspace, WIDE).contains("Inference budget across agents"));

    key(&mut workspace, KeyCode::Esc);
    wait_for_text(&mut workspace, "2610.90001v1  p. 1");
    key(&mut workspace, KeyCode::Enter);
    wait_for_page(&mut workspace, 1);
    assert_eq!(workspace.active_document().unwrap().0.id, fixture.a.id);
    key(&mut workspace, KeyCode::Esc);
    key(&mut workspace, KeyCode::Esc);
    wait_for_text(&mut workspace, QUESTION);
}

#[test]
fn same_edition_browse_detour_keeps_the_notebook_source_picker() {
    let fixture = Fixture::new();
    fixture.write_notebook("[Budget result](didakt://arxiv/2610.90001/v1?p=2)");
    let mut workspace = fixture.workspace();
    open_notebook(&mut workspace);
    wait_for_text(&mut workspace, "Budget result");
    key(&mut workspace, KeyCode::Char('g'));
    wait_for_text(&mut workspace, "2610.90001v1  p. 2");
    key(&mut workspace, KeyCode::Enter);
    wait_for_page(&mut workspace, 2);

    open_browse_result(&mut workspace, &fixture.a);
    wait_for_page(&mut workspace, 2);
    key(&mut workspace, KeyCode::Esc);
    wait_for_text(&mut workspace, "Subjects");
    key(&mut workspace, KeyCode::Esc);
    wait_for_page(&mut workspace, 2);

    key(&mut workspace, KeyCode::Esc);
    wait_for_text(&mut workspace, "2610.90001v1  p. 2");
    key(&mut workspace, KeyCode::Esc);
    wait_for_text(&mut workspace, "Budget result");
}

#[test]
fn following_a_link_from_edit_preview_cannot_restore_stale_editable_text() {
    let fixture = Fixture::new();
    fixture.write_notebook("[Budget result](didakt://arxiv/2610.90001/v1?p=2)");
    let mut workspace = fixture.workspace();
    open_notebook(&mut workspace);
    wait_for_text(&mut workspace, "Budget result");
    key(&mut workspace, KeyCode::Char('e'));
    control(&mut workspace, 'l');
    click(&mut workspace, "Budget result");
    wait_for_page(&mut workspace, 2);

    let external = "A newer finding was added while the source was open.";
    fixture.write_notebook(external);
    key(&mut workspace, KeyCode::Esc);
    wait_for_text(&mut workspace, external);
    key(&mut workspace, KeyCode::Esc);
    wait_for_text(&mut workspace, "Agent evaluations / Papers");
    assert_eq!(
        fs::read_to_string(fixture.notebook_path()).unwrap(),
        external
    );
}

#[test]
fn another_project_notebook_does_not_replace_the_sources_return_document() {
    let fixture = Fixture::new();
    fixture.write_notebook("[Budget result](didakt://arxiv/2610.90001/v1?p=2)");
    let other_project = "Replication group";
    fixture
        .store
        .apply_project(ProjectCommand::Create {
            name: other_project.into(),
            papers: Vec::new(),
        })
        .unwrap();
    let mut workspace = fixture.workspace();
    open_notebook(&mut workspace);
    click(&mut workspace, "Budget result");
    wait_for_page(&mut workspace, 2);

    start_notebook_excerpt(&mut workspace);
    click(&mut workspace, other_project);
    key(&mut workspace, KeyCode::Enter);
    wait_for_text(&mut workspace, "To Replication group");
    click(&mut workspace, "Append");
    wait_for_text(&mut workspace, "Open notebook");
    control(&mut workspace, 'o');
    wait_for_text(&mut workspace, "Replication group / Notebook");
    wait_for_text(&mut workspace, "Notes on a replication.");

    key(&mut workspace, KeyCode::Esc);
    wait_for_page(&mut workspace, 2);
    key(&mut workspace, KeyCode::Esc);
    let notebook = wait_for_text(&mut workspace, "Budget result");
    assert!(
        notebook.contains("Agent evaluations / Notebook"),
        "{notebook}"
    );
    assert!(!notebook.contains("Notes on a replication."), "{notebook}");
}

#[test]
fn opening_the_same_notebook_after_appending_returns_to_its_existing_view() {
    let fixture = Fixture::new();
    let mut workspace = append_from_notebook_source(&fixture);
    control(&mut workspace, 'o');
    wait_for_text(&mut workspace, "2610.90001v1  p. 2");

    key(&mut workspace, KeyCode::Esc);
    wait_for_text(&mut workspace, "Notes on a replication.");
    key(&mut workspace, KeyCode::Esc);
    wait_for_text(&mut workspace, "Agent evaluations / Papers");
    assert!(workspace.active_document().is_none());
}

#[test]
fn opening_the_appended_source_notebook_closes_the_shortcut_browse_visit() {
    let fixture = Fixture::new();
    let mut workspace = append_from_notebook_source(&fixture);
    prefix(&mut workspace, 'n');
    wait_for_text(&mut workspace, "Subjects");

    control(&mut workspace, 'o');
    wait_for_text(&mut workspace, "2610.90001v1  p. 2");
    key(&mut workspace, KeyCode::Esc);
    wait_for_text(&mut workspace, "Notes on a replication.");
}

fn append_from_notebook_source(fixture: &Fixture) -> Workspace {
    fixture.write_notebook("[Budget result](didakt://arxiv/2610.90001/v1?p=2)");
    let mut workspace = fixture.workspace();
    open_notebook(&mut workspace);
    wait_for_text(&mut workspace, "Budget result");
    key(&mut workspace, KeyCode::Char('g'));
    wait_for_text(&mut workspace, "2610.90001v1  p. 2");
    key(&mut workspace, KeyCode::Enter);
    wait_for_page(&mut workspace, 2);

    start_notebook_excerpt(&mut workspace);
    key(&mut workspace, KeyCode::Enter);
    wait_for_text(&mut workspace, "To Agent evaluations");
    click(&mut workspace, "Append");
    wait_for_text(&mut workspace, "Open notebook");
    workspace
}

#[test]
fn notebook_capture_rechecks_a_project_archived_while_preview_is_open() {
    let fixture = Fixture::new();
    let mut workspace = fixture.workspace();
    workspace.open(fixture.a.clone());
    wait_for_page(&mut workspace, 2);
    start_notebook_excerpt(&mut workspace);
    key(&mut workspace, KeyCode::Enter);
    wait_for_text(&mut workspace, "To Agent evaluations");

    fixture
        .store
        .apply_project(ProjectCommand::Archive(fixture.project))
        .unwrap();
    click(&mut workspace, "Append");
    let failed = wait_for_text(&mut workspace, "This project is no longer available");
    assert!(failed.contains("Notes on a replication."));
    assert!(!fixture.notebook_path().exists());
    key(&mut workspace, KeyCode::Esc);
    wait_for_page(&mut workspace, 2);
}

fn start_notebook_excerpt(workspace: &mut Workspace) {
    open_reader_action(workspace, "Send this page to notebook");
    wait_for_text(workspace, "Excerpt from p. 2");
    assert!(workspace.handle_paste("Notes on a replication.".into()));
    key(workspace, KeyCode::Tab);
    key(workspace, KeyCode::Enter);
}

#[cfg(feature = "project-questions")]
#[test]
fn capture_attach_open_both_sources_resolve_and_restart_through_the_workspace() {
    let fixture = Fixture::new();
    let mut workspace = fixture.workspace();
    workspace.open(fixture.a.clone());
    wait_for_page(&mut workspace, 2);

    open_reader_action(&mut workspace, "Capture project question");
    click(&mut workspace, "New project…");
    assert!(workspace.handle_paste("Abandoned project".into()));
    key(&mut workspace, KeyCode::Enter);
    assert!(workspace.handle_paste("Unsaved draft".into()));
    for _ in 0..3 {
        key(&mut workspace, KeyCode::Esc);
    }
    assert_eq!(fixture.store.load_projects().unwrap().records().len(), 1);

    open_reader_action(&mut workspace, "Capture project question");
    click(&mut workspace, PROJECT);
    let capture = draw(&workspace, WIDE);
    assert!(capture.contains("2610.90001v1") && capture.contains("p.2"));
    assert!(workspace.handle_paste(QUESTION.into()));
    key(&mut workspace, KeyCode::Enter);
    assert!(workspace.handle_paste("q, ?, s".into()));
    key(&mut workspace, KeyCode::Tab);
    key(&mut workspace, KeyCode::Enter);
    wait_for_text(&mut workspace, "Page 2");
    fixture.wait_for_question(&mut workspace, |question| question.origin().is_some());

    workspace.open(fixture.b.clone());
    wait_for_page(&mut workspace, 3);
    open_reader_action(&mut workspace, "Add this page to a question");
    click(&mut workspace, PROJECT);
    key(&mut workspace, KeyCode::Enter);
    let attach = draw(&workspace, WIDE);
    assert!(attach.contains("2610.90002v1") && attach.contains("p.3"));
    click(&mut workspace, "Attach");
    fixture.wait_for_question(&mut workspace, |question| question.evidence().len() == 1);

    key(&mut workspace, KeyCode::Esc);
    open_questions(&mut workspace);
    let questions = draw(&workspace, WIDE);
    assert!(questions.contains("2 sources"));
    assert!(!questions.contains("Remove"));
    key(&mut workspace, KeyCode::Char('x'));
    assert!(draw(&workspace, WIDE).contains(QUESTION));
    click(&mut workspace, "2610.90001v1");
    wait_for_page(&mut workspace, 2);
    key(&mut workspace, KeyCode::Esc);
    click(&mut workspace, "2610.90002v1");
    wait_for_page(&mut workspace, 3);
    key(&mut workspace, KeyCode::Esc);

    key(&mut workspace, KeyCode::Char('r'));
    wait_for_text(&mut workspace, "Resolve question");
    key(&mut workspace, KeyCode::Tab);
    key(&mut workspace, KeyCode::Enter);
    fixture.wait_for_question(&mut workspace, |question| {
        question.state() == QuestionState::Resolved
    });
    wait_for_text(&mut workspace, "No open questions.");
    key(&mut workspace, KeyCode::Char('f'));
    wait_for_text(&mut workspace, "Reopen");
    assert!(draw(&workspace, WIDE).contains("Open questions  0"));
    key(&mut workspace, KeyCode::Char('r'));
    fixture.wait_for_question(&mut workspace, |question| {
        question.state() == QuestionState::Open
    });

    drop(workspace);
    let mut workspace = fixture.workspace();
    open_questions(&mut workspace);
    wait_for_text(&mut workspace, QUESTION);
    let before = fixture.store.load_projects().unwrap();
    let saved = &before.get(fixture.project).unwrap().questions()[0];
    assert_eq!(saved.text(), format!("{QUESTION}\nq, ?, s"));
    assert!(saved.answer().is_none());
    assert_eq!(saved.evidence().len(), 1);

    workspace.open(fixture.b.clone());
    wait_for_page(&mut workspace, 3);
    open_reader_action(&mut workspace, "Add this page to a question");
    click(&mut workspace, PROJECT);
    key(&mut workspace, KeyCode::Enter);
    click(&mut workspace, "Attach");
    let deadline = Instant::now() + CASE_TIMEOUT;
    while draw(&workspace, WIDE).contains("Add this page to a question") {
        assert!(Instant::now() < deadline, "The attachment did not finish");
        workspace.poll();
        thread::sleep(Duration::from_millis(5));
    }
    let after = fixture.store.load_projects().unwrap();
    assert_eq!(
        after.get(fixture.project).unwrap().questions(),
        std::slice::from_ref(saved)
    );
}

#[cfg(feature = "project-questions")]
#[test]
fn changing_a_conflicting_staged_project_name_keeps_the_question_and_origin() {
    let fixture = Fixture::new();
    let mut workspace = fixture.workspace();
    workspace.open(fixture.a.clone());
    wait_for_page(&mut workspace, 2);
    open_reader_action(&mut workspace, "Capture project question");
    click(&mut workspace, "New project…");
    let original_name = "Staged project";
    let draft = "Keep the draft\nAnd its second line";
    assert!(workspace.handle_paste(original_name.into()));
    key(&mut workspace, KeyCode::Enter);
    assert!(workspace.handle_paste(draft.into()));

    fixture
        .store
        .apply_project(ProjectCommand::Create {
            name: original_name.into(),
            papers: Vec::new(),
        })
        .unwrap();
    key(&mut workspace, KeyCode::Tab);
    key(&mut workspace, KeyCode::Enter);
    wait_for_text(&mut workspace, "Project name already exists.");

    key(&mut workspace, KeyCode::Esc);
    wait_for_text(&mut workspace, "Continue");
    key(&mut workspace, KeyCode::End);
    assert!(workspace.handle_paste(" revised".into()));
    key(&mut workspace, KeyCode::Enter);
    let capture = wait_for_text(&mut workspace, "Staged project revised");
    assert!(capture.contains("Keep the draft"));
    assert!(capture.contains("And its second line"));
    assert!(capture.contains("p.2"));

    key(&mut workspace, KeyCode::Tab);
    key(&mut workspace, KeyCode::Enter);
    let deadline = Instant::now() + CASE_TIMEOUT;
    while draw(&workspace, WIDE).contains("Capture project question") {
        assert!(
            Instant::now() < deadline,
            "The revised capture did not finish"
        );
        workspace.poll();
        thread::sleep(Duration::from_millis(5));
    }
    let projects = fixture.store.load_projects().unwrap();
    let revised = projects
        .records()
        .iter()
        .find(|project| project.name() == "Staged project revised");
    let captured = &revised.unwrap().questions()[0];
    assert_eq!(captured.text(), draft);
    assert_eq!(captured.origin().unwrap().paper().id, fixture.a.id);
    assert_eq!(captured.origin().unwrap().page().get(), 2);
}

#[cfg(feature = "project-questions")]
#[test]
fn an_archived_question_project_preserves_the_draft_and_has_no_stale_actions() {
    let fixture = Fixture::new();
    fixture.seed_question();
    let mut workspace = fixture.workspace();
    open_questions(&mut workspace);

    key(&mut workspace, KeyCode::Char('n'));
    wait_for_text(&mut workspace, "Save question");
    assert!(workspace.handle_paste("Read this draft after the race".into()));
    fixture
        .store
        .apply_project(ProjectCommand::Archive(fixture.project))
        .unwrap();
    key(&mut workspace, KeyCode::Tab);
    key(&mut workspace, KeyCode::Enter);
    let failed = wait_for_text(&mut workspace, "Project is archived.");
    assert!(failed.contains("Read this draft after the race"));

    key(&mut workspace, KeyCode::Esc);
    wait_for_text(&mut workspace, "Project unavailable");
    key(&mut workspace, KeyCode::Char('a'));
    assert!(!draw(&workspace, WIDE).contains("New question"));
    key(&mut workspace, KeyCode::Enter);

    let records = fixture.store.load_projects().unwrap();
    let archived = records.get(fixture.project).unwrap();
    assert!(archived.is_archived());
    assert_eq!(archived.questions().len(), 1);
    assert_eq!(archived.questions()[0].text(), QUESTION);
}

#[cfg(feature = "project-questions")]
#[test]
fn source_survives_library_unlink_and_failed_pdf_retry_returns_to_the_question() {
    let fixture = Fixture::new();
    fixture.seed_question();
    let mut workspace = fixture.workspace();
    open_questions(&mut workspace);

    fixture.store.unlink_saved(&fixture.a.id).unwrap();
    click(&mut workspace, "2610.90001v1");
    wait_for_page(&mut workspace, 2);
    key(&mut workspace, KeyCode::Esc);

    let cached = fixture.cache.join("2610.90001v1.pdf");
    fs::remove_file(&cached).unwrap();
    click(&mut workspace, "2610.90001v1");
    wait_for_text(&mut workspace, "PDF failed");
    let short = draw(&workspace, Rect::new(0, 0, 36, 7));
    assert!(short.contains("2610.90001v1") && short.contains("page 2"));
    assert!(short.contains("Retry") && short.contains("Back"));
    let _ = draw(&workspace, WIDE);
    key(&mut workspace, KeyCode::Esc);
    wait_for_text(&mut workspace, QUESTION);

    click(&mut workspace, "2610.90001v1");
    wait_for_text(&mut workspace, "PDF failed");
    fs::write(cached, PROFILE_PDF).unwrap();
    key(&mut workspace, KeyCode::Char('r'));
    wait_for_page(&mut workspace, 2);
    key(&mut workspace, KeyCode::Esc);

    assert!(draw(&workspace, WIDE).contains(QUESTION));
    assert_eq!(
        fixture
            .store
            .load_projects()
            .unwrap()
            .get(fixture.project)
            .unwrap()
            .questions()
            .len(),
        1
    );
}

#[cfg(feature = "project-questions")]
#[test]
fn failed_question_write_keeps_the_draft_and_retry_uses_the_same_origin() {
    let fixture = Fixture::new();
    let mut workspace = fixture.workspace();
    workspace.open(fixture.a.clone());
    wait_for_page(&mut workspace, 2);

    open_reader_action(&mut workspace, "Capture project question");
    click(&mut workspace, PROJECT);
    assert!(workspace.handle_paste(QUESTION.into()));
    key(&mut workspace, KeyCode::Tab);

    let state = fixture.library.join("workspace/research.json");
    let backup = fixture.library.join("workspace/research.backup");
    fs::rename(&state, &backup).unwrap();
    fs::create_dir(&state).unwrap();
    key(&mut workspace, KeyCode::Enter);
    let failed = wait_for_text(&mut workspace, "Retry");
    assert!(failed.contains(QUESTION));
    assert!(failed.contains("2610.90001v1") && failed.contains("p.2"));

    fs::remove_dir(&state).unwrap();
    fs::rename(backup, state).unwrap();
    key(&mut workspace, KeyCode::Enter);
    fixture.wait_for_question(&mut workspace, |question| question.text() == QUESTION);
    wait_for_text(&mut workspace, "Page 2");
    let projects = fixture.store.load_projects().unwrap();
    let questions = projects.get(fixture.project).unwrap().questions();
    assert_eq!(questions.len(), 1);
    assert_eq!(questions[0].origin().unwrap().page().get(), 2);
}

#[cfg(feature = "project-questions")]
#[test]
fn a_conflicting_edit_shows_the_current_question_and_keeps_the_users_draft() {
    use didakt::workspace::questions::QuestionMutation;

    let fixture = Fixture::new();
    fixture.seed_question();
    let mut workspace = fixture.workspace();
    open_questions(&mut workspace);
    key(&mut workspace, KeyCode::Char('a'));
    click(&mut workspace, "Edit question");
    key(&mut workspace, KeyCode::End);
    assert!(workspace.handle_paste(" My draft.".into()));

    let projects = fixture.store.load_projects().unwrap();
    let saved = &projects.get(fixture.project).unwrap().questions()[0];
    fixture
        .store
        .apply_question(QuestionMutation::EditQuestion {
            project: fixture.project,
            question: saved.id(),
            original: QUESTION.into(),
            text: "An edit written in another window".into(),
        })
        .unwrap();

    key(&mut workspace, KeyCode::Tab);
    key(&mut workspace, KeyCode::Enter);
    let conflict = wait_for_text(&mut workspace, "Current: An edit written in another window");
    assert!(conflict.contains("My draft."));
    assert!(conflict.contains("Replace question"));
    let projects = fixture.store.load_projects().unwrap();
    assert_eq!(
        projects.get(fixture.project).unwrap().questions()[0].text(),
        "An edit written in another window"
    );

    key(&mut workspace, KeyCode::Tab);
    key(&mut workspace, KeyCode::Enter);
    fixture.wait_for_question(&mut workspace, |question| {
        question.text().ends_with("My draft.")
    });
}

#[cfg(feature = "project-questions")]
#[test]
fn answering_a_rewritten_question_requires_review_before_saving_the_draft() {
    use didakt::workspace::questions::QuestionMutation;

    let revised_ending = "Which datasets were used for training?";
    let revised = format!("{}\n{revised_ending}", QUESTION.repeat(12));
    let draft = "Both studies used the same inference budget.";

    for resolving in [true, false] {
        let fixture = Fixture::new();
        fixture.seed_question();
        let mut workspace = fixture.workspace();
        open_questions(&mut workspace);
        if resolving {
            key(&mut workspace, KeyCode::Char('r'));
            wait_for_text(&mut workspace, "Resolve question");
        } else {
            key(&mut workspace, KeyCode::Char('a'));
            click(&mut workspace, "Edit answer");
        }
        assert!(workspace.handle_paste(draft.into()));

        let projects = fixture.store.load_projects().unwrap();
        let question = &projects.get(fixture.project).unwrap().questions()[0];
        fixture
            .store
            .apply_question(QuestionMutation::EditQuestion {
                project: fixture.project,
                question: question.id(),
                original: QUESTION.into(),
                text: revised.clone(),
            })
            .unwrap();

        key(&mut workspace, KeyCode::Tab);
        key(&mut workspace, KeyCode::Enter);
        let conflict = wait_for_text(&mut workspace, "Changed in another session.");
        assert!(conflict.contains(draft), "{conflict}");
        assert!(conflict.contains("Review question"), "{conflict}");
        let submit = if resolving {
            "Resolve revised"
        } else {
            "Replace answer"
        };
        assert!(!conflict.contains(submit), "{conflict}");
        let projects = fixture.store.load_projects().unwrap();
        let question = &projects.get(fixture.project).unwrap().questions()[0];
        assert_eq!(question.state(), QuestionState::Open);
        assert_eq!(question.answer(), None);

        click(&mut workspace, "Review question");
        let compact = Rect::new(0, 0, 55, 13);
        let review_start = draw(&workspace, compact);
        assert!(review_start.contains("Revised question"));
        assert!(review_start.contains(QUESTION));
        assert!(!review_start.contains(revised_ending));
        key(&mut workspace, KeyCode::Esc);
        assert!(draw(&workspace, WIDE).contains(draft));
        click(&mut workspace, "Review question");
        draw(&workspace, compact);
        key(&mut workspace, KeyCode::PageDown);
        key(&mut workspace, KeyCode::PageDown);
        assert!(draw(&workspace, compact).contains(revised_ending));
        assert!(!workspace.handle_paste("Do not edit the saved question".into()));

        click(&mut workspace, "Use draft");
        let form = wait_for_text(&mut workspace, submit);
        assert!(form.contains(draft), "{form}");
        let projects = fixture.store.load_projects().unwrap();
        let question = &projects.get(fixture.project).unwrap().questions()[0];
        assert_eq!(question.state(), QuestionState::Open);
        assert_eq!(question.answer(), None);

        key(&mut workspace, KeyCode::Tab);
        key(&mut workspace, KeyCode::Enter);
        fixture.wait_for_question(&mut workspace, |question| {
            question.text() == revised
                && question.answer() == Some(draft)
                && (question.state() == QuestionState::Resolved) == resolving
        });
    }
}

#[cfg(feature = "project-questions")]
#[test]
fn compact_evidence_chooser_attaches_the_displayed_page_and_returns_to_detail() {
    let fixture = Fixture::new();
    fixture.seed_question();
    let mut workspace = fixture.workspace();
    open_questions(&mut workspace);

    let compact = Rect::new(0, 0, 55, 13);
    let initial = draw(&workspace, compact);
    assert!(initial.contains("Details"));
    begin_choosing_evidence(&mut workspace);

    let deadline = Instant::now() + CASE_TIMEOUT;
    while workspace.active_document().is_none() {
        workspace.poll();
        assert!(
            Instant::now() < deadline,
            "The evidence reader did not open"
        );
        thread::sleep(Duration::from_millis(5));
    }
    let (_, _, position) = workspace.active_document().unwrap();
    assert_eq!(position.page, 3);
    let frame = draw(&workspace, compact);
    assert!(frame.contains("Attach this page"));
    assert!(frame.contains("Cancel"));

    let tiny = Rect::new(0, 0, 36, 7);
    let frame = draw(&workspace, tiny);
    let (row, footer) = frame
        .lines()
        .enumerate()
        .find(|(_, line)| line.contains("Attach this page"))
        .unwrap();
    assert!((row as u16) < tiny.bottom() - 1);
    assert!(footer.contains("Cancel"), "{footer}");
    let attach = footer.find("Attach this page").unwrap();
    let column = Line::raw(&footer[..attach]).width() as u16;
    assert!(workspace.handle_mouse(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row: row as u16,
            modifiers: KeyModifiers::NONE,
        },
        tiny
    ));
    key(&mut workspace, KeyCode::Enter);
    fixture.wait_for_question(&mut workspace, |question| question.evidence().len() == 1);
    wait_for_text(&mut workspace, &format!("{PROJECT} / Question"));

    let state = fixture.store.load_projects().unwrap();
    let question = &state.get(fixture.project).unwrap().questions()[0];
    assert_eq!(question.evidence()[0].paper().id, fixture.b.id);
    assert_eq!(question.evidence()[0].page().get(), 3);
    assert!(workspace.active_document().is_none());
    assert!(draw(&workspace, compact).contains("Evidence"));
}

#[cfg(feature = "project-questions")]
#[test]
fn hovering_over_questions_does_not_move_keyboard_focus_from_the_tree() {
    let fixture = Fixture::new();
    fixture.seed_question();
    let mut workspace = fixture.workspace();
    open_questions(&mut workspace);
    prefix(&mut workspace, 'r');

    workspace.handle_mouse(
        MouseEvent {
            kind: MouseEventKind::Moved,
            column: WIDE.width / 2,
            row: WIDE.height / 2,
            modifiers: KeyModifiers::NONE,
        },
        WIDE,
    );
    key(&mut workspace, KeyCode::Char('n'));
    assert!(!draw(&workspace, WIDE).contains("Save question"));
}

#[cfg(feature = "project-questions")]
#[test]
fn clicking_attach_in_the_evidence_reader_works_while_chat_has_focus() {
    let fixture = Fixture::new();
    fixture.seed_question();
    let mut workspace = fixture.workspace();
    open_questions(&mut workspace);
    begin_choosing_evidence(&mut workspace);
    wait_for_text(&mut workspace, "Attach this page");

    prefix(&mut workspace, 'c');
    click(&mut workspace, "Attach this page");
    wait_for_text(&mut workspace, "Add this page to a question");
}

#[cfg(feature = "project-questions")]
#[test]
fn reopening_the_same_pinned_edition_through_browse_keeps_the_question_back_address() {
    let fixture = Fixture::new();
    fixture.seed_question();
    let mut workspace = fixture.workspace();
    open_questions(&mut workspace);
    click(&mut workspace, "2610.90001v1");
    wait_for_page(&mut workspace, 2);

    open_browse_result(&mut workspace, &fixture.a);
    wait_for_page(&mut workspace, 2);
    key(&mut workspace, KeyCode::Esc);
    wait_for_text(&mut workspace, "Subjects");
    key(&mut workspace, KeyCode::Esc);
    wait_for_page(&mut workspace, 2);
    key(&mut workspace, KeyCode::Esc);
    wait_for_text(&mut workspace, QUESTION);
}

#[cfg(feature = "project-questions")]
#[test]
fn choosing_an_evidence_page_preserves_its_target_through_a_browse_detour() {
    let fixture = Fixture::new();
    fixture.seed_question();
    let mut workspace = fixture.workspace();
    open_questions(&mut workspace);
    begin_choosing_evidence(&mut workspace);
    wait_for_text(&mut workspace, "Attach this page");

    open_browse_result(&mut workspace, &fixture.a);
    wait_for_page(&mut workspace, 2);
    key(&mut workspace, KeyCode::Esc);
    assert!(!wait_for_text(&mut workspace, "Subjects").contains("Attach this page"));
    key(&mut workspace, KeyCode::Esc);
    wait_for_text(&mut workspace, "Attach this page");
    key(&mut workspace, KeyCode::Char('a'));
    let actions = wait_for_text(&mut workspace, "Add to queue");
    assert!(actions.contains("╭ Actions"), "{actions}");
    key(&mut workspace, KeyCode::Esc);

    key(&mut workspace, KeyCode::Char('e'));
    wait_for_text(&mut workspace, "Add this page to a question");
    key(&mut workspace, KeyCode::Enter);
    fixture.wait_for_question(&mut workspace, |question| question.evidence().len() == 1);
    wait_for_text(&mut workspace, QUESTION);

    let state = fixture.store.load_projects().unwrap();
    let actual = &state.get(fixture.project).unwrap().questions()[0].evidence()[0];
    assert_eq!(actual.paper().id, fixture.b.id);
    assert_eq!(actual.page().get(), 3);
}

#[cfg(feature = "project-questions")]
#[test]
fn reopening_the_evidence_edition_through_browse_preserves_each_back_stop() {
    let fixture = Fixture::new();
    fixture.seed_question();
    let mut workspace = fixture.workspace();
    open_questions(&mut workspace);
    begin_choosing_evidence(&mut workspace);
    wait_for_text(&mut workspace, "Attach this page");

    open_browse_result(&mut workspace, &fixture.b);
    let frame = wait_for_text(&mut workspace, "Attach this page");
    let footer = frame
        .lines()
        .find(|line| line.contains("Attach this page"))
        .unwrap();
    assert!(footer.contains("Cancel"));
    assert!(!footer.contains("Esc"), "{footer}");
    key(&mut workspace, KeyCode::Esc);
    assert!(!wait_for_text(&mut workspace, "Subjects").contains("Attach this page"));
    key(&mut workspace, KeyCode::Esc);
    wait_for_text(&mut workspace, "Attach this page");

    click(&mut workspace, "Cancel");
    wait_for_text(&mut workspace, QUESTION);
    assert!(workspace.active_document().is_none());
}

#[cfg(feature = "project-questions")]
#[test]
fn held_profile_lock_leaves_question_save_cancelable_and_retryable() {
    let fixture = Fixture::new();
    let mut workspace = fixture.workspace();
    open_questions(&mut workspace);
    key(&mut workspace, KeyCode::Char('n'));
    wait_for_text(&mut workspace, "Save question");
    assert!(workspace.handle_paste("Draft behind the lock".into()));
    key(&mut workspace, KeyCode::Tab);
    let lock = fs::File::open(fixture.library.join(".lock")).unwrap();
    lock.lock().unwrap();
    key(&mut workspace, KeyCode::Enter);
    let message = wait_for_text(&mut workspace, "Library is busy. Try again.");
    assert!(message.contains("Draft behind the lock"));
    key(&mut workspace, KeyCode::Esc);
    wait_for_text(&mut workspace, "No open questions.");
    lock.unlock().unwrap();
    assert!(
        fixture
            .store
            .load_projects()
            .unwrap()
            .get(fixture.project)
            .unwrap()
            .questions()
            .is_empty()
    );

    key(&mut workspace, KeyCode::Char('n'));
    assert!(workspace.handle_paste("Keep this retry".into()));
    key(&mut workspace, KeyCode::Tab);
    lock.lock().unwrap();
    key(&mut workspace, KeyCode::Enter);
    let message = wait_for_text(&mut workspace, "Library is busy. Try again.");
    assert!(message.contains("Keep this retry"));
    lock.unlock().unwrap();
    key(&mut workspace, KeyCode::Enter);
    fixture.wait_for_question(&mut workspace, |record| record.text() == "Keep this retry");
}

#[cfg(feature = "project-questions")]
#[test]
fn out_of_range_page_never_opens_the_last_page_as_a_substitute() {
    let fixture = Fixture::new();
    fixture.seed_question_at(4);
    let mut workspace = fixture.workspace();
    open_questions(&mut workspace);
    click(&mut workspace, "2610.90001v1");

    let failure = wait_for_text(&mut workspace, "PDF has 3 physical pages");
    assert!(failure.contains("page 4"));
    assert!(workspace.active_document().is_none());
    click(&mut workspace, "Back");
    assert!(draw(&workspace, WIDE).contains(QUESTION));
}

struct Fixture {
    _profile: TempDir,
    library: PathBuf,
    cache: PathBuf,
    store: ResearchStore,
    project: ProjectId,
    a: Paper,
    b: Paper,
}

impl Fixture {
    fn new() -> Self {
        let profile = tempfile::tempdir().unwrap();
        let library = profile.path().join("library");
        let cache = profile.path().join("pdf");
        let unavailable = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        fs::create_dir(&cache).unwrap();

        let saved = Library::new(library.clone());
        let a = fixture_paper("2610.90001", "Inference budget across agents", unavailable);
        let b = fixture_paper(
            "2610.90002",
            "Measuring inference under constraints",
            unavailable,
        );
        for (paper, page) in [(&a, 2), (&b, 3)] {
            fs::write(cache.join(format!("{}.pdf", paper.id)), PROFILE_PDF).unwrap();
            saved
                .save(
                    paper.clone(),
                    ReadingPosition {
                        page,
                        ..ReadingPosition::default()
                    },
                )
                .unwrap();
        }
        let store = ResearchStore::new(library.clone());
        let project = store
            .apply_project(ProjectCommand::Create {
                name: PROJECT.into(),
                papers: vec![a.id.clone(), b.id.clone()],
            })
            .unwrap()
            .id;
        fs::write(
            library.join("workspace/pane-sizes.json"),
            format!(r#"{{"sidebar":{SIDEBAR_WIDTH}}}"#),
        )
        .unwrap();

        Self {
            _profile: profile,
            library,
            cache,
            store,
            project,
            a,
            b,
        }
    }

    fn workspace(&self) -> Workspace {
        Workspace::with_profile(self.library.clone(), self.cache.clone()).unwrap()
    }

    fn notebook_path(&self) -> PathBuf {
        self.library
            .join("workspace/projects")
            .join(self.project.to_string())
            .join("notebook.md")
    }

    fn write_notebook(&self, markdown: &str) {
        let path = self.notebook_path();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, markdown).unwrap();
    }

    fn seed_question(&self) {
        self.seed_question_at(2);
    }

    fn seed_question_at(&self, physical_page: usize) {
        use didakt::workspace::questions::{QuestionMutation, QuestionTarget};
        let origin = didakt::paper_source::PaperSource::new(
            self.a.clone(),
            std::num::NonZeroUsize::new(physical_page).unwrap(),
        );
        let question = didakt::project_questions::ProjectQuestion::new(
            QUESTION,
            Some(origin),
            time::OffsetDateTime::UNIX_EPOCH,
        )
        .unwrap();
        self.store
            .apply_question(QuestionMutation::Create {
                project: QuestionTarget::Existing(self.project),
                question,
            })
            .unwrap();
    }

    #[cfg(feature = "project-questions")]
    fn wait_for_question(
        &self,
        workspace: &mut Workspace,
        condition: impl Fn(&didakt::project_questions::ProjectQuestion) -> bool,
    ) {
        #[derive(serde::Deserialize)]
        struct ResearchSnapshot {
            projects: Projects,
        }

        let path = self.library.join("workspace/research.json");
        let deadline = Instant::now() + CASE_TIMEOUT;
        loop {
            workspace.poll();
            // Read the atomic snapshot without contending with the worker's try-lock.
            let state: ResearchSnapshot =
                serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            if state
                .projects
                .get(self.project)
                .unwrap()
                .questions()
                .first()
                .is_some_and(&condition)
            {
                workspace.poll();
                return;
            }

            assert!(
                Instant::now() < deadline,
                "The question write did not reach durable state"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }
}

fn fixture_paper(id: &str, title: &str, unavailable: std::net::SocketAddr) -> Paper {
    Paper {
        id: PaperId::new(id, NonZeroU32::MIN),
        title: title.into(),
        authors: Vec::new(),
        summary: String::new(),
        categories: Vec::new(),
        pdf_url: format!("http://{unavailable}/pdf/{id}v1"),
        published_at: None,
    }
}

fn wait_for_page(workspace: &mut Workspace, page: usize) {
    let deadline = Instant::now() + CASE_TIMEOUT;
    loop {
        workspace.poll();
        if workspace
            .active_document()
            .is_some_and(|(_, _, position)| position.page == page)
        {
            wait_for_text(workspace, "Actions");
            return;
        }
        assert!(
            Instant::now() < deadline,
            "Reader never reached physical page {page}"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(feature = "project-questions")]
fn begin_choosing_evidence(workspace: &mut Workspace) {
    key(workspace, KeyCode::Enter);
    key(workspace, KeyCode::Char('a'));
    for _ in 0..4 {
        key(workspace, KeyCode::Down);
    }
    key(workspace, KeyCode::Enter);
    key(workspace, KeyCode::Down);
    key(workspace, KeyCode::Enter);
}

fn open_browse_result(workspace: &mut Workspace, paper: &Paper) {
    prefix(workspace, 'n');
    wait_for_text(workspace, "Subjects");
    key(workspace, KeyCode::Char('/'));
    assert!(workspace.handle_paste("inference".into()));
    key(workspace, KeyCode::Enter);
    let request = workspace.take_discovery_update().unwrap();
    workspace.finish_discovery(Completion {
        generation: request.generation,
        result: Ok(FeedResults::Papers(vec![paper.clone()])),
    });
    wait_for_text(workspace, &paper.title);
    key(workspace, KeyCode::Enter);
}

fn open_reader_action(workspace: &mut Workspace, action: &str) {
    key(workspace, KeyCode::Char('a'));
    click(workspace, action);
}

fn expand_project(workspace: &mut Workspace) {
    wait_for_text(workspace, PROJECT);
    click(workspace, PROJECT);
    prefix(workspace, 'r');
    key(workspace, KeyCode::Right);
}

#[cfg(feature = "project-questions")]
fn open_questions(workspace: &mut Workspace) {
    expand_project(workspace);
    click(workspace, "Open questions");
    wait_for_text(workspace, "Agent evaluations / Open questions");
}

fn open_notebook(workspace: &mut Workspace) {
    expand_project(workspace);
    click(workspace, "Notebook");
    wait_for_text(workspace, "Agent evaluations / Notebook");
}

fn control(workspace: &mut Workspace, command: char) {
    let event = KeyEvent::new(KeyCode::Char(command), KeyModifiers::CONTROL);
    assert_eq!(workspace.handle_key(event), ControlFlow::Continue(()));
}

fn prefix(workspace: &mut Workspace, command: char) {
    let _ = workspace.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
    key(workspace, KeyCode::Char(command));
}

fn key(workspace: &mut Workspace, code: KeyCode) {
    let _ = workspace.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
}

fn click(workspace: &mut Workspace, label: &str) {
    let frame = wait_for_text(workspace, label);
    let (row, column) = frame
        .lines()
        .enumerate()
        .filter_map(|(row, line)| {
            line.find(label)
                .map(|byte| (row, Line::raw(&line[..byte]).width()))
        })
        .min_by_key(|(row, column)| {
            row.abs_diff(usize::from(WIDE.height / 2))
                + column.abs_diff(usize::from(WIDE.width / 2))
        })
        .unwrap();
    let mouse = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: column as u16,
        row: row as u16,
        modifiers: KeyModifiers::NONE,
    };

    assert!(
        workspace.handle_mouse(mouse, WIDE),
        "No mouse target for {label:?}"
    );
}

fn wait_for_text(workspace: &mut Workspace, needle: &str) -> String {
    let deadline = Instant::now() + CASE_TIMEOUT;
    loop {
        workspace.poll();
        let frame = draw(workspace, WIDE);
        if frame.contains(needle) {
            return frame;
        }

        assert!(Instant::now() < deadline, "{needle:?} was absent:\n{frame}");
        thread::sleep(Duration::from_millis(5));
    }
}

fn draw(workspace: &Workspace, area: Rect) -> String {
    let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    let buffer = terminal.backend().buffer();

    (0..area.height)
        .map(|row| {
            (0..area.width)
                .map(|column| buffer[(column, row)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}
