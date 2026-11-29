use std::collections::HashSet;
use std::num::NonZeroU32;

use dactyl::paper::PaperId;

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

    assert_eq!(id.arxiv_id(), "astro-ph/9901234");
    assert_eq!(id.version().get(), 3);
    assert_eq!(id.to_string(), "astro-ph/9901234v3");
}
