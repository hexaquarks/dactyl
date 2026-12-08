use std::num::{NonZeroU32, NonZeroUsize};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use dactyl::paper::{Paper, PaperId};
use dactyl::paper_source::PaperSource;
use dactyl::project_questions::ProjectQuestion;
use dactyl::workspace::questions::{
    QuestionAction, QuestionEffect, QuestionMutation, QuestionProject, QuestionTarget,
    QuestionWorkspace,
};
use ratatui::{Terminal, backend::TestBackend, layout::Rect};
use time::OffsetDateTime;

const PROJECT: u8 = 1;
const SECOND_PROJECT: u8 = 2;
const QUESTION: &str = "Did both studies use the same inference budget?";
const ANSWER: &str = "Both studies used 100 samples.";

#[test]
fn capture_pastes_printable_keys_and_keeps_its_exact_source_and_id_on_retry() {
    let project = project(PROJECT, &[]);
    let origin = source("2610.90001", 6);
    let mut workspace = QuestionWorkspace::default();
    workspace.begin_capture(origin.clone(), Some(PROJECT), &[project]);

    assert!(workspace.paste("q, ?, s"));
    assert!(key(&mut workspace, KeyCode::Enter, &[project]).is_none());
    assert!(workspace.paste(QUESTION));
    assert!(key(&mut workspace, KeyCode::Tab, &[project]).is_none());

    let first = key(&mut workspace, KeyCode::Enter, &[project]).unwrap();
    let (target, saved) = capture(first);
    assert_eq!(target, QuestionTarget::Existing(PROJECT));
    assert_eq!(saved.origin(), Some(&origin));
    assert_eq!(saved.text(), format!("q, ?, s\n{QUESTION}"));

    workspace.write_failed("Workspace is busy. Retry.");
    assert!(screen(&workspace, &[project], 55, 13).contains("Workspace is busy. Retry."));
    let (target, retried) = capture(key(&mut workspace, KeyCode::Enter, &[project]).unwrap());

    assert_eq!(target, QuestionTarget::Existing(PROJECT));
    assert_eq!(retried, saved);
}

#[test]
fn cancelled_new_project_capture_never_emits_a_write() {
    let mut workspace = QuestionWorkspace::<u8>::default();
    workspace.begin_capture(source("2610.90001", 6), None, &[]);

    assert!(screen(&workspace, &[], 36, 7).contains("New project"));
    assert!(key(&mut workspace, KeyCode::Enter, &[]).is_none());
    assert!(workspace.paste("Untouched project"));
    assert!(key(&mut workspace, KeyCode::Enter, &[]).is_none());

    assert!(workspace.paste(QUESTION));
    assert!(key(&mut workspace, KeyCode::Esc, &[]).is_none());
    assert!(screen(&workspace, &[], 36, 7).contains("New project"));
    assert!(key(&mut workspace, KeyCode::Esc, &[]).is_none());
    assert!(screen(&workspace, &[], 36, 7).contains("Choose project"));
    assert!(key(&mut workspace, KeyCode::Esc, &[]).is_none());
    assert!(!workspace.overlay_open());
}

#[test]
fn compact_question_detail_opens_exact_source_and_restores_list_selection() {
    let origin = source("2610.90001", 6);
    let saved = question(Some(origin.clone()));
    let project = project(PROJECT, std::slice::from_ref(&saved));
    let mut workspace = QuestionWorkspace::default();
    workspace.show_project(PROJECT);

    let list = screen(&workspace, &[project], 55, 13);
    assert!(list.contains("Open"));
    assert!(list.contains("1 source"));
    assert!(key(&mut workspace, KeyCode::Enter, &[project]).is_none());

    let detail = screen(&workspace, &[project], 55, 13);
    assert!(detail.contains("Origin"));
    assert!(detail.contains("2610.90001v1"));
    let effect = key(&mut workspace, KeyCode::Enter, &[project]).unwrap();
    assert!(matches!(effect, QuestionEffect::OpenSource(source) if source == origin));

    assert!(key(&mut workspace, KeyCode::Esc, &[project]).is_none());
    assert_eq!(
        workspace.selected_question(&[project]).unwrap().id(),
        saved.id()
    );
}

#[test]
fn attachment_requires_explicit_project_question_and_confirmation() {
    let saved = question(None);
    let projects = [
        project(PROJECT, &[]),
        project(SECOND_PROJECT, std::slice::from_ref(&saved)),
    ];
    let mut workspace = QuestionWorkspace::default();
    let evidence = source("2610.90002", 9);
    workspace.begin_attachment(evidence.clone(), None, &projects);

    assert!(key(&mut workspace, KeyCode::Down, &projects).is_none());
    assert!(key(&mut workspace, KeyCode::Enter, &projects).is_none());
    assert!(key(&mut workspace, KeyCode::Enter, &projects).is_none());
    assert!(screen(&workspace, &projects, 80, 24).contains("2610.90002v1"));

    let effect = key(&mut workspace, KeyCode::Enter, &projects).unwrap();
    assert!(matches!(
        effect,
        QuestionEffect::Write(QuestionMutation::Attach { project, question, source })
            if project == SECOND_PROJECT && question == saved.id() && source == evidence
    ));
}

#[test]
fn attachment_escape_restores_the_selected_project_and_question_picker() {
    let saved = question(None);
    let projects = [
        project(PROJECT, std::slice::from_ref(&saved)),
        project(SECOND_PROJECT, std::slice::from_ref(&saved)),
    ];
    let mut workspace = QuestionWorkspace::default();
    workspace.begin_attachment(source("2610.90002", 9), None, &projects);

    key(&mut workspace, KeyCode::Down, &projects);
    key(&mut workspace, KeyCode::Enter, &projects);
    key(&mut workspace, KeyCode::Enter, &projects);
    assert!(screen(&workspace, &projects, 55, 13).contains("Add this page to a question"));

    key(&mut workspace, KeyCode::Esc, &projects);
    assert!(screen(&workspace, &projects, 55, 13).contains("Choose question"));
    key(&mut workspace, KeyCode::Esc, &projects);
    assert!(screen(&workspace, &projects, 55, 13).contains("❯ Second project"));
}

#[test]
fn reader_project_is_a_preference_for_attachment_and_never_hides_other_projects() {
    let saved = question(None);
    let projects = [
        project(PROJECT, &[]),
        project(SECOND_PROJECT, std::slice::from_ref(&saved)),
    ];
    let mut workspace = QuestionWorkspace::default();
    workspace.begin_attachment(source("2610.90002", 9), Some(PROJECT), &projects);

    let chooser = screen(&workspace, &projects, 55, 13);
    assert!(chooser.contains("Second project"));
    key(&mut workspace, KeyCode::Enter, &projects);
    assert!(screen(&workspace, &projects, 55, 13).contains(QUESTION));
}

#[test]
fn an_offscreen_source_requires_selection_and_resolve_returns_to_the_list() {
    let origin = source("2610.90001", 6);
    let mut saved = ProjectQuestion::new(
        &format!("{QUESTION}\n{}", "More question context.\n".repeat(10)),
        Some(origin.clone()),
        OffsetDateTime::UNIX_EPOCH,
    )
    .unwrap();
    let mut workspace = QuestionWorkspace::default();
    workspace.show_project(PROJECT);
    let projects = [project(PROJECT, std::slice::from_ref(&saved))];

    key(&mut workspace, KeyCode::Enter, &projects);
    let compact = screen(&workspace, &projects, 36, 7);
    assert!(!compact.contains("2610.90001v1"));
    assert!(key(&mut workspace, KeyCode::Enter, &projects).is_none());
    key(&mut workspace, KeyCode::Down, &projects);
    assert!(screen(&workspace, &projects, 36, 7).contains("2610.90001v1"));
    assert!(matches!(
        key(&mut workspace, KeyCode::Enter, &projects),
        Some(QuestionEffect::OpenSource(source)) if source == origin
    ));

    workspace.activate(QuestionAction::Resolve, &projects);
    key(&mut workspace, KeyCode::Tab, &projects);
    key(&mut workspace, KeyCode::Enter, &projects);
    assert!(saved.resolve("", OffsetDateTime::UNIX_EPOCH));
    workspace.write_succeeded();
    let projects = [project(PROJECT, std::slice::from_ref(&saved))];
    assert!(screen(&workspace, &projects, 55, 13).contains("No open questions."));
}

#[test]
fn resolve_form_allows_an_answer_and_reopen_is_available_in_resolved_filter() {
    let mut saved = question(None);
    let mut workspace = QuestionWorkspace::default();
    workspace.show_project(PROJECT);
    let projects = [project(PROJECT, std::slice::from_ref(&saved))];

    workspace.activate(QuestionAction::Resolve, &projects);
    assert!(workspace.paste(ANSWER));
    assert!(key(&mut workspace, KeyCode::Tab, &projects).is_none());
    let effect = key(&mut workspace, KeyCode::Enter, &projects).unwrap();
    assert!(matches!(
        effect,
        QuestionEffect::Write(QuestionMutation::Resolve { project, question, answer, .. })
            if project == PROJECT && question == saved.id() && answer == ANSWER
    ));

    assert!(saved.resolve(ANSWER, OffsetDateTime::UNIX_EPOCH));
    workspace.write_succeeded();
    let projects = [project(PROJECT, std::slice::from_ref(&saved))];
    key(&mut workspace, KeyCode::Char('f'), &projects);
    assert!(screen(&workspace, &projects, 100, 24).contains("Reopen"));

    let effect = key(&mut workspace, KeyCode::Char('r'), &projects).unwrap();
    assert!(matches!(
        effect,
        QuestionEffect::Write(QuestionMutation::Reopen { project, question, .. })
            if project == PROJECT && question == saved.id()
    ));
}

#[test]
fn stale_question_edits_preserve_current_text_and_concurrent_evidence() {
    let mut earlier = question(None);
    let existing = earlier.text().to_owned();
    let evidence = source("2610.90002", 9);
    assert!(earlier.attach_evidence(evidence.clone(), OffsetDateTime::UNIX_EPOCH));
    let mut entries = vec![earlier.clone()];
    let edit = QuestionMutation::EditQuestion {
        project: PROJECT,
        question: earlier.id(),
        original: existing,
        text: "A changed question".into(),
    };

    assert!(
        edit.apply(&mut entries, OffsetDateTime::UNIX_EPOCH)
            .unwrap()
    );
    assert_eq!(entries[0].evidence(), &[evidence]);

    let stale = QuestionMutation::EditQuestion {
        project: PROJECT,
        question: earlier.id(),
        original: earlier.text().to_owned(),
        text: "A stale edit".into(),
    };
    assert!(
        stale
            .apply(&mut entries, OffsetDateTime::UNIX_EPOCH)
            .is_err()
    );
    assert_eq!(entries[0].text(), "A changed question");
}

#[test]
fn mouse_uses_the_rendered_source_and_filter_hits_at_wide_and_short_sizes() {
    let source = source("2610.90001", 6);
    let saved = question(Some(source.clone()));
    let projects = [project(PROJECT, std::slice::from_ref(&saved))];
    let mut workspace = QuestionWorkspace::default();
    workspace.show_project(PROJECT);

    let wide = screen(&workspace, &projects, 160, 44);
    assert!(wide.contains("Agent evaluations / Open questions"));
    assert!(wide.contains("Did both studies"));
    assert!(wide.contains("Evidence"));
    let click = click_text(&wide, "2610.90001v1");
    assert!(
        matches!(workspace.mouse(click, &projects), Some(QuestionEffect::OpenSource(opened)) if opened == source)
    );

    assert!(key(&mut workspace, KeyCode::Esc, &projects).is_none());
    let short = screen(&workspace, &projects, 36, 7);
    assert!(short.contains("Actions"));
    let click = click_text(&short, "Resolved");
    assert!(workspace.mouse(click, &projects).is_none());
    assert!(screen(&workspace, &projects, 55, 13).contains("No resolved questions."));
}

#[test]
fn a_stale_source_hit_cannot_open_another_questions_same_numbered_row() {
    let first = question(Some(source("2610.90001", 6)));
    let second = question(Some(source("2610.90002", 9)));
    let mut questions = [first, second];
    let projects = [project(PROJECT, &questions)];
    let mut workspace = QuestionWorkspace::default();
    workspace.show_project(PROJECT);

    let wide = screen(&workspace, &projects, 160, 44);
    let click = click_text(&wide, "2610.90001v1");

    questions[0].resolve("", OffsetDateTime::UNIX_EPOCH);
    let projects = [project(PROJECT, &questions)];
    assert!(workspace.mouse(click, &projects).is_none());
}

#[test]
fn a_stale_reopen_button_cannot_reopen_a_different_question() {
    let mut questions = [question(None), question(None)];
    for question in &mut questions {
        question.resolve("", OffsetDateTime::UNIX_EPOCH);
    }
    let projects = [project(PROJECT, &questions)];
    let mut workspace = QuestionWorkspace::default();
    workspace.show_project(PROJECT);
    key(&mut workspace, KeyCode::Char('f'), &projects);

    let wide = screen(&workspace, &projects, 160, 44);
    let reopen = click_text(&wide, "r  Reopen");
    let details = click_text(&wide, "Enter  Details");
    let actions = click_text(&wide, "Actions");

    questions[0].reopen(OffsetDateTime::UNIX_EPOCH);
    let projects = [project(PROJECT, &questions)];
    assert!(workspace.mouse(reopen, &projects).is_none());
    assert!(workspace.mouse(details, &projects).is_none());
    assert!(workspace.mouse(actions, &projects).is_none());

    let wide = screen(&workspace, &projects, 160, 44);
    assert!(wide.contains("Enter  Details"));
    let current = click_text(&wide, "r  Reopen");
    assert!(matches!(
        workspace.mouse(current, &projects),
        Some(QuestionEffect::Write(QuestionMutation::Reopen { question, .. }))
            if question == questions[1].id()
    ));
}

#[test]
fn evidence_picker_keeps_same_title_editions_distinguishable_in_compact_layouts() {
    let saved = question(None);
    let paper = source("2610.90002", 9);
    let mut first = paper.paper().clone();
    first.title = "A long study title shared by both editions and clipped at small widths".into();
    let mut second = first.clone();
    second.id = PaperId::new(first.id.arxiv_id(), NonZeroU32::new(2).unwrap());
    let papers = [&first, &second];
    let mut project = project(PROJECT, std::slice::from_ref(&saved));
    project.papers = &papers;
    let projects = [project];
    let mut workspace = QuestionWorkspace::default();
    workspace.show_project(PROJECT);
    workspace.activate(QuestionAction::AddEvidence, &projects);

    let compact = screen(&workspace, &projects, 80, 24);
    assert!(compact.contains("2610.90002v1"));
    assert!(compact.contains("2610.90002v2"));

    let tiny = screen(&workspace, &projects, 36, 7);
    assert!(tiny.contains("2610.90002v1"));
    let second_row = click_text(&tiny, "2610.90002v2");
    assert!(matches!(
        workspace.mouse(second_row, &projects),
        Some(QuestionEffect::ChooseEvidencePage { paper, .. }) if paper.id == second.id
    ));
}

#[test]
fn evidence_paper_picker_returns_to_the_original_question_after_confirmation_or_cancel() {
    let saved = question(None);
    let evidence = source("2610.90002", 9);
    let papers = [evidence.paper()];
    let mut project = project(PROJECT, std::slice::from_ref(&saved));
    project.papers = &papers;
    let projects = [project];
    let mut workspace = QuestionWorkspace::default();
    workspace.show_project(PROJECT);

    workspace.activate(QuestionAction::AddEvidence, &projects);
    let chooser = screen(&workspace, &projects, 55, 13);
    let click = click_text(&chooser, &evidence.paper().title);
    let effect = workspace.mouse(click, &projects).unwrap();
    assert!(matches!(
        effect,
        QuestionEffect::ChooseEvidencePage { project, question, paper }
            if project == PROJECT && question == saved.id() && paper == *evidence.paper()
    ));

    assert!(workspace.begin_evidence_confirmation(
        evidence.clone(),
        PROJECT,
        saved.id(),
        &projects
    ));
    assert!(matches!(
        key(&mut workspace, KeyCode::Esc, &projects),
        Some(QuestionEffect::BackFromEvidence)
    ));
    assert!(workspace.begin_evidence_confirmation(
        evidence.clone(),
        PROJECT,
        saved.id(),
        &projects
    ));
    let effect = key(&mut workspace, KeyCode::Enter, &projects).unwrap();
    assert!(matches!(
        effect,
        QuestionEffect::Write(QuestionMutation::Attach { project, question, source })
            if project == PROJECT && question == saved.id() && source == evidence
    ));
    assert!(matches!(
        workspace.write_succeeded(),
        Some(QuestionEffect::BackFromEvidence)
    ));
}

fn project(id: u8, questions: &[ProjectQuestion]) -> QuestionProject<'_, u8> {
    QuestionProject {
        id,
        name: if id == PROJECT {
            "Agent evaluations"
        } else {
            "Second project"
        },
        questions,
        papers: &[],
    }
}

fn question(origin: Option<PaperSource>) -> ProjectQuestion {
    ProjectQuestion::new(QUESTION, origin, OffsetDateTime::UNIX_EPOCH).unwrap()
}

fn source(id: &str, page: usize) -> PaperSource {
    PaperSource::new(
        Paper {
            id: PaperId::new(id, NonZeroU32::MIN),
            title: "Inference budget measurements".into(),
            authors: Vec::new(),
            summary: String::new(),
            categories: Vec::new(),
            pdf_url: format!("https://arxiv.org/pdf/{id}v1"),
            published_at: None,
        },
        NonZeroUsize::new(page).unwrap(),
    )
}

fn key(
    workspace: &mut QuestionWorkspace<u8>,
    code: KeyCode,
    projects: &[QuestionProject<'_, u8>],
) -> Option<QuestionEffect<u8>> {
    workspace.key(KeyEvent::new(code, KeyModifiers::NONE), projects)
}

fn click_text(screen: &str, label: &str) -> MouseEvent {
    let (row, line, position) = screen
        .lines()
        .enumerate()
        .find_map(|(row, line)| line.find(label).map(|position| (row, line, position)))
        .unwrap_or_else(|| panic!("Could not find {label:?} in {screen:?}"));
    let column = line[..position].chars().count();

    MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: column as u16,
        row: row as u16,
        modifiers: KeyModifiers::NONE,
    }
}

fn capture(effect: QuestionEffect<u8>) -> (QuestionTarget<u8>, ProjectQuestion) {
    match effect {
        QuestionEffect::Write(QuestionMutation::Create { project, question }) => {
            (project, question)
        }
        _ => panic!("Expected to create a question"),
    }
}

fn screen(
    workspace: &QuestionWorkspace<u8>,
    projects: &[QuestionProject<'_, u8>],
    width: u16,
    height: u16,
) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| {
            let area = Rect::new(0, 0, width, height);
            workspace.draw(frame, area, projects, true);
            workspace.draw_overlay(frame, area);
        })
        .unwrap();
    terminal_text(terminal.backend())
}

fn terminal_text(backend: &TestBackend) -> String {
    let buffer = backend.buffer();
    (0..buffer.area.height)
        .map(|row| {
            (0..buffer.area.width)
                .map(|column| buffer[(column, row)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}
