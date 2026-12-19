use std::fs;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use didakt::library::{Library, ReadingPosition};
use didakt::paper::{Paper, PaperId};
use didakt::theme;
use didakt::workspace::{
    Workspace,
    research::{QueueCommand, ResearchStore},
};
use ratatui::{Terminal, backend::TestBackend};
use tempfile::TempDir;
use time::OffsetDateTime;

const WIDTH: u16 = 100;
const HEIGHT: u16 = 24;
const DEADLINE: Duration = Duration::from_secs(8);
const PDF: &[u8] = include_bytes!("../fixtures/raster-retention.pdf");

#[test]
fn paper_identity_is_visible_only_for_matching_continue_reading_titles() {
    let profile = Profile::new();
    let first = profile.save("2611.10001", "Shared title", 2, true);

    let mut second = first.clone();
    second.id = PaperId::new("2611.10001", NonZeroU32::new(2).unwrap());
    Library::new(profile.library())
        .save(second.clone(), ReadingPosition::default())
        .unwrap();

    fs::write(profile.pdf().join(format!("{}.pdf", second.id)), PDF).unwrap();

    let unique = profile.save("2611.10002", "Distinct title", 1, true);

    let note = profile.notes().join(format!("{}.notes.md", first.id));
    fs::write(note, "Check this edition").unwrap();

    let store = ResearchStore::new(profile.library());
    for paper in [&first, &second, &unique] {
        store
            .apply_queue(QueueCommand::Add {
                id: paper.id.clone(),
                queued_at: OffsetDateTime::UNIX_EPOCH,
                opened_at: Some(OffsetDateTime::UNIX_EPOCH),
            })
            .unwrap();
    }

    let mut workspace = profile.workspace();
    enter_queue(&mut workspace);
    for (width, height) in [(141, 35), (58, 18)] {
        let screen = wait_at(&mut workspace, "Notes  3 words", width, height);
        assert!(screen.contains("Distinct title"), "{screen}");
        assert!(screen.contains("2611.10001v1"), "{screen}");
        assert!(screen.contains("2611.10001v2"), "{screen}");
        assert!(!screen.contains("2611.10002"), "{screen}");
    }
}

#[test]
fn up_next_stays_visible_until_the_two_sections_meet() {
    let profile = Profile::new();
    let store = ResearchStore::new(profile.library());
    for number in 1..=8 {
        let paper = profile.save_and_queue(
            &format!("2611.1000{number}"),
            &format!("Started {number} with a long title that wraps in narrow panes"),
            number,
            false,
        );
        store
            .apply_queue(QueueCommand::Opened {
                id: paper.id,
                at: OffsetDateTime::UNIX_EPOCH,
            })
            .unwrap();
    }

    profile.save_and_queue("2611.20001", "First upcoming", 1, false);
    let second = profile.save_and_queue("2611.20002", "Second upcoming", 1, false);
    let note = profile.notes().join(format!("{}.notes.md", second.id));
    fs::write(note, "Read the appendix").unwrap();
    profile.save_and_queue("2611.20003", "Last upcoming", 1, false);

    let mut workspace = profile.workspace();
    enter_queue(&mut workspace);
    let start = wait_at(&mut workspace, "Notes  3 words", 120, 36);
    assert!(start.contains("Started 1"), "{start}");
    assert!(!start.contains("Read the appendix"), "{start}");
    assert!(!start.contains("Last upcoming"), "{start}");

    let compact = wait_at(&mut workspace, "Started 1", 58, 18);
    assert!(compact.contains("Up next  3"), "{compact}");
    assert_numbered_row(&compact, "01", "First upcoming");
    assert_numbered_row(&compact, "02", "Second upcoming");

    click(&mut workspace, &compact, "First upcoming", 58, 18);
    let selected = wait_at(&mut workspace, "First upcoming", 58, 18);
    assert!(selected.contains("Started 1"), "{selected}");
    assert!(
        selected
            .lines()
            .any(|line| line.contains('▌') && line.contains("First upcoming"))
    );

    key(&mut workspace, KeyCode::Up);
    let previous = wait_at(&mut workspace, "Started 8", 58, 18);
    assert!(previous.contains("Resume p. 8"), "{previous}");

    key(&mut workspace, KeyCode::End);
    let end = wait_at(&mut workspace, "Last upcoming", 120, 36);
    for label in [
        "Up next",
        "First upcoming",
        "Second upcoming",
        "Last upcoming",
    ] {
        assert_eq!(end.matches(label).count(), 1, "{end}");
    }

    key(&mut workspace, KeyCode::Home);
    for height in 7..=18 {
        let screen = wait_at(&mut workspace, "Started 1", 58, height);
        assert!(!screen.contains("Last upcoming"), "{screen}");
    }
}

#[test]
fn both_started_papers_have_matching_cards_and_note_links() {
    let profile = Profile::new();
    let first = profile.save_and_queue("2611.34934", "First started paper", 9, false);
    let second = profile.save_and_queue("2611.34935", "Second started paper", 5, false);
    profile.save_and_queue("2611.34936", "Upcoming paper", 1, false);

    fs::create_dir_all(profile.pdf()).unwrap();
    fs::write(
        profile.pdf().join(format!("{}.notes.md", first.id)),
        "> > Compare the estimates\n>\n",
    )
    .unwrap();
    fs::write(
        profile.notes().join(format!("{}.notes.md", second.id)),
        "> Check the data",
    )
    .unwrap();

    let store = ResearchStore::new(profile.library());
    for paper in [first, second] {
        store
            .apply_queue(QueueCommand::Opened {
                id: paper.id,
                at: OffsetDateTime::UNIX_EPOCH,
            })
            .unwrap();
    }

    let mut workspace = profile.workspace();
    enter_queue(&mut workspace);

    let queue = wait_for_screen(
        &mut workspace,
        120,
        32,
        "unavailable covers and notes",
        |screen| screen.matches(" Notes").count() == 2 && screen.matches("No preview").count() == 2,
    );
    assert!(queue.contains("Continue reading  2"), "{queue}");
    assert!(queue.contains("Up next  1"), "{queue}");
    assert!(!queue.contains("Compare the estimates"), "{queue}");
    assert!(!queue.contains("Check the data"), "{queue}");

    let mut rows = queue.lines();
    for _ in 0..2 {
        rows.find(|row| row.contains("Notes  3 words")).unwrap();
        assert!(rows.next().unwrap().contains("0%"), "{queue}");
    }

    let shorter = wait_at(&mut workspace, "Upcoming paper", 120, 28);
    assert!(!shorter.contains("No preview"), "{shorter}");

    let compact = wait_at(&mut workspace, "First started paper", 55, 14);
    assert!(compact.contains("Continue reading  2"), "{compact}");
    assert!(!compact.contains("No preview"), "{compact}");

    let mut rows = compact.lines();
    rows.find(|row| row.contains("Notes  3 words")).unwrap();
    assert!(rows.next().unwrap().contains("0%"), "{compact}");

    key(&mut workspace, KeyCode::Down);
    let compact = wait_at(&mut workspace, "Second started paper", 55, 14);
    assert!(compact.contains("Resume p. 5"), "{compact}");
    assert!(!compact.contains("No preview"), "{compact}");
}

#[test]
fn only_continue_reading_shows_coverage_while_resume_uses_the_saved_position() {
    let profile = Profile::new();
    let current = profile.save_and_queue("2611.34934", "Reading paper", 9, true);
    let upcoming = profile.save_and_queue("2611.34935", "Next paper", 1, false);

    for paper in [&current, &upcoming] {
        let path = profile.library().join(format!("{}.json", paper.id));
        let mut record: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        record["progress"] = serde_json::json!({
            "page_count": 9,
            "viewed": [2, 7, 8],
        });
        fs::write(path, serde_json::to_vec(&record).unwrap()).unwrap();
    }

    ResearchStore::new(profile.library())
        .apply_queue(QueueCommand::Opened {
            id: current.id,
            at: OffsetDateTime::UNIX_EPOCH,
        })
        .unwrap();

    let mut workspace = profile.workspace();
    enter_queue(&mut workspace);
    for (width, height) in [(120, 28), (43, 28), (55, 13)] {
        let queue = wait_at(&mut workspace, "Continue reading", width, height);
        assert_eq!(queue.matches("33%").count(), 1, "{queue}");
        assert!(queue.contains("━"), "{queue}");
        assert!(queue.contains("Resume p. 9"), "{queue}");
    }
}

#[test]
fn queue_reserves_pdf_status_space_only_for_downloads_and_errors() {
    let profile = Profile::new();
    let current = profile.save_and_queue("2611.34934", "Current paper", 9, true);
    let ready = profile.save_and_queue("2611.34935", "Ready paper", 2, true);
    profile.save_and_queue("2611.34936", "Missing paper", 3, false);
    let broken = profile.save_and_queue("2611.34937", "Broken paper", 4, false);

    let note = profile.notes().join(format!("{}.notes.md", ready.id));
    fs::write(note, "Check estimates").unwrap();

    let invalid_pdf = profile.pdf().join(format!("{}.pdf", broken.id));
    fs::write(invalid_pdf, b"invalid PDF").unwrap();

    ResearchStore::new(profile.library())
        .apply_queue(QueueCommand::Opened {
            id: current.id,
            at: OffsetDateTime::UNIX_EPOCH,
        })
        .unwrap();

    let mut workspace = profile.workspace();
    enter_queue(&mut workspace);

    for width in [120, 55] {
        let queue = wait_at(&mut workspace, "Notes  2 words", width, 32);
        assert!(!queue.contains("PDF on disk"), "{queue}");
        assert!(queue.contains("━   0%"), "{queue}");
        assert!(!queue.contains("0%  |"), "{queue}");

        assert!(
            queue.contains("Page 2   Notes  2 words")
                || queue.contains("Page 2  ▤ Notes  2 words"),
            "{queue}"
        );
        assert!(
            queue.contains("Page 3  |  PDF downloads on open"),
            "{queue}"
        );
        assert!(
            queue.contains("Page 4  |  Cached PDF unavailable"),
            "{queue}"
        );
    }
}

#[test]
fn queue_highlights_the_current_paper_and_keeps_actions_in_one_footer() {
    let profile = Profile::new();
    let current = profile.save_and_queue(
        "2611.34934",
        "Measuring Long-Range Correlations Across Independent Observations of Distant Galaxies",
        9,
        true,
    );
    let note = profile.notes().join(format!("{}.notes.md", current.id));
    fs::write(note, "Compare the estimates").unwrap();
    ResearchStore::new(profile.library())
        .apply_queue(QueueCommand::Opened {
            id: current.id,
            at: OffsetDateTime::UNIX_EPOCH,
        })
        .unwrap();
    profile.save_and_queue("2611.34935", "First follow-up", 1, false);
    profile.save_and_queue("2611.34936", "Second follow-up", 1, false);

    let mut workspace = profile.workspace();
    enter_queue(&mut workspace);

    let queue = wait(&mut workspace, "Continue reading");
    assert!(queue.contains("▌"), "{queue}");
    assert!(queue.contains("Distant Galaxies"), "{queue}");
    assert!(!queue.contains("Page 9"), "{queue}");
    assert_eq!(queue.matches("━   0%").count(), 1, "{queue}");
    assert!(!queue.contains("Compare the estimates"), "{queue}");
    assert_numbered_row(&queue, "01", "First follow-up");
    assert_numbered_row(&queue, "02", "Second follow-up");

    let footer = queue
        .lines()
        .find(|line| line.contains("Resume p. 9"))
        .unwrap();
    for action in ["Enter", "Finish", "Remove", "Actions"] {
        assert!(footer.contains(action), "{queue}");
    }
    assert!(
        !queue.lines().last().unwrap().contains("Actions"),
        "{queue}"
    );

    prefix(&mut workspace, 'h');
    click(&mut workspace, &queue, "Actions", WIDTH, HEIGHT);
    wait(&mut workspace, "Remove from queue");
    key(&mut workspace, KeyCode::Esc);
    key(&mut workspace, KeyCode::Down);

    let upcoming = wait(&mut workspace, "Enter  Open");
    assert!(!upcoming.contains("Resume p. 9"), "{upcoming}");

    key(&mut workspace, KeyCode::Up);
    let short = wait_at(&mut workspace, "Measuring Long-Range", 55, 10);
    assert!(short.contains("Enter  Resume p. 9"), "{short}");
    assert!(!short.contains("PDF on disk"), "{short}");
    assert!(short.contains("━   0%"), "{short}");

    key(&mut workspace, KeyCode::Down);
    let queue = wait(&mut workspace, "x  Remove");
    click(&mut workspace, &queue, "x  Remove", WIDTH, HEIGHT);
    wait(&mut workspace, "Undo");
    key(&mut workspace, KeyCode::Up);
    let recovering = wait_at(&mut workspace, "Enter  Resume p. 9", 36, 7);
    let footer = recovering
        .lines()
        .find(|line| line.contains("Resume p. 9"))
        .unwrap();
    assert!(footer.contains(" u "), "{recovering}");
    assert!(footer.contains("Actions"), "{recovering}");
}

#[test]
fn compact_pdf_keeps_actions_and_returns_to_the_reading_queue() {
    let profile = Profile::new();
    let paper = profile.save_and_queue("2611.34934", "Queued reader fixture", 1, true);
    let mut workspace = profile.workspace();
    enter_queue(&mut workspace);
    wait(&mut workspace, &paper.title);
    key(&mut workspace, KeyCode::Enter);

    for (width, height, pager) in [(53, 18, "Page 1 / 9"), (43, 13, "1/9  100%")] {
        let reader = wait_at(&mut workspace, pager, width, height);
        assert!(reader.contains("Bookmarked"), "{reader}");
        assert!(reader.contains("Esc  Back"), "{reader}");
        assert!(reader.contains("a  Actions"), "{reader}");
        assert!(!reader.contains("In reading queue"), "{reader}");
        assert!(!reader.contains("Open queue"), "{reader}");

        click(&mut workspace, &reader, "a  Actions", width, height);
        wait_at(&mut workspace, "Open queue", width, height);
        key(&mut workspace, KeyCode::Esc);
    }

    key(&mut workspace, KeyCode::Char('a'));
    wait_at(&mut workspace, "Open queue", 53, 18);
    key(&mut workspace, KeyCode::Esc);

    let reader = wait_at(&mut workspace, "Esc  Back", 53, 18);
    click(&mut workspace, &reader, "Esc  Back", 53, 18);
    let queue = wait_at(&mut workspace, "Continue reading", 53, 18);
    assert!(queue.contains(&paper.title), "{queue}");
    assert!(queue.contains('▌'), "{queue}");
}

#[test]
fn compact_pdf_opened_from_saved_keeps_actions_for_a_queued_paper() {
    let profile = Profile::new();
    let paper = profile.save_and_queue("2611.34934", "Saved reader fixture", 1, true);
    let mut workspace = profile.workspace();
    wait(&mut workspace, &paper.title);
    prefix(&mut workspace, 'p');
    key(&mut workspace, KeyCode::Enter);

    let reader = wait_at(&mut workspace, "1/9  100%", 43, 13);
    assert!(
        reader
            .lines()
            .any(|row| row.contains("a  Actions") && row.contains("o  Open queue")),
        "{reader}"
    );
    assert!(!reader.contains("In reading queue"), "{reader}");

    key(&mut workspace, KeyCode::Char('a'));
    wait_at(&mut workspace, "Open queue", 43, 13);
    key(&mut workspace, KeyCode::Esc);
    key(&mut workspace, KeyCode::Esc);

    let saved = wait_at(&mut workspace, "All subjects", 53, 18);
    assert!(saved.contains(&paper.title), "{saved}");
}

#[test]
fn queue_without_a_current_paper_keeps_numbered_rows_and_open_at_compact_sizes() {
    let profile = Profile::new();
    profile.save_and_queue("2611.34934", "First paper to read", 1, false);
    profile.save_and_queue("2611.34935", "Second paper to read", 1, false);
    let mut workspace = profile.workspace();
    enter_queue(&mut workspace);

    let compact = wait_at(&mut workspace, "First paper", 55, 13);
    assert!(compact.contains("Up next  2"), "{compact}");
    assert_numbered_row(&compact, "01", "First paper");
    assert_numbered_row(&compact, "02", "Second paper");
    assert!(!compact.contains("Continue reading"), "{compact}");
    let mut lines = compact.lines();
    lines
        .find(|line| line.contains("First paper to read"))
        .unwrap();
    let byline = lines.next().unwrap();
    assert!(
        byline.contains("Fixture Author") && byline.contains("1970-01-01"),
        "{compact}"
    );
    assert!(lines.next().unwrap().contains("Page 1"), "{compact}");

    let mut terminal = Terminal::new(TestBackend::new(55, 13)).unwrap();
    terminal.draw(|frame| workspace.draw(frame)).unwrap();
    let buffer = terminal.backend().buffer();
    let author = "Fixture Author";
    let byline_cells = buffer
        .content
        .windows(author.len())
        .find(|cells| cells.iter().map(|cell| cell.symbol()).collect::<String>() == author)
        .unwrap();
    assert!(byline_cells.iter().all(|cell| cell.fg == theme::LAVENDER));

    let tiny = wait_at(&mut workspace, "First paper", 36, 7);
    assert_numbered_row(&tiny, "01", "First paper");
    assert!(tiny.contains("Enter  Open"), "{tiny}");
    assert!(tiny.contains("Actions"), "{tiny}");
}

fn assert_numbered_row(screen: &str, number: &str, title: &str) {
    assert!(
        screen
            .lines()
            .any(|line| line.contains(number) && line.contains(title)),
        "{screen}"
    );
}

#[test]
fn queued_saved_paper_keeps_remove_and_actions_paired_with_their_keys() {
    let profile = Profile::new();
    let paper = profile.save_and_queue("2611.34934", "Field survey", 1, true);
    let note = profile.notes().join(format!("{}.notes.md", paper.id));
    fs::write(note, "Survey notes").unwrap();

    let mut workspace = profile.workspace();
    prefix(&mut workspace, 'p');

    let saved = wait_at(&mut workspace, "n  Notes", 37, 13);
    assert!(saved.contains("o  Open queue"), "{saved}");
    assert!(saved.contains("x  Remove"), "{saved}");
    assert!(saved.contains("a  Actions"), "{saved}");

    click(&mut workspace, &saved, "x  Remove", 37, 13);
    wait_at(&mut workspace, "Remove from Library?", 37, 13);
    key(&mut workspace, KeyCode::Esc);

    key(&mut workspace, KeyCode::Char('a'));
    wait_at(&mut workspace, "╭ Actions", 37, 13);
}

#[test]
fn open_queue_follows_the_selected_edition_and_leaves_search_text_alone() {
    let profile = Profile::new();
    let paper = profile.save_and_queue("2611.34934", "Orion", 1, true);
    let mut workspace = profile.workspace();
    wait(&mut workspace, &paper.title);
    prefix(&mut workspace, 'p');
    wait(&mut workspace, "o  Open queue");

    key(&mut workspace, KeyCode::Char('/'));
    for ch in "orio".chars() {
        key(&mut workspace, KeyCode::Char(ch));
    }
    let search = wait(&mut workspace, "orio");
    assert!(!search.contains("Open queue"), "{search}");
    key(&mut workspace, KeyCode::Esc);

    key(&mut workspace, KeyCode::Enter);
    wait(&mut workspace, "Page 1 /");
    key(&mut workspace, KeyCode::Char('o'));
    let queue = wait(&mut workspace, "Continue reading");
    assert!(queue.contains(&paper.title), "{queue}");
    assert!(!queue.contains("Open queue"), "{queue}");
}

#[test]
fn concurrent_queue_add_shows_only_the_shortcut() {
    let profile = Profile::new();
    let paper = profile.save("2611.34934", "Concurrent addition", 1, false);
    let mut workspace = profile.workspace();
    wait(&mut workspace, &paper.title);
    prefix(&mut workspace, 'p');
    key(&mut workspace, KeyCode::Char('a'));
    wait(&mut workspace, "Add to queue");

    ResearchStore::new(profile.library())
        .apply_queue(QueueCommand::Add {
            id: paper.id,
            queued_at: OffsetDateTime::UNIX_EPOCH,
            opened_at: None,
        })
        .unwrap();
    key(&mut workspace, KeyCode::Enter);

    let saved = wait(&mut workspace, "o  Open queue");
    assert!(!saved.contains("Added to reading queue"), "{saved}");
    assert!(!saved.contains("In reading queue"), "{saved}");
    assert_eq!(saved.matches("Open queue").count(), 1);
    key(&mut workspace, KeyCode::Char('o'));
    wait(&mut workspace, "Up next  1");
}

#[test]
fn compact_saved_queue_result_preserves_actions_and_the_queue_link() {
    let profile = Profile::new();
    profile.save("2611.34934", "Compact reading", 9, true);
    let mut workspace = profile.workspace();
    prefix(&mut workspace, 'p');

    wait_at(&mut workspace, "Compact reading", 55, 13);
    key(&mut workspace, KeyCode::Char('a'));
    let menu = wait_at(&mut workspace, "Add to queue", 55, 13);
    click(&mut workspace, &menu, "Add to queue", 55, 13);

    let saved = wait_at(&mut workspace, "o  Open queue", 55, 13);
    assert!(saved.contains("Enter  Resume p. 9"), "{saved}");
    assert!(saved.contains("Open queue"), "{saved}");
    let status = saved.lines().last().unwrap();
    assert!(status.contains("Settings"), "{saved}");
    assert!(
        !status.contains("Open queue") && !status.contains("Resume"),
        "{saved}"
    );
    click(&mut workspace, &saved, "Actions", 55, 13);
    let menu = wait_at(&mut workspace, "╭ Actions", 55, 13);
    assert!(menu.contains("Open queue"), "{menu}");
    key(&mut workspace, KeyCode::Esc);

    let tiny = wait_at(&mut workspace, "o  Open queue", 36, 7);
    assert!(tiny.contains("▌   2611.34934v1"), "{tiny}");
    assert!(tiny.contains("Actions"), "{tiny}");
    assert!(tiny.contains("Ctrl-x s"), "{tiny}");
    assert!(tiny.contains("Open queue"), "{tiny}");

    let saved = wait_at(&mut workspace, "Open queue", 55, 13);
    click(&mut workspace, &saved, "Open queue", 55, 13);
    let queue = wait_at(&mut workspace, "Up next", 55, 13);
    assert!(queue.contains("Page 9"), "{queue}");

    key(&mut workspace, KeyCode::Enter);
    let reader = wait_at(&mut workspace, "Page 9 /", 55, 13);
    assert!(reader.contains("a  Actions"), "{reader}");
    assert!(!reader.contains("o  Open queue"), "{reader}");
}

#[test]
fn compact_saved_shows_the_full_queue_failure_and_a_clickable_retry_menu() {
    let profile = Profile::new();
    profile.save("2611.34934", "Compact failed addition", 1, false);
    let mut workspace = profile.workspace();
    prefix(&mut workspace, 'p');
    wait_at(&mut workspace, "Compact failed addition", 55, 13);

    let store = profile.library().join("workspace");
    fs::create_dir_all(&store).unwrap();
    fs::write(store.join("research.json"), b"{broken").unwrap();
    key(&mut workspace, KeyCode::Char('a'));
    wait_at(&mut workspace, "Add to queue", 55, 13);
    key(&mut workspace, KeyCode::Enter);

    let saved = wait_at(
        &mut workspace,
        "Bookmarked. Couldn’t add to queue. Retry.",
        55,
        13,
    );
    assert!(!saved.contains("Open queue"), "{saved}");
    click(&mut workspace, &saved, "Actions", 55, 13);
    wait_at(&mut workspace, "Retry adding to queue", 55, 13);
}

#[test]
fn narrow_up_next_counts_the_full_note_without_clipping_digits() {
    let profile = Profile::new();
    let paper = profile.save_and_queue("2611.34934", "Survey", 1, true);
    let path = profile.notes().join(format!("{}.notes.md", paper.id));
    fs::write(path, "estimate ".repeat(1234)).unwrap();

    let mut workspace = profile.workspace();
    enter_queue(&mut workspace);
    wait(&mut workspace, "Notes  1234 words");

    let narrow = wait_at(&mut workspace, "Page 1", 32, 13);
    assert!(narrow.contains("Notes 1234"), "{narrow}");
}

#[test]
fn full_page_coverage_stays_active_after_undoing_finish() {
    let profile = Profile::new();
    let paper = profile.save_and_queue("2611.34934", "One page", 1, false);
    let path = profile.library().join(format!("{}.json", paper.id));
    let mut record: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    record["progress"] = serde_json::json!({
        "page_count": 1,
        "viewed": [1],
    });
    fs::write(path, serde_json::to_vec(&record).unwrap()).unwrap();

    ResearchStore::new(profile.library())
        .apply_queue(QueueCommand::Opened {
            id: paper.id,
            at: OffsetDateTime::UNIX_EPOCH,
        })
        .unwrap();

    let mut workspace = profile.workspace();
    enter_queue(&mut workspace);
    let active = wait(&mut workspace, "100%");
    assert!(active.contains("Continue reading"), "{active}");
    assert!(!active.contains("Finished"), "{active}");

    key(&mut workspace, KeyCode::Char('F'));
    wait(&mut workspace, "Browse saved papers");
    key(&mut workspace, KeyCode::Char('u'));

    let restored = wait_at(&mut workspace, "100%", 58, 18);
    assert!(restored.contains("Continue reading"), "{restored}");
    assert!(!restored.contains("Finished"), "{restored}");
}

#[test]
fn queue_reopens_at_saved_position_and_restores_finish_through_undo() {
    let profile = Profile::new();
    let edition = profile.save_and_queue("2611.34934", "Reading sequence", 9, true);
    let note = profile.notes().join(format!("{}.notes.md", edition.id));
    fs::write(note, "First thought\n\nCompare the estimates\n").unwrap();

    let mut workspace = profile.workspace();
    enter_queue(&mut workspace);

    let view = wait(&mut workspace, "Notes  5 words");
    assert!(view.contains("Page 9"));
    assert!(view.contains("Reading sequence"));
    assert!(view.contains("Up next"));
    assert!(!view.contains("Compare the estimates"));
    assert!(view.contains("1 to read"), "{view}");
    key(&mut workspace, KeyCode::Enter);

    wait(&mut workspace, "Page 9 /");
    let (_, _, position) = workspace.active_document().unwrap();
    assert_eq!(position.page, 9);

    key(&mut workspace, KeyCode::Esc);
    let queue = wait(&mut workspace, "Continue reading");
    assert!(queue.contains("Reading sequence"));
    assert!(queue.contains("0 to read"), "{queue}");

    let _ = workspace.handle_key(KeyEvent::new(KeyCode::Char('F'), KeyModifiers::SHIFT));
    wait(&mut workspace, "Browse saved papers");
    key(&mut workspace, KeyCode::Char('u'));
    let restored = wait(&mut workspace, "Continue reading");
    assert!(restored.contains("Reading sequence"));
    assert!(restored.contains("Resume p. 9"));

    key(&mut workspace, KeyCode::Char('F'));
    wait(&mut workspace, "Browse saved papers");
    key(&mut workspace, KeyCode::Enter);
    wait(&mut workspace, "Finished");

    let saved = Library::new(profile.library()).load().unwrap();
    assert_eq!(saved.position(&edition.id).unwrap().page, 9);
}

#[test]
fn failed_open_stays_up_next_and_page_one_retry_starts_reading() {
    let profile = Profile::new();
    let edition = profile.save_and_queue("2611.34934", "Offline reading", 1, false);
    let mut workspace = profile.workspace();
    enter_queue(&mut workspace);

    wait(&mut workspace, "Offline reading");
    key(&mut workspace, KeyCode::Enter);
    wait(&mut workspace, "Retry");
    key(&mut workspace, KeyCode::Esc);

    let queue = wait(&mut workspace, "Up next");
    assert!(queue.contains("Offline reading"));
    assert!(!queue.contains("Continue reading"));

    fs::create_dir_all(profile.pdf()).unwrap();
    fs::write(profile.pdf().join(format!("{}.pdf", edition.id)), PDF).unwrap();
    key(&mut workspace, KeyCode::Enter);
    wait(&mut workspace, "Page 1 /");
    key(&mut workspace, KeyCode::Esc);

    let queue = wait(&mut workspace, "Continue reading");
    assert!(queue.contains("Offline reading"));
}

#[test]
fn a_failed_ready_update_can_retry_from_the_queue_without_another_open() {
    let profile = Profile::new();
    let edition = profile.save_and_queue("2611.34934", "Ready update recovery", 1, true);
    let mut workspace = profile.workspace();
    enter_queue(&mut workspace);
    wait(&mut workspace, "Up next");

    let path = profile.library().join("workspace/research.json");
    let previous_state = fs::read(&path).unwrap();
    fs::write(&path, b"{broken").unwrap();
    key(&mut workspace, KeyCode::Enter);

    let reader = wait_at(&mut workspace, "Could not record successful open", 53, 18);
    assert!(reader.contains("Esc  Back"), "{reader}");
    key(&mut workspace, KeyCode::Char('a'));
    wait_at(&mut workspace, "Retry recording open", 53, 18);
    key(&mut workspace, KeyCode::Esc);

    key(&mut workspace, KeyCode::Esc);
    let queue = wait(&mut workspace, "Could not record successful open");
    assert!(queue.contains("Up next"));
    assert!(queue.contains("Retry"));

    fs::write(path, previous_state).unwrap();
    key(&mut workspace, KeyCode::Char('r'));
    wait(&mut workspace, "Continue reading");

    let snapshot = ResearchStore::new(profile.library()).load_queue().unwrap();
    assert_eq!(snapshot.reading()[0].id, edition.id);
}

#[test]
fn both_failed_ready_updates_remain_retryable_for_their_own_editions() {
    let profile = Profile::new();
    let first = profile.save_and_queue("2611.34934", "First failed update", 1, true);
    let second = profile.save_and_queue("2611.34935", "Second failed update", 1, true);
    let mut workspace = profile.workspace();
    enter_queue(&mut workspace);
    wait(&mut workspace, "Up next");

    let path = profile.library().join("workspace/research.json");
    let previous_state = fs::read(&path).unwrap();
    fs::write(&path, b"{broken").unwrap();

    key(&mut workspace, KeyCode::Enter);
    wait(&mut workspace, "Page 1 /");
    key(&mut workspace, KeyCode::Esc);
    wait(&mut workspace, "Could not record successful open");

    key(&mut workspace, KeyCode::Down);
    key(&mut workspace, KeyCode::Enter);
    wait(&mut workspace, "Page 1 /");
    key(&mut workspace, KeyCode::Esc);
    wait(&mut workspace, "Up next");

    fs::write(path, previous_state).unwrap();
    key(&mut workspace, KeyCode::Char('r'));
    wait(&mut workspace, "Continue reading");
    key(&mut workspace, KeyCode::Down);
    key(&mut workspace, KeyCode::Char('r'));

    wait_for_screen(
        &mut workspace,
        WIDTH,
        HEIGHT,
        "both editions started",
        |screen| {
            screen.contains("First failed update")
                && screen.contains("Second failed update")
                && !screen.contains("Up next")
        },
    );
    let queue = ResearchStore::new(profile.library()).load_queue().unwrap();
    assert_eq!(queue.reading()[0].id, second.id);
    assert_eq!(queue.reading()[1].id, first.id);
}

#[test]
fn undo_conflict_refreshes_a_new_exact_edition_saved_by_another_client() {
    let profile = Profile::new();
    profile.save_and_queue("2611.34934", "Original queue item", 1, false);
    let mut workspace = profile.workspace();
    enter_queue(&mut workspace);
    wait(&mut workspace, "Original queue item");

    key(&mut workspace, KeyCode::Char('F'));
    wait(&mut workspace, "Undo");
    profile.save_and_queue("2611.34935", "Another session's edition", 1, false);
    key(&mut workspace, KeyCode::Char('u'));

    wait(&mut workspace, "Queue changed. Review queue.");
    let queue = wait(&mut workspace, "Another session's edition");
    assert!(!queue.contains("Original queue item"));
}

#[test]
fn moving_up_next_keeps_the_selected_edition_and_undo_is_clickable_after_resize() {
    let profile = Profile::new();
    let first = profile.save_and_queue("2611.34934", "First reading", 1, false);
    profile.save_and_queue("2611.34935", "Second reading", 1, false);
    let mut workspace = profile.workspace();
    enter_queue(&mut workspace);

    wait(&mut workspace, "First reading");
    key(&mut workspace, KeyCode::Char('a'));
    let menu = wait(&mut workspace, "Move later");
    click(&mut workspace, &menu, "Move later", WIDTH, HEIGHT);
    wait_for_order(&mut workspace, "Second reading", "First reading");

    key(&mut workspace, KeyCode::Delete);
    assert!(workspace.accepts_paste());
    assert!(!workspace.handle_paste("x".into()));
    let queue = wait(&mut workspace, "First reading");
    assert!(!queue.contains("Undo"), "{queue}");

    key(&mut workspace, KeyCode::Char('x'));
    let queue = wait_at(&mut workspace, "Undo", 55, 13);
    assert!(queue.contains("Second reading"));
    assert!(!queue.contains("First reading"));
    click(&mut workspace, &queue, "Undo", 55, 13);
    wait_for_order(&mut workspace, "Second reading", "First reading");

    let compact = wait_at(&mut workspace, "First reading", 36, 7);
    assert_numbered_row(&compact, "02", "First reading");
    assert!(compact.contains('▌'));
    assert!(compact.contains("Enter  Open"));
    let queue = ResearchStore::new(profile.library()).load_queue().unwrap();
    assert_eq!(queue.up_next()[1].id, first.id);
}

fn click(workspace: &mut Workspace, screen: &str, label: &str, width: u16, height: u16) {
    let (row, line, column) = screen
        .lines()
        .enumerate()
        .find_map(|(row, line)| line.find(label).map(|column| (row, line, column)))
        .unwrap();
    let mouse = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: line[..column].chars().count() as u16,
        row: row as u16,
        modifiers: KeyModifiers::NONE,
    };
    workspace.handle_mouse(mouse, ratatui::layout::Rect::new(0, 0, width, height));
}

fn wait_for_order(workspace: &mut Workspace, first: &str, second: &str) {
    wait_for_screen(
        workspace,
        WIDTH,
        HEIGHT,
        "queue order",
        |screen| matches!((screen.find(first), screen.find(second)), (Some(before), Some(after)) if before < after),
    );
}

struct Profile(TempDir);

impl Profile {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn notes(&self) -> PathBuf {
        let notes = self.library().join("notes");
        fs::create_dir_all(&notes).unwrap();
        notes
    }

    fn library(&self) -> PathBuf {
        self.0.path().join("library")
    }

    fn pdf(&self) -> PathBuf {
        self.0.path().join("pdf")
    }

    fn workspace(&self) -> Workspace {
        Workspace::with_profile(self.library(), self.pdf()).unwrap()
    }

    fn save_and_queue(&self, id: &str, title: &str, page: usize, cached: bool) -> Paper {
        let paper = self.save(id, title, page, cached);
        ResearchStore::new(self.library())
            .apply_queue(QueueCommand::Add {
                id: paper.id.clone(),
                queued_at: OffsetDateTime::UNIX_EPOCH,
                opened_at: None,
            })
            .unwrap();
        paper
    }

    fn save(&self, id: &str, title: &str, page: usize, cached: bool) -> Paper {
        let paper = Paper {
            id: PaperId::new(id, NonZeroU32::MIN),
            title: title.into(),
            authors: vec!["Fixture Author".into()],
            summary: String::new(),
            categories: Vec::new(),
            pdf_url: "http://127.0.0.1:1/offline.pdf".into(),
            published_at: Some(OffsetDateTime::UNIX_EPOCH),
        };
        if cached {
            fs::create_dir_all(self.pdf()).unwrap();
            fs::write(self.pdf().join(format!("{}.pdf", paper.id)), PDF).unwrap();
        }

        let position = ReadingPosition {
            page,
            ..ReadingPosition::default()
        };
        Library::new(self.library())
            .save(paper.clone(), position)
            .unwrap();
        paper
    }
}

fn enter_queue(workspace: &mut Workspace) {
    wait(workspace, "Saved papers");
    prefix(workspace, 'h');
    key(workspace, KeyCode::Down);
    key(workspace, KeyCode::Enter);
}

fn prefix(workspace: &mut Workspace, binding: char) {
    let _ = workspace.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
    key(workspace, KeyCode::Char(binding));
}

fn key(workspace: &mut Workspace, code: KeyCode) {
    let _ = workspace.handle_key(KeyEvent::from(code));
}

fn wait(workspace: &mut Workspace, expected: &str) -> String {
    wait_at(workspace, expected, WIDTH, HEIGHT)
}

fn wait_at(workspace: &mut Workspace, expected: &str, width: u16, height: u16) -> String {
    wait_for_screen(workspace, width, height, expected, |screen| {
        screen.contains(expected)
    })
}

fn wait_for_screen(
    workspace: &mut Workspace,
    width: u16,
    height: u16,
    expected: &str,
    ready: impl Fn(&str) -> bool,
) -> String {
    let deadline = Instant::now() + DEADLINE;
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();

    loop {
        workspace.poll();
        terminal.draw(|frame| workspace.draw(frame)).unwrap();
        let screen = terminal.backend().to_string();

        if ready(&screen) {
            return screen;
        }
        assert!(Instant::now() < deadline, "Missing {expected:?}:\n{screen}");
        thread::sleep(Duration::from_millis(10));
    }
}
