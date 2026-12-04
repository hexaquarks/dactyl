use std::fs;
use std::num::NonZeroU32;
use std::thread;
use std::time::{Duration, Instant};

use dactyl::library::{Library, ReadingPosition};
use dactyl::paper::{Paper, PaperId};
use dactyl::projects::{ProjectError, Projects};
use dactyl::workspace::Workspace;
use uuid::{Uuid, Version};

const READER_OPEN_TIMEOUT: Duration = Duration::from_secs(5);
const READER_POLL_INTERVAL: Duration = Duration::from_millis(5);

#[test]
fn creation_trims_names_and_generates_distinct_project_ids() {
    let mut projects = Projects::default();
    let first = projects.create("  Agent evaluations \t").unwrap();
    let second = projects.create("Replication").unwrap();

    assert_ne!(first, second);
    let displayed_id = first.to_string();
    let uuid = Uuid::parse_str(&displayed_id).unwrap();
    let canonical_id = uuid.hyphenated().to_string();
    assert_eq!(uuid.get_version(), Some(Version::Random));
    assert_eq!(displayed_id, canonical_id);
    assert_eq!(serde_json::to_value(first).unwrap(), canonical_id);

    let project = projects.get(first).unwrap();
    assert_eq!(project.name(), "Agent evaluations");
    assert!(!project.is_archived());
    assert!(project.papers().is_empty());
}

#[test]
fn invalid_creation_and_rename_leave_existing_records_intact() {
    let mut projects = Projects::default();
    let first = projects.create("Agent evaluations").unwrap();
    let second = projects.create("Replication").unwrap();

    assert_eq!(projects.create(" \t\n "), Err(ProjectError::BlankName));
    assert_eq!(
        projects.create(" agent EVALUATIONS  "),
        Err(ProjectError::DuplicateName)
    );
    assert_eq!(projects.rename(first, " "), Err(ProjectError::BlankName));
    assert_eq!(
        projects.rename(first, " replication "),
        Err(ProjectError::DuplicateName)
    );
    assert_eq!(projects.records().len(), 2);
    assert_eq!(projects.get(first).unwrap().name(), "Agent evaluations");
    assert_eq!(projects.get(second).unwrap().name(), "Replication");
}

#[test]
fn renaming_preserves_the_id_and_exact_membership_across_a_round_trip() {
    let mut projects = Projects::default();
    let project = projects.create("Agent evaluations").unwrap();
    let edition = PaperId::new("hep-th/9901001", NonZeroU32::MIN);
    projects.add_papers(project, [edition.clone()]).unwrap();

    projects.rename(project, " Agent Evaluations ").unwrap();
    projects.rename(project, " Reliability ").unwrap();

    let json = serde_json::to_value(&projects).unwrap();
    assert_eq!(
        json,
        serde_json::json!([{
            "id": project.to_string(),
            "name": "Reliability",
            "archived": false,
            "papers": [{"arxiv_id": "hep-th/9901001", "version": 1}]
        }])
    );

    let reloaded: Projects = serde_json::from_value(json).unwrap();
    let record = reloaded.get(project).unwrap();
    assert_eq!(record.id(), project);
    assert_eq!(record.name(), "Reliability");
    assert_eq!(record.papers(), &[edition]);
}

#[test]
fn archive_keeps_membership_and_restore_checks_for_a_new_active_name_collision() {
    let mut projects = Projects::default();
    let project = projects.create("Agent evaluations").unwrap();
    let edition = PaperId::new("2611.34934", NonZeroU32::MIN);
    projects.add_papers(project, [edition.clone()]).unwrap();

    projects.archive(project).unwrap();
    projects.archive(project).unwrap();
    let replacement = projects.create("agent evaluations").unwrap();

    assert_eq!(projects.restore(project), Err(ProjectError::DuplicateName));
    let archived = projects.get(project).unwrap();
    assert!(archived.is_archived());
    assert_eq!(archived.papers(), std::slice::from_ref(&edition));

    projects.rename(replacement, "Replication").unwrap();
    projects.restore(project).unwrap();
    projects.restore(project).unwrap();

    let restored = projects.get(project).unwrap();
    assert_eq!(restored.id(), project);
    assert!(!restored.is_archived());
    assert_eq!(restored.papers(), &[edition]);
}

#[test]
fn stale_mutations_cannot_edit_an_archived_project() {
    let mut projects = Projects::default();
    let project = projects.create("Agent evaluations").unwrap();
    let edition = PaperId::new("2611.34934", NonZeroU32::MIN);
    projects.add_papers(project, [edition.clone()]).unwrap();
    projects.archive(project).unwrap();

    assert_eq!(
        projects.rename(project, "Reliability"),
        Err(ProjectError::Archived)
    );
    let other_edition = PaperId::new(edition.arxiv_id(), NonZeroU32::new(2).unwrap());
    assert_eq!(
        projects.add_papers(project, [other_edition]),
        Err(ProjectError::Archived)
    );
    assert_eq!(
        projects.remove_paper(project, &edition),
        Err(ProjectError::Archived)
    );

    let record = projects.get(project).unwrap();
    assert_eq!(record.name(), "Agent evaluations");
    assert_eq!(record.papers(), &[edition]);
}

#[test]
fn stale_project_ids_fail_without_creating_or_modifying_a_project() {
    let mut another_profile = Projects::default();
    let unknown = another_profile.create("Agent evaluations").unwrap();

    let mut projects = Projects::default();
    let existing = projects.create("Replication").unwrap();
    let edition = PaperId::new("2611.34934", NonZeroU32::MIN);

    assert_eq!(
        projects.rename(unknown, "Reliability"),
        Err(ProjectError::Missing)
    );
    assert_eq!(projects.archive(unknown), Err(ProjectError::Missing));
    assert_eq!(projects.restore(unknown), Err(ProjectError::Missing));
    assert_eq!(
        projects.add_papers(unknown, [edition.clone()]),
        Err(ProjectError::Missing)
    );
    assert_eq!(
        projects.remove_paper(unknown, &edition),
        Err(ProjectError::Missing)
    );
    assert_eq!(projects.records().len(), 1);
    assert_eq!(projects.get(existing).unwrap().name(), "Replication");
}

#[test]
fn unlink_preserves_the_other_project_and_the_saved_edition_at_page_nine() {
    let profile = tempfile::tempdir().unwrap();
    let library_dir = profile.path().join("library");
    let pdf_dir = profile.path().join("pdf");
    fs::create_dir(&pdf_dir).unwrap();

    let v1 = PaperId::new("2611.34934", NonZeroU32::MIN);
    let v2 = PaperId::new(v1.arxiv_id(), NonZeroU32::new(2).unwrap());
    let pdf = include_bytes!("fixtures/raster-retention.pdf");
    let pdf_path = pdf_dir.join(format!("{v1}.pdf"));
    let notes_path = pdf_path.with_extension("notes.md");
    let notes = b"# Agent evaluation notes\n\nEvidence from physical page 9.\n";
    fs::write(&pdf_path, pdf).unwrap();
    fs::write(&notes_path, notes).unwrap();

    let saved_page = 9;
    let position = ReadingPosition {
        page: saved_page,
        ..ReadingPosition::default()
    };
    let paper = Paper {
        id: v1.clone(),
        title: "Fixture paper".into(),
        authors: vec!["Fixture Author".into()],
        summary: "Synthetic evaluation paper.".into(),
        categories: vec!["cs.AI".into()],
        pdf_url: "offline".into(),
        published_at: None,
    };
    let library = Library::new(library_dir.clone());
    library.save(paper.clone(), position).unwrap();
    library
        .save(
            Paper {
                id: v2.clone(),
                ..paper
            },
            ReadingPosition::default(),
        )
        .unwrap();
    let before_unlink = library.load().unwrap();

    let mut projects = Projects::default();
    let first = projects.create("Agent evaluations").unwrap();
    let second = projects.create("Replication").unwrap();
    assert_eq!(
        projects.add_papers(first, [v1.clone(), v1.clone(), v2.clone()]),
        Ok(2)
    );
    assert_eq!(projects.add_papers(first, [v2.clone()]), Ok(0));
    assert_eq!(projects.add_papers(second, [v1.clone()]), Ok(1));

    assert_eq!(projects.remove_paper(first, &v1), Ok(true));
    assert_eq!(projects.remove_paper(first, &v1), Ok(false));
    assert_eq!(projects.get(first).unwrap().papers(), &[v2]);
    assert_eq!(
        projects.get(second).unwrap().papers(),
        std::slice::from_ref(&v1)
    );

    let reopened = Library::new(library_dir.clone()).load().unwrap();
    assert_eq!(reopened.entries(), before_unlink.entries());
    assert_eq!(fs::read(&notes_path).unwrap(), notes);
    assert_eq!(fs::read(&pdf_path).unwrap(), pdf.as_slice());

    let saved_v1 = reopened
        .entries()
        .iter()
        .find(|entry| entry.paper.id == v1)
        .unwrap();
    let mut workspace = Workspace::with_profile(library_dir, pdf_dir).unwrap();
    workspace.open(saved_v1.paper.clone());
    let deadline = Instant::now() + READER_OPEN_TIMEOUT;

    loop {
        workspace.poll();
        if let Some((paper, document, resumed)) = workspace.active_document() {
            assert_eq!(paper.id, v1);
            assert_eq!(resumed, position);
            assert!(document.page_count() >= saved_page);
            break;
        }

        assert!(
            Instant::now() < deadline,
            "The saved edition did not reopen"
        );
        thread::sleep(READER_POLL_INTERVAL);
    }
}

#[test]
fn confirmed_creation_and_add_expose_the_complete_exact_version_selection() {
    use dactyl::projects::ProjectCommand;

    let v1 = PaperId::new("2611.34934", NonZeroU32::MIN);
    let v2 = PaperId::new(v1.arxiv_id(), NonZeroU32::new(2).unwrap());
    let command = ProjectCommand::Create {
        name: " Agent evaluations ".into(),
        papers: vec![v1.clone(), v2.clone()],
    };
    assert_eq!(command.saved_editions(), &[v1.clone(), v2.clone()]);

    let mut projects = Projects::default();
    let id = projects.apply(command).unwrap();
    assert_eq!(projects.get(id).unwrap().name(), "Agent evaluations");
    assert_eq!(projects.get(id).unwrap().papers(), &[v1, v2]);
}

#[test]
fn saved_unlink_counts_and_removes_exact_memberships_even_in_archived_projects() {
    let v1 = PaperId::new("2611.34934", NonZeroU32::MIN);
    let v2 = PaperId::new(v1.arxiv_id(), NonZeroU32::new(2).unwrap());
    let mut projects = Projects::default();
    let active = projects.create("Agent evaluations").unwrap();
    let archived = projects.create("Replication").unwrap();
    projects
        .add_papers(active, [v1.clone(), v2.clone()])
        .unwrap();
    projects.add_papers(archived, [v1.clone()]).unwrap();
    projects.archive(archived).unwrap();

    let counts = projects.memberships(&v1);
    assert_eq!(counts.active, 1);
    assert_eq!(counts.archived, 1);
    assert!(projects.remove_saved_edition(&v1));
    assert!(!projects.remove_saved_edition(&v1));
    assert_eq!(projects.get(active).unwrap().papers(), &[v2]);
    assert!(projects.get(archived).unwrap().papers().is_empty());
    assert!(projects.get(archived).unwrap().is_archived());
}

#[test]
fn persisted_project_validation_rejects_ambiguous_ids_names_and_memberships() {
    let mut projects = Projects::default();
    let active = projects.create("Agent evaluations").unwrap();
    let archived = projects.create("Replication").unwrap();
    projects.archive(archived).unwrap();
    assert!(projects.validate().is_ok());

    let records = serde_json::to_value(&projects).unwrap();
    let mut duplicate_id = records.clone();
    duplicate_id[1]["id"] = serde_json::json!(active);
    let mut duplicate_active_name = records.clone();
    duplicate_active_name[1]["name"] = serde_json::json!("agent evaluations");
    duplicate_active_name[1]["archived"] = serde_json::json!(false);
    let mut invalid_name = records.clone();
    invalid_name[0]["name"] = serde_json::json!(" Agent evaluations ");
    let mut duplicate_papers = records;
    duplicate_papers[0]["papers"] = serde_json::json!([
        {"arxiv_id": "2611.34934", "version": 1},
        {"arxiv_id": "2611.34934", "version": 1}
    ]);

    for malformed in [
        duplicate_id,
        duplicate_active_name,
        invalid_name,
        duplicate_papers,
    ] {
        let loaded: Projects = serde_json::from_value(malformed).unwrap();
        assert!(loaded.validate().is_err());
    }
}
