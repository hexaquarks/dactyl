use std::process::Command;

use didakt::discovery::{
    ArrivalBatch, ArrivalCompletion, ArrivalRequest, DiscoveryError, OpenAlexFilter, OpenAlexQuota,
};

use super::*;

const WAIT_LIMIT: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(5);
const PDF: &[u8] = include_bytes!("../fixtures/graphics-pages.pdf");

fn subscriptions(profile: &Path, subjects: &[&str]) {
    let directory = profile.join("library/workspace");
    fs::create_dir_all(&directory).unwrap();
    let following = subjects
        .iter()
        .map(|key| (*key, None::<()>))
        .collect::<std::collections::BTreeMap<_, _>>();
    let data = serde_json::json!({
        "stars": {},
        "following": following,
    });
    fs::write(directory.join("discover-favorites.json"), data.to_string()).unwrap();
}

fn launch(profile: &Path) -> Workspace {
    let mut workspace =
        Workspace::with_profile(profile.join("library"), profile.join("pdf")).unwrap();
    open_inbox(&mut workspace);
    workspace
}

fn arrival(work: &str, title: &str) -> Paper {
    let digest = blake3::hash(PDF).to_string();
    Paper {
        id: PaperId::OpenAlex {
            openalex_id: work.into(),
            pdf_digest: digest,
        },
        title: title.into(),
        authors: vec!["Fixture author".into()],
        summary: "Offline arrival".into(),
        categories: vec!["subfield:1702".into()],
        pdf_url: "offline".into(),
        published_at: Some(edition_fixture_date()),
    }
}

fn next(workspace: &mut Workspace) -> ArrivalRequest {
    let start = Instant::now();
    loop {
        workspace.poll();
        if let Some(request) = workspace.take_arrival_request() {
            return request;
        }

        assert!(
            start.elapsed() < WAIT_LIMIT,
            "{}",
            render(workspace, 100, 26)
        );
        thread::sleep(POLL_INTERVAL);
    }
}

fn deliver(workspace: &mut Workspace, request: &ArrivalRequest, batch: ArrivalBatch) {
    assert!(workspace.finish_arrivals(ArrivalCompletion {
        generation: request.generation,
        result: Ok(batch),
    }));
}

fn key(workspace: &mut Workspace, code: KeyCode) {
    press(workspace, code, KeyModifiers::NONE);
}

#[test]
fn mixed_checks_reuse_verified_editions_and_keep_selection_and_flags_after_restart() {
    let profile = tempfile::tempdir().unwrap();
    let root = profile.path();
    subscriptions(root, &["cs.AI", "field:17", "subfield:1702"]);
    let store = InboxStore::new(&root.join("library"));
    let mut workspace = launch(root);
    let field = next(&mut workspace);
    assert_eq!(field.filter, OpenAlexFilter::Field("17"));

    let request = next_request(&mut workspace);
    assert_eq!(request.subject(), "cs.AI");
    assert!(workspace.take_inbox_request().is_none());
    let mut native = sample_paper();
    native.title = "Native paper".into();
    native.categories = vec!["cs.AI".into()];
    workspace.finish_inbox_coverage(CoverageCompletion {
        request,
        result: CoverageResult::Complete(vec![native]),
    });
    wait(&mut workspace, |app| {
        render(app, 95, 24).contains("▌   Native paper")
    });

    let paper = arrival("W123", "Field survey");
    let digest = blake3::hash(PDF);
    let cache = root.join("pdf/inbox");
    fs::create_dir_all(&cache).unwrap();
    fs::write(cache.join(format!("openalex-W123-{digest}.pdf")), PDF).unwrap();
    deliver(
        &mut workspace,
        &field,
        ArrivalBatch {
            papers: vec![paper.clone()],
            next: Some(7),
            ..ArrivalBatch::default()
        },
    );

    let overlap = next(&mut workspace);
    assert_eq!(overlap.filter, OpenAlexFilter::Subfield("1702"));
    assert!(overlap.known.contains("W123"));
    deliver(
        &mut workspace,
        &overlap,
        ArrivalBatch {
            matched_known: vec!["W123".into()],
            ..ArrivalBatch::default()
        },
    );
    wait(&mut workspace, |_| {
        store.load().unwrap().events()["W123"].subjects.len() == 2
    });
    let feed = render(&workspace, 95, 24);
    assert!(feed.contains("▌   Native paper"), "{feed}");
    assert!(feed.contains("2 papers"), "{feed}");
    assert!(feed.contains("cs  Fixture author"), "{feed}");
    assert!(!feed.contains("field:17"), "{feed}");
    assert!(store.load().unwrap().events()["W123"].is_read());

    key(&mut workspace, KeyCode::Up);
    key(&mut workspace, KeyCode::Char('m'));
    wait(&mut workspace, |app| {
        render(app, 95, 24).contains("1 unread")
    });
    let observed = store.load().unwrap().events()["W123"].observed_at;
    drop(workspace);

    let mut workspace = launch(root);
    wait(&mut workspace, |app| {
        render(app, 58, 18).contains("Field survey")
    });
    assert!(workspace.take_arrival_request().is_none());
    key(&mut workspace, KeyCode::Char('p'));
    wait(&mut workspace, |app| {
        render(app, 58, 18).contains(['▀', '▄'])
    });
    key(&mut workspace, KeyCode::Esc);
    key(&mut workspace, KeyCode::Enter);
    wait(&mut workspace, |app| app.active_document().is_some());
    key(&mut workspace, KeyCode::Esc);
    assert!(render(&workspace, 58, 18).contains("▌ • Field survey"));

    key(&mut workspace, KeyCode::End);
    key(&mut workspace, KeyCode::Enter);
    let more = next(&mut workspace);
    assert_eq!((more.from, more.through), (field.from, field.through));
    assert_eq!(more.start, 7);
    deliver(
        &mut workspace,
        &more,
        ArrivalBatch {
            papers: vec![arrival("W124", "Older result")],
            ..ArrivalBatch::default()
        },
    );
    wait(&mut workspace, |app| {
        render(app, 95, 24).contains("▌   Older result")
    });

    key(&mut workspace, KeyCode::Char('r'));
    let refresh = next(&mut workspace);
    assert_eq!(refresh.start, 0);
    assert!(refresh.from < field.through);
    let mut changed = paper.clone();
    changed.id = PaperId::OpenAlex {
        openalex_id: "W123".into(),
        pdf_digest: blake3::hash(b"other edition").to_string(),
    };
    deliver(
        &mut workspace,
        &refresh,
        ArrivalBatch {
            papers: vec![changed, arrival("W125", "Late publication")],
            ..ArrivalBatch::default()
        },
    );
    wait(&mut workspace, |app| {
        render(app, 95, 24).contains("2 unread")
    });

    let snapshot = store.load().unwrap();
    let original = &snapshot.events()["W123"];
    assert_eq!(original.observed_at, observed);
    assert_eq!(original.paper.id, paper.id);
    assert!(!original.is_read());
    assert!(snapshot.events()["W124"].is_read());
    assert!(!snapshot.events()["W125"].is_read());
}

#[test]
fn large_following_defers_work_and_quota_does_not_block_arxiv() {
    let profile = tempfile::tempdir().unwrap();
    subscriptions(
        profile.path(),
        &[
            "field:11", "field:13", "field:17", "field:27", "field:31", "cs.AI",
        ],
    );
    let mut workspace = launch(profile.path());
    for _ in 0..3 {
        let request = next(&mut workspace);
        deliver(&mut workspace, &request, ArrivalBatch::default());
    }
    wait(&mut workspace, |app| {
        render(app, 90, 22).contains("Checking 4 of 4")
    });
    assert!(workspace.take_arrival_request().is_none());
    click_label(&mut workspace, 90, 22, "Load more");
    let request = next(&mut workspace);
    assert_eq!(request.filter, OpenAlexFilter::Field("27"));
    workspace.update_inbox_quota(OpenAlexQuota {
        remaining: 0,
        retry_in: Some(Duration::from_secs(120)),
        estimated: false,
        ..OpenAlexQuota::default()
    });
    workspace.finish_arrivals(ArrivalCompletion {
        generation: request.generation,
        result: Err(DiscoveryError::Failed("429".into())),
    });
    let native = next_request(&mut workspace);
    workspace.finish_inbox_coverage(CoverageCompletion {
        request: native,
        result: CoverageResult::Complete(vec![sample_paper()]),
    });
    wait(&mut workspace, |app| {
        render(app, 92, 22).contains("Galaxies")
    });
    let feed = render(&workspace, 92, 22);
    assert!(feed.contains("OpenAlex limit. Retry in 2 min"), "{feed}");
    assert!(workspace.take_arrival_request().is_none());
}

#[test]
fn concurrent_process_cannot_replace_a_newer_snapshot_or_reinstate_an_unfollow() {
    const CHILD_PROFILE: &str = "DIDAKT_INBOX_CHILD_PROFILE";
    if let Some(path) = std::env::var_os(CHILD_PROFILE) {
        let mut workspace = launch(Path::new(&path));
        let request = next(&mut workspace);
        deliver(
            &mut workspace,
            &request,
            ArrivalBatch {
                papers: vec![arrival("W7", "Committed first")],
                ..ArrivalBatch::default()
            },
        );
        wait(&mut workspace, |app| {
            render(app, 80, 20).contains("Committed first")
        });
        return;
    }

    let profile = tempfile::tempdir().unwrap();
    let root = profile.path();
    subscriptions(root, &["field:17"]);
    let mut workspace = launch(root);
    let held = next(&mut workspace);
    let status = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "arrivals::concurrent_process_cannot_replace_a_newer_snapshot_or_reinstate_an_unfollow",
        ])
        .env(CHILD_PROFILE, root)
        .status()
        .unwrap();
    assert!(status.success());

    deliver(
        &mut workspace,
        &held,
        ArrivalBatch {
            papers: vec![arrival("W8", "Stale")],
            ..ArrivalBatch::default()
        },
    );
    wait(&mut workspace, |app| {
        render(app, 80, 20).contains("Committed first")
    });
    key(&mut workspace, KeyCode::Char('r'));
    let held = next(&mut workspace);
    subscriptions(root, &[]);
    deliver(
        &mut workspace,
        &held,
        ArrivalBatch {
            papers: vec![arrival("W9", "Unfollowed")],
            ..ArrivalBatch::default()
        },
    );
    wait(&mut workspace, |app| {
        render(app, 80, 20).contains("No followed subjects")
    });
    let state = InboxStore::new(&root.join("library")).load().unwrap();
    assert_eq!(state.events().len(), 1);
    assert!(state.events().contains_key("W7"));
    assert!(state.checkpoint("field:17").is_none());
}

#[test]
fn failed_first_wave_rotates_to_deferred_subjects_and_local_expansion_is_free() {
    let profile = tempfile::tempdir().unwrap();
    let root = profile.path();
    subscriptions(
        root,
        &["field:11", "field:13", "field:17", "field:27", "field:31"],
    );
    let mut workspace = launch(root);
    for field in ["11", "13", "17"] {
        let request = next(&mut workspace);
        assert_eq!(request.filter, OpenAlexFilter::Field(field));
        workspace.finish_arrivals(ArrivalCompletion {
            generation: request.generation,
            result: Err(DiscoveryError::Unavailable("Offline fixture".into())),
        });
    }
    wait(&mut workspace, |app| {
        let feed = render(app, 90, 22);
        feed.contains("Offline") && feed.contains("Load more") && !feed.contains("Checking")
    });
    assert!(workspace.take_arrival_request().is_none());
    drop(workspace);

    let mut workspace = launch(root);
    for (field, start) in [("27", 1), ("31", 5)] {
        let request = next(&mut workspace);
        assert_eq!(request.filter, OpenAlexFilter::Field(field));
        let papers = (start..start + 4)
            .map(|number| arrival(&format!("W{number}"), &format!("Survey {number}")))
            .collect();
        deliver(
            &mut workspace,
            &request,
            ArrivalBatch {
                papers,
                next: Some(6),
                ..ArrivalBatch::default()
            },
        );
    }

    wait(&mut workspace, |app| {
        render(app, 100, 35).contains("8 papers")
    });
    assert!(workspace.take_arrival_request().is_none());
    assert!(render(&workspace, 100, 35).contains("Show 3 more"));
    key(&mut workspace, KeyCode::Home);
    key(&mut workspace, KeyCode::Char('+'));
    let expanded = render(&workspace, 100, 35);
    assert!(expanded.contains("Survey 4"), "{expanded}");
    assert!(!expanded.contains("Show 3 more"), "{expanded}");
    assert!(workspace.take_arrival_request().is_none());

    key(&mut workspace, KeyCode::End);
    key(&mut workspace, KeyCode::Enter);
    let page = next(&mut workspace);
    assert_eq!(page.start, 6);
    deliver(&mut workspace, &page, ArrivalBatch::default());
    wait(&mut workspace, |app| {
        !render(app, 100, 35).contains("Checking")
    });
    key(&mut workspace, KeyCode::Char('r'));
    assert_eq!(next(&mut workspace).filter, OpenAlexFilter::Field("11"));
}

#[test]
fn paused_and_failed_continuations_keep_their_window_and_rotate() {
    let profile = tempfile::tempdir().unwrap();
    subscriptions(profile.path(), &["field:17", "field:27"]);
    let mut workspace = launch(profile.path());
    for _ in 0..2 {
        let request = next(&mut workspace);
        deliver(
            &mut workspace,
            &request,
            ArrivalBatch {
                next: Some(7),
                ..ArrivalBatch::default()
            },
        );
    }
    wait(&mut workspace, |app| {
        render(app, 90, 22).contains("Partial results")
    });

    key(&mut workspace, KeyCode::End);
    key(&mut workspace, KeyCode::Char('+'));
    let paused = OpenAlexQuota {
        retry_in: Some(Duration::from_secs(60)),
        ..OpenAlexQuota::default()
    };
    workspace.update_inbox_quota(paused);
    key(&mut workspace, KeyCode::Enter);
    assert!(workspace.take_arrival_request().is_none());
    workspace.update_inbox_quota(OpenAlexQuota::default());
    assert!(workspace.take_arrival_request().is_none());

    key(&mut workspace, KeyCode::Enter);
    let first = next(&mut workspace);
    assert_eq!(first.start, 7);
    assert_eq!(first.filter, OpenAlexFilter::Field("17"));
    workspace.finish_arrivals(ArrivalCompletion {
        generation: first.generation,
        result: Err(DiscoveryError::Unavailable("Offline".into())),
    });
    wait(&mut workspace, |app| {
        render(app, 90, 22).contains("Offline")
    });

    key(&mut workspace, KeyCode::Enter);
    let second = next(&mut workspace);
    assert_eq!(second.filter, OpenAlexFilter::Field("27"));
    deliver(&mut workspace, &second, ArrivalBatch::default());
    wait(&mut workspace, |app| {
        !render(app, 90, 22).contains("Checking")
    });

    key(&mut workspace, KeyCode::Enter);
    let retry = next(&mut workspace);
    assert_eq!(retry.filter, first.filter);
    assert_eq!(retry.start, first.start);
    assert_eq!((retry.from, retry.through), (first.from, first.through));
}

#[test]
fn manual_refresh_rotates_after_failures_and_recovers_in_another_workspace() {
    let profile = tempfile::tempdir().unwrap();
    let root = profile.path();
    subscriptions(root, &["field:11", "field:13", "field:17", "field:27"]);
    let mut workspace = launch(root);
    for field in ["11", "13", "17"] {
        let request = next(&mut workspace);
        assert_eq!(request.filter, OpenAlexFilter::Field(field));
        workspace.finish_arrivals(ArrivalCompletion {
            generation: request.generation,
            result: Err(DiscoveryError::Failed("Check failed".into())),
        });
    }
    wait(&mut workspace, |app| {
        let feed = render(app, 90, 22);
        feed.contains("Load more") && !feed.contains("Checking")
    });

    key(&mut workspace, KeyCode::Char('r'));
    let deferred = next(&mut workspace);
    assert_eq!(deferred.filter, OpenAlexFilter::Field("27"));
    deliver(&mut workspace, &deferred, ArrivalBatch::default());
    for _ in 0..2 {
        let request = next(&mut workspace);
        deliver(&mut workspace, &request, ArrivalBatch::default());
    }
    wait(&mut workspace, |app| {
        let screen = render(app, 90, 22);
        screen.contains("Check failed for Computer Science") && !screen.contains("Checking")
    });

    let mut other = launch(root);
    key(&mut other, KeyCode::Char('r'));
    let request = next(&mut other);
    assert_eq!(request.filter, OpenAlexFilter::Field("17"));
    deliver(
        &mut other,
        &request,
        ArrivalBatch {
            papers: vec![arrival("W90", "Recovered")],
            ..ArrivalBatch::default()
        },
    );
    wait(&mut other, |app| render(app, 90, 22).contains("Recovered"));

    open_inbox(&mut workspace);
    wait(&mut workspace, |app| {
        let screen = render(app, 90, 22);
        screen.contains("Recovered") && !screen.contains("Check failed")
    });
}

#[test]
fn last_unread_keeps_feedback_and_requires_explicit_paging_in_both_scopes() {
    for (width, height) in [(141, 35), (58, 18)] {
        check_last_unread(width, height, None);
        check_last_unread(width, height, Some("Computer Science"));
    }
}

fn check_last_unread(width: u16, height: u16, subject: Option<&str>) {
    let profile = tempfile::tempdir().unwrap();
    subscriptions(
        profile.path(),
        &["field:11", "field:17", "field:27", "field:31"],
    );
    let mut workspace = launch(profile.path());

    // Finish three baselines so both the continuation and the deferred
    // subject can deliver unread papers on the next refresh.
    for _ in 0..3 {
        let request = next(&mut workspace);
        deliver(&mut workspace, &request, ArrivalBatch::default());
    }
    wait(&mut workspace, |app| {
        let screen = render(app, width, height);
        screen.contains("Load more") && !screen.contains("Checking")
    });

    key(&mut workspace, KeyCode::Char('r'));
    for _ in 0..2 {
        let request = next(&mut workspace);
        deliver(&mut workspace, &request, ArrivalBatch::default());
    }

    let science = next(&mut workspace);
    assert_eq!(science.filter, OpenAlexFilter::Field("17"));
    deliver(
        &mut workspace,
        &science,
        ArrivalBatch {
            papers: vec![arrival("W17", "Final paper")],
            next: Some(7),
            ..ArrivalBatch::default()
        },
    );
    wait(&mut workspace, |app| {
        render(app, width, height).contains("Final paper")
    });

    if let Some(label) = subject {
        key(&mut workspace, KeyCode::Char('s'));
        for letter in label.chars() {
            key(&mut workspace, KeyCode::Char(letter));
        }
        key(&mut workspace, KeyCode::Enter);
        let filtered = render(&workspace, width, height);
        assert!(filtered.contains("Computer Science ▾"), "{filtered}");
    }

    key(&mut workspace, KeyCode::Char('f'));
    key(&mut workspace, KeyCode::Char('m'));
    wait(&mut workspace, |app| {
        render(app, width, height).contains("Marked read")
    });

    let empty = render(&workspace, width, height);
    assert!(empty.contains("Show all"), "{empty}");
    assert!(empty.contains("+  Load more"), "{empty}");
    assert!(!empty.contains("Final paper"), "{empty}");
    key(&mut workspace, KeyCode::Enter);
    assert!(workspace.take_arrival_request().is_none());
    assert!(render(&workspace, width, height).contains("Marked read"));

    let request = if subject.is_some() {
        key(&mut workspace, KeyCode::Char('+'));
        let page = next(&mut workspace);
        assert_eq!(page.filter, science.filter);
        assert_eq!(page.start, 7);
        page
    } else {
        click_label(&mut workspace, width, height, "Load more");
        let deferred = next(&mut workspace);
        assert_eq!(deferred.filter, OpenAlexFilter::Field("27"));
        assert_eq!(deferred.start, 0);
        deferred
    };

    deliver(
        &mut workspace,
        &request,
        ArrivalBatch {
            papers: vec![arrival("W99", "Next paper")],
            ..ArrivalBatch::default()
        },
    );
    wait(&mut workspace, |app| {
        render(app, width, height).contains("▌ • Next paper")
    });
    let selected = render(&workspace, width, height);
    assert!(!selected.contains("Marked read"), "{selected}");
    if width == 141 {
        assert!(selected.contains("Offline arrival"), "{selected}");
    }

    key(&mut workspace, KeyCode::Char('f'));
    let restored = render(&workspace, width, height);
    assert!(restored.contains("Final paper"), "{restored}");
    assert!(!restored.contains("Marked read"), "{restored}");
}

#[test]
fn local_expansion_and_fetch_have_distinct_rows_and_actions() {
    for (width, height) in [(141, 35), (58, 18)] {
        check_paging_actions(width, height, false);
        check_paging_actions(width, height, true);
    }
}

fn check_paging_actions(width: u16, height: u16, mouse: bool) {
    let profile = tempfile::tempdir().unwrap();
    subscriptions(profile.path(), &["field:17", "field:27"]);
    let mut workspace = launch(profile.path());

    for numbers in [1..=3, 4..=7] {
        let request = next(&mut workspace);
        let papers = numbers
            .map(|number| arrival(&format!("W{number}"), &format!("Survey {number}")))
            .collect();
        deliver(
            &mut workspace,
            &request,
            ArrivalBatch {
                papers,
                next: Some(7),
                ..ArrivalBatch::default()
            },
        );
    }

    wait(&mut workspace, |app| {
        render(app, 100, 35).contains("7 papers")
    });
    key(&mut workspace, KeyCode::End);
    let bottom = render(&workspace, width, height);
    assert!(bottom.contains("Show 2 more"), "{bottom}");
    assert!(!bottom.contains("+  Show 2 more"), "{bottom}");
    assert_eq!(bottom.matches("Load more").count(), 2, "{bottom}");

    if mouse {
        click_label(&mut workspace, width, height, "Show 2 more");
    } else {
        key(&mut workspace, KeyCode::Up);
        let local = render(&workspace, width, height);
        assert!(local.contains("Show more"), "{local}");
        assert!(!local.contains("+  Load more"), "{local}");
        key(&mut workspace, KeyCode::Enter);
    }

    let expanded = render(&workspace, width, height);
    assert!(!expanded.contains("Show 2 more"), "{expanded}");
    assert!(workspace.take_arrival_request().is_none());

    key(&mut workspace, KeyCode::End);
    if mouse {
        click_label(&mut workspace, width, height, "Load more");
    } else {
        key(&mut workspace, KeyCode::Enter);
    }
    assert_eq!(next(&mut workspace).start, 7);
}

#[test]
fn compact_paper_tags_keep_the_subject_filter_descriptive() {
    let profile = tempfile::tempdir().unwrap();
    subscriptions(profile.path(), &["subfield:1703"]);
    let mut workspace = launch(profile.path());
    let request = next(&mut workspace);
    assert_eq!(request.filter, OpenAlexFilter::Subfield("1703"));

    let mut paper = arrival("W1703", "A bound for finite graphs");
    paper.categories = vec!["topic:T11727".into()];
    deliver(
        &mut workspace,
        &request,
        ArrivalBatch {
            papers: vec![paper],
            ..ArrivalBatch::default()
        },
    );
    wait(&mut workspace, |app| {
        render(app, 58, 18).contains("A bound for finite graphs")
    });

    for (width, height) in [(141, 35), (58, 18)] {
        let screen = render(&workspace, width, height);
        assert!(screen.contains("cs.CTM  Fixture author"), "{screen}");
        assert!(screen.contains("2025-01-12"), "{screen}");
        assert!(!screen.contains("subfield:"), "{screen}");
        assert!(!screen.contains("topic:"), "{screen}");
    }

    key(&mut workspace, KeyCode::Char('s'));
    key(&mut workspace, KeyCode::Down);
    key(&mut workspace, KeyCode::Enter);
    let filtered = render(&workspace, 141, 35);
    assert!(
        filtered.contains("Computational Theory and Mathematics ▾"),
        "{filtered}"
    );
    assert!(filtered.contains("cs.CTM  Fixture author"), "{filtered}");
}
