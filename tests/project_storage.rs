use std::{fs, num::NonZeroU32, sync::Barrier, thread};

use dactyl::{
    library::{Library, ReadingPosition},
    paper::{Paper, PaperId},
    projects::ProjectCommand,
    workspace::research::{QueueCommand, ResearchStore},
};

#[test]
fn simultaneous_project_adds_keep_both_writers_and_the_reading_queue() {
    let profile = tempfile::tempdir().unwrap();
    let path = profile.path().join("library");
    let library = Library::new(path.clone());
    let (first, second) = (paper(NonZeroU32::MIN), paper(NonZeroU32::new(2).unwrap()));
    for record in [&first, &second] {
        library
            .save(record.clone(), ReadingPosition::default())
            .unwrap();
    }

    let store = ResearchStore::new(path.clone());
    let id = store
        .apply_project(ProjectCommand::Create {
            name: "Agent evaluations".into(),
            papers: Vec::new(),
        })
        .unwrap()
        .id;
    store
        .apply_queue(QueueCommand::Add {
            id: first.id.clone(),
            opened_at: None,
            queued_at: time::OffsetDateTime::UNIX_EPOCH,
        })
        .unwrap();

    let barrier = Barrier::new(2);
    thread::scope(|scope| {
        for paper in [&first, &second] {
            let path = path.clone();
            let barrier = &barrier;
            scope.spawn(move || {
                let browser = ResearchStore::new(path);
                barrier.wait();
                browser
                    .apply_project(ProjectCommand::Add {
                        id,
                        papers: vec![paper.id.clone()],
                    })
                    .unwrap();
            });
        }
    });

    let projects = ResearchStore::new(path).load_projects().unwrap();
    let papers = projects.get(id).unwrap().papers();
    assert!(papers.contains(&first.id));
    assert!(papers.contains(&second.id));
    assert_eq!(store.load_queue().unwrap().up_next()[0].id, first.id);
}

#[test]
fn journal_recovery_removes_active_and_archived_membership_and_keeps_the_resaved_edition() {
    let profile = tempfile::tempdir().unwrap();
    let path = profile.path().join("library");
    let library = Library::new(path.clone());
    let (first, second) = (paper(NonZeroU32::MIN), paper(NonZeroU32::new(2).unwrap()));
    for record in [&first, &second] {
        library
            .save(record.clone(), ReadingPosition::default())
            .unwrap();
    }
    let store = ResearchStore::new(path.clone());
    let active = store
        .apply_project(ProjectCommand::Create {
            name: "Agent evaluations".into(),
            papers: vec![first.id.clone(), second.id.clone()],
        })
        .unwrap()
        .id;
    let archived = store
        .apply_project(ProjectCommand::Create {
            name: "Replication".into(),
            papers: vec![first.id.clone()],
        })
        .unwrap()
        .id;
    store
        .apply_project(ProjectCommand::Archive(archived))
        .unwrap();

    let pending = path.join("workspace/pending-library-unlink.json");
    fs::rename(path.join(format!("{}.json", first.id)), &pending).unwrap();
    library
        .save(
            first.clone(),
            ReadingPosition {
                page: 9,
                ..ReadingPosition::default()
            },
        )
        .unwrap();

    let projects = ResearchStore::new(path).load_projects().unwrap();
    assert_eq!(projects.get(active).unwrap().papers(), &[second.id]);
    let archived = projects.get(archived).unwrap();
    assert!(archived.is_archived());
    assert!(archived.papers().is_empty());
    assert!(!pending.exists());
    assert_eq!(library.load().unwrap().position(&first.id).unwrap().page, 9);
}

#[test]
fn invalid_or_missing_editions_do_not_publish_a_staged_project() {
    let profile = tempfile::tempdir().unwrap();
    let path = profile.path().join("library");
    let library = Library::new(path.clone());
    let first = paper(NonZeroU32::MIN);
    let unsaved = paper(NonZeroU32::new(2).unwrap());
    library
        .save(first.clone(), ReadingPosition::default())
        .unwrap();

    let store = ResearchStore::new(path.clone());
    let failed = store.apply_project(ProjectCommand::Create {
        name: "Agent evaluations".into(),
        papers: vec![first.id, unsaved.id],
    });
    assert_eq!(failed.unwrap_err().kind(), std::io::ErrorKind::NotFound);
    assert!(
        ResearchStore::new(path.clone())
            .load_projects()
            .unwrap()
            .records()
            .is_empty()
    );

    let research = path.join("workspace/research.json");
    fs::create_dir_all(&research).unwrap();
    let blocked = store.apply_project(ProjectCommand::Create {
        name: "Agent evaluations".into(),
        papers: Vec::new(),
    });
    assert!(blocked.is_err());
    fs::remove_dir(research).unwrap();
    assert!(store.load_projects().unwrap().records().is_empty());
}

fn paper(version: NonZeroU32) -> Paper {
    let id = PaperId::new("2611.34934", version);
    Paper {
        id,
        title: "Fixture paper".into(),
        authors: vec!["Fixture Author".into()],
        summary: String::new(),
        categories: vec!["cs.AI".into()],
        pdf_url: "offline".into(),
        published_at: None,
    }
}

#[cfg(unix)]
#[test]
fn failed_state_replacement_preserves_the_previous_project_snapshot() {
    let profile = tempfile::tempdir().unwrap();
    let directory = profile.path().join("library");
    let store = ResearchStore::new(directory.clone());
    let id = store
        .apply_project(ProjectCommand::Create {
            name: "Agent evaluations".into(),
            papers: Vec::new(),
        })
        .unwrap()
        .id;
    let state_directory = directory.join("workspace");
    let state = state_directory.join("research.json");
    let original = fs::read(&state).unwrap();

    let original_permissions = fs::metadata(&state_directory).unwrap().permissions();
    let mut read_only = original_permissions.clone();
    read_only.set_readonly(true);
    fs::set_permissions(&state_directory, read_only).unwrap();
    let result = store.apply_project(ProjectCommand::Rename {
        id,
        name: "Replication".into(),
    });
    fs::set_permissions(&state_directory, original_permissions).unwrap();

    assert_eq!(
        result.unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied
    );
    assert_eq!(fs::read(state).unwrap(), original);
    assert_eq!(
        store.load_projects().unwrap().get(id).unwrap().name(),
        "Agent evaluations"
    );
}
