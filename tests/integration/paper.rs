use std::collections::HashSet;
use std::num::NonZeroU32;

use didakt::paper::PaperId;

#[test]
fn different_versions_of_the_same_paper_have_distinct_keys() {
    let first = PaperId::new("2501.01234", NonZeroU32::MIN);
    let second = PaperId::new("2501.01234", NonZeroU32::new(2).unwrap());

    let versions = HashSet::from([first.clone(), first, second]);

    assert_eq!(versions.len(), 2);
}

#[test]
fn versioned_identity_preserves_legacy_archive_prefixes() {
    let id = PaperId::new("astro-ph/9901234", NonZeroU32::new(3).unwrap());

    assert_eq!(id.work_id(), "astro-ph/9901234");
    assert_eq!(id.version().unwrap().get(), 3);
    assert_eq!(id.to_string(), "astro-ph/9901234v3");
}

#[test]
fn mixed_library_keeps_notes_progress_and_conversations_with_the_exact_copy() {
    use didakt::{
        conversation_storage::{CompletedTurn, ConversationStorage},
        library::{Library, ReadingPosition},
        paper::Paper,
        paper_notes::PaperNotes,
    };

    let profile = tempfile::tempdir().unwrap();
    let library = Library::new(profile.path().to_owned());
    let notes = PaperNotes::new(profile.path());
    let conversations = ConversationStorage::new(profile.path());

    let legacy = serde_json::json!({
        "arxiv_id": "astro-ph/9901234",
        "version": 3
    });
    let original: PaperId = serde_json::from_value(legacy.clone()).unwrap();
    assert_eq!(serde_json::to_value(&original).unwrap(), legacy);

    let copy = |bytes: &[u8]| PaperId::OpenAlex {
        openalex_id: "W123".into(),
        pdf_digest: blake3::hash(bytes).to_hex().to_string(),
    };
    let editions = [original, copy(b"preprint"), copy(b"published")];
    std::fs::create_dir(profile.path().join("notes")).unwrap();

    for (index, id) in editions.iter().enumerate() {
        let paper = Paper {
            id: id.clone(),
            title: "Shared title".into(),
            authors: Vec::new(),
            summary: String::new(),
            categories: Vec::new(),
            pdf_url: String::new(),
            published_at: None,
        };
        let position = ReadingPosition {
            page: index + 1,
            ..ReadingPosition::default()
        };
        library.save(paper, position).unwrap();
        std::fs::write(notes.path(id).unwrap(), id.to_string()).unwrap();

        let turn = CompletedTurn {
            question: "Which copy?".into(),
            answer: id.to_string(),
            cited_pages: vec![position.page],
        };
        conversations.checkpoint(id, &[turn]).unwrap();
    }

    let saved = library.load().unwrap();
    assert_eq!(notes.ids().unwrap().len(), editions.len());

    for (index, id) in editions.iter().enumerate() {
        assert_eq!(saved.position(id).unwrap().page, index + 1);
        assert_eq!(notes.read(id).unwrap().unwrap(), id.to_string());
        assert_eq!(conversations.load(id).unwrap()[0].answer, id.to_string());
    }
}
