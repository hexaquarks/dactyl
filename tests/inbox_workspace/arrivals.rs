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
        published_at: Some(OffsetDateTime::now_utc()),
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
            papers: vec![Paper {
                published_at: paper.published_at,
                ..arrival("W124", "Older result")
            }],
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
            arrivals: [("W125".into(), refresh.through)].into(),
            papers: vec![
                changed,
                Paper {
                    published_at: paper.published_at,
                    ..arrival("W125", "Late publication")
                },
            ],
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
    click_label(&mut workspace, 90, 22, "Load up to 15 across dates");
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
        render(app, 80, 20).contains("No starred subjects")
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
        feed.contains("Offline")
            && feed.contains("Load up to 15 across dates")
            && !feed.contains("Checking")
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
    assert!(render(&workspace, 100, 35).contains("Load 3 more"));
    key(&mut workspace, KeyCode::Home);
    key(&mut workspace, KeyCode::Char('+'));
    let expanded = render(&workspace, 100, 35);
    assert!(expanded.contains("Survey 4"), "{expanded}");
    assert!(!expanded.contains("Load 3 more"), "{expanded}");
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
        feed.contains("Load up to 15 across dates") && !feed.contains("Checking")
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
        screen.contains("Load up to 15 across dates") && !screen.contains("Checking")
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
            sample: Some(Default::default()),
            arrivals: [
                ("W17".into(), science.through),
                ("W99".into(), science.through),
            ]
            .into(),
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
    let action = if subject.is_some() {
        "+  Load up to 6 more across dates"
    } else {
        "+  Load up to 15 across dates"
    };
    assert!(empty.contains(action), "{empty}");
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
        click_label(&mut workspace, width, height, "Load up to 15 across dates");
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
            arrivals: if request.continuation {
                Default::default()
            } else {
                [("W99".into(), request.through)].into()
            },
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
fn local_expansion_precedes_network_paging_on_the_same_day() {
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
    assert_eq!(bottom.matches("Load 2 more").count(), 2, "{bottom}");
    assert!(!bottom.contains("+  Load 2 more"), "{bottom}");
    assert!(!bottom.contains("Load up to"), "{bottom}");

    if mouse {
        click_label(&mut workspace, width, height, "Load 2 more");
    } else {
        key(&mut workspace, KeyCode::Enter);
    }

    let expanded = render(&workspace, width, height);
    assert!(!expanded.contains("Load 2 more"), "{expanded}");
    assert!(workspace.take_arrival_request().is_none());

    key(&mut workspace, KeyCode::End);
    if mouse {
        click_label(&mut workspace, width, height, "Load up to 6 more");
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
        assert!(screen.contains(&request.through.to_string()), "{screen}");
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

#[test]
fn streamed_publication_days_keep_selection_through_filters_and_restart() {
    let profile = tempfile::tempdir().unwrap();
    let root = profile.path();
    subscriptions(root, &["field:17"]);
    let mut workspace = launch(root);
    let request = next(&mut workspace);
    let today = request.through;
    assert_eq!(request.from, today - time::Duration::days(2));

    let mut papers = Vec::new();
    for (key, title, age) in [
        ("W1", "Yesterday", 1),
        ("W2", "Today", 0),
        ("W3", "Two days ago", 2),
        ("W4", "Another today", 0),
    ] {
        let mut paper = arrival(key, title);
        let date = today - time::Duration::days(age);
        paper.published_at = Some(date.midnight().assume_utc());
        papers.push(paper.clone());

        deliver(
            &mut workspace,
            &request,
            ArrivalBatch {
                papers: vec![paper],
                partial: true,
                ..ArrivalBatch::default()
            },
        );
        wait(&mut workspace, |app| {
            render(app, 100, 35).contains("▌   Yesterday")
        });
    }

    deliver(
        &mut workspace,
        &request,
        ArrivalBatch {
            papers,
            sample: Some(Default::default()),
            ..ArrivalBatch::default()
        },
    );
    wait(&mut workspace, |app| {
        let screen = render(app, 100, 35);
        screen.contains("2 papers") && !screen.contains("Checking")
    });
    let screen = render(&workspace, 100, 35);
    assert_eq!(screen.matches("1 paper").count(), 2, "{screen}");
    assert_eq!(screen.matches("2 papers").count(), 1, "{screen}");
    assert!(screen.contains("▌   Yesterday"), "{screen}");

    key(&mut workspace, KeyCode::Char('f'));
    assert!(render(&workspace, 100, 35).contains("No unread papers"));
    key(&mut workspace, KeyCode::Char('f'));
    assert!(render(&workspace, 100, 35).contains("▌   Yesterday"));
    drop(workspace);

    let mut reopened = launch(root);
    wait(&mut reopened, |app| {
        render(app, 100, 35).contains("▌   Yesterday")
    });
    assert!(reopened.take_arrival_request().is_none());
}

#[test]
fn expanded_days_explain_exhaustion_and_unavailable_pdfs_separately() {
    let profile = tempfile::tempdir().unwrap();
    subscriptions(profile.path(), &["field:17"]);
    let mut workspace = launch(profile.path());
    let request = next(&mut workspace);
    let today = request.through;
    let yesterday = today.previous_day().unwrap();

    let mut sample = request.previous_sample.clone();
    sample.exhausted_days.extend([today, yesterday]);
    let mut batch = ArrivalBatch {
        sample: Some(sample),
        ..ArrivalBatch::default()
    };

    for (id, title, date) in [("W1", "Today", today), ("W2", "Yesterday", yesterday)] {
        let mut paper = arrival(id, title);
        paper.published_at = Some(date.midnight().assume_utc());
        batch.papers.push(paper);
    }
    batch.failed.insert("W3".into(), yesterday);
    deliver(&mut workspace, &request, batch);

    let complete = "✓  No more papers for this day";
    let unavailable = "!  No more to show (some PDFs unavailable)";
    wait(&mut workspace, |app| {
        render(app, 141, 35).contains("Some PDFs unavailable")
    });
    let screen = render(&workspace, 141, 35);
    let (first, second) = screen.split_once(complete).expect(&screen);
    assert!(first.contains("Today"), "{screen}");
    assert!(!first.contains(unavailable), "{screen}");
    assert!(second.contains("Yesterday"), "{screen}");
    assert!(second.contains(unavailable), "{screen}");
    assert!(!second.contains(complete), "{screen}");

    key(&mut workspace, KeyCode::End);
    let compact = render(&workspace, 58, 18);
    assert!(compact.contains(unavailable), "{compact}");

    for width in [46, 36] {
        let narrow = render(&workspace, width, 19);
        assert!(narrow.contains("!  No more. Some PDFs failed"), "{narrow}");
    }

    for width in [34, 31, 29] {
        let narrow = render(&workspace, width, 19);
        assert!(narrow.contains("     !  Some PDFs failed"), "{narrow}");
    }

    key(&mut workspace, KeyCode::Left);
    let closed = render(&workspace, 141, 35);
    assert!(closed.contains(complete), "{closed}");
    assert!(!closed.contains(unavailable), "{closed}");
}

#[test]
fn five_verified_papers_end_only_when_the_day_is_exhausted() {
    for (width, height) in [(141, 35), (58, 18)] {
        let profile = tempfile::tempdir().unwrap();
        subscriptions(profile.path(), &["field:17"]);
        let mut workspace = launch(profile.path());
        let request = next(&mut workspace);
        let papers = (1..=5)
            .map(|i| arrival(&format!("W{i}"), &format!("Paper {i}")))
            .collect();
        deliver(
            &mut workspace,
            &request,
            ArrivalBatch {
                papers,
                ..ArrivalBatch::default()
            },
        );
        wait(&mut workspace, |app| {
            render(app, 141, 35).contains("5 papers")
        });
        key(&mut workspace, KeyCode::End);
        let screen = render(&workspace, width, height);
        assert_eq!(
            screen.matches("No more papers for this day").count(),
            1,
            "{screen}"
        );
        assert!(!screen.contains("Load"), "{screen}");

        key(&mut workspace, KeyCode::Left);
        assert!(!render(&workspace, width, height).contains("No more papers for this day"));
        key(&mut workspace, KeyCode::Right);
        key(&mut workspace, KeyCode::Char('r'));
        let refresh = next(&mut workspace);
        assert!(!render(&workspace, 141, 35).contains("No more papers for this day"));

        let mut batch = ArrivalBatch {
            sample: Some(Default::default()),
            ..ArrivalBatch::default()
        };
        batch.failed.insert("W6".into(), refresh.through);
        deliver(&mut workspace, &refresh, batch);
        wait(&mut workspace, |app| {
            render(app, 141, 35).contains("Some PDFs unavailable")
        });
        let screen = render(&workspace, 141, 35);
        assert!(screen.contains("5 papers"), "{screen}");
        assert!(!screen.contains("No more papers for this day"), "{screen}");
        assert!(!screen.contains("Load up to"), "{screen}");
    }
}

fn day_spinners(screen: &str) -> Vec<Option<char>> {
    screen
        .lines()
        .filter(|line| line.contains(['▼', '▶']))
        .map(|line| line.chars().find(|glyph| "◐◓◑◒".contains(*glyph)))
        .collect()
}

#[test]
fn mixed_date_can_be_checking_before_its_first_openalex_paper() {
    let profile = tempfile::tempdir().unwrap();
    subscriptions(profile.path(), &["cs.AI", "field:17"]);
    let mut workspace = launch(profile.path());
    let field = next(&mut workspace);
    assert_eq!(field.filter, OpenAlexFilter::Field("17"));

    let request = next_request(&mut workspace);
    let mut native = sample_paper();
    native.title = "Native paper".into();
    native.categories = vec!["cs.AI".into()];
    workspace.finish_inbox_coverage(CoverageCompletion {
        request,
        result: CoverageResult::Complete(vec![native]),
    });
    wait(&mut workspace, |app| {
        render(app, 95, 24).contains("Native paper")
    });

    let all = render(&workspace, 95, 24);
    assert!(matches!(day_spinners(&all).as_slice(), [Some(_)]), "{all}");

    key(&mut workspace, KeyCode::Char('s'));
    for letter in "cs.AI".chars() {
        key(&mut workspace, KeyCode::Char(letter));
    }
    key(&mut workspace, KeyCode::Enter);
    let filtered = render(&workspace, 95, 24);
    assert!(filtered.contains("Native paper"), "{filtered}");
    assert_eq!(day_spinners(&filtered), [None], "{filtered}");
}

#[test]
fn date_counts_follow_the_active_subject_through_filter_changes() {
    let profile = tempfile::tempdir().unwrap();
    subscriptions(profile.path(), &["field:17", "field:27"]);
    let mut workspace = launch(profile.path());
    let science = next(&mut workspace);
    assert_eq!(science.filter, OpenAlexFilter::Field("17"));
    deliver(
        &mut workspace,
        &science,
        ArrivalBatch {
            papers: vec![arrival("W1", "Computing")],
            ..ArrivalBatch::default()
        },
    );
    wait(&mut workspace, |app| {
        render(app, 141, 35).contains("Computing")
    });
    let queued = render(&workspace, 141, 35);
    assert_eq!(day_spinners(&queued), [None], "{queued}");

    let medicine = next(&mut workspace);
    assert_eq!(medicine.filter, OpenAlexFilter::Field("27"));
    deliver(
        &mut workspace,
        &medicine,
        ArrivalBatch {
            papers: vec![arrival("W2", "Clinical study")],
            partial: true,
            ..ArrivalBatch::default()
        },
    );
    wait(&mut workspace, |app| {
        render(app, 141, 35).contains("2 papers")
    });
    let all = render(&workspace, 141, 35);
    assert!(matches!(day_spinners(&all).as_slice(), [Some(_)]), "{all}");

    for (subject, checking) in [("Computer Science", false), ("Medicine", true)] {
        key(&mut workspace, KeyCode::Char('s'));
        for letter in subject.chars() {
            key(&mut workspace, KeyCode::Char(letter));
        }
        key(&mut workspace, KeyCode::Enter);

        let filtered = render(&workspace, 141, 35);
        assert!(filtered.contains("1 paper"), "{filtered}");
        let frames = day_spinners(&filtered);
        assert_eq!(frames.len(), 1, "{filtered}");
        assert_eq!(frames[0].is_some(), checking, "{filtered}");
    }
}

#[test]
fn adjacent_days_page_independently_across_failure_and_restart() {
    let profile = tempfile::tempdir().unwrap();
    subscriptions(profile.path(), &["field:17"]);
    let mut workspace = launch(profile.path());
    let request = next(&mut workspace);
    let today = request.through;
    let yesterday = today.previous_day().unwrap();
    let mut older = arrival("W1", "Yesterday");
    older.published_at = Some(yesterday.midnight().assume_utc());

    let mut sample = request.previous_sample.clone();
    sample.from = Some(request.from);
    sample.complete_days.insert(request.from);
    sample.exhausted_days.insert(request.from);
    sample.day_offsets = vec![(today, 9), (yesterday, 3)];
    let batch = ArrivalBatch {
        sample: Some(sample),
        papers: vec![older, arrival("W2", "Today")],
        next: Some(9),
        ..ArrivalBatch::default()
    };
    deliver(&mut workspace, &request, batch);
    wait(&mut workspace, |app| {
        render(app, 141, 35).matches("Load up to 6 more").count() == 2
    });

    let idle = render(&workspace, 141, 35);
    assert_eq!(day_spinners(&idle), [None, None], "{idle}");

    key(&mut workspace, KeyCode::End);
    let screen = render(&workspace, 58, 18);
    assert!(!screen.contains("No more papers for this day"), "{screen}");
    key(&mut workspace, KeyCode::Enter);
    let page = next(&mut workspace);
    assert_eq!(
        (page.from, page.through, page.start),
        (yesterday, yesterday, 3)
    );

    key(&mut workspace, KeyCode::Home);
    for (width, height) in [(141, 35), (58, 18)] {
        let active = render(&workspace, width, height);
        let frames = day_spinners(&active);
        let [None, Some(first)] = frames.as_slice() else {
            panic!("Only yesterday should animate:\n{active}");
        };
        wait(&mut workspace, |app| {
            let frames = day_spinners(&render(app, width, height));
            matches!(frames.as_slice(), [None, Some(next)] if next != first)
        });
    }

    workspace.finish_arrivals(ArrivalCompletion {
        generation: page.generation,
        result: Err(DiscoveryError::Unavailable("Offline fixture".into())),
    });
    wait(&mut workspace, |app| {
        render(app, 141, 35).contains("Offline")
    });
    let failed = render(&workspace, 141, 35);
    assert_eq!(day_spinners(&failed), [None, None], "{failed}");
    drop(workspace);

    let mut reopened = launch(profile.path());
    wait(&mut reopened, |app| {
        render(app, 141, 35).contains("Yesterday")
    });
    key(&mut reopened, KeyCode::End);
    key(&mut reopened, KeyCode::Enter);
    let retry = next(&mut reopened);
    assert_eq!(
        (retry.from, retry.through, retry.start),
        (yesterday, yesterday, 3)
    );
    deliver(&mut reopened, &retry, ArrivalBatch::default());
    wait(&mut reopened, |app| {
        render(app, 141, 35).contains("No more papers for this day")
    });

    let done = render(&reopened, 141, 35);
    assert_eq!(day_spinners(&done), [None, None], "{done}");

    key(&mut reopened, KeyCode::Home);
    key(&mut reopened, KeyCode::Down);
    let screen = render(&reopened, 141, 35);
    let footer_column = |text: &str| {
        screen
            .lines()
            .find_map(|line| {
                let (prefix, _) = line.split_once(text)?;
                Some(prefix.chars().count())
            })
            .expect(&screen)
    };
    assert_eq!(
        footer_column("+  Load up to 6 more"),
        footer_column("✓  No more papers for this day"),
        "{screen}"
    );

    click_label(&mut reopened, 141, 35, "Load up to 6 more");
    let remaining = next(&mut reopened);
    assert_eq!(
        (remaining.from, remaining.through, remaining.start),
        (today, today, 9)
    );
}
