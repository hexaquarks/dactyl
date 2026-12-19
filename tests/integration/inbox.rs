use std::fs::{self, File};

use didakt::{
    arxiv::{CoverageCompletion, CoverageResult, parse_feed},
    workspace::inbox::{InboxState, RefreshStatus},
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

#[test]
fn same_edition_search_enriches_an_arrival_without_moving_it() {
    let mut inbox = InboxState::default();
    let followed_at = timestamp("2025-01-01T00:00:00Z");
    let observed_at = timestamp("2025-01-03T10:00:00Z");
    let checked_at = timestamp("2025-01-04T10:00:00Z");
    let mut announcement = fixture_papers().remove(0);
    let metadata = announcement.clone();
    announcement.published_at = None;
    announcement.authors.clear();
    announcement.summary.clear();
    announcement.categories = vec!["astro-ph.GA".into()];

    inbox.follow("astro-ph.GA", followed_at);
    let request = inbox.refresh_request("astro-ph.GA", observed_at).unwrap();
    inbox.apply(
        CoverageCompletion {
            request,
            result: CoverageResult::Announcements(vec![announcement]),
        },
        observed_at,
    );

    let request = inbox.refresh_request("astro-ph.GA", checked_at).unwrap();
    inbox.apply(
        CoverageCompletion {
            request,
            result: CoverageResult::Complete(vec![metadata.clone()]),
        },
        checked_at,
    );

    let event = &inbox.events()[metadata.id.work_id()];
    assert_eq!(event.observed_at, observed_at);
    assert_eq!(event.paper.authors, metadata.authors);
    assert_eq!(event.paper.summary, metadata.summary);
    assert_eq!(event.paper.published_at, metadata.published_at);
    for category in metadata.categories {
        assert!(event.paper.categories.contains(&category));
    }
}

#[test]
fn a_delayed_first_check_uses_the_original_follow_second_and_deduplicates_by_base_id() {
    let mut inbox = InboxState::default();
    let followed_at = timestamp("2025-01-03T12:30:30Z");
    let checked_at = timestamp("2025-01-05T19:05:42Z");
    let observed_at = timestamp("2025-01-05T19:06:12Z");
    inbox.follow("astro-ph.GA", followed_at);
    inbox.follow("astro-ph.CO", followed_at);

    let mut papers = fixture_papers();
    papers[1].published_at = Some(timestamp("2025-01-03T12:30:31Z"));
    let mut next_version = papers[1].clone();
    next_version.id = didakt::paper::PaperId::new(next_version.id.work_id(), 3.try_into().unwrap());

    let request = inbox.refresh_request("astro-ph.GA", checked_at).unwrap();
    let completion = CoverageCompletion {
        request,
        result: CoverageResult::Complete(papers.clone()),
    };
    assert_eq!(
        inbox.apply(completion, observed_at),
        RefreshStatus::Complete
    );

    let request = inbox.refresh_request("astro-ph.CO", checked_at).unwrap();
    let completion = CoverageCompletion {
        request,
        result: CoverageResult::Complete(vec![next_version]),
    };
    assert_eq!(
        inbox.apply(completion, observed_at),
        RefreshStatus::Complete
    );

    assert_eq!(inbox.events().len(), 2);
    assert!(inbox.events()["2501.01234"].is_read());
    let event = &inbox.events()["astro-ph/9901234"];
    assert!(!event.is_read());
    assert_eq!(event.paper.id, papers[1].id);
    assert_eq!(event.observed_at, observed_at);
    let reasons: Vec<_> = event.subjects.iter().map(String::as_str).collect();
    assert_eq!(reasons, ["astro-ph.CO", "astro-ph.GA"]);
    assert_eq!(inbox.checkpoint("astro-ph.GA"), Some(checked_at));
}

#[test]
fn limited_and_failed_checks_preserve_cached_rows_and_the_last_complete_checkpoint() {
    let mut inbox = InboxState::default();
    let followed_at = timestamp("2025-01-02T10:00:00Z");
    let checked_at = timestamp("2025-01-05T19:05:42Z");
    let retry_at = timestamp("2025-01-06T19:05:43Z");
    inbox.follow("astro-ph.GA", followed_at);
    inbox.follow("cs.AI", followed_at);

    let request = inbox.refresh_request("astro-ph.GA", checked_at).unwrap();
    let completion = CoverageCompletion {
        request,
        result: CoverageResult::Complete(fixture_papers()),
    };
    assert_eq!(inbox.apply(completion, checked_at), RefreshStatus::Complete);

    let profile = tempfile::tempdir().unwrap();
    let library_dir = profile.path().join("library");
    let pdf_dir = profile.path().join("pdf");
    let workspace_dir = library_dir.join("workspace");
    fs::create_dir_all(&workspace_dir).unwrap();
    fs::create_dir(&pdf_dir).unwrap();

    let snapshot = workspace_dir.join("inbox-fixture.json");
    let cached_json = serde_json::to_string(&inbox).unwrap();
    fs::write(&snapshot, &cached_json).unwrap();
    let mut restarted: InboxState = serde_json::from_reader(File::open(snapshot).unwrap()).unwrap();

    let request = restarted.refresh_request("astro-ph.GA", retry_at).unwrap();
    let completion = CoverageCompletion {
        request,
        result: CoverageResult::Limited {
            reason: "Daily announcements only".into(),
        },
    };
    assert_eq!(
        restarted.apply(completion, retry_at),
        RefreshStatus::Limited("Daily announcements only".into())
    );

    let request = restarted.refresh_request("cs.AI", retry_at).unwrap();
    let completion = CoverageCompletion {
        request,
        result: CoverageResult::Failed("Connection refused".into()),
    };
    assert_eq!(
        restarted.apply(completion, retry_at),
        RefreshStatus::Failed("Connection refused".into())
    );

    assert_eq!(restarted.checkpoint("astro-ph.GA"), Some(checked_at));
    assert_eq!(restarted.checkpoint("cs.AI"), None);
    assert_eq!(serde_json::to_string(&restarted).unwrap(), cached_json);
    assert_eq!(pdf_dir.read_dir().unwrap().count(), 0);
}

#[test]
fn undated_announcements_preserve_first_observation_and_yield_to_dated_coverage() {
    let mut inbox = InboxState::default();
    let followed_at = timestamp("2025-01-02T10:00:00Z");
    let baseline_at = timestamp("2025-01-03T12:00:00Z");
    let observed_at = timestamp("2025-01-04T12:00:00Z");
    let retry_at = timestamp("2025-01-05T12:00:00Z");
    let complete_at = timestamp("2025-01-06T12:00:00Z");
    inbox.follow("astro-ph.GA", followed_at);

    let request = inbox.refresh_request("astro-ph.GA", baseline_at).unwrap();
    assert_eq!(
        inbox.apply(
            CoverageCompletion {
                request,
                result: CoverageResult::Complete(Vec::new()),
            },
            baseline_at,
        ),
        RefreshStatus::Complete
    );

    let mut paper = fixture_papers().remove(0);
    paper.published_at = None;
    let id = paper.id.work_id().to_owned();
    for at in [observed_at, retry_at] {
        let request = inbox.refresh_request("astro-ph.GA", at).unwrap();
        let status = inbox.apply(
            CoverageCompletion {
                request,
                result: CoverageResult::Announcements(vec![paper.clone()]),
            },
            at,
        );
        assert!(matches!(status, RefreshStatus::Limited(_)));
        assert_eq!(inbox.checkpoint("astro-ph.GA"), Some(baseline_at));
    }
    assert_eq!(inbox.events().len(), 1);
    assert_eq!(inbox.events()[&id].event_time(), observed_at);
    assert!(inbox.events()[&id].is_read());

    let published_at = followed_at - time::Duration::seconds(1);
    paper.published_at = Some(published_at);
    let request = inbox.refresh_request("astro-ph.GA", complete_at).unwrap();
    assert_eq!(
        inbox.apply(
            CoverageCompletion {
                request,
                result: CoverageResult::Complete(vec![paper]),
            },
            complete_at,
        ),
        RefreshStatus::Complete
    );
    let event = &inbox.events()[&id];
    assert_eq!(event.observed_at, observed_at);
    assert_eq!(event.event_time(), published_at);
    assert!(!event.is_read());
    assert_eq!(inbox.checkpoint("astro-ph.GA"), Some(complete_at));
}

#[test]
fn stale_checks_cannot_advance_an_unfollowed_or_replaced_subscription() {
    let mut inbox = InboxState::default();
    let followed_at = timestamp("2025-01-03T12:30:30Z");
    let checked_at = timestamp("2025-01-05T19:05:42Z");
    inbox.follow("astro-ph.GA", followed_at);

    let request = inbox.refresh_request("astro-ph.GA", checked_at).unwrap();
    inbox.unfollow("astro-ph.GA");
    assert!(inbox.refresh_request("astro-ph.GA", checked_at).is_none());

    inbox.follow("astro-ph.GA", followed_at);
    let completion = CoverageCompletion {
        request,
        result: CoverageResult::Complete(fixture_papers()),
    };
    assert_eq!(inbox.apply(completion, checked_at), RefreshStatus::Stale);
    assert!(inbox.events().is_empty());
    assert_eq!(inbox.checkpoint("astro-ph.GA"), None);
}

#[test]
fn an_older_response_cannot_replace_a_checkpoint_advanced_by_another_check() {
    let mut inbox = InboxState::default();
    let followed_at = timestamp("2025-01-03T12:30:30Z");
    let earlier_check = timestamp("2025-01-05T19:05:42Z");
    let later_check = timestamp("2025-01-05T19:05:44Z");
    inbox.follow("astro-ph.GA", followed_at);

    let earlier = inbox.refresh_request("astro-ph.GA", earlier_check).unwrap();
    let later = inbox.refresh_request("astro-ph.GA", later_check).unwrap();

    let completion = CoverageCompletion {
        request: later,
        result: CoverageResult::Complete(Vec::new()),
    };
    assert_eq!(
        inbox.apply(completion, later_check),
        RefreshStatus::Complete
    );

    let completion = CoverageCompletion {
        request: earlier,
        result: CoverageResult::Complete(fixture_papers()),
    };
    assert_eq!(inbox.apply(completion, later_check), RefreshStatus::Stale);
    assert!(inbox.events().is_empty());
    assert_eq!(inbox.checkpoint("astro-ph.GA"), Some(later_check));
}

#[test]
fn an_older_baseline_for_another_subject_cannot_hide_a_genuinely_new_match() {
    let mut inbox = InboxState::default();
    let recently_followed_at = timestamp("2025-01-03T12:40:30Z");
    let already_followed_at = timestamp("2025-01-03T12:20:30Z");
    let checked_at = timestamp("2025-01-05T19:05:42Z");
    inbox.follow("astro-ph.GA", recently_followed_at);
    inbox.follow("astro-ph.CO", already_followed_at);

    let paper = fixture_papers().remove(0);
    let request = inbox.refresh_request("astro-ph.GA", checked_at).unwrap();
    let baseline = CoverageCompletion {
        request,
        result: CoverageResult::Complete(vec![paper.clone()]),
    };
    assert_eq!(inbox.apply(baseline, checked_at), RefreshStatus::Complete);
    assert!(inbox.events()["2501.01234"].is_read());

    let request = inbox.refresh_request("astro-ph.CO", checked_at).unwrap();
    let earlier_follow = CoverageCompletion {
        request,
        result: CoverageResult::Complete(vec![paper]),
    };
    assert_eq!(
        inbox.apply(earlier_follow, checked_at),
        RefreshStatus::Complete
    );
    assert!(!inbox.events()["2501.01234"].is_read());
}

#[test]
fn a_pre_follow_submission_first_indexed_after_the_complete_baseline_is_unread() {
    let mut inbox = InboxState::default();
    let followed_at = timestamp("2025-01-03T12:30:30Z");
    let baseline_at = timestamp("2025-01-03T12:40:00Z");
    let next_check = timestamp("2025-01-03T13:00:00Z");
    inbox.follow("astro-ph.GA", followed_at);

    let request = inbox.refresh_request("astro-ph.GA", baseline_at).unwrap();
    let baseline = CoverageCompletion {
        request,
        result: CoverageResult::Complete(Vec::new()),
    };
    assert_eq!(inbox.apply(baseline, baseline_at), RefreshStatus::Complete);

    let request = inbox.refresh_request("astro-ph.GA", next_check).unwrap();
    let late_indexed_paper = fixture_papers().remove(0);
    let repeat = CoverageCompletion {
        request,
        result: CoverageResult::Complete(vec![late_indexed_paper]),
    };
    assert_eq!(inbox.apply(repeat, next_check), RefreshStatus::Complete);
    assert!(!inbox.events()["2501.01234"].is_read());
}

fn fixture_papers() -> Vec<didakt::paper::Paper> {
    parse_feed(include_str!("../fixtures/arxiv/papers.xml")).unwrap()
}

fn timestamp(value: &str) -> OffsetDateTime {
    OffsetDateTime::parse(value, &Rfc3339).unwrap()
}

#[test]
fn locked_inbox_updates_merge_coverage_with_a_read_from_another_session() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let pdf = profile.path().join("pdf");
    fs::create_dir(&pdf).unwrap();

    let first = didakt::workspace::inbox::store::InboxStore::new(&library);
    let second = didakt::workspace::inbox::store::InboxStore::new(&library);
    let followed = timestamp("2025-01-03T12:00:00Z");
    let baseline_at = timestamp("2025-01-03T13:00:00Z");
    let updated_at = timestamp("2025-01-03T14:00:00Z");

    first
        .update(|state| state.follow("astro-ph.GA", followed))
        .unwrap();
    let baseline = first
        .load()
        .unwrap()
        .refresh_request("astro-ph.GA", baseline_at)
        .unwrap();
    first
        .update(|state| {
            state.apply(
                CoverageCompletion {
                    request: baseline,
                    result: CoverageResult::Complete(vec![fixture_papers().remove(0)]),
                },
                baseline_at,
            )
        })
        .unwrap();

    let request = first
        .load()
        .unwrap()
        .refresh_request("astro-ph.GA", updated_at)
        .unwrap();
    let id = didakt::workspace::inbox::EventId::NewPaper("2501.01234".into());
    second.update(|state| state.set_read(&id, true)).unwrap();
    first
        .update(|state| {
            state.apply(
                CoverageCompletion {
                    request,
                    result: CoverageResult::Complete(vec![fixture_papers().remove(0)]),
                },
                updated_at,
            )
        })
        .unwrap();

    let reopened = second.load().unwrap();
    assert_eq!(reopened.checkpoint("astro-ph.GA"), Some(updated_at));
    assert!(reopened.events()["2501.01234"].is_read());
    assert!(library.join("workspace/inbox.json").is_file());
    assert_eq!(pdf.read_dir().unwrap().count(), 0);
}

#[test]
fn only_canonical_arxiv_subscriptions_can_request_announcement_coverage() {
    let mut inbox = InboxState::default();
    let now = OffsetDateTime::now_utc();
    for key in [
        "field:17",
        "subfield:1702",
        "cs.ai",
        "phys.ACC",
        "d004",
        "topic:T12618",
    ] {
        inbox.follow(key, now);
        assert!(inbox.refresh_request(key, now).is_none(), "{key}");
    }

    inbox.follow("stat.ML", now);
    assert_eq!(
        inbox.refresh_request("stat.ML", now).unwrap().subject(),
        "stat.ML"
    );
}
