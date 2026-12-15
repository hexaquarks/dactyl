use std::num::NonZeroU32;

use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::{Terminal, backend::TestBackend};

use super::{ProjectAction, ProjectOption, ProjectUi};
use crate::library::{Library, ReadingPosition, SavedPapers};
use crate::paper::{Paper, PaperId};
use crate::projects::{ProjectCommand, Projects};

#[test]
fn project_creation_cancels_without_a_command_and_keeps_draft_after_failure() {
    let mut ui = ProjectUi::default();
    ui.replace(Projects::default());
    let saved = SavedPapers::default();

    assert!(ui.key(key(KeyCode::Char('n')), &saved).is_none());
    assert!(ui.paste("Agent evaluations"));
    assert!(ui.key(key(KeyCode::Esc), &saved).is_none());
    assert!(!ui.has_dialog());
    assert!(ui.projects().records().is_empty());

    ui.key(key(KeyCode::Char('n')), &saved);
    ui.paste("Agent evaluations");
    assert!(matches!(
        ui.key(key(KeyCode::Enter), &saved),
        Some(ProjectAction::Submit(write))
            if matches!(&write.command, ProjectCommand::Create { name, papers }
                if name == "Agent evaluations" && papers.is_empty())
    ));
    ui.failed("A project with this name already exists.".into());

    let mut terminal = Terminal::new(TestBackend::new(36, 7)).unwrap();
    draw_dialog(&ui, &saved, &mut terminal);
    let screen = terminal.backend().to_string();
    assert!(screen.contains("Agent evaluations"), "{screen}");
    assert!(
        screen.contains("already exists") || screen.contains("with this name"),
        "{screen}"
    );
    assert!(ui.projects().records().is_empty());
}

#[test]
fn picker_can_filter_multiple_editions_without_losing_a_checked_row() {
    let profile = tempfile::tempdir().unwrap();
    let library = Library::new(profile.path().join("library"));
    let first = paper("Budget Study", NonZeroU32::MIN);
    let second = paper("Replication Study", NonZeroU32::new(2).unwrap());
    for paper in [&first, &second] {
        library
            .save(paper.clone(), ReadingPosition::default())
            .unwrap();
    }
    let saved = library.load().unwrap();

    let mut projects = Projects::default();
    let project = projects.create("Agent evaluations").unwrap();
    let mut ui = ProjectUi::default();
    ui.replace(projects);

    ui.show_add(project);
    for (width, height, label) in [(58, 18, "Space  Toggle"), (40, 12, "Space")] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        draw_dialog(&ui, &saved, &mut terminal);
        let picker = terminal.backend().to_string();
        assert!(picker.contains(label), "{picker}");
    }

    ui.key(key(KeyCode::Char(' ')), &saved);
    ui.key(key(KeyCode::Tab), &saved);
    assert!(ui.paste("Replication"));
    assert!(ui.key(key(KeyCode::Enter), &saved).is_none());
    ui.key(key(KeyCode::Char(' ')), &saved);

    ui.key(key(KeyCode::Tab), &saved);
    assert!(ui.paste("-no-matches"));
    let repeat = KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Repeat);
    assert!(ui.key(key(KeyCode::Enter), &saved).is_none());
    assert!(ui.key(repeat, &saved).is_none());
    assert!(ui.has_dialog());

    let Some(ProjectAction::Submit(write)) = ui.key(key(KeyCode::Enter), &saved) else {
        panic!("Enter on the paper list should submit the checked papers");
    };
    let ProjectCommand::Add { id, papers } = &write.command else {
        panic!("Expected an Add command");
    };

    assert_eq!(*id, project);
    assert_eq!(papers, &[first.id, second.id]);
}

#[test]
fn from_unsaved_source_new_project_remains_staged_until_submit() {
    let saved = SavedPapers::default();
    let paper = paper("Budget Study", NonZeroU32::MIN);
    let mut ui = ProjectUi::default();
    ui.replace(Projects::default());
    ui.show_destinations(paper.clone(), false, ReadingPosition::default());

    assert!(ui.key(key(KeyCode::Enter), &saved).is_none());
    assert!(ui.paste("Derivation"));
    assert!(ui.key(key(KeyCode::Esc), &saved).is_none());
    assert!(ui.has_dialog());
    assert!(ui.projects().records().is_empty());

    ui.key(key(KeyCode::Enter), &saved);
    ui.paste("Agent evaluations");
    assert!(matches!(
        ui.key(key(KeyCode::Enter), &saved),
        Some(ProjectAction::Submit(write))
            if write.ensure_saved.as_ref().is_some_and(|source| source.paper == paper)
                && matches!(&write.command, ProjectCommand::Create { name, papers }
                    if name == "Agent evaluations" && papers == &[paper.id])
    ));
}

#[test]
fn manager_filters_archived_projects_and_exposes_restore_for_the_selected_id() {
    let mut projects = Projects::default();
    let active = projects.create("Agent evaluations").unwrap();
    let archived = projects.create("Replication").unwrap();
    projects.archive(archived).unwrap();

    let mut ui = ProjectUi::default();
    ui.replace(projects);
    let saved = SavedPapers::default();
    assert!(matches!(
        ui.key(key(KeyCode::Enter), &saved),
        Some(ProjectAction::Open(active_id)) if active_id == active
    ));

    ui.key(key(KeyCode::Char('f')), &saved);
    assert!(ui.key(key(KeyCode::Enter), &saved).is_none());
    assert_eq!(ui.options(), [ProjectOption::Restore(archived)]);
}

#[test]
fn project_picker_mouse_uses_the_drawn_popup_row_and_cancel_button() {
    let saved = SavedPapers::default();
    let paper = paper("Budget Study", NonZeroU32::MIN);
    let mut projects = Projects::default();
    let existing = projects.create("Agent evaluations").unwrap();
    projects.add_papers(existing, [paper.id.clone()]).unwrap();

    let mut ui = ProjectUi::default();
    ui.replace(projects);
    ui.show_destinations(paper, true, ReadingPosition::default());

    let mut terminal = Terminal::new(TestBackend::new(55, 13)).unwrap();
    draw_dialog(&ui, &saved, &mut terminal);
    let screen = terminal.backend().to_string();
    assert!(screen.contains("Already added"), "{screen}");
    assert!(ui.mouse(click(&screen, "New project"), &saved).is_none());

    draw_dialog(&ui, &saved, &mut terminal);
    let screen = terminal.backend().to_string();
    assert!(screen.contains("Project name"), "{screen}");
    assert!(ui.mouse(click(&screen, "Cancel"), &saved).is_none());
    assert!(ui.has_dialog());
    assert_eq!(ui.projects().records().len(), 1);
}

fn draw_dialog(ui: &ProjectUi, saved: &SavedPapers, terminal: &mut Terminal<TestBackend>) {
    terminal.draw(|frame| ui.draw_dialog(frame, saved)).unwrap();
}

fn click(screen: &str, label: &str) -> MouseEvent {
    let (row, line) = screen
        .lines()
        .enumerate()
        .find(|(_, line)| line.contains(label))
        .unwrap();
    let column = line.split_once(label).unwrap().0.chars().count() as u16;
    MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row: row as u16,
        modifiers: KeyModifiers::NONE,
    }
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn paper(title: &str, version: NonZeroU32) -> Paper {
    Paper {
        id: PaperId::new("2611.34934", version),
        title: title.into(),
        authors: vec!["Fixture Author".into()],
        summary: String::new(),
        categories: vec!["cs.AI".into()],
        pdf_url: "offline".into(),
        published_at: None,
    }
}

#[test]
fn rename_keeps_the_selected_project_after_it_moves_in_sorted_order() {
    let mut projects = Projects::default();
    let selected = projects.create("Agent evaluations").unwrap();
    projects.create("Replication").unwrap();

    let mut ui = ProjectUi::default();
    ui.replace(projects.clone());
    assert_eq!(ui.options()[0], ProjectOption::Rename(selected));

    projects.rename(selected, "Zeta").unwrap();
    ui.completed(projects, "Renamed to Zeta".into());

    assert_eq!(ui.options()[0], ProjectOption::Rename(selected));
}

#[test]
fn unlink_confirmation_displays_the_edition_at_the_smallest_size() {
    let mut projects = Projects::default();
    let long_name = "Research notes and evaluation planning ".repeat(8);
    let project = projects.create(&long_name).unwrap();
    let paper = paper("Budget Study", NonZeroU32::MIN);
    projects.add_papers(project, [paper.id.clone()]).unwrap();

    let mut ui = ProjectUi::default();
    ui.replace(projects);
    ui.show_remove(project, &paper);
    let mut terminal = Terminal::new(TestBackend::new(36, 7)).unwrap();
    draw_dialog(&ui, &SavedPapers::default(), &mut terminal);

    let screen = terminal.backend().to_string();
    assert!(screen.contains(&paper.id.to_string()), "{screen}");
    assert!(screen.contains("Cancel"), "{screen}");
}

#[test]
fn manager_keeps_the_retry_control_and_wheel_moves_the_drawn_list() {
    let mut ui = ProjectUi::default();
    ui.load_failed("Profile unavailable".into());
    assert!(!ui.can_add_to_project());
    let saved = SavedPapers::default();
    assert!(matches!(
        ui.key(key(KeyCode::Char('r')), &saved),
        Some(ProjectAction::Refresh)
    ));

    let mut projects = Projects::default();
    let first = projects.create("Agent evaluations").unwrap();
    let second = projects.create("Replication").unwrap();
    ui.replace(projects);
    assert!(ui.can_add_to_project());

    let mut terminal = Terminal::new(TestBackend::new(55, 13)).unwrap();
    terminal
        .draw(|frame| ui.draw_manager(frame, frame.area(), true))
        .unwrap();
    let screen = terminal.backend().to_string();
    let wheel = MouseEvent {
        kind: MouseEventKind::ScrollDown,
        ..click(&screen, "Agent evaluations")
    };
    ui.mouse(wheel, &saved);
    assert_eq!(ui.options()[0], ProjectOption::Rename(first));
    ui.key(key(KeyCode::Char('j')), &saved);
    assert_eq!(ui.options()[0], ProjectOption::Rename(second));

    ui.choose_option(ProjectOption::Archive(second));
    draw_dialog(&ui, &saved, &mut terminal);
    assert!(terminal.backend().to_string().contains("Archive project?"));
}

#[test]
fn name_editing_keeps_option_characters_and_ignores_a_line_break_command() {
    let mut ui = ProjectUi::default();
    ui.replace(Projects::default());
    let saved = SavedPapers::default();
    ui.key(key(KeyCode::Char('n')), &saved);
    ui.paste("Study ");
    ui.key(
        KeyEvent::new(KeyCode::Char('m'), KeyModifiers::CONTROL),
        &saved,
    );
    ui.key(KeyEvent::new(KeyCode::Char('é'), KeyModifiers::ALT), &saved);

    assert!(matches!(
        ui.key(key(KeyCode::Enter), &saved),
        Some(ProjectAction::Submit(write))
            if matches!(&write.command, ProjectCommand::Create { name, .. } if name == "Study é")
    ));
}

#[test]
fn add_picker_drops_editions_that_disappear_from_saved() {
    let profile = tempfile::tempdir().unwrap();
    let library = Library::new(profile.path().join("library"));
    let paper = paper("Budget Study", NonZeroU32::MIN);
    library
        .save(paper.clone(), ReadingPosition::default())
        .unwrap();

    let mut projects = Projects::default();
    let project = projects.create("Agent evaluations").unwrap();
    let mut ui = ProjectUi::default();
    ui.replace(projects);
    ui.show_add(project);
    ui.key(key(KeyCode::Char(' ')), &library.load().unwrap());

    library.remove(&paper.id).unwrap();
    let saved = library.load().unwrap();
    ui.reconcile_saved(&saved);
    assert!(ui.key(key(KeyCode::Enter), &saved).is_none());

    let mut terminal = Terminal::new(TestBackend::new(55, 13)).unwrap();
    draw_dialog(&ui, &saved, &mut terminal);
    let picker = terminal.backend().to_string();
    assert!(picker.contains("Add selected (0)"));
    assert!(!picker.contains("Space  Toggle"), "{picker}");
}

#[test]
fn pending_restore_cannot_open_an_unrelated_project_dialog() {
    let mut projects = Projects::default();
    let restored = projects.create("Replication").unwrap();
    projects.archive(restored).unwrap();
    let mut ui = ProjectUi::default();
    ui.replace(projects);

    assert!(matches!(
        ui.choose_option(ProjectOption::Restore(restored)),
        Some(ProjectAction::Submit(_))
    ));
    assert!(ui.options().is_empty());
    assert!(ui.choose_option(ProjectOption::Restore(restored)).is_none());
    ui.show_destinations(
        paper("Source paper", NonZeroU32::MIN),
        false,
        ReadingPosition::default(),
    );
    assert!(!ui.has_dialog());
}
