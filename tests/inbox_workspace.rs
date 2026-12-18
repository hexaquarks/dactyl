use std::{
    fs, io,
    net::TcpListener,
    path::Path,
    thread,
    time::{Duration, Instant},
};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use didakt::{
    arxiv::{CoverageCompletion, CoverageRequest, CoverageResult, Search, parse_feed},
    library::Library,
    paper::{Paper, PaperId},
    workspace::{Workspace, inbox::store::InboxStore, research::ResearchStore},
};
use ratatui::{Terminal, backend::TestBackend, buffer::Buffer, layout::Position, style::Modifier};
use time::{Duration as Span, OffsetDateTime};

#[test]
fn sidebar_badge_groups_arrivals_and_early_visit_preserves_unread_papers() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let pdf = profile.path().join("pdf");
    let (width, height) = (110, 28);
    let arrival = edition_fixture_date();
    let store = InboxStore::new(&library);
    let mut workspace = Workspace::with_profile(library.clone(), pdf.clone()).unwrap();

    let empty = render(&workspace, width, height);
    assert!(empty.contains("What's new"), "{empty}");
    assert!(!empty.contains("new edition"), "{empty}");
    drop(workspace);

    write_followed_subjects(&library);
    save_edition_arrival(&store, arrival, "2501.00001");
    save_edition_arrival(&store, arrival + Span::hours(1), "2501.00002");
    workspace = Workspace::with_profile(library.clone(), pdf.clone()).unwrap();
    wait(&mut workspace, |workspace| {
        let sidebar = render(workspace, width, height);
        sidebar.contains("1 new edition") && !sidebar.contains("1 new editions")
    });
    drop(workspace);

    save_edition_arrival(&store, arrival + Span::days(1), "2501.00003");
    workspace = Workspace::with_profile(library.clone(), pdf.clone()).unwrap();
    wait(&mut workspace, |workspace| {
        render(workspace, width, height).contains("2 new editions")
    });
    drop(workspace);

    workspace = Workspace::with_profile(library.clone(), pdf.clone()).unwrap();
    open_inbox(&mut workspace);
    wait(&mut workspace, |workspace| {
        let feed = render(workspace, width, height);
        feed.contains("2 unread") && !feed.contains("new edition")
    });
    drop(workspace);

    let saved = store.load().unwrap();
    assert!(saved.events().values().all(|event| !event.is_read()));

    save_edition_arrival(
        &store,
        arrival + Span::days(1) + Span::hours(1),
        "2501.00004",
    );
    let mut reopened = Workspace::with_profile(library, pdf).unwrap();
    wait(&mut reopened, |workspace| {
        render(workspace, width, height).contains("1 new edition")
    });
}

#[test]
fn arrival_in_the_refresh_snapshot_stays_unseen_after_opening() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let pdf = profile.path().join("pdf");
    let (width, height) = (110, 28);
    let arrival = edition_fixture_date();
    let store = InboxStore::new(&library);
    write_followed_subjects(&library);
    save_edition_arrival(&store, arrival, "2501.00001");

    let mut workspace = Workspace::with_profile(library, pdf).unwrap();
    wait(&mut workspace, |workspace| {
        render(workspace, width, height).contains("1 new edition")
    });

    // Another workspace saves a same-day arrival before this view reloads the store.
    save_edition_arrival(&store, arrival + Span::hours(1), "2501.00002");
    open_inbox(&mut workspace);
    wait(&mut workspace, |workspace| {
        let feed = render(workspace, width, height);
        feed.contains("2 unread") && feed.contains("1 new edition")
    });

    save_edition_arrival(&store, arrival + Span::hours(2), "2501.00003");
    press(&mut workspace, KeyCode::Char('r'), KeyModifiers::NONE);
    wait(&mut workspace, |workspace| {
        let feed = render(workspace, width, height);
        feed.contains("3 unread") && feed.contains("1 new edition")
    });
}

fn edition_fixture_date() -> OffsetDateTime {
    use time::format_description::well_known::Rfc3339;

    OffsetDateTime::parse("2025-01-12T08:00:00Z", &Rfc3339).unwrap()
}

fn save_edition_arrival(store: &InboxStore, observed_at: OffsetDateTime, id: &str) {
    let subject = "astro-ph.GA";
    let mut paper = sample_paper();
    paper.id = PaperId::new(id, paper.id.version().unwrap());
    paper.published_at = Some(observed_at - Span::hours(1));

    store
        .update(|state| {
            state.follow(subject, observed_at - Span::days(1));
            let request = state.refresh_request(subject, observed_at).unwrap();
            let completion = CoverageCompletion {
                request,
                result: CoverageResult::Complete(vec![paper]),
            };
            state.apply(completion, observed_at)
        })
        .unwrap();
}

#[test]
fn arrival_days_are_collapsible_and_publication_stays_on_the_paper_row() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let mut workspace = seeded_arrival_workspace(&library);
    let (width, height) = (78, 19);
    wait(&mut workspace, |workspace| {
        render(workspace, width, height).contains("Recent arrival")
    });

    let initial = render(&workspace, width, height);
    assert!(initial.contains("Jan 13, 2025"), "{initial}");
    assert!(initial.contains("Jan 12, 2025"), "{initial}");
    assert!(initial.contains("1 unread"), "{initial}");
    assert!(initial.contains("2025-01-10"), "{initial}");
    assert!(initial.contains("Fixture Author"), "{initial}");
    assert!(initial.contains("cs.AI"), "{initial}");
    assert!(initial.contains("Cross-listed arrival"), "{initial}");

    press(&mut workspace, KeyCode::Home, KeyModifiers::NONE);
    press(&mut workspace, KeyCode::Enter, KeyModifiers::NONE);
    assert!(!render(&workspace, width, height).contains("Recent arrival"));

    press(&mut workspace, KeyCode::Down, KeyModifiers::NONE);
    press(&mut workspace, KeyCode::Enter, KeyModifiers::NONE);
    assert!(!render(&workspace, width, height).contains("Cross-listed arrival"));

    press(&mut workspace, KeyCode::Enter, KeyModifiers::NONE);
    let opened = render(&workspace, width, height);
    assert_eq!(
        opened.matches("Cross-listed arrival").count(),
        1,
        "{opened}"
    );
    assert!(opened.contains("Authors unavailable"), "{opened}");
    assert!(opened.contains("Date unavailable"), "{opened}");

    press(&mut workspace, KeyCode::Down, KeyModifiers::NONE);
    press(&mut workspace, KeyCode::Left, KeyModifiers::NONE);
    assert!(!render(&workspace, width, height).contains("Cross-listed arrival"));
    press(&mut workspace, KeyCode::Enter, KeyModifiers::NONE);
    assert!(render(&workspace, width, height).contains("▌ • Cross-listed arrival"));
}

#[test]
fn subject_search_and_date_jump_find_deduplicated_cross_listings() {
    let profile = tempfile::tempdir().unwrap();
    let mut workspace = seeded_arrival_workspace(&profile.path().join("library"));
    let (width, height) = (78, 27);
    wait(&mut workspace, |workspace| {
        render(workspace, width, height).contains("Recent arrival")
    });

    let initial = render(&workspace, width, height);
    assert!(initial.contains("f  All updates"), "{initial}");
    assert!(!initial.contains("All updates ▾"), "{initial}");
    assert!(initial.contains("s  All subjects ▾"), "{initial}");

    click_label(&mut workspace, width, height, "All updates");
    let unread = render(&workspace, width, height);
    assert!(unread.contains("f  Unread"), "{unread}");
    assert!(!unread.contains("Unread ▾"), "{unread}");
    press(&mut workspace, KeyCode::Char('f'), KeyModifiers::NONE);

    click_label(&mut workspace, width, height, "All subjects ▾");
    press(&mut workspace, KeyCode::Char('j'), KeyModifiers::NONE);
    let highlighted = render(&workspace, width, height);
    assert!(highlighted.contains("Followed subjects"), "{highlighted}");
    assert!(highlighted.contains("s  All subjects"), "{highlighted}");

    press(&mut workspace, KeyCode::Esc, KeyModifiers::NONE);
    let cancelled = render(&workspace, width, height);
    assert!(!cancelled.contains("Followed subjects"), "{cancelled}");
    assert!(cancelled.contains("Recent arrival"), "{cancelled}");

    press(&mut workspace, KeyCode::Char('s'), KeyModifiers::NONE);
    for character in "machine learning".chars() {
        press(&mut workspace, KeyCode::Char(character), KeyModifiers::NONE);
    }
    press(&mut workspace, KeyCode::Enter, KeyModifiers::NONE);
    let filtered = render(&workspace, width, height);
    assert!(filtered.contains("Cross-listed arrival"), "{filtered}");
    assert!(filtered.contains("cs.LG"), "{filtered}");
    assert!(!filtered.contains("Recent arrival"), "{filtered}");

    press(&mut workspace, KeyCode::Char('s'), KeyModifiers::NONE);
    press(&mut workspace, KeyCode::Home, KeyModifiers::NONE);
    press(&mut workspace, KeyCode::Enter, KeyModifiers::NONE);
    press(&mut workspace, KeyCode::Char('g'), KeyModifiers::NONE);
    let picker = render(&workspace, width, height);
    assert!(picker.contains("Jump to date"), "{picker}");
    assert!(picker.contains("Search by date"), "{picker}");
    for character in "2025-01-12".chars() {
        press(&mut workspace, KeyCode::Char(character), KeyModifiers::NONE);
    }
    press(&mut workspace, KeyCode::Enter, KeyModifiers::NONE);
    let jumped = render(&workspace, width, height);
    assert!(jumped.contains("Cross-listed arrival"), "{jumped}");
    assert_eq!(
        jumped.matches("Cross-listed arrival").count(),
        1,
        "{jumped}"
    );
}

#[test]
fn preview_shortcut_tracks_the_layout_and_leaves_the_paper_unread() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let pdf = profile.path().join("pdf");
    seed(&library);
    fs::create_dir(&pdf).unwrap();
    fs::write(
        pdf.join("2501.01234v3.pdf"),
        include_bytes!("fixtures/graphics-pages.pdf"),
    )
    .unwrap();

    let mut workspace = Workspace::with_profile(library.clone(), pdf).unwrap();
    open_inbox(&mut workspace);
    wait(&mut workspace, |workspace| {
        render(workspace, 72, 24).contains("Galaxies")
    });

    let compact = render(&workspace, 72, 24);
    assert!(compact.contains("p  Preview"), "{compact}");
    assert!(!compact.contains(['▀', '▄']), "{compact}");

    press(&mut workspace, KeyCode::Char('p'), KeyModifiers::NONE);
    wait(&mut workspace, |workspace| {
        let screen = render(workspace, 72, 24);
        screen.contains("Close preview") && screen.contains(['▀', '▄'])
    });
    let dialog = render(&workspace, 72, 24);
    assert!(!dialog.contains("PDF page"), "{dialog}");
    press(&mut workspace, KeyCode::Esc, KeyModifiers::NONE);

    let closed = render(&workspace, 72, 24);
    assert!(!closed.contains(['▀', '▄']), "{closed}");

    wait(&mut workspace, |workspace| {
        render(workspace, 150, 40).contains(['▀', '▄'])
    });
    let wide = render(&workspace, 150, 40);
    assert!(!wide.contains("PDF page"), "{wide}");
    assert!(!wide.contains("p  Preview"), "{wide}");
    assert!(wide.contains("a  Actions"), "{wide}");
    press(&mut workspace, KeyCode::Char('p'), KeyModifiers::NONE);
    let after_key = render(&workspace, 150, 40);
    assert!(after_key.contains(['▀', '▄']), "{after_key}");
    assert!(!after_key.contains("PDF page"), "{after_key}");
    assert!(!after_key.contains("Close preview"), "{after_key}");

    let short = render(&workspace, 150, 16);
    assert!(short.contains("p  Preview"), "{short}");
    click_label(&mut workspace, 150, 16, "p  Preview");
    let dialog = render(&workspace, 150, 16);
    assert!(dialog.contains("Close preview"), "{dialog}");
    press(&mut workspace, KeyCode::Esc, KeyModifiers::NONE);

    let compact_again = render(&workspace, 72, 24);
    assert!(compact_again.contains("▌ • Galaxies"), "{compact_again}");
    press(&mut workspace, KeyCode::Char('p'), KeyModifiers::NONE);
    assert!(render(&workspace, 72, 24).contains("Close preview"));
    assert!(!InboxStore::new(&library).load().unwrap().events()["2501.01234"].is_read());
}

#[test]
fn inbox_opens_the_two_newest_populated_days_and_previews_the_first_paper() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let pdf = profile.path().join("pdf");
    let newest = edition_fixture_date();
    write_followed_subjects(&library);
    save_inbox_batch(&library, newest - Span::days(4), "Older", 3, 1);
    save_inbox_batch(&library, newest - Span::days(2), "Previous", 2, 6);
    save_inbox_batch(&library, newest, "Newest", 1, 6);

    fs::create_dir(&pdf).unwrap();
    fs::write(
        pdf.join("2501.00011v1.pdf"),
        include_bytes!("fixtures/graphics-pages.pdf"),
    )
    .unwrap();

    let mut workspace = Workspace::with_profile(library.clone(), pdf).unwrap();
    open_inbox(&mut workspace);
    let (width, height) = (150, 45);
    wait(&mut workspace, |workspace| {
        render(workspace, width, height).contains(['▀', '▄'])
    });

    let initial = render(&workspace, width, height);
    assert!(initial.contains("▌ • Newest paper 1"), "{initial}");
    for day in ["Newest", "Previous"] {
        for index in 1..=5 {
            assert!(
                initial.contains(&format!("{day} paper {index}")),
                "{initial}"
            );
        }
        assert!(!initial.contains(&format!("{day} paper 6")), "{initial}");
    }
    assert_eq!(initial.matches("Show 1 more").count(), 2, "{initial}");
    assert!(!initial.contains("Older paper"), "{initial}");
    assert!(!initial.contains("PDF page"), "{initial}");
    assert!(
        InboxStore::new(&library)
            .load()
            .unwrap()
            .events()
            .values()
            .all(|event| !event.is_read())
    );

    // Scroll with the keyboard through the first day's action to the next paper.
    let (width, height) = (46, 19);
    render(&workspace, width, height);
    for _ in 0..7 {
        press(&mut workspace, KeyCode::Down, KeyModifiers::NONE);
        render(&workspace, width, height);
    }
    let compact = render(&workspace, width, height);
    assert!(compact.contains("▌ • Previous paper 1"), "{compact}");
    assert!(!compact.contains("Newest paper 1"), "{compact}");

    press(&mut workspace, KeyCode::Left, KeyModifiers::NONE);
    let collapsed = render(&workspace, 150, 45);
    assert!(collapsed.contains("Newest paper 1"), "{collapsed}");
    assert!(!collapsed.contains("Previous paper"), "{collapsed}");
    assert!(!collapsed.contains("Older paper"), "{collapsed}");
}

#[test]
fn first_visit_uses_papers_that_arrived_while_the_inbox_was_closed() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let newest = edition_fixture_date();
    save_inbox_batch(&library, newest - Span::days(2), "Oldest", 3, 1);
    save_inbox_batch(&library, newest, "Previous", 2, 1);
    fs::write(
        library.join("workspace/discover-favorites.json"),
        r#"["astro-ph.GA","cs.AI"]"#,
    )
    .unwrap();
    InboxStore::new(&library)
        .update(|state| state.follow("cs.AI", newest))
        .unwrap();

    let mut workspace = Workspace::with_profile(library, profile.path().join("pdf")).unwrap();
    let request = next_request(&mut workspace);
    assert_eq!(request.subject(), "cs.AI");
    let mut paper = sample_paper();
    paper.title = "Latest background arrival".into();
    paper.categories = vec!["cs.AI".into()];
    paper.published_at = Some(OffsetDateTime::now_utc() - Span::hours(1));
    assert!(workspace.finish_inbox_coverage(CoverageCompletion {
        request,
        result: CoverageResult::Complete(vec![paper]),
    }));
    wait(&mut workspace, |workspace| {
        render(workspace, 125, 32).contains("3 new editions")
    });

    open_inbox(&mut workspace);
    let opened = render(&workspace, 125, 32);
    assert!(opened.contains("▌ • Latest background arrival"), "{opened}");
    assert!(opened.contains("Previous paper 1"), "{opened}");
    assert!(!opened.contains("Oldest paper 1"), "{opened}");
}

#[test]
fn empty_inbox_selects_first_arrival_when_background_results_land() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let pdf = profile.path().join("pdf");
    write_followed_subjects(&library);
    let now = OffsetDateTime::now_utc();
    save_inbox_batch(&library, now - Span::days(1), "Yesterday", 2, 0);

    let paper = sample_paper();
    let mut workspace = Workspace::with_profile(library, pdf.clone()).unwrap();
    open_inbox(&mut workspace);
    let (width, height) = (150, 40);
    wait(&mut workspace, |workspace| {
        render(workspace, width, height).contains("No papers yet")
    });
    let empty = render(&workspace, width, height);
    assert!(empty.contains("No paper selected"), "{empty}");

    fs::create_dir(&pdf).unwrap();
    fs::write(
        pdf.join("2501.01234v3.pdf"),
        include_bytes!("fixtures/graphics-pages.pdf"),
    )
    .unwrap();
    let request = next_request(&mut workspace);
    assert!(workspace.finish_inbox_coverage(CoverageCompletion {
        request,
        result: CoverageResult::Complete(vec![paper]),
    }));
    wait(&mut workspace, |workspace| {
        let screen = render(workspace, width, height);
        screen.contains("▌ • Galaxies") && screen.contains(['▀', '▄'])
    });
}

#[test]
fn yesterday_selection_and_collapse_survive_a_later_today_arrival() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let now = OffsetDateTime::now_utc();
    write_followed_subjects(&library);
    save_inbox_batch(&library, now - Span::days(1), "Yesterday", 2, 2);

    let store = InboxStore::new(&library);
    let mut workspace = Workspace::with_profile(library, profile.path().join("pdf")).unwrap();
    open_inbox(&mut workspace);
    let (width, height) = (150, 40);
    wait(&mut workspace, |workspace| {
        render(workspace, width, height).contains("▌ • Yesterday paper 1")
    });
    let initial = render(&workspace, width, height);
    assert!(initial.contains("Yesterday paper 2"), "{initial}");
    assert!(!initial.contains("Show 1 more"), "{initial}");

    press(&mut workspace, KeyCode::Down, KeyModifiers::NONE);
    let selected = render(&workspace, width, height);
    assert!(selected.contains("▌ • Yesterday paper 2"), "{selected}");

    let request = next_request(&mut workspace);
    assert!(workspace.finish_inbox_coverage(CoverageCompletion {
        request,
        result: CoverageResult::Complete(vec![sample_paper()]),
    }));
    wait(&mut workspace, |workspace| {
        render(workspace, width, height).contains("Galaxies")
    });
    let refreshed = render(&workspace, width, height);
    assert!(refreshed.contains("▌ • Yesterday paper 2"), "{refreshed}");

    let earlier_checkpoint = store.load().unwrap().checkpoint("astro-ph.GA");
    press(&mut workspace, KeyCode::Left, KeyModifiers::NONE);
    press(&mut workspace, KeyCode::Char('r'), KeyModifiers::NONE);
    let request = next_request(&mut workspace);
    assert!(workspace.finish_inbox_coverage(CoverageCompletion {
        request,
        result: CoverageResult::Complete(Vec::new()),
    }));
    wait(&mut workspace, |workspace| {
        store.load().unwrap().checkpoint("astro-ph.GA") > earlier_checkpoint
            && !render(workspace, width, height).contains("Checking")
    });
    let collapsed = render(&workspace, width, height);
    assert!(collapsed.contains("▌▶"), "{collapsed}");
    assert!(!collapsed.contains("Yesterday paper"), "{collapsed}");
    assert!(collapsed.contains("Galaxies"), "{collapsed}");
}

#[test]
fn inbox_reveals_five_papers_then_loads_the_next_ten_in_place() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let pdf = profile.path().join("pdf");
    seed_long_inbox(&library);

    let mut workspace = Workspace::with_profile(library, pdf).unwrap();
    open_inbox(&mut workspace);
    let (width, height) = (80, 48);
    wait(&mut workspace, |workspace| {
        render(workspace, width, height).contains("Inbox fixture 05")
    });

    let initial = render(&workspace, width, height);
    let last_paper = initial
        .lines()
        .position(|line| line.contains("Inbox fixture 05"))
        .unwrap();
    let expand = initial
        .lines()
        .position(|line| line.contains("Show 10 more"))
        .unwrap();
    assert_eq!(expand, last_paper + 2, "{initial}");
    assert!(!initial.contains("Inbox fixture 06"), "{initial}");

    click_label(&mut workspace, width, height, "Show 10 more");
    let expanded = render(&workspace, width, height);
    assert!(expanded.contains("▌ • Inbox fixture 06"), "{expanded}");
    assert!(expanded.contains("Inbox fixture 15"), "{expanded}");
    assert!(expanded.contains("Show 1 more"), "{expanded}");
    assert!(!expanded.contains("Inbox fixture 16"), "{expanded}");

    press(&mut workspace, KeyCode::Char('+'), KeyModifiers::SHIFT);
    let complete = render(&workspace, width, height);
    assert!(complete.contains("▌ • Inbox fixture 16"), "{complete}");
    assert!(!complete.contains("Show 1 more"), "{complete}");
}

#[test]
fn selected_inbox_paper_has_a_bold_title_and_regular_metadata() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    seed(&library);

    let mut workspace = Workspace::with_profile(library, profile.path().join("pdf")).unwrap();
    open_inbox(&mut workspace);
    wait(&mut workspace, |workspace| {
        render(workspace, 58, 18).contains("• Galaxies")
    });

    let mut terminal = Terminal::new(TestBackend::new(58, 18)).unwrap();
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    let buffer = terminal.backend().buffer();

    let title = find_label(buffer, "Galaxies & their neighbors");
    assert!(buffer[title].modifier.contains(Modifier::BOLD));

    let author = find_label(buffer, "Ana Example");
    for column in author.x..buffer.area.right() {
        let cell = &buffer[(column, author.y)];
        if !cell.symbol().trim().is_empty() {
            assert!(!cell.modifier.contains(Modifier::BOLD), "{cell:?}");
        }
    }
}

#[test]
fn inbox_open_uses_enter_when_the_footer_has_room() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    seed_long_inbox(&library);

    let mut workspace = Workspace::with_profile(library, profile.path().join("pdf")).unwrap();
    open_inbox(&mut workspace);
    wait(&mut workspace, |workspace| {
        render(workspace, 141, 35).contains("Inbox fixture 01")
    });

    let wide = render(&workspace, 141, 35);
    assert!(wide.contains("Enter  Open"), "{wide}");

    let narrow = render(&workspace, 46, 19);
    assert!(narrow.contains("↵  Open"), "{narrow}");
}

#[test]
fn inbox_expands_the_focused_show_more_row_with_enter() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    seed_long_inbox(&library);

    let mut workspace = Workspace::with_profile(library, profile.path().join("pdf")).unwrap();
    open_inbox(&mut workspace);
    let (width, height) = (46, 19);
    wait(&mut workspace, |workspace| {
        render(workspace, width, height).contains("▌ • Inbox fixture 01")
    });

    for _ in 0..5 {
        press(&mut workspace, KeyCode::Down, KeyModifiers::NONE);
    }
    let focused = render(&workspace, width, height);
    assert!(
        focused
            .lines()
            .any(|line| line.contains('▌') && line.contains("Show 10 more")),
        "{focused}"
    );
    assert!(!focused.contains("Mark read"), "{focused}");
    assert!(
        focused
            .lines()
            .any(|line| line.contains("↵") && line.contains("Show 10 more")),
        "{focused}"
    );

    press(&mut workspace, KeyCode::Down, KeyModifiers::NONE);
    let end = render(&workspace, width, height);
    assert!(
        end.lines()
            .any(|line| line.contains('▌') && line.contains("Show 10 more")),
        "{end}"
    );

    press(&mut workspace, KeyCode::Up, KeyModifiers::NONE);
    let previous = render(&workspace, width, height);
    assert!(previous.contains("▌ • Inbox fixture 05"), "{previous}");

    press(&mut workspace, KeyCode::Char('j'), KeyModifiers::NONE);
    press(&mut workspace, KeyCode::Enter, KeyModifiers::NONE);
    let expanded = render(&workspace, width, height);
    assert!(expanded.contains("▌ • Inbox fixture 06"), "{expanded}");
    let actions = expanded
        .lines()
        .filter(|line| line.contains("Actions"))
        .collect::<Vec<_>>();
    assert_eq!(actions.len(), 1, "{expanded}");
    assert!(
        actions[0].contains("Open") && actions[0].contains("a Actions"),
        "{expanded}"
    );
    assert!(expanded.contains("p Preview"), "{expanded}");
    assert!(!end.contains("Actions"), "{end}");
}

#[test]
fn refresh_keeps_action_focus_without_revealing_extra_papers() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let publication_day = seed_long_inbox(&library);

    let mut workspace = Workspace::with_profile(library, profile.path().join("pdf")).unwrap();
    open_inbox(&mut workspace);
    let (width, height) = (80, 40);
    wait(&mut workspace, |workspace| {
        render(workspace, width, height).contains("Inbox fixture 01")
    });
    press(&mut workspace, KeyCode::End, KeyModifiers::NONE);
    let focused = render(&workspace, width, height);
    assert!(
        focused
            .lines()
            .any(|line| line.contains('▌') && line.contains("Show 10 more")),
        "{focused}"
    );

    press(&mut workspace, KeyCode::Char('r'), KeyModifiers::NONE);
    let request = next_request(&mut workspace);
    let mut arrival = sample_paper();
    arrival.id = PaperId::new("2501.99999", 1.try_into().unwrap());
    arrival.title = "New first paper".into();
    arrival.published_at = Some(publication_day);
    assert!(workspace.finish_inbox_coverage(CoverageCompletion {
        request,
        result: CoverageResult::Complete(vec![arrival]),
    }));
    wait(&mut workspace, |workspace| {
        render(workspace, width, height).contains("New first paper")
    });

    press(&mut workspace, KeyCode::PageDown, KeyModifiers::NONE);
    let refreshed = render(&workspace, width, height);
    assert!(!refreshed.contains("Inbox fixture 05"), "{refreshed}");
    assert!(
        refreshed
            .lines()
            .any(|line| line.contains('▌') && line.contains("Show 10 more")),
        "{refreshed}"
    );
}

#[test]
fn refresh_keeps_a_detached_viewport_when_a_new_paper_pushes_its_anchor_past_five() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let pdf = profile.path().join("pdf");
    let publication_day = seed_long_inbox(&library);

    let mut workspace = Workspace::with_profile(library, pdf).unwrap();
    open_inbox(&mut workspace);
    let (width, height) = (62, 7);
    wait(&mut workspace, |workspace| {
        render(workspace, width, height).contains("▌ • Inbox fixture 01")
    });

    for _ in 0..8 {
        let short = render(&workspace, width, height);
        if short.contains("Inbox fixture 05") && short.contains("Show 10 more") {
            break;
        }

        let visible_paper = (1..=5)
            .map(|index| format!("Inbox fixture {index:02}"))
            .find(|title| short.contains(title.as_str()))
            .unwrap();
        mouse_at_label(
            &mut workspace,
            width,
            height,
            &visible_paper,
            MouseEventKind::ScrollDown,
        );
    }

    let detached = render(&workspace, width, height);
    assert!(detached.contains("Inbox fixture 05"), "{detached}");
    assert!(!detached.contains("Inbox fixture 01"), "{detached}");

    press(&mut workspace, KeyCode::Char('r'), KeyModifiers::NONE);
    let request = next_request(&mut workspace);
    let mut arrival = sample_paper();
    arrival.id = PaperId::new("2501.99999", 1.try_into().unwrap());
    arrival.title = "New first paper".into();
    arrival.published_at = Some(publication_day);
    assert!(workspace.finish_inbox_coverage(CoverageCompletion {
        request,
        result: CoverageResult::Complete(vec![arrival]),
    }));
    wait(&mut workspace, |workspace| {
        render(workspace, width, height).contains("✓ Checked")
    });

    let refreshed = render(&workspace, width, height);
    assert!(refreshed.contains("Inbox fixture 05"), "{refreshed}");
    assert!(!refreshed.contains("Inbox fixture 01"), "{refreshed}");
    press(&mut workspace, KeyCode::Down, KeyModifiers::NONE);
    let revealed = render(&workspace, width, height);
    assert!(revealed.contains("▌ • Inbox fixture 02"), "{revealed}");
}

#[test]
fn inbox_wheel_keeps_an_offscreen_selection_and_clicks_the_visible_paper() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let pdf = profile.path().join("pdf");
    seed_long_inbox(&library);
    let store = InboxStore::new(&library);

    let mut workspace = Workspace::with_profile(library, pdf.clone()).unwrap();
    open_inbox(&mut workspace);
    let (width, height) = (62, 13);
    wait(&mut workspace, |workspace| {
        render(workspace, width, height).contains("▌ • Inbox fixture 01")
    });

    press(&mut workspace, KeyCode::Char('+'), KeyModifiers::NONE);
    press(&mut workspace, KeyCode::Char('+'), KeyModifiers::NONE);
    press(&mut workspace, KeyCode::Home, KeyModifiers::NONE);
    render(&workspace, width, height);

    let point = mouse_at_label(
        &mut workspace,
        width,
        height,
        "Inbox fixture 01",
        MouseEventKind::ScrollDown,
    );
    let moved = render(&workspace, width, height);
    assert!(!moved.contains("▌ • Inbox fixture 02"), "{moved}");

    press(&mut workspace, KeyCode::End, KeyModifiers::NONE);
    let end = render(&workspace, width, height);
    assert!(end.contains("▌ • Inbox fixture 16"), "{end}");
    let screen = ratatui::layout::Rect::new(0, 0, width, height);
    let scroll = |workspace: &mut Workspace, kind| {
        for _ in 0..60 {
            assert!(workspace.handle_mouse(
                MouseEvent {
                    kind,
                    column: point.x,
                    row: point.y,
                    modifiers: KeyModifiers::NONE,
                },
                screen,
            ));
        }
    };
    scroll(&mut workspace, MouseEventKind::ScrollUp);
    let top = render(&workspace, width, height);
    assert!(top.contains("Inbox fixture 01"), "{top}");
    assert!(!top.contains("Inbox fixture 16"), "{top}");

    press(&mut workspace, KeyCode::Char('m'), KeyModifiers::NONE);
    wait(&mut workspace, |_| {
        store.load().unwrap().events()["2501.00016"].is_read()
    });
    press(&mut workspace, KeyCode::Char('k'), KeyModifiers::NONE);
    let revealed = render(&workspace, width, height);
    assert!(revealed.contains("▌ • Inbox fixture 15"), "{revealed}");

    scroll(&mut workspace, MouseEventKind::ScrollDown);
    click_label(&mut workspace, width, height, "Inbox fixture 16");
    wait(&mut workspace, |workspace| {
        render(workspace, width, height).contains("▌   Inbox fixture 16")
    });
    assert!(!pdf.exists());
}

#[test]
fn inbox_keeps_a_selected_paper_through_refresh_and_toggles_read_independently() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let pdf = profile.path().join("pdf");
    seed(&library);

    let mut workspace = Workspace::with_profile(library.clone(), pdf.clone()).unwrap();
    open_inbox(&mut workspace);

    wait(&mut workspace, |workspace| {
        render(workspace, 80, 24).contains("Galaxies")
    });
    let initial = render(&workspace, 80, 24);
    assert!(initial.contains("What's new"), "{initial}");
    assert!(initial.contains("• Galaxies"), "{initial}");
    assert!(initial.contains("astro.GA"), "{initial}");

    press(&mut workspace, KeyCode::Char('r'), KeyModifiers::NONE);
    let request = next_request(&mut workspace);
    let mut arrival = sample_paper();
    arrival.id = PaperId::new("2501.99999", 1.try_into().unwrap());
    arrival.title = "Nearby transient".into();
    arrival.published_at = Some(OffsetDateTime::now_utc() - Span::minutes(10));
    let pdf_requests = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    pdf_requests.set_nonblocking(true).unwrap();
    arrival.pdf_url = format!(
        "http://{}/pdf/{}",
        pdf_requests.local_addr().unwrap(),
        arrival.id
    );

    assert!(workspace.finish_inbox_coverage(CoverageCompletion {
        request,
        result: CoverageResult::Complete(vec![arrival]),
    }));
    wait(&mut workspace, |workspace| {
        render(workspace, 160, 44).contains("Nearby transient")
    });

    press(&mut workspace, KeyCode::Char('m'), KeyModifiers::NONE);
    wait(&mut workspace, |workspace| {
        render(workspace, 55, 13).contains("▌   Galaxies")
    });
    let state = InboxStore::new(&library).load().unwrap();
    assert!(state.events()["2501.01234"].is_read());

    let short = render(&workspace, 36, 7);
    assert!(short.contains("Galaxies"), "{short}");
    click_label(&mut workspace, 78, 24, "Nearby transient");
    assert!(render(&workspace, 78, 24).contains("▌ • Nearby transient"));
    assert_no_pdf_requests(&mut workspace, &pdf_requests);
    assert!(!pdf.exists());
}

#[test]
fn opening_leaves_the_paper_unread_until_an_explicit_mark() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let pdf = profile.path().join("pdf");
    seed(&library);

    let mut workspace = Workspace::with_profile(library.clone(), pdf.clone()).unwrap();
    open_inbox(&mut workspace);
    wait(&mut workspace, |workspace| {
        render(workspace, 80, 24).contains("Galaxies")
    });
    press(&mut workspace, KeyCode::Char('f'), KeyModifiers::NONE);
    press(&mut workspace, KeyCode::Enter, KeyModifiers::NONE);
    wait(&mut workspace, |workspace| {
        render(workspace, 80, 24).contains("Retry")
    });

    let store = InboxStore::new(&library);
    assert!(!store.load().unwrap().events()["2501.01234"].is_read());
    press(&mut workspace, KeyCode::Esc, KeyModifiers::NONE);
    assert!(render(&workspace, 80, 24).contains("• Galaxies"));

    fs::create_dir_all(&pdf).unwrap();
    fs::write(
        pdf.join("2501.01234v3.pdf"),
        include_bytes!("fixtures/graphics-pages.pdf"),
    )
    .unwrap();
    press(&mut workspace, KeyCode::Enter, KeyModifiers::NONE);
    wait(&mut workspace, |workspace| {
        workspace.active_document().is_some()
    });
    assert!(!store.load().unwrap().events()["2501.01234"].is_read());

    press(&mut workspace, KeyCode::Esc, KeyModifiers::NONE);
    press(&mut workspace, KeyCode::Char('m'), KeyModifiers::NONE);
    wait(&mut workspace, |workspace| {
        render(workspace, 80, 24).contains("Marked read")
    });
    assert!(store.load().unwrap().events()["2501.01234"].is_read());
    let filtered = render(&workspace, 80, 24);
    assert!(filtered.contains("Marked read"), "{filtered}");
    assert!(!filtered.contains("Galaxies"), "{filtered}");

    click_label(&mut workspace, 80, 24, "Show all");
    assert!(render(&workspace, 80, 24).contains("▌   Galaxies"));
}

#[test]
fn opening_an_observed_announcement_leaves_it_unread_when_search_confirms_it() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let pdf = profile.path().join("pdf");
    write_followed_subjects(&library);
    fs::create_dir_all(&pdf).unwrap();
    fs::write(
        pdf.join("2501.01234v3.pdf"),
        include_bytes!("fixtures/graphics-pages.pdf"),
    )
    .unwrap();
    let store = InboxStore::new(&library);
    let followed_at = OffsetDateTime::now_utc() - Span::days(1);
    store
        .update(|state| state.follow("astro-ph.GA", followed_at))
        .unwrap();

    let mut workspace = Workspace::with_profile(library, pdf).unwrap();
    open_inbox(&mut workspace);
    let request = next_request(&mut workspace);
    let mut paper = sample_paper();
    paper.published_at = None;
    assert!(workspace.finish_inbox_coverage(CoverageCompletion {
        request,
        result: CoverageResult::Announcements(vec![paper.clone()]),
    }));
    wait(&mut workspace, |workspace| {
        render(workspace, 80, 24).contains("▌   Galaxies")
    });

    press(&mut workspace, KeyCode::Enter, KeyModifiers::NONE);
    wait(&mut workspace, |workspace| {
        workspace.active_document().is_some()
    });
    assert!(!matches!(
        store.load().unwrap().events()["2501.01234"].read_state,
        didakt::workspace::inbox::ReadState::Read
    ));

    press(&mut workspace, KeyCode::Esc, KeyModifiers::NONE);
    press(&mut workspace, KeyCode::Char('r'), KeyModifiers::NONE);
    let request = next_request(&mut workspace);
    paper.published_at = Some(followed_at + Span::minutes(1));
    assert!(workspace.finish_inbox_coverage(CoverageCompletion {
        request,
        result: CoverageResult::Complete(vec![paper]),
    }));
    wait(&mut workspace, |_| {
        store.load().unwrap().checkpoint("astro-ph.GA").is_some()
    });
    assert!(!store.load().unwrap().events()["2501.01234"].is_read());
}

#[test]
fn browse_current_papers_opens_the_followed_scope_and_back_restores_inbox_filter() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let pdf = profile.path().join("pdf");
    seed(&library);
    let mut workspace = Workspace::with_profile(library, pdf).unwrap();
    open_inbox(&mut workspace);
    wait(&mut workspace, |workspace| {
        render(workspace, 100, 24).contains("• Galaxies")
    });
    press(&mut workspace, KeyCode::Char('f'), KeyModifiers::NONE);

    click_label(&mut workspace, 100, 24, "Details");
    // Details can show the background edition check until its reply is polled.
    wait(&mut workspace, |workspace| {
        render(workspace, 100, 24).contains("Browse current papers")
    });
    click_label(&mut workspace, 100, 24, "Browse current papers");
    let browse = render(&workspace, 100, 24);
    assert!(browse.contains("Astrophysics of Galaxies"), "{browse}");
    let update = workspace.take_discovery_update().unwrap();
    let query = update.query.unwrap();
    assert_eq!(
        Search::new(&query).unwrap().parameters()[0],
        ("search_query", "cat:astro-ph.GA".to_owned())
    );

    press(&mut workspace, KeyCode::Esc, KeyModifiers::NONE);
    let returned = render(&workspace, 55, 13);
    assert!(returned.contains("f  Unread"), "{returned}");
    assert!(returned.contains("▌ • Galaxies"), "{returned}");
}

#[test]
fn refreshing_inbox_does_not_require_the_favorites_writer_lock() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let pdf = profile.path().join("pdf");
    seed(&library);
    let store = InboxStore::new(&library);
    let previous = store.load().unwrap().checkpoint("astro-ph.GA");

    let writer_lock = fs::File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(library.join("workspace/discover-favorites.lock"))
        .unwrap();
    writer_lock.try_lock().unwrap();

    let mut workspace = Workspace::with_profile(library, pdf).unwrap();
    open_inbox(&mut workspace);
    press(&mut workspace, KeyCode::Char('r'), KeyModifiers::NONE);
    let request = next_request(&mut workspace);
    assert_eq!(request.subject(), "astro-ph.GA");
    assert!(workspace.finish_inbox_coverage(CoverageCompletion {
        request,
        result: CoverageResult::Complete(Vec::new()),
    }));
    wait(&mut workspace, |workspace| {
        let screen = render(workspace, 80, 24);
        !screen.contains("Checking")
            && !screen.contains("Inbox storage")
            && store.load().unwrap().checkpoint("astro-ph.GA") > previous
    });
    writer_lock.unlock().unwrap();
}

#[test]
fn a_held_inbox_write_lock_reports_a_recoverable_refresh_error() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let pdf = profile.path().join("pdf");
    seed(&library);

    let mut workspace = Workspace::with_profile(library.clone(), pdf).unwrap();
    open_inbox(&mut workspace);
    wait(&mut workspace, |workspace| {
        render(workspace, 80, 24).contains("• Galaxies")
    });

    let inbox_lock = fs::File::options()
        .write(true)
        .open(library.join("workspace/inbox.lock"))
        .unwrap();
    inbox_lock.lock().unwrap();
    press(&mut workspace, KeyCode::Char('r'), KeyModifiers::NONE);
    wait(&mut workspace, |workspace| {
        render(workspace, 80, 24).contains("Inbox storage")
    });
    assert!(render(&workspace, 80, 24).contains("• Galaxies"));
    assert!(workspace.take_inbox_request().is_none());
    inbox_lock.unlock().unwrap();

    press(&mut workspace, KeyCode::Char('r'), KeyModifiers::NONE);
    assert_eq!(next_request(&mut workspace).subject(), "astro-ph.GA");
}

#[test]
fn another_subjects_success_does_not_clear_a_coverage_write_failure() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let pdf = profile.path().join("pdf");
    seed(&library);
    fs::write(
        library.join("workspace/discover-favorites.json"),
        r#"["astro-ph.GA","cs.AI"]"#,
    )
    .unwrap();
    let store = InboxStore::new(&library);
    let previous = store.load().unwrap().checkpoint("astro-ph.GA");
    let mut workspace = Workspace::with_profile(library.clone(), pdf).unwrap();
    open_inbox(&mut workspace);
    press(&mut workspace, KeyCode::Char('r'), KeyModifiers::NONE);
    let mut requests = [next_request(&mut workspace), next_request(&mut workspace)];
    requests.sort_by(|left, right| left.subject().cmp(right.subject()));
    let [held, other] = requests;

    let lock = fs::File::options()
        .write(true)
        .open(library.join("workspace/inbox.lock"))
        .unwrap();
    lock.lock().unwrap();
    assert!(workspace.finish_inbox_coverage(CoverageCompletion {
        request: held,
        result: CoverageResult::Complete(Vec::new()),
    }));
    wait(&mut workspace, |workspace| {
        let screen = render(workspace, 160, 44);
        screen.contains("Check failed for astro-ph.GA") && screen.contains("Inbox is busy")
    });
    lock.unlock().unwrap();
    assert!(workspace.finish_inbox_coverage(CoverageCompletion {
        request: other,
        result: CoverageResult::Complete(Vec::new()),
    }));
    wait(&mut workspace, |workspace| {
        !render(workspace, 160, 44).contains("Checking")
    });

    let persisted = store.load().unwrap();
    assert_eq!(persisted.checkpoint("astro-ph.GA"), previous);
    assert!(persisted.checkpoint("cs.AI").is_some());
    let after = render(&workspace, 160, 44);
    assert!(after.contains("Check failed for astro-ph.GA"), "{after}");
    assert!(after.contains("Inbox is busy"), "{after}");

    press(&mut workspace, KeyCode::Char('r'), KeyModifiers::NONE);
    let partial = next_request(&mut workspace);
    assert_eq!(partial.subject(), "astro-ph.GA");
    let other = next_request(&mut workspace);
    assert!(workspace.finish_inbox_coverage(CoverageCompletion {
        request: partial,
        result: CoverageResult::Announcements(Vec::new()),
    }));
    assert!(workspace.finish_inbox_coverage(CoverageCompletion {
        request: other,
        result: CoverageResult::Complete(Vec::new()),
    }));
    wait(&mut workspace, |workspace| {
        let screen = render(workspace, 160, 44);
        screen.contains("Limited coverage / Check failed") && !screen.contains("Checking")
    });
    inspect_status(&mut workspace, 160, 44, "Inbox is busy");
    inspect_status(&mut workspace, 160, 44, "Limited coverage for astro-ph.GA");
    press(&mut workspace, KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(store.load().unwrap().checkpoint("astro-ph.GA"), previous);

    press(&mut workspace, KeyCode::Char('r'), KeyModifiers::NONE);
    let retry = next_request(&mut workspace);
    assert_eq!(retry.subject(), "astro-ph.GA");
    assert!(workspace.finish_inbox_coverage(CoverageCompletion {
        request: retry,
        result: CoverageResult::Complete(Vec::new()),
    }));
    wait(&mut workspace, |workspace| {
        store.load().unwrap().checkpoint("astro-ph.GA") > previous
            && !render(workspace, 160, 44).contains("Limited coverage / Check failed")
    });
}

#[test]
fn a_replacement_follow_does_not_inherit_the_previous_write_failure() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let pdf = profile.path().join("pdf");
    seed(&library);

    let mut workspace = Workspace::with_profile(library.clone(), pdf).unwrap();
    open_inbox(&mut workspace);
    press(&mut workspace, KeyCode::Char('r'), KeyModifiers::NONE);
    let first = next_request(&mut workspace);

    let settings = library.join("workspace");
    let lock = fs::File::options()
        .write(true)
        .open(settings.join("inbox.lock"))
        .unwrap();
    lock.lock().unwrap();
    assert!(workspace.finish_inbox_coverage(CoverageCompletion {
        request: first,
        result: CoverageResult::Complete(Vec::new()),
    }));
    wait(&mut workspace, |workspace| {
        render(workspace, 160, 44).contains("Could not save coverage")
    });

    // A second session can unfollow and refollow between reads of Favorites.
    let replacement = serde_json::json!({
        "astro-ph.GA": {
            "id": uuid::Uuid::new_v4(),
            "at": OffsetDateTime::now_utc(),
        },
    });
    let file = tempfile::NamedTempFile::new_in(&settings).unwrap();
    serde_json::to_writer(file.as_file(), &replacement).unwrap();
    file.persist(settings.join("discover-favorites.json"))
        .unwrap();
    lock.unlock().unwrap();

    press(&mut workspace, KeyCode::Char('r'), KeyModifiers::NONE);
    let retry = next_request(&mut workspace);
    assert_eq!(retry.subject(), "astro-ph.GA");
    assert!(workspace.finish_inbox_coverage(CoverageCompletion {
        request: retry,
        result: CoverageResult::Announcements(Vec::new()),
    }));
    wait(&mut workspace, |workspace| {
        render(workspace, 160, 44).contains("Limited coverage for astro-ph.GA")
    });

    let screen = render(&workspace, 160, 44);
    assert!(
        screen.contains("Limited coverage for astro-ph.GA"),
        "{screen}"
    );
    inspect_status(&mut workspace, 160, 44, "Waiting for first check");
    assert!(!screen.contains("Could not save coverage"), "{screen}");
    assert!(!screen.contains("✓ Checked"), "{screen}");
    assert_eq!(
        InboxStore::new(&library)
            .load()
            .unwrap()
            .checkpoint("astro-ph.GA"),
        None
    );
}

#[test]
fn inbox_actions_save_or_queue_exact_editions_without_reading_or_fetching_them() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let pdf = profile.path().join("pdf");
    seed(&library);

    let mut workspace = Workspace::with_profile(library.clone(), pdf.clone()).unwrap();
    open_inbox(&mut workspace);
    press(&mut workspace, KeyCode::Char('r'), KeyModifiers::NONE);
    let request = next_request(&mut workspace);

    let original = sample_paper();
    let mut queued = original.clone();
    queued.id = PaperId::new("2501.99999", 2.try_into().unwrap());
    queued.title = "Nearby transient".into();
    queued.published_at = Some(OffsetDateTime::now_utc() - Span::minutes(10));
    let pdf_requests = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    pdf_requests.set_nonblocking(true).unwrap();
    queued.pdf_url = format!("http://{}/pdf", pdf_requests.local_addr().unwrap());
    assert!(workspace.finish_inbox_coverage(CoverageCompletion {
        request,
        result: CoverageResult::Complete(vec![queued.clone()]),
    }));
    wait(&mut workspace, |workspace| {
        render(workspace, 100, 24).contains(&queued.title)
    });

    click_label(&mut workspace, 100, 24, "Galaxies & their neighbors");
    click_label(&mut workspace, 100, 24, "a  Actions");
    click_label(&mut workspace, 100, 24, "Bookmark");
    wait(&mut workspace, |workspace| {
        Library::new(library.clone())
            .load()
            .unwrap()
            .position(&original.id)
            .is_some()
            && render(workspace, 100, 24).contains("Saved")
    });

    click_label(&mut workspace, 100, 24, &queued.title);
    press(&mut workspace, KeyCode::Char('a'), KeyModifiers::NONE);
    click_label(&mut workspace, 100, 24, "Bookmark & queue");
    wait(&mut workspace, |workspace| {
        render(workspace, 100, 24).contains("o Open queue")
    });

    let feedback = render(&workspace, 100, 24);
    let lines: Vec<_> = feedback.lines().collect();
    let notice = lines
        .iter()
        .position(|line| line.contains("o Open queue"))
        .unwrap();

    assert!(lines[notice].contains("Actions"), "{feedback}");
    assert!(lines[notice - 1].contains("────"), "{feedback}");
    assert!(!feedback.contains("Added to reading queue"), "{feedback}");

    press(&mut workspace, KeyCode::Char('p'), KeyModifiers::NONE);
    let preview = render(&workspace, 55, 20);
    assert!(
        preview
            .lines()
            .any(|row| row.contains("Close preview") && row.contains("o  Open queue")),
        "{preview}"
    );
    click_label(&mut workspace, 55, 20, "Open queue");
    wait(&mut workspace, |workspace| {
        render(workspace, 55, 20).contains("Up next")
    });

    assert_no_pdf_requests(&mut workspace, &pdf_requests);
    assert!(!pdf.exists());

    drop(workspace);
    let saved = Library::new(library.clone()).load().unwrap();
    assert!(saved.position(&original.id).is_some());
    assert!(saved.position(&queued.id).is_some());
    let queue = ResearchStore::new(library.clone()).load_queue().unwrap();
    assert_eq!(queue.up_next().len(), 1);
    assert_eq!(queue.up_next()[0].id, queued.id);
    assert!(queue.reading().is_empty());

    let state = InboxStore::new(&library).load().unwrap();
    assert_eq!(state.events().len(), 2);
    assert!(state.events().values().all(|event| !event.is_read()));
}

#[test]
fn compact_offline_inbox_keeps_filter_rows_and_separates_footer_actions() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    seed(&library);

    let mut workspace = Workspace::with_profile(library, profile.path().join("pdf")).unwrap();
    open_inbox(&mut workspace);
    wait(&mut workspace, |workspace| {
        render(workspace, 64, 19).contains("• Galaxies")
    });

    press(&mut workspace, KeyCode::Char('r'), KeyModifiers::NONE);
    let request = next_request(&mut workspace);
    workspace.finish_inbox_coverage(CoverageCompletion {
        request,
        result: CoverageResult::Offline("Connection refused".into()),
    });

    let screen = render(&workspace, 64, 19);
    let mut rows = screen.lines();
    rows.find(|row| row.contains("All updates"))
        .expect("updates filter");
    let navigation = rows.next().expect("navigation row");
    assert!(navigation.contains("All subjects"), "{screen}");
    assert!(navigation.contains("Jump to date"), "{screen}");

    let warning = rows.next().expect("offline warning");
    assert!(warning.contains("Offline for astro-ph.GA"), "{screen}");
    assert!(rows.any(|row| row.contains("• Galaxies")), "{screen}");

    let compact = render(&workspace, 58, 18);
    assert!(
        compact.contains("a Actions r Retry p Preview m Mark read"),
        "{compact}"
    );

    press(&mut workspace, KeyCode::Char('m'), KeyModifiers::NONE);
    wait(&mut workspace, |workspace| {
        render(workspace, 58, 18).contains("p Preview m Mark unread")
    });

    click_label(&mut workspace, 58, 18, "Mark unread");
    wait(&mut workspace, |workspace| {
        render(workspace, 58, 18).contains("m Mark read")
    });
}

#[test]
fn restart_during_offline_retry_keeps_cached_results_and_checkpoint() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let pdf = profile.path().join("pdf");
    seed(&library);
    fs::write(
        library.join("workspace/discover-favorites.json"),
        r#"["astro-ph.GA","cs.AI"]"#,
    )
    .unwrap();
    let store = InboxStore::new(&library);
    let previous = store.load().unwrap().checkpoint("astro-ph.GA");
    store
        .update(|state| {
            let checked_at = previous.unwrap();
            state.follow("cs.AI", checked_at - Span::days(1));
            let request = state.refresh_request("cs.AI", checked_at).unwrap();
            state.apply(
                CoverageCompletion {
                    request,
                    result: CoverageResult::Complete(Vec::new()),
                },
                checked_at,
            )
        })
        .unwrap();

    let mut workspace = Workspace::with_profile(library.clone(), pdf.clone()).unwrap();
    open_inbox(&mut workspace);
    wait(&mut workspace, |workspace| {
        render(workspace, 80, 24).contains("• Galaxies")
    });
    press(&mut workspace, KeyCode::Char('m'), KeyModifiers::NONE);
    wait(&mut workspace, |_| {
        store.load().unwrap().events()["2501.01234"].is_read()
    });
    press(&mut workspace, KeyCode::Char('r'), KeyModifiers::NONE);
    let held = next_request(&mut workspace);
    assert_eq!(held.subject(), "astro-ph.GA");
    drop(workspace);

    let mut workspace = Workspace::with_profile(library, pdf.clone()).unwrap();
    open_inbox(&mut workspace);
    wait(&mut workspace, |workspace| {
        render(workspace, 80, 24).contains("▌   Galaxies")
    });
    assert!(workspace.take_inbox_request().is_none());
    press(&mut workspace, KeyCode::Char('r'), KeyModifiers::NONE);
    for _ in 0..2 {
        let request = next_request(&mut workspace);
        assert!(workspace.finish_inbox_coverage(CoverageCompletion {
            request,
            result: CoverageResult::Offline("Connection refused".into()),
        }));
    }

    let offline = render(&workspace, 55, 13);
    assert!(offline.contains("Offline. Cached papers"), "{offline}");
    assert!(offline.contains("▌   Galaxies"), "{offline}");
    assert!(offline.contains("Retry"), "{offline}");
    assert_eq!(store.load().unwrap().checkpoint("astro-ph.GA"), previous);
    assert!(!pdf.exists());
}

#[test]
fn compact_offline_details_shows_the_full_retry_count() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let pdf = profile.path().join("pdf");
    let subjects = [
        "astro-ph.GA",
        "cs.AI",
        "cs.CL",
        "cs.CV",
        "cs.DS",
        "cs.LG",
        "cs.NI",
        "cs.PL",
        "cs.SE",
        "cs.SY",
    ];
    seed(&library);
    fs::write(
        library.join("workspace/discover-favorites.json"),
        serde_json::to_vec(&subjects).unwrap(),
    )
    .unwrap();

    let checked_at = OffsetDateTime::now_utc();
    InboxStore::new(&library)
        .update(|state| {
            for subject in &subjects[1..] {
                state.follow(subject, checked_at - Span::days(1));
                let request = state.refresh_request(subject, checked_at).unwrap();
                state.apply(
                    CoverageCompletion {
                        request,
                        result: CoverageResult::Complete(Vec::new()),
                    },
                    checked_at,
                );
            }
        })
        .unwrap();

    let mut workspace = Workspace::with_profile(library, pdf).unwrap();
    open_inbox(&mut workspace);
    press(&mut workspace, KeyCode::Char('r'), KeyModifiers::NONE);
    let checks: Vec<_> = subjects
        .iter()
        .map(|_| next_request(&mut workspace))
        .collect();
    for request in checks {
        assert!(workspace.finish_inbox_coverage(CoverageCompletion {
            request,
            result: CoverageResult::Offline("Connection refused".into()),
        }));
    }

    click_label(&mut workspace, 55, 13, "Details");
    press(&mut workspace, KeyCode::Char('r'), KeyModifiers::NONE);
    for _ in subjects {
        next_request(&mut workspace);
    }

    let compact = render(&workspace, 55, 13);
    assert!(compact.contains("Checking 1 of 10"), "{compact}");
    assert!(compact.contains("c  Next"), "{compact}");
    assert!(compact.contains("▌ • Galaxies"), "{compact}");
}

#[test]
fn overlapping_refreshes_show_mixed_results_and_only_commit_complete_coverage() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let pdf = profile.path().join("pdf");
    seed(&library);
    fs::write(
        library.join("workspace/discover-favorites.json"),
        r#"["astro-ph.GA","cs.AI","cs.LG"]"#,
    )
    .unwrap();
    let store = InboxStore::new(&library);
    let previous = store.load().unwrap().checkpoint("astro-ph.GA");

    let mut workspace = Workspace::with_profile(library, pdf.clone()).unwrap();
    open_inbox(&mut workspace);
    press(&mut workspace, KeyCode::Char('r'), KeyModifiers::NONE);
    let mut requests = [
        next_request(&mut workspace),
        next_request(&mut workspace),
        next_request(&mut workspace),
    ];
    requests.sort_by(|left, right| left.subject().cmp(right.subject()));
    let [complete, failed, limited] = requests;
    assert_eq!(complete.subject(), "astro-ph.GA");
    assert_eq!(failed.subject(), "cs.AI");
    assert_eq!(limited.subject(), "cs.LG");
    let checking = render(&workspace, 160, 44);
    let progress = "Checking 1 of 3 subjects";
    let spinner = |screen: &str| {
        screen
            .lines()
            .find(|line| line.contains(progress))
            .and_then(|line| line.chars().find(|glyph| "◐◓◑◒".contains(*glyph)))
    };
    let first_frame = spinner(&checking).expect(&checking);
    assert!(checking.contains("Details"), "{checking}");
    assert!(checking.contains("• Galaxies"), "{checking}");

    let started = Instant::now();
    let animation_deadline = Duration::from_secs(2);
    let next_frame = loop {
        assert!(
            started.elapsed() < animation_deadline,
            "Checking spinner did not redraw"
        );
        if workspace.poll() {
            let screen = render(&workspace, 160, 44);
            if spinner(&screen).is_some_and(|glyph| glyph != first_frame) {
                break screen;
            }
        }

        thread::sleep(Duration::from_millis(5));
    };
    assert!(next_frame.contains("Details"), "{next_frame}");

    press(&mut workspace, KeyCode::Char('r'), KeyModifiers::NONE);
    press(&mut workspace, KeyCode::Char('m'), KeyModifiers::NONE);
    assert!(workspace.finish_inbox_coverage(CoverageCompletion {
        request: failed,
        result: CoverageResult::Failed("HTTP 503".into()),
    }));
    let checking = render(&workspace, 160, 44);
    assert!(checking.contains("Checking 2 of 3"), "{checking}");
    assert!(workspace.finish_inbox_coverage(CoverageCompletion {
        request: limited,
        result: CoverageResult::Limited {
            reason: "Daily announcements only".into(),
        },
    }));
    wait(&mut workspace, |workspace| {
        render(workspace, 160, 44).contains("▌   Galaxies")
    });
    assert!(workspace.take_inbox_request().is_none());
    let checking = render(&workspace, 160, 44);
    assert!(checking.contains("Checking 3 of 3"), "{checking}");

    let mut cross_listed = sample_paper();
    cross_listed.id = PaperId::new("2501.99999", 1.try_into().unwrap());
    cross_listed.title = "Cross-listed transient".into();
    cross_listed.categories = vec!["astro-ph.GA".into(), "cs.LG".into(), "cs.CL".into()];
    cross_listed.published_at = Some(OffsetDateTime::now_utc() - Span::minutes(5));
    assert!(workspace.finish_inbox_coverage(CoverageCompletion {
        request: complete,
        result: CoverageResult::Complete(vec![cross_listed]),
    }));
    wait(&mut workspace, |workspace| {
        let screen = render(workspace, 160, 44);
        !screen.contains("Checking") && screen.contains("Cross-listed transient")
    });

    let result = render(&workspace, 160, 44);
    assert!(
        result.contains("Limited coverage / Check failed"),
        "{result}"
    );
    assert!(result.contains("astro.GA"), "{result}");
    assert_eq!(
        result.matches("Cross-listed transient").count(),
        1,
        "{result}"
    );
    assert!(!result.contains("cs.CL"), "{result}");
    assert!(result.contains("▌   Galaxies"), "{result}");
    let compact = render(&workspace, 55, 13);
    assert!(compact.contains("Limited coverage"), "{compact}");
    assert!(compact.contains("Retry"), "{compact}");
    click_label(&mut workspace, 55, 13, "Details");
    let first = render(&workspace, 55, 13);
    assert!(first.contains("Check failed for cs.AI"), "{first}");
    click_label(&mut workspace, 55, 13, "c  Next");
    let second = render(&workspace, 55, 13);
    assert!(second.contains("Limited coverage for cs.LG"), "{second}");
    press(&mut workspace, KeyCode::Esc, KeyModifiers::NONE);
    assert!(render(&workspace, 55, 13).contains("▌   Galaxies"));
    let short = render(&workspace, 36, 7);
    assert!(short.contains("Limited coverage"), "{short}");
    click_label(&mut workspace, 36, 7, "Details");
    let first = render(&workspace, 36, 7);
    assert!(first.contains("Check failed for cs.AI"), "{first}");
    press(&mut workspace, KeyCode::Char('c'), KeyModifiers::NONE);
    let second = render(&workspace, 36, 7);
    assert!(second.contains("Limited coverage for cs.LG"), "{second}");

    press(&mut workspace, KeyCode::Char('r'), KeyModifiers::NONE);
    let _held = next_request(&mut workspace);
    let retrying = render(&workspace, 55, 13);
    assert!(retrying.contains("Checking 1 of 3"), "{retrying}");
    assert!(
        retrying.contains("Limited coverage for cs.LG"),
        "{retrying}"
    );
    assert!(retrying.contains("Retry"), "{retrying}");
    assert!(retrying.contains("▌   Galaxies"), "{retrying}");

    let persisted = store.load().unwrap();
    assert!(persisted.checkpoint("astro-ph.GA") > previous);
    assert_eq!(persisted.checkpoint("cs.AI"), None);
    assert_eq!(persisted.checkpoint("cs.LG"), None);
    assert_eq!(persisted.events().len(), 2);
    assert!(!pdf.exists());
}

#[test]
fn browse_stars_never_request_announcement_coverage_even_after_restart() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let pdf = profile.path().join("pdf");

    // Domain and topic stars predate the field-only Browse filter.
    let settings = library.join("workspace");
    fs::create_dir_all(&settings).unwrap();
    fs::write(
        settings.join("discover-favorites.json"),
        r#"{
            "stars": {"d001": null, "d1416": null},
            "following": {}
        }"#,
    )
    .unwrap();

    let mut workspace = Workspace::with_profile(library.clone(), pdf.clone()).unwrap();

    press(&mut workspace, KeyCode::Char('d'), KeyModifiers::CONTROL);
    for code in ["cs.AI", "bio.PS"] {
        press(&mut workspace, KeyCode::Char('f'), KeyModifiers::NONE);
        press(&mut workspace, KeyCode::Char('u'), KeyModifiers::CONTROL);
        for letter in code.chars() {
            press(&mut workspace, KeyCode::Char(letter), KeyModifiers::NONE);
        }

        press(&mut workspace, KeyCode::Enter, KeyModifiers::NONE);
        press(&mut workspace, KeyCode::Char('s'), KeyModifiers::NONE);
        wait(&mut workspace, |workspace| {
            render(workspace, 141, 35).contains("Unstar")
        });
        assert!(workspace.take_inbox_request().is_none());
    }
    drop(workspace);

    let path = library.join("workspace/discover-favorites.json");
    let saved: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    let stars = saved["stars"].as_object().unwrap();
    let ids: Vec<_> = stars.keys().map(String::as_str).collect();
    assert_eq!(ids, ["d001", "d003", "d089", "d1416"]);

    let mut restarted = Workspace::with_profile(library, pdf).unwrap();
    open_inbox(&mut restarted);
    wait(&mut restarted, |workspace| {
        render(workspace, 141, 35).contains("No followed subjects")
    });
    assert!(restarted.take_inbox_request().is_none());
}

#[test]
fn following_without_a_star_is_available_in_the_inbox_subject_picker() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let pdf = profile.path().join("pdf");
    let mut workspace = Workspace::with_profile(library, pdf).unwrap();

    follow_galaxies(&mut workspace);
    let request = next_request(&mut workspace);
    assert_eq!(request.subject(), "astro-ph.GA");

    press(&mut workspace, KeyCode::Char('v'), KeyModifiers::NONE);
    assert!(render(&workspace, 141, 35).contains("No favorites yet"));
    press(&mut workspace, KeyCode::Esc, KeyModifiers::NONE);

    open_inbox(&mut workspace);
    press(&mut workspace, KeyCode::Char('s'), KeyModifiers::NONE);
    let picker = render(&workspace, 141, 35);
    assert!(picker.contains("Followed subjects"), "{picker}");
    assert!(picker.contains("astro-ph.GA"), "{picker}");
}

#[test]
fn following_a_subject_queues_a_baseline_before_the_reader_visits_the_inbox() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let pdf = profile.path().join("pdf");
    let mut workspace = Workspace::with_profile(library.clone(), pdf.clone()).unwrap();

    follow_galaxies(&mut workspace);

    let request = next_request(&mut workspace);
    assert_eq!(request.subject(), "astro-ph.GA");
    assert!(workspace.finish_inbox_coverage(CoverageCompletion {
        request,
        result: CoverageResult::Offline("Connection refused".into()),
    }));
    press(&mut workspace, KeyCode::Esc, KeyModifiers::NONE);
    open_inbox(&mut workspace);
    let retry = next_request(&mut workspace);
    assert!(workspace.finish_inbox_coverage(CoverageCompletion {
        request: retry,
        result: CoverageResult::Offline("Connection refused".into()),
    }));
    wait(&mut workspace, |workspace| {
        render(workspace, 36, 7).contains("Offline")
    });
    inspect_status(&mut workspace, 36, 7, "Waiting for first check");

    let persisted = InboxStore::new(&library).load().unwrap();
    assert!(
        persisted
            .refresh_request("astro-ph.GA", OffsetDateTime::now_utc())
            .is_some()
    );
    assert_eq!(persisted.checkpoint("astro-ph.GA"), None);
    assert!(!pdf.exists());
}

#[test]
fn restart_recovers_a_new_follow_whose_first_check_had_not_been_queued() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let pdf = profile.path().join("pdf");
    let mut workspace = Workspace::with_profile(library.clone(), pdf.clone()).unwrap();
    follow_galaxies(&mut workspace);

    // The Favorites writer finishes on quit, even before Workspace polls it.
    drop(workspace);
    let store = InboxStore::new(&library);
    assert!(
        store
            .load()
            .unwrap()
            .refresh_request("astro-ph.GA", OffsetDateTime::now_utc())
            .is_none()
    );

    let mut restarted = Workspace::with_profile(library, pdf).unwrap();
    let request = next_request(&mut restarted);
    assert_eq!(request.subject(), "astro-ph.GA");
    assert!(restarted.finish_inbox_coverage(CoverageCompletion {
        request,
        result: CoverageResult::Complete(Vec::new()),
    }));
    wait(&mut restarted, |_| {
        store.load().unwrap().checkpoint("astro-ph.GA").is_some()
    });
}

#[test]
fn existing_favorites_begin_tracking_on_the_first_inbox_visit() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let pdf = profile.path().join("pdf");
    write_followed_subjects(&library);
    let mut workspace = Workspace::with_profile(library.clone(), pdf).unwrap();
    workspace.poll();
    assert!(workspace.take_inbox_request().is_none());

    open_inbox(&mut workspace);
    let request = next_request(&mut workspace);
    assert_eq!(request.subject(), "astro-ph.GA");
    inspect_status(
        &mut workspace,
        160,
        44,
        "Existing follows are tracked from this check",
    );
}

#[test]
fn a_held_response_cannot_commit_after_another_workspace_unfollows() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let pdf = profile.path().join("pdf");
    seed(&library);

    let mut workspace = Workspace::with_profile(library.clone(), pdf).unwrap();
    open_inbox(&mut workspace);
    press(&mut workspace, KeyCode::Char('r'), KeyModifiers::NONE);
    let request = next_request(&mut workspace);

    let favorites = library.join("workspace/discover-favorites.json");
    fs::write(favorites, "[]").unwrap();
    let mut new = sample_paper();
    new.id = PaperId::new("2501.99999", 1.try_into().unwrap());
    assert!(workspace.finish_inbox_coverage(CoverageCompletion {
        request,
        result: CoverageResult::Complete(vec![new]),
    }));

    wait(&mut workspace, |workspace| {
        render(workspace, 80, 24).contains("No followed subjects")
    });
    let state = InboxStore::new(&library).load().unwrap();
    assert_eq!(state.events().len(), 1);
    assert_eq!(state.checkpoint("astro-ph.GA"), None);
}

#[test]
fn consecutive_mark_keys_toggle_twice_even_before_the_first_write_completes() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let pdf = profile.path().join("pdf");
    seed(&library);

    let mut workspace = Workspace::with_profile(library.clone(), pdf).unwrap();
    open_inbox(&mut workspace);
    wait(&mut workspace, |workspace| {
        render(workspace, 80, 24).contains("Galaxies")
    });

    press(&mut workspace, KeyCode::Char('m'), KeyModifiers::NONE);
    press(&mut workspace, KeyCode::Char('m'), KeyModifiers::NONE);
    // Joining the local worker proves both queued writes were applied.
    drop(workspace);

    let state = InboxStore::new(&library).load().unwrap();
    let event = &state.events()["2501.01234"];
    assert!(!event.is_read());
    assert!(matches!(
        event.read_state,
        didakt::workspace::inbox::ReadState::Unread
    ));
}

fn open_inbox(workspace: &mut Workspace) {
    press(workspace, KeyCode::Char('x'), KeyModifiers::CONTROL);
    press(workspace, KeyCode::Char('r'), KeyModifiers::NONE);
    press(workspace, KeyCode::Home, KeyModifiers::NONE);
    press(workspace, KeyCode::Down, KeyModifiers::NONE);
    press(workspace, KeyCode::Down, KeyModifiers::NONE);
    press(workspace, KeyCode::Down, KeyModifiers::NONE);
    press(workspace, KeyCode::Down, KeyModifiers::NONE);
    press(workspace, KeyCode::Enter, KeyModifiers::NONE);
}

fn follow_galaxies(workspace: &mut Workspace) {
    press(workspace, KeyCode::Char('d'), KeyModifiers::CONTROL);
    press(workspace, KeyCode::Char('f'), KeyModifiers::NONE);
    for letter in "astro-ph.GA".chars() {
        press(workspace, KeyCode::Char(letter), KeyModifiers::NONE);
    }
    press(workspace, KeyCode::Enter, KeyModifiers::NONE);
    press(workspace, KeyCode::Char('w'), KeyModifiers::NONE);
}

fn next_request(workspace: &mut Workspace) -> CoverageRequest {
    let started = Instant::now();
    loop {
        workspace.poll();
        if let Some(request) = workspace.take_inbox_request() {
            return request;
        }
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "No inbox refresh was queued"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

fn click_label(workspace: &mut Workspace, width: u16, height: u16, label: &str) {
    mouse_at_label(
        workspace,
        width,
        height,
        label,
        MouseEventKind::Down(MouseButton::Left),
    );
}

fn mouse_at_label(
    workspace: &mut Workspace,
    width: u16,
    height: u16,
    label: &str,
    kind: MouseEventKind,
) -> ratatui::layout::Position {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    let buffer = terminal.backend().buffer();
    let point = find_label(buffer, label);

    assert!(workspace.handle_mouse(
        MouseEvent {
            kind,
            column: point.x,
            row: point.y,
            modifiers: KeyModifiers::NONE,
        },
        buffer.area
    ));
    point
}

fn find_label(buffer: &Buffer, label: &str) -> Position {
    let label_width = label.chars().count() as u16;
    buffer
        .area
        .positions()
        .find(|point| {
            if point.x + label_width > buffer.area.right() {
                return false;
            }

            let text: String = (point.x..point.x + label_width)
                .map(|column| buffer[(column, point.y)].symbol())
                .collect();
            text == label
        })
        .unwrap_or_else(|| panic!("Missing label {label}"))
}

fn sample_paper() -> Paper {
    let mut paper = parse_feed(include_str!("fixtures/arxiv/papers.xml"))
        .unwrap()
        .remove(0);
    paper.pdf_url = "offline fixture".into();
    paper
}

fn seeded_arrival_workspace(library: &Path) -> Workspace {
    use time::format_description::well_known::Rfc3339;

    let at = |iso| OffsetDateTime::parse(iso, &Rfc3339).unwrap();

    let subjects = ["cs.AI", "cs.LG", "cs.PL", "cs.CL", "cs.CV", "astro-ph.GA"];
    fs::create_dir_all(library.join("workspace")).unwrap();
    fs::write(
        library.join("workspace/discover-favorites.json"),
        serde_json::to_vec(&subjects).unwrap(),
    )
    .unwrap();

    let mut recent = sample_paper();
    recent.title = "Recent arrival".into();
    recent.authors = vec!["Fixture Author".into()];
    recent.categories = vec!["cs.AI".into()];
    recent.published_at = Some(at("2025-01-10T14:00:00Z"));

    let mut cross_listed = sample_paper();
    cross_listed.id = PaperId::new("2501.99999", 1.try_into().unwrap());
    cross_listed.title = "Cross-listed arrival".into();
    cross_listed.authors.clear();
    cross_listed.published_at = None;
    cross_listed.categories = vec!["cs.AI".into(), "cs.LG".into()];

    InboxStore::new(library)
        .update(|state| {
            for subject in subjects {
                state.follow(subject, at("2025-01-01T00:00:00Z"));
            }

            let older = at("2025-01-12T23:00:00Z");
            let newer = at("2025-01-13T08:00:00Z");
            for (subject, observed_at, papers) in [
                ("cs.AI", older, vec![cross_listed.clone()]),
                ("cs.AI", newer, vec![recent]),
                ("cs.LG", newer, vec![cross_listed]),
            ] {
                let request = state.refresh_request(subject, observed_at).unwrap();
                state.apply(
                    CoverageCompletion {
                        request,
                        result: CoverageResult::Complete(papers),
                    },
                    observed_at,
                );
            }

            for index in 1..=12 {
                let observed_at = older - Span::days(index);
                let mut paper = sample_paper();
                paper.id = PaperId::new(format!("2501.{index:05}"), 1.try_into().unwrap());
                paper.title = format!("Backlog arrival {index}");
                paper.categories = vec!["astro-ph.GA".into()];

                let request = state.refresh_request("astro-ph.GA", newer).unwrap();
                state.apply(
                    CoverageCompletion {
                        request,
                        result: CoverageResult::Announcements(vec![paper]),
                    },
                    observed_at,
                );
            }

            let id = didakt::workspace::inbox::EventId::NewPaper("2501.99999".into());
            state.set_read(&id, false);
        })
        .unwrap();

    let pdf = library.parent().unwrap().join("pdf");
    let mut workspace = Workspace::with_profile(library.to_owned(), pdf).unwrap();
    open_inbox(&mut workspace);
    workspace
}

fn seed_long_inbox(library: &Path) -> OffsetDateTime {
    let store = InboxStore::new(library);
    let now = OffsetDateTime::now_utc();
    let publication_day = now.replace_time(time::Time::MIDNIGHT) - Span::hours(12);
    let papers = (1..=16)
        .map(|index| {
            let mut paper = sample_paper();
            paper.id = PaperId::new(format!("2501.{index:05}"), 1.try_into().unwrap());
            paper.title = format!("Inbox fixture {index:02}");
            paper.published_at = Some(publication_day - Span::minutes(index));
            paper
        })
        .collect();
    write_followed_subjects(library);
    store
        .update(|state| {
            state.follow("astro-ph.GA", publication_day - Span::days(1));
            let request = state.refresh_request("astro-ph.GA", now).unwrap();
            state.apply(
                CoverageCompletion {
                    request,
                    result: CoverageResult::Complete(papers),
                },
                now,
            )
        })
        .unwrap();

    publication_day
}

fn save_inbox_batch(
    library: &Path,
    observed_at: OffsetDateTime,
    label: &str,
    batch: usize,
    count: usize,
) {
    let subject = "astro-ph.GA";
    let papers = (1..=count)
        .map(|index| {
            let mut paper = sample_paper();
            paper.id = PaperId::new(format!("2501.{batch:04}{index}"), 1.try_into().unwrap());
            paper.title = format!("{label} paper {index}");
            paper.published_at = Some(observed_at - Span::minutes(index as i64));
            paper
        })
        .collect();

    InboxStore::new(library)
        .update(|state| {
            state.follow(subject, observed_at - Span::days(1));
            let request = state.refresh_request(subject, observed_at).unwrap();
            state.apply(
                CoverageCompletion {
                    request,
                    result: CoverageResult::Complete(papers),
                },
                observed_at,
            )
        })
        .unwrap();
}

fn seed(library: &Path) {
    let store = InboxStore::new(library);
    let now = OffsetDateTime::now_utc();
    let followed_at = now - Span::days(1);
    let mut paper = sample_paper();
    paper.published_at = Some(now - Span::hours(1));

    write_followed_subjects(library);
    store
        .update(|state| {
            state.follow("astro-ph.GA", followed_at);
            let completion = CoverageCompletion {
                request: state.refresh_request("astro-ph.GA", now).unwrap(),
                result: CoverageResult::Complete(vec![paper]),
            };
            state.apply(completion, now)
        })
        .unwrap();
}

fn write_followed_subjects(library: &Path) {
    fs::create_dir_all(library.join("workspace")).unwrap();
    fs::write(
        library.join("workspace/discover-favorites.json"),
        r#"["astro-ph.GA"]"#,
    )
    .unwrap();
}

fn wait(workspace: &mut Workspace, condition: impl Fn(&Workspace) -> bool) {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(2) {
        workspace.poll();
        if condition(workspace) {
            return;
        }
        thread::sleep(Duration::from_millis(5));
    }
    panic!("Inbox did not update:\n{}", render(workspace, 80, 24));
}

fn assert_no_pdf_requests(workspace: &mut Workspace, listener: &TcpListener) {
    let started = Instant::now();
    let preview_observation = Duration::from_millis(400);
    while started.elapsed() < preview_observation {
        workspace.poll();
        match listener.accept() {
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Ok(_) => panic!("Inbox selection requested a PDF"),
            Err(error) => panic!("PDF fixture endpoint failed: {error}"),
        }
        thread::sleep(Duration::from_millis(5));
    }
}

fn press(workspace: &mut Workspace, code: KeyCode, modifiers: KeyModifiers) {
    assert!(
        workspace
            .handle_key(KeyEvent::new(code, modifiers))
            .is_continue()
    );
}

fn inspect_status(workspace: &mut Workspace, width: u16, height: u16, expected: &str) {
    for _ in 0..8 {
        press(workspace, KeyCode::Char('c'), KeyModifiers::NONE);
        if render(workspace, width, height).contains(expected) {
            return;
        }
    }

    panic!(
        "Missing status {expected:?}:\n{}",
        render(workspace, width, height)
    );
}

fn render(workspace: &Workspace, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    terminal.backend().to_string()
}

#[path = "inbox_workspace/arrivals.rs"]
mod arrivals;
