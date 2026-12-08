use std::{
    fs, io,
    net::TcpListener,
    path::Path,
    thread,
    time::{Duration, Instant},
};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use dactyl::{
    arxiv::{CoverageCompletion, CoverageRequest, CoverageResult, parse_feed},
    library::Library,
    paper::{Paper, PaperId},
    workspace::{Workspace, inbox::store::InboxStore, research::ResearchStore},
};
use ratatui::{Terminal, backend::TestBackend};
use time::{Duration as Span, OffsetDateTime};

#[test]
fn grouped_inbox_selects_wrapped_titles_without_selecting_headings() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let pdf = profile.path().join("pdf");
    let now = OffsetDateTime::now_utc();
    let date = now.replace_time(time::Time::MIDNIGHT) - Span::hours(16);
    let groups = [
        ("cs.AI", "Artificial Intelligence"),
        ("astro-ph.GA", "Astrophysics of Galaxies"),
    ];
    let workspace_dir = library.join("workspace");
    fs::create_dir_all(&workspace_dir).unwrap();
    fs::write(
        workspace_dir.join("discover-favorites.json"),
        r#"["cs.AI","astro-ph.GA"]"#,
    )
    .unwrap();

    InboxStore::new(&library)
        .update(|state| {
            for (index, (code, _)) in groups.into_iter().enumerate() {
                state.follow(code, date - Span::days(4));
                let request = state.refresh_request(code, date + Span::hours(1)).unwrap();
                let papers = (0..2)
                    .map(|paper_index| {
                        let mut paper = sample_paper();
                        let id = index * 2 + paper_index;
                        paper.id = PaperId::new(format!("2501.{id:05}"), 1.try_into().unwrap());
                        paper.categories = if index == 0 {
                            vec!["cs.AI".into(), "astro-ph.GA".into()]
                        } else {
                            vec!["astro-ph.GA".into()]
                        };
                        paper.title = if id == 2 {
                            "Mapping intergalactic filaments across cosmic time with faint hydrogen signatures"
                                .into()
                        } else {
                            format!("Paper in {code} {paper_index}")
                        };
                        paper.published_at = Some(date - Span::minutes(paper_index as i64));
                        paper
                    })
                    .collect();
                state.apply(CoverageCompletion {
                    request,
                    result: CoverageResult::Complete(papers),
                }, date);
            }
        })
        .unwrap();

    let mut workspace = Workspace::with_profile(library, pdf).unwrap();
    open_inbox(&mut workspace);
    wait(&mut workspace, |workspace| {
        render(workspace, 60, 24).contains("Mapping intergalactic")
    });

    let screen = render(&workspace, 60, 24);
    for (_, name) in groups {
        assert_eq!(screen.matches(name).count(), 1, "{screen}");
    }
    assert_eq!(
        screen.matches("Mapping intergalactic").count(),
        1,
        "{screen}"
    );
    assert!(screen.contains("Mark read"), "{screen}");

    let mut terminal = Terminal::new(TestBackend::new(60, 24)).unwrap();
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    let buffer = terminal.backend().buffer();
    let title = screen
        .lines()
        .position(|line| line.contains("Mapping intergalactic"))
        .unwrap();
    let lines: Vec<_> = screen.lines().collect();
    let header = lines
        .iter()
        .position(|line| line.contains("What's new"))
        .unwrap();
    let filters = lines
        .iter()
        .position(|line| line.contains("All updates"))
        .unwrap();
    assert_eq!(filters, header + 2, "{screen}");
    assert!(lines[filters].contains("Details"), "{screen}");
    assert!(lines[filters].contains("Actions"), "{screen}");

    let filter_row = filters as u16;
    let key_column = (0..buffer.area.width)
        .find(|&column| buffer[(column, filter_row)].symbol() == "f")
        .unwrap();
    let filter_key = &buffer[(key_column, filter_row)];
    let filter_label = &buffer[(key_column + 3, filter_row)];

    assert_eq!(filter_label.symbol(), "A");
    assert_eq!(filter_label.fg, dactyl::theme::TEXT);
    assert_ne!(filter_label.bg, dactyl::theme::CANVAS);
    assert_eq!(filter_key.bg, dactyl::theme::KEYCAP);

    assert_eq!(buffer[(3, header as u16)].fg, dactyl::theme::TEXT);
    assert_eq!(buffer[(5, header as u16)].fg, dactyl::theme::TEXT);

    let subject = lines
        .iter()
        .position(|line| line.contains("Astrophysics of Galaxies"))
        .unwrap();
    assert_eq!(buffer[(7, subject as u16)].fg, dactyl::theme::METADATA);
    let code = lines[subject].find("astro-ph.GA").unwrap() - 1;
    assert_eq!(
        buffer[(code as u16, subject as u16)].bg,
        dactyl::theme::ELEVATED
    );
    assert_eq!(
        buffer[(code as u16, subject as u16)].fg,
        dactyl::theme::REFERENCE_TEXT
    );
    assert!(!lines[subject - 1].contains('─'), "{screen}");
    assert_eq!(title, subject + 2, "{screen}");
    let another_paper = lines
        .iter()
        .position(|line| line.contains("Paper in astro-ph.GA 1"))
        .unwrap();
    assert!(another_paper > title + 2, "{screen}");
    assert_ne!(buffer[(3, another_paper as u16 - 1)].symbol(), "▌");
    let first = &buffer[(3, title as u16)];
    let continuation = &buffer[(3, title as u16 + 1)];
    assert_eq!(first.symbol(), "▌");
    assert_eq!(continuation.symbol(), first.symbol());
    assert_eq!(first.fg, dactyl::theme::ACCENT);
    assert_eq!(continuation.fg, first.fg);
    assert_eq!(first.bg, dactyl::theme::SELECTION);
    assert_eq!(buffer[(5, title as u16)].fg, dactyl::theme::ATTENTION);
    assert!(
        buffer[(7, title as u16)]
            .modifier
            .contains(ratatui::style::Modifier::BOLD)
    );
    assert!(
        !buffer[(7, another_paper as u16)]
            .modifier
            .contains(ratatui::style::Modifier::BOLD)
    );

    let compact = render(&workspace, 36, 13);
    assert!(compact.contains("Actions"), "{compact}");
    assert!(compact.contains("Details"), "{compact}");

    press(&mut workspace, KeyCode::Down, KeyModifiers::NONE);
    let moved = render(&workspace, 60, 24);
    assert!(
        moved
            .lines()
            .any(|line| line.contains("▌") && line.contains("Paper in astro-ph.GA 1")),
        "{moved}"
    );
    press(&mut workspace, KeyCode::Down, KeyModifiers::NONE);
    let moved = render(&workspace, 60, 24);
    assert!(
        moved
            .lines()
            .any(|line| line.contains("▌") && line.contains("Paper in cs.AI 0")),
        "{moved}"
    );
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
fn inbox_expands_the_focused_show_more_row_with_enter() {
    let profile = tempfile::tempdir().unwrap();
    let library = profile.path().join("library");
    let publication_day = seed_long_inbox(&library);
    let mut older_paper = sample_paper();
    older_paper.id = PaperId::new("2501.50000", 1.try_into().unwrap());
    older_paper.title = "Previous day fixture".into();
    older_paper.published_at = Some(publication_day - Span::days(1));
    let checked_at = OffsetDateTime::now_utc() + Span::seconds(1);
    InboxStore::new(&library)
        .update(|state| {
            let request = state.refresh_request("astro-ph.GA", checked_at).unwrap();
            state.apply(
                CoverageCompletion {
                    request,
                    result: CoverageResult::Complete(vec![older_paper]),
                },
                checked_at,
            )
        })
        .unwrap();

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
    let next_group = render(&workspace, width, height);
    assert!(
        next_group
            .lines()
            .any(|line| line.contains('▌') && line.contains("Previous day fixture")),
        "{next_group}"
    );

    press(&mut workspace, KeyCode::Up, KeyModifiers::NONE);
    let action_again = render(&workspace, width, height);
    assert!(
        action_again
            .lines()
            .any(|line| line.contains('▌') && line.contains("Show 10 more")),
        "{action_again}"
    );
    press(&mut workspace, KeyCode::Up, KeyModifiers::NONE);
    let previous = render(&workspace, width, height);
    assert!(previous.contains("▌ • Inbox fixture 05"), "{previous}");

    press(&mut workspace, KeyCode::Char('j'), KeyModifiers::NONE);
    press(&mut workspace, KeyCode::Enter, KeyModifiers::NONE);
    let expanded = render(&workspace, width, height);
    assert!(expanded.contains("▌ • Inbox fixture 06"), "{expanded}");
    assert!(expanded.contains("Mark read"), "{expanded}");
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
    assert!(initial.contains("astro-ph.GA"), "{initial}");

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
    click_label(&mut workspace, 160, 44, "Nearby transient");
    assert!(render(&workspace, 160, 44).contains("▌ • Nearby transient"));
    assert_no_pdf_requests(&mut workspace, &pdf_requests);
    assert!(!pdf.exists());
}

#[test]
fn only_a_ready_pdf_marks_read_and_unread_filter_removes_it_after_back() {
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
    wait(&mut workspace, |_| {
        store.load().unwrap().events()["2501.01234"].is_read()
    });

    assert!(workspace.active_document().is_some());
    press(&mut workspace, KeyCode::Esc, KeyModifiers::NONE);
    wait(&mut workspace, |workspace| {
        render(workspace, 80, 24).contains("Marked read")
    });
    let filtered = render(&workspace, 80, 24);
    assert!(filtered.contains("Marked read"), "{filtered}");
    assert!(!filtered.contains("Galaxies"), "{filtered}");

    click_label(&mut workspace, 80, 24, "Show all");
    assert!(render(&workspace, 80, 24).contains("▌   Galaxies"));
}

#[test]
fn opening_an_observed_announcement_keeps_it_read_when_search_confirms_it() {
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
    wait(&mut workspace, |_| {
        store.load().unwrap().events()["2501.01234"].read_state
            == dactyl::workspace::inbox::ReadState::Read
    });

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
    assert!(store.load().unwrap().events()["2501.01234"].is_read());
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
        query.parameters()[0],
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
    click_label(&mut workspace, 100, 24, "Actions");
    click_label(&mut workspace, 100, 24, "Save to library");
    wait(&mut workspace, |workspace| {
        Library::new(library.clone())
            .load()
            .unwrap()
            .position(&original.id)
            .is_some()
            && render(workspace, 100, 24).contains("Saved")
    });

    click_label(&mut workspace, 100, 24, &queued.title);
    press(&mut workspace, KeyCode::Char('x'), KeyModifiers::CONTROL);
    press(&mut workspace, KeyCode::Char('a'), KeyModifiers::NONE);
    click_label(&mut workspace, 100, 24, "Save & queue");
    wait(&mut workspace, |workspace| {
        render(workspace, 100, 24).contains("Added to reading queue")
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
    assert!(compact.contains("Next"), "{compact}");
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
    assert!(result.contains("astro-ph.GA"), "{result}");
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
    press(&mut workspace, KeyCode::Char('c'), KeyModifiers::NONE);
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
        dactyl::workspace::inbox::ReadState::Unread
    ));
}

fn open_inbox(workspace: &mut Workspace) {
    press(workspace, KeyCode::Char('x'), KeyModifiers::CONTROL);
    press(workspace, KeyCode::Char('r'), KeyModifiers::NONE);
    press(workspace, KeyCode::Home, KeyModifiers::NONE);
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
    press(workspace, KeyCode::Char('s'), KeyModifiers::NONE);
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
    let label_width = label.chars().count() as u16;
    let point = buffer
        .area
        .positions()
        .find(|point| {
            if point.x + label_width > width {
                return false;
            }
            let text: String = (point.x..point.x + label_width)
                .map(|column| buffer[(column, point.y)].symbol())
                .collect();
            text == label
        })
        .unwrap_or_else(|| panic!("Missing clickable label {label}"));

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

fn sample_paper() -> Paper {
    let mut paper = parse_feed(include_str!("fixtures/arxiv/papers.xml"))
        .unwrap()
        .remove(0);
    paper.pdf_url = "offline fixture".into();
    paper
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
