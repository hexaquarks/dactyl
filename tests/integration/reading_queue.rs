use std::fs;
use std::io;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::Barrier;
use std::thread;

use didakt::library::{Library, ReadingPosition};
use didakt::paper::{Paper, PaperId};
use didakt::workspace::research::{
    MoveDirection, QueueCommand, QueueOutcome, QueueUndo, ReadingQueue, ResearchStore,
};
use tempfile::TempDir;
use time::{Duration, OffsetDateTime};

#[test]
fn concurrent_adds_keep_one_entry_per_exact_saved_edition() {
    let profile = Profile::new();
    let first = paper("astro-ph/9901001", 1);
    let second = paper("astro-ph/9901001", 2);
    let position = ReadingPosition {
        page: 9,
        pdf_scroll_row: 12,
        pdf_scroll_page_rows: 80,
    };
    profile.library().save(first.clone(), position).unwrap();
    profile.save(&second);

    let ready = Barrier::new(2);
    thread::scope(|scope| {
        for edition in [&first, &second] {
            let ready = &ready;
            let client = profile.client();
            let duplicate = &first.id;

            scope.spawn(move || {
                ready.wait();
                add(&client, &edition.id);
                add(&client, duplicate);
            });
        }
    });

    let restarted = profile.client().load_queue().unwrap();
    let queued = up_next_ids(&restarted);
    assert_eq!(queued.len(), 2);
    assert!(queued.contains(&&first.id));
    assert!(queued.contains(&&second.id));

    let saved = profile.library().load().unwrap();
    assert_eq!(saved.position(&first.id), Some(position));
    assert_eq!(saved.unreadable_records(), 0);
}

#[test]
fn an_unsaved_edition_cannot_be_added_even_when_another_version_is_saved() {
    let profile = Profile::new();
    profile.save(&paper("2611.34934", 1));
    let unsaved = paper("2611.34934", 2);
    let client = profile.client();

    let result = client.apply_queue(QueueCommand::Add {
        id: unsaved.id,
        queued_at: OffsetDateTime::UNIX_EPOCH,
        opened_at: None,
    });

    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::NotFound);
    assert!(up_next_ids(&client.load_queue().unwrap()).is_empty());
}

#[test]
fn only_a_successful_open_starts_a_queued_edition_and_latest_open_wins() {
    let profile = Profile::new();
    let first = paper("2611.34934", 1);
    let second = paper("2611.34935", 1);
    let unscheduled = paper("2611.34936", 1);
    profile.save(&first);
    profile.save(&second);
    profile.save(&unscheduled);

    let client = profile.client();
    let other = profile.client();
    add(&client, &first.id);
    add(&client, &second.id);
    let at = OffsetDateTime::UNIX_EPOCH;

    // Failed PDF loads and position writes send no successful-open command.
    let before_open = client.load_queue().unwrap();
    assert_eq!(up_next_ids(&before_open), [&first.id, &second.id]);
    assert!(before_open.reading().is_empty());
    opened(&client, &unscheduled.id, at);

    opened(&client, &first.id, at);
    let queue = other.load_queue().unwrap();
    assert_eq!(queue.reading()[0].id, first.id);
    assert_eq!(queue.reading()[0].last_opened, at);
    assert_eq!(up_next_ids(&queue), [&second.id]);

    let later = at + Duration::minutes(1);
    opened(&other, &second.id, later);
    opened(&client, &first.id, later + Duration::minutes(1));
    opened(&other, &first.id, at);

    let queue = profile.client().load_queue().unwrap();
    assert_eq!(queue.reading().len(), 2);
    assert_eq!(queue.reading()[0].id, first.id);
    assert_eq!(queue.reading()[0].last_opened, later + Duration::minutes(1));
    assert_eq!(queue.reading()[1].id, second.id);
    assert!(up_next_ids(&queue).is_empty());
    assert!(!queue.is_finished(&first.id));
}

#[test]
fn a_delayed_ready_event_does_not_start_a_fresh_queue_entry() {
    let profile = Profile::new();
    let edition = paper("2611.34934", 1);
    profile.save(&edition);
    let reader = profile.client();
    let other = profile.client();
    add(&reader, &edition.id);

    let previous_open = OffsetDateTime::UNIX_EPOCH + Duration::minutes(1);
    other
        .apply_queue(QueueCommand::Remove(edition.id.clone()))
        .unwrap();
    let queued_at = previous_open + Duration::minutes(1);
    other
        .apply_queue(QueueCommand::Add {
            id: edition.id.clone(),
            queued_at,
            opened_at: None,
        })
        .unwrap();

    opened(&reader, &edition.id, previous_open);

    let queue = other.load_queue().unwrap();
    assert_eq!(up_next_ids(&queue), [&edition.id]);
    assert!(queue.reading().is_empty());

    opened(&reader, &edition.id, queued_at + Duration::minutes(1));
    let started = other.load_queue().unwrap();
    assert!(up_next_ids(&started).is_empty());
    assert_eq!(started.reading()[0].id, edition.id);
}

#[test]
fn an_open_while_removed_does_not_start_the_entry_restored_by_undo() {
    let profile = Profile::new();
    let edition = paper("2611.34934", 1);
    profile.save(&edition);
    let reader = profile.client();
    let other = profile.client();
    add(&reader, &edition.id);

    let removed = other
        .apply_queue(QueueCommand::Remove(edition.id.clone()))
        .unwrap();
    let open_while_removed = OffsetDateTime::UNIX_EPOCH + Duration::minutes(1);
    other
        .apply_queue(QueueCommand::Undo {
            token: undo_token(removed.outcome),
            at: open_while_removed + Duration::minutes(1),
        })
        .unwrap();
    opened(&reader, &edition.id, open_while_removed);

    let queue = other.load_queue().unwrap();
    assert_eq!(up_next_ids(&queue), [&edition.id]);
    assert!(queue.reading().is_empty());
}

#[test]
fn adding_a_ready_paper_starts_it_and_readding_a_finished_paper_starts_fresh() {
    let profile = Profile::new();
    let edition = paper("2611.34934", 1);
    profile.save(&edition);
    let client = profile.client();
    let at = OffsetDateTime::UNIX_EPOCH;

    let added = client
        .apply_queue(QueueCommand::Add {
            id: edition.id.clone(),
            queued_at: at,
            opened_at: Some(at),
        })
        .unwrap();

    assert_eq!(added.queue.reading()[0].last_opened, at);
    assert!(up_next_ids(&added.queue).is_empty());

    let finished = client
        .apply_queue(QueueCommand::Finish(edition.id.clone()))
        .unwrap();
    assert!(finished.queue.is_finished(&edition.id));
    assert!(finished.queue.reading().is_empty());
    opened(&profile.client(), &edition.id, at + Duration::minutes(1));
    assert!(client.load_queue().unwrap().is_finished(&edition.id));

    add(&profile.client(), &edition.id);
    let queue = client.load_queue().unwrap();
    assert_eq!(up_next_ids(&queue), [&edition.id]);
    assert!(!queue.is_finished(&edition.id));
    assert!(queue.reading().is_empty());
}

#[test]
fn ordered_moves_and_removal_undo_restore_the_previous_manual_order_after_restart() {
    let profile = Profile::new();
    let first = paper("2611.34934", 1);
    let second = paper("2611.34935", 1);
    let third = paper("2611.34936", 1);
    let client = profile.client();

    for edition in [&first, &second, &third] {
        profile.save(edition);
        add(&client, &edition.id);
    }

    let moved = client
        .apply_queue(QueueCommand::Move {
            id: first.id.clone(),
            direction: MoveDirection::Later,
        })
        .unwrap();
    assert_eq!(
        up_next_ids(&moved.queue),
        [&second.id, &first.id, &third.id]
    );

    let restarted = profile.client();
    let unchanged = restarted
        .apply_queue(QueueCommand::Move {
            id: second.id.clone(),
            direction: MoveDirection::Earlier,
        })
        .unwrap();
    assert!(matches!(unchanged.outcome, QueueOutcome::Unchanged));
    assert_eq!(up_next_ids(&unchanged.queue), up_next_ids(&moved.queue));

    let removed = restarted
        .apply_queue(QueueCommand::Remove(first.id.clone()))
        .unwrap();
    assert!(!removed.queue.is_finished(&first.id));
    assert_eq!(up_next_ids(&removed.queue), [&second.id, &third.id]);

    let restored = client.apply_queue(undo_command(removed.outcome)).unwrap();
    assert_eq!(
        up_next_ids(&restored.queue),
        [&second.id, &first.id, &third.id]
    );

    let moved = restarted
        .apply_queue(QueueCommand::Move {
            id: third.id.clone(),
            direction: MoveDirection::Earlier,
        })
        .unwrap();
    assert_eq!(
        up_next_ids(&moved.queue),
        [&second.id, &third.id, &first.id]
    );
}

#[test]
fn undo_restores_a_started_paper_and_refuses_to_overwrite_a_competing_mutation() {
    let profile = Profile::new();
    let first = paper("2611.34934", 1);
    let second = paper("2611.34935", 1);
    profile.save(&first);
    profile.save(&second);

    let client = profile.client();
    let other = profile.client();
    let opened_at = OffsetDateTime::UNIX_EPOCH;
    add(&client, &first.id);
    opened(&client, &first.id, opened_at);
    add(&other, &second.id);

    let finished = client
        .apply_queue(QueueCommand::Finish(first.id.clone()))
        .unwrap();
    add(&other, &second.id);
    let restored = other.apply_queue(undo_command(finished.outcome)).unwrap();
    assert!(!restored.queue.is_finished(&first.id));
    assert_eq!(restored.queue.reading()[0].id, first.id);
    assert_eq!(restored.queue.reading()[0].last_opened, opened_at);
    assert_eq!(up_next_ids(&restored.queue), [&second.id]);

    let finished_again = client
        .apply_queue(QueueCommand::Finish(first.id.clone()))
        .unwrap();
    opened(&other, &second.id, opened_at);
    let conflict = client
        .apply_queue(undo_command(finished_again.outcome))
        .unwrap();

    assert!(matches!(conflict.outcome, QueueOutcome::Conflict));
    assert!(conflict.queue.is_finished(&first.id));
    assert_eq!(conflict.queue.reading()[0].id, second.id);
}

#[test]
fn unlink_removes_only_the_disconnected_edition_and_invalidates_undo() {
    let profile = Profile::new();
    let first = paper("2611.34934", 1);
    let second = paper("2611.34934", 2);
    profile.save(&first);
    profile.save(&second);
    let client = profile.client();
    let other = profile.client();
    add(&client, &first.id);
    add(&other, &second.id);

    let finished = client
        .apply_queue(QueueCommand::Finish(first.id.clone()))
        .unwrap();
    other.unlink_saved(&first.id).unwrap();
    let conflict = client.apply_queue(undo_command(finished.outcome)).unwrap();

    assert!(matches!(conflict.outcome, QueueOutcome::Conflict));
    assert!(!conflict.queue.is_finished(&first.id));
    assert_eq!(up_next_ids(&conflict.queue), [&second.id]);
    let saved = profile.library().load().unwrap();
    assert_eq!(saved.position(&first.id), None);
    assert_eq!(saved.position(&second.id), Some(ReadingPosition::default()));
}

#[test]
fn unlink_after_queue_removal_prevents_undo_even_if_the_edition_is_saved_again() {
    let profile = Profile::new();
    let edition = paper("2611.34934", 1);
    profile.save(&edition);
    let client = profile.client();
    let other = profile.client();
    add(&client, &edition.id);

    let removed = client
        .apply_queue(QueueCommand::Remove(edition.id.clone()))
        .unwrap();
    other.unlink_saved(&edition.id).unwrap();
    profile.save(&edition);

    let conflict = client.apply_queue(undo_command(removed.outcome)).unwrap();
    assert!(matches!(conflict.outcome, QueueOutcome::Conflict));
    assert!(up_next_ids(&conflict.queue).is_empty());
}

#[test]
fn restart_recovers_an_interrupted_unlink_and_keeps_a_newly_saved_copy_and_sidecars() {
    let profile = Profile::new();
    let first = paper("astro-ph/9901001", 1);
    let second = paper("astro-ph/9901001", 2);
    profile.save(&first);
    profile.save(&second);
    let client = profile.client();
    add(&client, &first.id);
    add(&client, &second.id);

    let pdf_path = profile.root.path().join("pdf/astro-ph_9901001v1.pdf");
    let notes_path = pdf_path.with_extension("notes.md");
    let chat_path = profile
        .directory()
        .join("conversations/astro-ph_9901001v1.json");
    let sidecars: [(_, &[u8]); 3] = [
        (pdf_path, include_bytes!("../fixtures/physical-pages.pdf")),
        (notes_path, b"Edition-specific note"),
        (chat_path, b"Edition-specific conversation"),
    ];
    for (path, bytes) in &sidecars {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    // Recreate the on-disk boundary after the atomic unlink and before research cleanup.
    let directory = profile.directory();
    let journal = directory.join("workspace/pending-library-unlink.json");
    let lock = fs::File::options()
        .write(true)
        .open(directory.join(".lock"))
        .unwrap();
    lock.lock().unwrap();
    fs::rename(directory.join("astro-ph_9901001v1.json"), &journal).unwrap();
    drop(lock);

    let new_position = ReadingPosition {
        page: 9,
        ..ReadingPosition::default()
    };
    profile.library().save(first.clone(), new_position).unwrap();

    let queue = profile.client().load_queue().unwrap();
    assert_eq!(up_next_ids(&queue), [&second.id]);
    assert!(!journal.exists());
    assert_eq!(
        profile.library().load().unwrap().position(&first.id),
        Some(new_position)
    );

    for (path, expected) in &sidecars {
        assert_eq!(fs::read(path).unwrap(), *expected);
    }

    add(&client, &first.id);
    assert_eq!(
        up_next_ids(&profile.client().load_queue().unwrap()),
        [&second.id, &first.id]
    );
}

#[test]
fn unreadable_research_state_is_preserved_and_blocks_unlink() {
    let profile = Profile::new();
    let edition = paper("2611.34934", 1);
    profile.save(&edition);
    let client = profile.client();
    add(&client, &edition.id);

    let path = profile.directory().join("workspace/research.json");
    let corrupt = b"{incomplete";
    fs::write(&path, corrupt).unwrap();

    assert!(client.unlink_saved(&edition.id).is_err());
    assert_eq!(fs::read(&path).unwrap(), corrupt);
    assert_eq!(
        profile.library().load().unwrap().position(&edition.id),
        Some(ReadingPosition::default())
    );
}

struct Profile {
    root: TempDir,
}

impl Profile {
    fn new() -> Self {
        Self {
            root: tempfile::tempdir().unwrap(),
        }
    }

    fn directory(&self) -> PathBuf {
        self.root.path().join("library")
    }

    fn library(&self) -> Library {
        Library::new(self.directory())
    }

    fn client(&self) -> ResearchStore {
        ResearchStore::new(self.directory())
    }

    fn save(&self, edition: &Paper) {
        self.library()
            .save(edition.clone(), ReadingPosition::default())
            .unwrap();
    }
}

fn paper(id: &str, version: u32) -> Paper {
    Paper {
        id: PaperId::new(id, NonZeroU32::new(version).unwrap()),
        title: "A fixture paper".into(),
        authors: vec!["Fixture Author".into()],
        summary: "A deterministic local fixture.".into(),
        categories: vec!["cs.AI".into()],
        pdf_url: "offline".into(),
        published_at: None,
    }
}

fn add(client: &ResearchStore, id: &PaperId) {
    client
        .apply_queue(QueueCommand::Add {
            id: id.clone(),
            queued_at: OffsetDateTime::UNIX_EPOCH,
            opened_at: None,
        })
        .unwrap();
}

fn opened(client: &ResearchStore, id: &PaperId, at: OffsetDateTime) {
    client
        .apply_queue(QueueCommand::Opened { id: id.clone(), at })
        .unwrap();
}

fn undo_token(outcome: QueueOutcome) -> QueueUndo {
    match outcome {
        QueueOutcome::UndoAvailable(token) => token,
        other => panic!("Expected Undo, got {other:?}"),
    }
}

fn up_next_ids(queue: &ReadingQueue) -> Vec<&PaperId> {
    queue.up_next().iter().map(|entry| &entry.id).collect()
}

fn undo_command(outcome: QueueOutcome) -> QueueCommand {
    QueueCommand::Undo {
        token: undo_token(outcome),
        at: OffsetDateTime::UNIX_EPOCH,
    }
}
