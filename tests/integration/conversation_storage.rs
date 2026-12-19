use std::fs;
use std::io::{self, Read};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::Barrier;
use std::thread;

use didakt::conversation_storage::{CompletedTurn, ConversationStorage};
use didakt::library::{Library, ReadingPosition};
use didakt::paper::{Paper, PaperId};
use tempfile::tempdir;
use time::OffsetDateTime;

const SAVED_CONVERSATION: &str = include_str!("../fixtures/saved-conversation.json");
const FIXTURE_ID: &str = "astro-ph/0601001";
const FIXTURE_FILE: &str = "astro-ph_0601001v2.json";

#[test]
fn opens_the_fixture_offline_for_the_exact_paper_version() {
    let profile = tempdir().unwrap();
    let library = profile.path().join("library");
    let fixture = transcript_path(&library);
    fs::create_dir_all(fixture.parent().unwrap()).unwrap();
    fs::write(&fixture, SAVED_CONVERSATION).unwrap();

    let storage = ConversationStorage::new(&library);
    let turns = storage.load(&paper_id(FIXTURE_ID, 2)).unwrap();

    assert_eq!(turns, fixture_turns());
    assert!(storage.load(&paper_id(FIXTURE_ID, 1)).unwrap().is_empty());
    assert!(
        storage
            .load(&paper_id("astro-ph/0601002", 2))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn two_versions_keep_distinct_checkpoints_across_restart() {
    let profile = tempdir().unwrap();
    let first_version = paper_id(FIXTURE_ID, 1);
    let second_version = paper_id(FIXTURE_ID, 2);
    let second_turns = fixture_turns();
    let mut first_turns = second_turns.clone();
    first_turns[0].question = "What happens to the first version?\n\tIs there a signal?\n".into();
    first_turns[0].answer = "The first version reports a flat signal.\n[PDF p. 1]".into();
    first_turns[0].cited_pages = vec![1];

    let storage = ConversationStorage::new(profile.path());
    storage.checkpoint(&first_version, &first_turns).unwrap();
    storage.checkpoint(&second_version, &second_turns).unwrap();

    let restarted = ConversationStorage::new(profile.path());
    assert_eq!(restarted.load(&first_version).unwrap(), first_turns);
    assert_eq!(restarted.load(&second_version).unwrap(), second_turns);
}

#[test]
fn checkpointing_after_the_paper_is_saved_keeps_history_and_notes_separate() {
    let profile = tempdir().unwrap();
    let library_path = profile.path().join("library");
    let library = Library::new(library_path.clone());
    let storage = ConversationStorage::new(&library_path);
    let paper = paper(paper_id(FIXTURE_ID, 2));
    let completed_history = fixture_turns();

    let pdf_cache = profile.path().join("pdf");
    fs::create_dir(&pdf_cache).unwrap();
    let notes = pdf_cache.join("astro-ph_0601001v2.notes.md");
    fs::write(&notes, "Reader's private note").unwrap();

    assert!(storage.load(&paper.id).unwrap().is_empty());
    assert!(library.load().unwrap().entries().is_empty());
    assert!(!transcript_path(&library_path).exists());

    let saved = library.save(paper, ReadingPosition::default()).unwrap();
    storage
        .checkpoint(&saved.paper.id, &completed_history)
        .unwrap();

    let restarted = ConversationStorage::new(&library_path);
    let persisted = restarted.load(&saved.paper.id).unwrap();
    let reopened_library = library.load().unwrap();

    assert_eq!(persisted, completed_history);
    assert_eq!(reopened_library.entries(), &[saved]);
    assert_eq!(reopened_library.unreadable_records(), 0);
    assert_eq!(fs::read_to_string(notes).unwrap(), "Reader's private note");

    let written: serde_json::Value =
        serde_json::from_slice(&fs::read(transcript_path(&library_path)).unwrap()).unwrap();
    let expected: serde_json::Value = serde_json::from_str(SAVED_CONVERSATION).unwrap();
    assert_eq!(written, expected);
}

#[test]
fn retries_and_stale_shorter_checkpoints_keep_each_completed_turn_once() {
    let profile = tempdir().unwrap();
    let storage = ConversationStorage::new(profile.path());
    let id = paper_id(FIXTURE_ID, 2);
    let turns = fixture_turns();

    storage.checkpoint(&id, &[]).unwrap();
    assert!(!transcript_path(profile.path()).exists());

    storage.checkpoint(&id, &turns[..1]).unwrap();
    storage.checkpoint(&id, &turns).unwrap();
    storage.checkpoint(&id, &turns).unwrap();
    storage.checkpoint(&id, &turns[..1]).unwrap();

    let restarted = ConversationStorage::new(profile.path());
    assert_eq!(restarted.load(&id).unwrap(), turns);
}

#[test]
fn a_failed_checkpoint_can_be_retried_without_losing_the_previous_turn() {
    let profile = tempdir().unwrap();
    let storage = ConversationStorage::new(profile.path());
    let id = paper_id(FIXTURE_ID, 2);
    let turns = fixture_turns();
    storage.checkpoint(&id, &turns[..1]).unwrap();

    let lock = profile.path().join("conversations/.lock");
    fs::remove_file(&lock).unwrap();
    fs::create_dir(&lock).unwrap();

    assert!(storage.checkpoint(&id, &turns).is_err());
    assert_eq!(storage.load(&id).unwrap(), &turns[..1]);

    fs::remove_dir(lock).unwrap();
    storage.checkpoint(&id, &turns).unwrap();

    let restarted = ConversationStorage::new(profile.path());
    assert_eq!(restarted.load(&id).unwrap(), turns);
}

#[test]
fn restart_ignores_an_interrupted_staging_write() {
    let profile = tempdir().unwrap();
    let id = paper_id(FIXTURE_ID, 2);
    let turns = fixture_turns();
    ConversationStorage::new(profile.path())
        .checkpoint(&id, &turns[..1])
        .unwrap();
    let checkpoint = transcript_path(profile.path());
    let staging = checkpoint.with_file_name(".tmp-interrupted");
    fs::write(&staging, br#"{"paper_id":"truncated"#).unwrap();

    let restarted = ConversationStorage::new(profile.path());
    assert_eq!(restarted.load(&id).unwrap(), &turns[..1]);
    restarted.checkpoint(&id, &turns).unwrap();
    assert_eq!(restarted.load(&id).unwrap(), turns);
}

#[test]
fn checkpoint_atomically_replaces_the_file_for_new_readers() {
    let profile = tempdir().unwrap();
    let storage = ConversationStorage::new(profile.path());
    let id = paper_id(FIXTURE_ID, 2);
    let turns = fixture_turns();
    let path = transcript_path(profile.path());
    storage.checkpoint(&id, &turns[..1]).unwrap();
    let previous_transcript = fs::read_to_string(&path).unwrap();
    let mut previous_reader = fs::File::open(&path).unwrap();

    storage.checkpoint(&id, &turns).unwrap();

    let mut transcript_through_open_handle = String::new();
    previous_reader
        .read_to_string(&mut transcript_through_open_handle)
        .unwrap();
    assert_eq!(transcript_through_open_handle, previous_transcript);
    assert_eq!(storage.load(&id).unwrap(), turns);
}

#[test]
fn independent_writers_cannot_replace_each_others_completed_turns() {
    let profile = tempdir().unwrap();
    let directory = profile.path();
    let id = paper_id(FIXTURE_ID, 2);
    let first = fixture_turns();
    let mut second = first.clone();
    second[1].question = "Is the estimate reproducible?".into();
    let ready = Barrier::new(2);

    let results = thread::scope(|scope| {
        let write = |turns: &[CompletedTurn]| {
            ready.wait();
            ConversationStorage::new(directory).checkpoint(&id, turns)
        };
        let first = &first;
        let second = &second;
        let first_write = scope.spawn(move || write(first));
        let second_write = scope.spawn(move || write(second));

        (first_write.join().unwrap(), second_write.join().unwrap())
    });

    let (expected, conflict) = match results {
        (Ok(()), Err(error)) => (first, error),
        (Err(error), Ok(())) => (second, error),
        results => panic!("expected a successful checkpoint and a conflict: {results:?}"),
    };
    assert_eq!(conflict.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(
        ConversationStorage::new(directory).load(&id).unwrap(),
        expected
    );
}

#[test]
fn a_misplaced_transcript_is_rejected_and_preserved() {
    let profile = tempdir().unwrap();
    let storage = ConversationStorage::new(profile.path());
    let id = paper_id(FIXTURE_ID, 2);
    let turns = fixture_turns();
    storage.checkpoint(&id, &turns).unwrap();

    let misplaced = transcript_path(profile.path()).with_file_name("astro-ph_0601001v1.json");
    fs::write(&misplaced, SAVED_CONVERSATION).unwrap();
    let other_version = paper_id(FIXTURE_ID, 1);

    assert_eq!(
        storage.load(&other_version).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    assert_eq!(
        storage
            .checkpoint(&other_version, &turns)
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
    assert_eq!(fs::read_to_string(misplaced).unwrap(), SAVED_CONVERSATION);
    assert_eq!(storage.load(&id).unwrap(), turns);
}

#[test]
fn a_missing_or_invalid_turn_cannot_replace_a_good_checkpoint() {
    let profile = tempdir().unwrap();
    let storage = ConversationStorage::new(profile.path());
    let id = paper_id(FIXTURE_ID, 2);
    let turns = fixture_turns();
    storage.checkpoint(&id, &turns[..1]).unwrap();

    let mut ungrounded = turns.clone();
    ungrounded[1].cited_pages = vec![0];
    let mut incomplete = turns;
    incomplete[1].answer.clear();

    for invalid_turns in [&ungrounded, &incomplete] {
        assert_eq!(
            storage.checkpoint(&id, invalid_turns).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }
    assert_eq!(storage.load(&id).unwrap(), &incomplete[..1]);
}

#[test]
fn corrupted_turns_are_not_returned_or_overwritten() {
    let profile = tempdir().unwrap();
    let storage = ConversationStorage::new(profile.path());
    let id = paper_id(FIXTURE_ID, 2);
    let path = transcript_path(profile.path());
    fs::create_dir_all(path.parent().unwrap()).unwrap();

    for broken in [
        "{".to_string(),
        SAVED_CONVERSATION.replace("[1, 3]", "[0, 3]"),
        SAVED_CONVERSATION.replace("What does", r"\u001bWhat does"),
        SAVED_CONVERSATION.replace("The measured signal", r"\u001bThe measured signal"),
    ] {
        fs::write(&path, &broken).unwrap();

        assert_eq!(
            storage.load(&id).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            storage
                .checkpoint(&id, &fixture_turns())
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), broken);
    }
}

#[test]
fn invalid_paper_ids_cannot_escape_the_conversation_directory() {
    let profile = tempdir().unwrap();
    let storage = ConversationStorage::new(profile.path());
    let invalid_id = paper_id("../outside", 2);

    assert_eq!(
        storage.load(&invalid_id).unwrap_err().kind(),
        io::ErrorKind::InvalidInput
    );
    assert_eq!(
        storage
            .checkpoint(&invalid_id, &fixture_turns())
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidInput
    );
    assert!(!profile.path().join("conversations").exists());
}

fn fixture_turns() -> Vec<CompletedTurn> {
    vec![
        CompletedTurn {
            question: "What does the simulation show?".into(),
            answer: concat!(
                "The measured signal increases with **density**.\n",
                "[PDF p. 1] [PDF p. 3]\n\n",
                "Evidence limit\nThe PDF does not report the uncertainty.",
            )
            .into(),
            cited_pages: vec![1, 3],
        },
        CompletedTurn {
            question: "What is the uncertainty?".into(),
            answer: "Evidence limit\nThe PDF does not give an uncertainty estimate.".into(),
            cited_pages: Vec::new(),
        },
    ]
}

fn transcript_path(library: &Path) -> PathBuf {
    library.join("conversations").join(FIXTURE_FILE)
}

fn paper_id(arxiv_id: &str, version: u32) -> PaperId {
    PaperId::new(arxiv_id, NonZeroU32::new(version).unwrap())
}

fn paper(id: PaperId) -> Paper {
    Paper {
        pdf_url: format!("https://arxiv.org/pdf/{id}"),
        id,
        title: "A fixture paper".into(),
        authors: vec!["Fixture Author".into()],
        summary: "The abstract is different from the PDF.".into(),
        categories: vec!["astro-ph.GA".into()],
        published_at: Some(OffsetDateTime::UNIX_EPOCH),
    }
}
