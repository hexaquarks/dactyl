use std::fs;
use std::num::NonZeroU32;
use std::sync::Barrier;
use std::thread;

use dactyl::library::{Library, ReadingPosition};
use dactyl::paper::{Paper, PaperId};
use tempfile::tempdir;
use time::OffsetDateTime;

#[test]
fn a_cross_listed_version_has_one_record_and_appears_under_both_subjects() {
    let profile = tempdir().unwrap();
    let library = Library::new(profile.path().to_path_buf());
    let original = paper(
        NonZeroU32::MIN,
        &["astro-ph.GA", "astro-ph.CO", "astro-ph.GA"],
    );
    let overlapping = paper(NonZeroU32::MIN, &["astro-ph.GA"]);
    let position = ReadingPosition::default();

    library.save(original, position).unwrap();
    library.save(overlapping, position).unwrap();
    let saved = library.load().unwrap();

    assert_eq!(saved.entries().len(), 1);
    assert_eq!(
        saved.entries()[0].paper.categories,
        ["astro-ph.GA", "astro-ph.CO"]
    );
    let json_records = fs::read_dir(profile.path())
        .unwrap()
        .filter(|entry| {
            entry
                .as_ref()
                .unwrap()
                .path()
                .extension()
                .is_some_and(|ext| ext == "json")
        })
        .count();
    assert_eq!(json_records, 1);

    let subjects = saved.by_subject();
    assert_eq!(subjects["astro-ph.GA"], [&saved.entries()[0]]);
    assert_eq!(subjects["astro-ph.CO"], [&saved.entries()[0]]);
}

#[test]
fn saving_an_announcement_preserves_a_known_publication_date_for_the_same_version() {
    let profile = tempdir().unwrap();
    let library = Library::new(profile.path().to_path_buf());
    let known = paper(NonZeroU32::MIN, &["astro-ph.GA"]);
    let mut announcement = known.clone();
    announcement.published_at = None;
    let position = ReadingPosition::default();

    library.save(announcement.clone(), position).unwrap();
    assert_eq!(
        library.load().unwrap().entries()[0].paper.published_at,
        None
    );

    library.save(known.clone(), position).unwrap();
    library.save(announcement, position).unwrap();
    assert_eq!(
        library.load().unwrap().entries()[0].paper.published_at,
        known.published_at
    );
}

#[test]
fn positions_survive_restart_and_are_isolated_by_version() {
    let profile = tempdir().unwrap();
    let first = paper(NonZeroU32::MIN, &["astro-ph.GA"]);
    let second = paper(NonZeroU32::new(2).unwrap(), &["astro-ph.GA"]);
    let starting_position = ReadingPosition::default();
    let resumed_position = ReadingPosition {
        page: 19,
        pdf_scroll_row: 0,
        pdf_scroll_page_rows: 0,
    };

    let library = Library::new(profile.path().to_path_buf());
    library.save(first.clone(), starting_position).unwrap();
    library.save(second.clone(), starting_position).unwrap();
    library
        .update_position(&first.id, resumed_position)
        .unwrap();

    let restarted = Library::new(profile.path().to_path_buf()).load().unwrap();

    assert_eq!(restarted.entries().len(), 2);
    assert_eq!(restarted.position(&first.id), Some(resumed_position));
    assert_eq!(restarted.position(&second.id), Some(starting_position));
}

#[test]
fn removing_a_version_protects_a_record_with_the_wrong_identity() {
    let profile = tempdir().unwrap();
    let library = Library::new(profile.path().to_path_buf());
    let first = paper(NonZeroU32::MIN, &["astro-ph.GA"]);
    let second = paper(NonZeroU32::new(2).unwrap(), &["astro-ph.GA"]);
    library
        .save(second.clone(), ReadingPosition::default())
        .unwrap();

    let original = profile.path().join(format!("{}.json", second.id));
    let misplaced = profile.path().join(format!("{}.json", first.id));
    fs::rename(original, &misplaced).unwrap();
    let contents = fs::read(&misplaced).unwrap();

    let error = library.remove(&first.id).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    assert_eq!(fs::read(&misplaced).unwrap(), contents);

    let saved = library.load().unwrap();
    assert!(saved.entries().is_empty());
    assert_eq!(saved.unreadable_records(), 1);
}

#[test]
fn recording_position_does_not_save_an_unsaved_version() {
    let profile = tempdir().unwrap();
    let library = Library::new(profile.path().to_path_buf());
    let unsaved = paper(NonZeroU32::MIN, &[]);

    library
        .update_position(
            &unsaved.id,
            ReadingPosition {
                page: 2,
                pdf_scroll_row: 0,
                pdf_scroll_page_rows: 0,
            },
        )
        .unwrap();

    assert!(library.load().unwrap().entries().is_empty());
}

#[test]
fn a_record_without_subject_metadata_can_still_be_found() {
    let profile = tempdir().unwrap();
    let library = Library::new(profile.path().to_path_buf());
    let unsorted = paper(NonZeroU32::MIN, &[]);

    library.save(unsorted, ReadingPosition::default()).unwrap();

    let saved = library.load().unwrap();
    assert_eq!(saved.by_subject()["Uncategorized"], [&saved.entries()[0]]);
}

#[test]
fn a_damaged_record_does_not_hide_other_saved_papers() {
    let profile = tempdir().unwrap();
    let library = Library::new(profile.path().to_path_buf());
    let readable = paper(NonZeroU32::MIN, &["astro-ph.GA"]);

    library
        .save(readable.clone(), ReadingPosition::default())
        .unwrap();
    fs::write(profile.path().join("2501.01234v2.json"), b"{incomplete").unwrap();

    let saved = library.load().unwrap();

    assert_eq!(saved.entries()[0].paper, readable);
    assert_eq!(saved.unreadable_records(), 1);
}

#[test]
fn concurrent_saves_preserve_all_cross_listed_subjects() {
    const WRITERS: usize = 12;
    let profile = tempdir().unwrap();
    let ready = Barrier::new(WRITERS);

    thread::scope(|scope| {
        for number in 0..WRITERS {
            let directory = profile.path().to_path_buf();
            let ready = &ready;
            scope.spawn(move || {
                let library = Library::new(directory);
                let category = format!("subject.{number}");
                let paper = paper(NonZeroU32::MIN, &[&category]);

                ready.wait();
                library.save(paper, ReadingPosition::default()).unwrap();
            });
        }
    });

    let saved = Library::new(profile.path().to_path_buf()).load().unwrap();
    assert_eq!(saved.entries().len(), 1);
    assert_eq!(saved.by_subject().len(), WRITERS);
}

#[test]
fn two_clients_ensuring_the_same_edition_keep_one_record_and_preserve_resume() {
    let profile = tempdir().unwrap();
    let first_client = Library::new(profile.path().to_owned());
    let second_client = Library::new(profile.path().to_owned());
    let original = paper(NonZeroU32::MIN, &["astro-ph.GA"]);
    let mut result_metadata = original.clone();
    result_metadata.title = "A different title from the feed".into();
    let ready = Barrier::new(2);

    let inserted_paper = thread::scope(|scope| {
        let first = scope.spawn(|| {
            ready.wait();
            first_client.ensure_saved(original.clone()).unwrap()
        });

        ready.wait();
        let second = second_client.ensure_saved(result_metadata.clone()).unwrap();
        assert_eq!(first.join().unwrap(), second);
        assert_eq!(second.position, ReadingPosition::default());

        second.paper
    });

    let resume = ReadingPosition {
        page: 9,
        pdf_scroll_row: 6,
        pdf_scroll_page_rows: 42,
    };
    first_client.update_position(&original.id, resume).unwrap();
    let repeated = second_client.ensure_saved(result_metadata).unwrap();

    assert_eq!(repeated.paper, inserted_paper);
    assert_eq!(repeated.position, resume);

    let restarted = Library::new(profile.path().to_owned()).load().unwrap();
    assert_eq!(restarted.entries(), &[repeated]);
}

#[test]
fn ensure_saved_leaves_an_unreadable_record_intact_for_recovery() {
    let profile = tempdir().unwrap();
    let library = Library::new(profile.path().to_owned());
    let result = paper(NonZeroU32::MIN, &["astro-ph.GA"]);
    let path = profile.path().join(format!("{}.json", result.id));
    let unreadable = b"{incomplete";
    fs::write(&path, unreadable).unwrap();

    assert!(library.ensure_saved(result.clone()).is_err());
    assert_eq!(fs::read(&path).unwrap(), unreadable);
    assert_eq!(library.load().unwrap().unreadable_records(), 1);

    fs::remove_file(path).unwrap();
    let saved = library.ensure_saved(result.clone()).unwrap();
    assert_eq!(saved.paper, result);
    assert_eq!(saved.position, ReadingPosition::default());
}

fn paper(version: NonZeroU32, categories: &[&str]) -> Paper {
    Paper {
        id: PaperId::new("2501.01234", version),
        title: "A fixture paper".into(),
        authors: vec!["Fixture Author".into()],
        summary: "The abstract is different from the body.".into(),
        categories: categories
            .iter()
            .map(|category| (*category).into())
            .collect(),
        pdf_url: format!("https://arxiv.org/pdf/2501.01234v{version}"),
        published_at: Some(OffsetDateTime::UNIX_EPOCH),
    }
}
