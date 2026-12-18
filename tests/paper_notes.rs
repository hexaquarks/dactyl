use std::fs;
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use didakt::assistant::{Answer, AnswerFuture, AssistantPrompt, AssistantTransport, Passage};
use didakt::discovery::{Completion, FeedResults};
use didakt::library::{Library, ReadingPosition};
use didakt::paper::{Paper, PaperId};
use didakt::paper_notes::PaperNotes;
use didakt::projects::{ProjectCommand, ProjectId};
use didakt::workspace::{Workspace, research::ResearchStore};
use ratatui::{Terminal, backend::TestBackend, layout::Rect, style::Modifier};
use tempfile::TempDir;
use time::OffsetDateTime;
use tokio::sync::oneshot;

const PDF: &[u8] = include_bytes!("fixtures/physical-pages.pdf");
const TIMEOUT: Duration = Duration::from_secs(5);
const EXPANDED_TREE_AREA: Rect = Rect::new(0, 0, 120, 32);
const NOTEBOOK_PROJECT: &str = "Agent audit";

#[test]
fn queue_shortcut_does_not_capture_text_in_chat_notes_or_notebook() {
    use didakt::workspace::research::QueueCommand;

    let profile = Profile::new();
    let project = profile.create_notebook_project();
    let paper = profile.paper(1);
    Library::new(profile.library_dir())
        .save(paper.clone(), ReadingPosition::default())
        .unwrap();
    ResearchStore::new(profile.library_dir())
        .apply_queue(QueueCommand::Add {
            id: paper.id.clone(),
            queued_at: OffsetDateTime::UNIX_EPOCH,
            opened_at: None,
        })
        .unwrap();

    let mut workspace = profile.workspace();
    open(&mut workspace, paper);
    wait_for(&mut workspace, |workspace| {
        screen(workspace).contains("o  Open queue")
    });
    press(&mut workspace, KeyCode::Tab);
    type_text(&mut workspace, "look");
    assert!(screen(&workspace).contains("look"));

    toggle_notes(&mut workspace);
    type_text(&mut workspace, "notes");
    assert!(screen(&workspace).contains("notes"));
    assert!(screen(&workspace).contains("o  Open queue"));

    let mut notebook = profile.workspace();
    open_notebook(&mut notebook);
    wait_for(&mut notebook, |workspace| {
        screen(workspace).contains("Write first note")
    });
    press(&mut notebook, KeyCode::Char('e'));
    type_text(&mut notebook, "notebook");
    press(&mut notebook, KeyCode::Esc);
    wait_for(&mut notebook, |_| {
        fs::read_to_string(profile.notebook_path(project))
            .as_deref()
            .is_ok_and(|text| text == "notebook")
    });
}

#[test]
fn project_notebook_reopens_saved_markdown_and_keeps_paper_notes_separate() {
    let profile = Profile::new();
    let project = profile.create_notebook_project();
    let path = profile.notebook_path(project);
    fs::write(profile.notes_path(1), "# Paper-only notes\n").unwrap();
    let mut workspace = profile.workspace();
    open_notebook(&mut workspace);

    wait_for(&mut workspace, |workspace| {
        screen(workspace).contains("Write first note")
    });
    press(&mut workspace, KeyCode::Char('e'));
    assert!(workspace.handle_paste("# Comparison\n\nBoth papers used the same budget.".into()));
    press(&mut workspace, KeyCode::Esc);
    wait_for(&mut workspace, |_| path.exists());
    wait_for(&mut workspace, |workspace| {
        screen(workspace).contains("e  Edit")
    });

    let mut restarted = profile.workspace();
    open_notebook(&mut restarted);
    wait_for(&mut restarted, |workspace| {
        screen(workspace).contains("Both papers used the same budget.")
    });
    assert_eq!(
        fs::read_to_string(path).unwrap(),
        "# Comparison\n\nBoth papers used the same budget."
    );
    assert_eq!(
        fs::read_to_string(profile.notes_path(1)).unwrap(),
        "# Paper-only notes\n"
    );
}

#[test]
fn paper_identity_keeps_project_removal_feedback_out_of_the_remaining_reader() {
    let profile = Profile::new();
    let library = Library::new(profile.library_dir());
    let first = profile.paper(1);
    let second = profile.paper(2);
    for paper in [&first, &second] {
        library
            .save(paper.clone(), ReadingPosition::default())
            .unwrap();
    }

    fs::write(profile.notes_path(1), "First edition notes").unwrap();
    fs::write(profile.notes_path(2), "Second edition notes").unwrap();

    let store = ResearchStore::new(profile.library_dir());
    let project = store
        .apply_project(ProjectCommand::Create {
            name: NOTEBOOK_PROJECT.into(),
            papers: vec![first.id.clone(), second.id.clone()],
        })
        .unwrap()
        .id;

    let mut workspace = profile.workspace();
    open_notebook(&mut workspace);
    wait_for_text(&mut workspace, "Write first note");
    press(&mut workspace, KeyCode::Esc);
    wait_for_text(&mut workspace, "x  Remove");

    press(&mut workspace, KeyCode::End);
    press(&mut workspace, KeyCode::Char('x'));
    wait_for_text(&mut workspace, "Remove from project?");
    press(&mut workspace, KeyCode::Right);
    press(&mut workspace, KeyCode::Enter);
    wait_for_text(&mut workspace, "Removed from Agent audit");

    let projects = store.load_projects().unwrap();
    assert_eq!(
        projects.get(project).unwrap().papers(),
        std::slice::from_ref(&first.id)
    );

    open_notebook(&mut workspace);
    wait_for_text(&mut workspace, "Write first note");
    press(&mut workspace, KeyCode::Char('p'));
    wait_for_text(&mut workspace, "First edition notes");
    press(&mut workspace, KeyCode::Char('p'));
    wait_for_document(&mut workspace, &first.id);
    prefix(&mut workspace, 'p');

    for (width, height) in [(141, 35), (58, 18)] {
        let reader = screen_at(&workspace, width, height);
        assert!(reader.contains("0601001v1"), "{reader}");
        assert!(!reader.contains("Removed from"), "{reader}");
    }
}

#[test]
fn project_notebooks_share_one_paper_note_without_sharing_synthesis() {
    let profile = Profile::new();
    let paper = profile.paper(1);
    Library::new(profile.library_dir())
        .save(paper.clone(), ReadingPosition::default())
        .unwrap();
    fs::write(profile.notes_path(1), "Original observation").unwrap();
    fs::write(profile.notes_path(2), "Other edition").unwrap();

    let store = ResearchStore::new(profile.library_dir());
    let create_project = |name: &str| {
        store
            .apply_project(ProjectCommand::Create {
                name: name.into(),
                papers: vec![paper.id.clone()],
            })
            .unwrap()
            .id
    };
    let audit = create_project(NOTEBOOK_PROJECT);
    let replication = create_project("Replication");

    let synthesis = "Audit only. [Evidence](didakt://arxiv/astro-ph%2F0601001/v1?p=2)";
    let notebook = profile.notebook_path(audit);
    fs::create_dir_all(notebook.parent().unwrap()).unwrap();
    fs::write(&notebook, synthesis).unwrap();

    let mut workspace = profile.workspace();
    open_notebook(&mut workspace);
    wait_for_text(&mut workspace, "Audit only");

    let short = screen_at(&workspace, 36, 7);
    assert!(short.contains("Audit only"), "{short}");

    let compact = screen_at(&workspace, 36, 10);
    for action in ["Edit", "Paper notes", "Sources", "Back"] {
        assert!(compact.contains(action), "{compact}");
    }

    press(&mut workspace, KeyCode::Char('p'));
    wait_for_text(&mut workspace, "Original observation");

    let results = screen(&workspace);
    assert!(!results.contains("Other edition"), "{results}");
    assert!(!results.contains("Audit only"), "{results}");

    press(&mut workspace, KeyCode::Char('e'));
    type_text(&mut workspace, "Shared ");
    press(&mut workspace, KeyCode::Esc);
    wait_for_text(&mut workspace, "Shared Original observation");

    press(&mut workspace, KeyCode::Esc);
    wait_for_text(&mut workspace, "Audit only");

    press(&mut workspace, KeyCode::Esc);
    wait_for_text(&mut workspace, "x  Remove");
    press(&mut workspace, KeyCode::Char('x'));
    press(&mut workspace, KeyCode::Tab);
    press(&mut workspace, KeyCode::Enter);
    wait_for_text(&mut workspace, "No papers in this project");

    open_notebook(&mut workspace);
    wait_for_text(&mut workspace, "Audit only");

    press(&mut workspace, KeyCode::Char('p'));
    wait_for_text(&mut workspace, "No matching notes");
    press(&mut workspace, KeyCode::Esc);
    wait_for_text(&mut workspace, "Audit only");

    press(&mut workspace, KeyCode::Char('g'));
    assert!(screen(&workspace).contains("astro-ph/0601001v1  p. 2"));
    press(&mut workspace, KeyCode::Enter);
    wait_for_document(&mut workspace, &paper.id);
    assert_eq!(workspace.active_document().unwrap().2.page, 2);

    assert_eq!(fs::read_to_string(notebook).unwrap(), synthesis);
    drop(workspace);

    let mut workspace = profile.workspace();
    wait_for_text(&mut workspace, "Replication");

    // Replication is the last project and its notebook is the last child.
    press(&mut workspace, KeyCode::End);
    press(&mut workspace, KeyCode::Right);
    press(&mut workspace, KeyCode::End);
    press(&mut workspace, KeyCode::Enter);
    wait_for_text(&mut workspace, "Write first note");

    click_label(&mut workspace, "Paper notes");
    wait_for_text(&mut workspace, "Shared Original observation");

    press(&mut workspace, KeyCode::Char('e'));
    type_text(&mut workspace, "Updated ");
    press(&mut workspace, KeyCode::Esc);

    assert_eq!(
        fs::read_to_string(profile.notes_path(1)).unwrap(),
        "Updated Shared Original observation"
    );
    assert_eq!(
        fs::read_to_string(profile.notes_path(2)).unwrap(),
        "Other edition"
    );
    assert!(!profile.notebook_path(replication).exists());
}

#[test]
fn notebook_conflict_keeps_editor_focus_and_recovers_local_bytes() {
    let profile = Profile::new();
    let project = profile.create_notebook_project();
    let path = profile.notebook_path(project);
    let directory = path.parent().unwrap();
    fs::create_dir_all(directory).unwrap();
    fs::write(&path, "Original").unwrap();
    let mut workspace = profile.workspace();
    open_notebook(&mut workspace);
    wait_for(&mut workspace, |workspace| {
        screen(workspace).contains("Original")
    });

    press(&mut workspace, KeyCode::Char('e'));
    assert!(workspace.handle_paste("Local dr".into()));
    press(&mut workspace, KeyCode::Char('a'));
    assert!(workspace.handle_paste("ft ".into()));
    assert!(screen(&workspace).contains("Local draft"));
    let lock = fs::File::create(directory.join(".notebook.lock")).unwrap();
    lock.try_lock().unwrap();
    prefix(&mut workspace, 'r');
    click_label_at(&mut workspace, "Saved papers", EXPANDED_TREE_AREA);
    wait_for(&mut workspace, |workspace| {
        screen(workspace).contains("notebook is locked by another process")
    });
    fs::write(&path, "External result").unwrap();
    lock.unlock().unwrap();
    press_control(&mut workspace, 's');
    wait_for(&mut workspace, |workspace| {
        screen(workspace).contains("notebook changed on disk")
    });
    let tiny = screen_at(&workspace, 36, 7);
    assert!(tiny.contains("Keep recovery copy"), "{tiny}");
    assert!(tiny.contains("Local draft"), "{tiny}");
    assert!(workspace.handle_paste("continued ".into()));
    assert_eq!(fs::read_to_string(&path).unwrap(), "External result");

    press_control(&mut workspace, 'z');
    wait_for(&mut workspace, |workspace| {
        screen(workspace).contains("Draft kept")
    });
    let copy = fs::read_dir(directory)
        .unwrap()
        .map(Result::unwrap)
        .find(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(".didakt-notebook-")
        })
        .unwrap();
    assert_eq!(
        fs::read_to_string(copy.path()).unwrap(),
        "Local draft continued Original"
    );
    let compact = screen_at(&workspace, 55, 13);
    assert!(
        compact.contains(copy.file_name().to_str().unwrap()),
        "{compact}"
    );
    assert!(compact.contains("Beside notebook.md"), "{compact}");

    press(&mut workspace, KeyCode::Esc);
    wait_for(&mut workspace, |workspace| {
        screen(workspace).contains("External result")
    });
    assert_eq!(fs::read_to_string(path).unwrap(), "External result");
}

#[test]
fn notebook_autosaves_the_latest_keyboard_and_paste_edits_without_leaving_the_editor() {
    let profile = Profile::new();
    let project = profile.create_notebook_project();
    let path = profile.notebook_path(project);
    let mut workspace = profile.workspace();
    open_notebook(&mut workspace);
    wait_for(&mut workspace, |workspace| {
        screen(workspace).contains("Write first note")
    });
    press(&mut workspace, KeyCode::Char('e'));

    assert!(workspace.handle_paste("A finding".into()));
    press(&mut workspace, KeyCode::Char('!'));
    wait_for(&mut workspace, |_| {
        fs::read_to_string(&path)
            .as_deref()
            .is_ok_and(|text| text == "A finding!")
    });
    wait_for(&mut workspace, |workspace| {
        screen(workspace).contains("Save")
    });
    assert!(workspace.handle_paste(" More detail.".into()));
    wait_for(&mut workspace, |_| {
        fs::read_to_string(&path)
            .as_deref()
            .is_ok_and(|text| text == "A finding! More detail.")
    });
}

#[test]
fn a_held_notebook_autosave_can_be_retried_without_overwriting_an_external_edit() {
    let profile = Profile::new();
    let project = profile.create_notebook_project();
    let path = profile.notebook_path(project);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "Original").unwrap();
    let lock = fs::File::create(path.with_file_name(".notebook.lock")).unwrap();
    lock.try_lock().unwrap();
    let mut workspace = profile.workspace();
    open_notebook(&mut workspace);
    wait_for(&mut workspace, |workspace| {
        screen(workspace).contains("Original")
    });
    press(&mut workspace, KeyCode::Char('e'));
    assert!(workspace.handle_paste("Local draft ".into()));

    wait_for(&mut workspace, |workspace| {
        screen(workspace).contains("notebook is locked by another process")
    });
    assert_eq!(fs::read_to_string(&path).unwrap(), "Original");
    fs::write(&path, "External").unwrap();
    lock.unlock().unwrap();
    click_label(&mut workspace, "Retry");
    wait_for(&mut workspace, |workspace| {
        screen(workspace).contains("notebook changed on disk")
    });
    assert!(screen(&workspace).contains("Local draft Original"));
    assert_eq!(fs::read_to_string(path).unwrap(), "External");
}

#[cfg(unix)]
#[test]
fn delayed_notebook_recovery_never_reopens_the_editor_against_old_bytes() {
    use std::io::Write;
    use std::process::Command;

    let (_profile, mut workspace, path, copy) = recovered_notebook();
    let external = "A newer version from the other session.";
    fs::remove_file(&path).unwrap();
    assert!(
        Command::new("mkfifo")
            .arg(&path)
            .status()
            .unwrap()
            .success()
    );

    let (opened, reader) = mpsc::channel();
    let fifo = path.clone();
    let writer = thread::spawn(move || {
        opened
            .send(fs::OpenOptions::new().write(true).open(fifo))
            .unwrap();
    });
    press(&mut workspace, KeyCode::Esc);
    let mut fifo = reader.recv_timeout(TIMEOUT).unwrap().unwrap();

    for _ in 0..3 {
        press(&mut workspace, KeyCode::Char('e'));
        press_control(&mut workspace, 's');
    }
    let during_reload = screen(&workspace);
    let replacement = path.with_extension("external");
    fs::write(&replacement, external).unwrap();
    fs::rename(replacement, &path).unwrap();
    fifo.write_all(external.as_bytes()).unwrap();
    drop(fifo);
    writer.join().unwrap();

    assert!(
        during_reload.contains("Loading notebook"),
        "{during_reload}"
    );
    wait_for(&mut workspace, |workspace| {
        screen(workspace).contains(external)
    });
    press(&mut workspace, KeyCode::Char('e'));
    assert!(workspace.handle_paste("Reviewed ".into()));
    press_control(&mut workspace, 's');
    wait_for(&mut workspace, |_| {
        fs::read_to_string(&path).unwrap() == format!("Reviewed {external}")
    });
    assert_eq!(fs::read_to_string(copy).unwrap(), "Local draft Original");
}

#[test]
fn failed_notebook_recovery_reload_offers_retry_and_keeps_the_copy() {
    let (_profile, mut workspace, path, copy) = recovered_notebook();
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    press(&mut workspace, KeyCode::Esc);
    wait_for(&mut workspace, |workspace| {
        screen(workspace).contains("Could not load notebook")
    });
    press(&mut workspace, KeyCode::Char('e'));
    assert!(!workspace.handle_paste("Do not use the stale editor ".into()));

    fs::remove_dir(&path).unwrap();
    fs::write(&path, "External after Retry").unwrap();
    press(&mut workspace, KeyCode::Char('r'));
    wait_for(&mut workspace, |workspace| {
        screen(workspace).contains("External after Retry")
    });
    assert_eq!(fs::read_to_string(copy).unwrap(), "Local draft Original");
}

fn recovered_notebook() -> (Profile, Workspace, PathBuf, PathBuf) {
    let profile = Profile::new();
    let project = profile.create_notebook_project();
    let path = profile.notebook_path(project);
    let directory = path.parent().unwrap();
    fs::create_dir_all(directory).unwrap();
    fs::write(&path, "Original").unwrap();
    let mut workspace = profile.workspace();
    open_notebook(&mut workspace);
    wait_for(&mut workspace, |workspace| {
        screen(workspace).contains("Original")
    });
    press(&mut workspace, KeyCode::Char('e'));
    assert!(workspace.handle_paste("Local draft ".into()));
    fs::write(&path, "External").unwrap();
    press_control(&mut workspace, 's');
    wait_for(&mut workspace, |workspace| {
        screen(workspace).contains("notebook changed on disk")
    });
    press_control(&mut workspace, 'z');
    wait_for(&mut workspace, |workspace| {
        screen(workspace).contains("Draft kept")
    });
    let copy = fs::read_dir(directory)
        .unwrap()
        .map(Result::unwrap)
        .find(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(".didakt-notebook-")
        })
        .unwrap()
        .path();

    (profile, workspace, path, copy)
}

#[test]
fn reopening_a_notebook_never_edits_an_old_snapshot_during_reload() {
    let profile = Profile::new();
    let project = profile.create_notebook_project();
    let path = profile.notebook_path(project);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "Original").unwrap();
    let mut workspace = profile.workspace();
    open_notebook(&mut workspace);
    wait_for(&mut workspace, |workspace| {
        screen(workspace).contains("Original")
    });
    press(&mut workspace, KeyCode::Char('e'));
    prefix(&mut workspace, 'r');
    click_label_at(&mut workspace, "Saved papers", EXPANDED_TREE_AREA);

    fs::write(&path, "External result").unwrap();
    open_notebook(&mut workspace);
    press(&mut workspace, KeyCode::Char('e'));
    assert!(!workspace.handle_paste("Should wait for reload ".into()));
    wait_for(&mut workspace, |workspace| {
        screen(workspace).contains("External result")
    });

    press(&mut workspace, KeyCode::Char('e'));
    assert!(workspace.handle_paste("Reviewed ".into()));
    press(&mut workspace, KeyCode::Esc);
    wait_for(&mut workspace, |_| {
        fs::read_to_string(&path).unwrap() == "Reviewed External result"
    });
}

#[test]
fn held_notebook_lock_retries_a_paper_note_capture_without_rewriting_the_note() {
    let profile = Profile::new();
    let project = profile.create_notebook_project();
    let path = profile.notebook_path(project);
    let directory = path.parent().unwrap();
    fs::create_dir_all(directory).unwrap();
    let lock = fs::File::create(directory.join(".notebook.lock")).unwrap();
    lock.try_lock().unwrap();

    let original = "# Methods\n\nOur note referenced [p. 2].\n";
    fs::write(profile.notes_path(1), original).unwrap();
    let mut workspace = profile.workspace();
    open(&mut workspace, profile.paper(1));
    toggle_notes(&mut workspace);
    press_control(&mut workspace, 'g');
    click_label(&mut workspace, "Send note excerpt to notebook");

    assert!(workspace.handle_paste("A focused excerpt [p. 2].".into()));
    press(&mut workspace, KeyCode::Tab);
    press(&mut workspace, KeyCode::Enter);
    press(&mut workspace, KeyCode::Down);
    press(&mut workspace, KeyCode::Enter);
    press(&mut workspace, KeyCode::Enter);
    press(&mut workspace, KeyCode::Tab);
    press(&mut workspace, KeyCode::Enter);
    wait_for(&mut workspace, |workspace| {
        screen(workspace).contains("Retry append")
    });
    assert!(!path.exists());

    lock.unlock().unwrap();
    press(&mut workspace, KeyCode::Enter);
    wait_for(&mut workspace, |workspace| {
        screen(workspace).contains("Open notebook")
    });
    let markdown = fs::read_to_string(path).unwrap();
    assert_eq!(markdown.matches("A focused excerpt").count(), 1);
    assert!(markdown.contains("didakt://arxiv/astro-ph%2F0601001/v1)"));
    assert!(!markdown.contains("?p="));
    assert_eq!(fs::read_to_string(profile.notes_path(1)).unwrap(), original);
    assert!(screen(&workspace).contains("Our note referenced"));
}

#[test]
fn notebook_vim_returns_to_insert_after_footer_preview_and_cited_page() {
    let profile = Profile::new();
    let project = profile.create_notebook_project();
    let paper = profile.paper(1);
    let path = profile.notebook_path(project);
    let markdown = "Draft\n\n[Source](didakt://arxiv/astro-ph%2F0601001/v1?p=2)";
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, markdown).unwrap();

    let mut workspace = profile.workspace();
    open_notebook(&mut workspace);
    wait_for_text(&mut workspace, "Draft");
    press(&mut workspace, KeyCode::Char('e'));
    change_notes_mode(&mut workspace, KeyCode::Right);
    assert!(screen(&workspace).contains("VIM NORMAL"));

    type_text(&mut workspace, "vl");
    assert!(screen(&workspace).contains("VIM VISUAL"));
    press(&mut workspace, KeyCode::Esc);
    type_text(&mut workspace, "0i");
    assert!(workspace.vim_insert_cursor());
    type_text(&mut workspace, "q?opg ");
    press_control(&mut workspace, 's');
    type_text(&mut workspace, "more ");

    press_control(&mut workspace, 'g');
    assert!(!workspace.vim_insert_cursor());
    press(&mut workspace, KeyCode::Right);
    press(&mut workspace, KeyCode::Enter);
    assert!(!workspace.vim_insert_cursor());
    assert!(screen(&workspace).contains("Ctrl-l  Edit"));
    press(&mut workspace, KeyCode::Esc);
    assert!(workspace.vim_insert_cursor());

    press_control(&mut workspace, 't');
    assert!(!workspace.vim_insert_cursor());
    press(&mut workspace, KeyCode::Enter);
    wait_for_document(&mut workspace, &paper.id);
    assert_eq!(workspace.active_document().unwrap().2.page, 2);

    press(&mut workspace, KeyCode::Esc);
    wait_for_text(&mut workspace, "q?opg more Draft");
    press(&mut workspace, KeyCode::Esc);
    assert!(workspace.vim_insert_cursor());
    type_text(&mut workspace, "text ");
    press(&mut workspace, KeyCode::Esc);
    assert!(screen(&workspace).contains("VIM NORMAL"));
    press(&mut workspace, KeyCode::Esc);
    wait_for_text(&mut workspace, "e  Edit");
    assert_eq!(
        fs::read_to_string(path).unwrap(),
        format!("q?opg more text {markdown}")
    );
}

#[test]
fn notebook_preview_saves_the_draft_before_following_a_link() {
    let profile = Profile::new();
    let project = profile.create_notebook_project();
    let paper = profile.paper(1);
    let path = profile.notebook_path(project);
    let mut workspace = profile.workspace();
    open_notebook(&mut workspace);
    wait_for_text(&mut workspace, "Write first note");
    press(&mut workspace, KeyCode::Enter);

    let markdown = "[Finding](didakt://arxiv/astro-ph%2F0601001/v1?p=2)";
    assert!(workspace.handle_paste(markdown.into()));
    press_control(&mut workspace, 'l');
    click_label_at(&mut workspace, "Finding", Rect::new(0, 0, 58, 18));
    wait_for_document(&mut workspace, &paper.id);
    assert_eq!(fs::read_to_string(path).unwrap(), markdown);

    press(&mut workspace, KeyCode::Esc);
    wait_for_text(&mut workspace, "Ctrl-l  Edit");
    press(&mut workspace, KeyCode::Esc);
    assert!(workspace.handle_paste(" continued".into()));
    assert!(screen(&workspace).contains("continued"));
}

#[test]
fn notebook_sources_keep_the_draft_and_cursor_through_resize_and_reader_return() {
    let profile = Profile::new();
    let project = profile.create_notebook_project();
    let paper = profile.paper(1);
    let path = profile.notebook_path(project);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let markdown = concat!(
        "Draft\n\n",
        "[First](didakt://arxiv/astro-ph%2F0601001/v1?p=1)\n\n",
        "[Missing](didakt://arxiv/astro-ph%2F0601001/v1?p=88)\n\n",
        "[Last](didakt://arxiv/astro-ph%2F0601001/v1?p=3)"
    );
    fs::write(&path, markdown).unwrap();

    let mut workspace = profile.workspace();
    open_notebook(&mut workspace);
    wait_for_text(&mut workspace, "Draft");
    press(&mut workspace, KeyCode::Char('e'));
    assert!(workspace.handle_paste("My ".into()));
    press_control(&mut workspace, 't');

    let split = screen(&workspace);
    assert!(split.contains("My Draft"), "{split}");
    assert!(split.contains("astro-ph/0601001v1  p. 1"), "{split}");
    assert!(!workspace.handle_paste("Unintended".into()));
    press(&mut workspace, KeyCode::Down);
    wait_for_text(&mut workspace, "Page 88 unavailable");
    assert!(workspace.active_document().is_none());

    let compact = screen_at(&workspace, 58, 18);
    assert!(compact.contains("Page 88 unavailable"), "{compact}");
    assert!(screen(&workspace).contains("My Draft"));
    press(&mut workspace, KeyCode::Down);
    press(&mut workspace, KeyCode::Enter);
    wait_for_document(&mut workspace, &paper.id);
    assert_eq!(workspace.active_document().unwrap().2.page, 3);

    press(&mut workspace, KeyCode::Esc);
    wait_for_text(&mut workspace, "My Draft");
    press(&mut workspace, KeyCode::Esc);
    assert!(workspace.handle_paste("revised ".into()));
    press(&mut workspace, KeyCode::Esc);
    wait_for(&mut workspace, |_| {
        fs::read_to_string(&path).unwrap() == format!("My revised {markdown}")
    });
}

#[test]
fn notebook_sources_preserve_the_scrolled_reading_view() {
    let profile = Profile::new();
    let project = profile.create_notebook_project();
    profile.paper(1);
    let path = profile.notebook_path(project);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut markdown = String::new();
    for index in 1..=48 {
        markdown.push_str(&format!("Finding {index}\n\n"));
    }
    markdown.push_str("[Last citation](didakt://arxiv/astro-ph%2F0601001/v1?p=2)");
    fs::write(path, markdown).unwrap();

    let mut workspace = profile.workspace();
    open_notebook(&mut workspace);
    wait_for_text(&mut workspace, "Finding 1");
    press(&mut workspace, KeyCode::End);
    let scrolled = screen(&workspace);
    assert!(scrolled.contains("Last citation"));

    press(&mut workspace, KeyCode::Char('g'));
    let split = screen(&workspace);
    assert!(split.contains("Last citation"), "{split}");
    assert!(split.contains("astro-ph/0601001v1  p. 2"), "{split}");

    press(&mut workspace, KeyCode::Esc);
    assert_eq!(screen(&workspace), scrolled);
}

#[test]
fn compact_notebook_source_links_open_on_click_and_return_to_the_preview() {
    let profile = Profile::new();
    let project = profile.create_notebook_project();
    let path = profile.notebook_path(project);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let paper = profile.paper(1);
    let revised = profile.paper(2);
    fs::write(
        &path,
        concat!(
            "# Findings\n\n[Read one](didakt://arxiv/astro-ph%2F0601001/v1?p=2)\n",
            "\n[Page zero](didakt://arxiv/astro-ph%2F0601001/v1?p=0) ",
            "[External](https://arxiv.org/pdf/astro-ph/0601001v1)\n",
            "\n[Outside the PDF](didakt://arxiv/astro-ph%2F0601001/v1?p=88)\n",
            "\n[Read revision](didakt://arxiv/astro-ph%2F0601001/v2?p=2)\n",
        ),
    )
    .unwrap();
    let mut workspace = profile.workspace();
    open_notebook(&mut workspace);
    wait_for(&mut workspace, |workspace| {
        screen(workspace).contains("Read one")
    });

    let compact = Rect::new(0, 0, 55, 13);
    for invalid in ["Page zero", "External"] {
        click_label_at(&mut workspace, invalid, compact);
        let preview = screen_at(&workspace, compact.width, compact.height);
        assert!(preview.contains("Read one"), "{preview}");
        assert!(workspace.active_document().is_none());
    }
    click_label_at(&mut workspace, "Read one", compact);
    wait_for_document(&mut workspace, &paper.id);
    assert_eq!(workspace.active_document().unwrap().2.page, 2);
    press(&mut workspace, KeyCode::Esc);
    wait_for(&mut workspace, |workspace| {
        screen_at(workspace, compact.width, compact.height).contains("Read one")
    });
    press(&mut workspace, KeyCode::Char('g'));
    assert!(screen_at(&workspace, 36, 7).contains("astro-ph/0601001v1  p. 2"));
    press(&mut workspace, KeyCode::Down);
    press(&mut workspace, KeyCode::Enter);
    wait_for(&mut workspace, |workspace| {
        screen(workspace).contains("PDF has 3 physical pages")
    });
    assert!(workspace.active_document().is_none());
    press(&mut workspace, KeyCode::Esc);
    wait_for(&mut workspace, |workspace| {
        screen_at(workspace, 36, 7).contains("astro-ph/0601001v1  p. 88")
    });
    press(&mut workspace, KeyCode::Down);
    press(&mut workspace, KeyCode::Enter);
    wait_for_document(&mut workspace, &revised.id);
    assert_eq!(workspace.active_document().unwrap().2.page, 2);
}

#[test]
fn hovering_over_notebook_keeps_keyboard_focus_in_the_tree() {
    let profile = Profile::new();
    profile.create_notebook_project();
    let mut workspace = profile.workspace();
    open_notebook(&mut workspace);
    wait_for(&mut workspace, |workspace| {
        screen(workspace).contains("Write first note")
    });
    prefix(&mut workspace, 'r');

    workspace.handle_mouse(
        MouseEvent {
            kind: MouseEventKind::Moved,
            column: 60,
            row: 14,
            modifiers: KeyModifiers::NONE,
        },
        Rect::new(0, 0, 120, 28),
    );
    press(&mut workspace, KeyCode::Char('e'));
    assert!(!workspace.handle_paste("Keyboard focus belongs to the tree.".into()));
}

#[test]
fn reader_notes_retry_reloads_a_previously_unreadable_draft() {
    let profile = Profile::new();
    let path = profile.notes_path(1);
    fs::create_dir_all(&path).unwrap();

    let mut workspace = profile.workspace();
    open(&mut workspace, profile.paper(1));
    toggle_notes(&mut workspace);
    assert!(screen(&workspace).contains("Could not load notes"));

    fs::remove_dir(&path).unwrap();
    fs::write(&path, "Recovered text").unwrap();
    click_label(&mut workspace, "Ctrl-s  Retry");

    let restored = screen(&workspace);
    assert!(restored.contains("Recovered text"));
    assert!(restored.contains("Ctrl-s  Save"));
}

#[test]
fn reader_actions_follow_the_clicked_pane_and_preserve_editor_keys() {
    for area in [Rect::new(0, 0, 120, 28), Rect::new(0, 0, 58, 24)] {
        let profile = Profile::new();
        let mut workspace = profile.workspace();
        open(&mut workspace, profile.paper(1));
        wait_for_text(&mut workspace, "Page 1 / 3");

        press(&mut workspace, KeyCode::Tab);
        type_text(&mut workspace, "a draft");
        press_control(&mut workspace, 'g');
        assert!(screen(&workspace).contains("Add to queue"));
        press(&mut workspace, KeyCode::Esc);
        assert!(screen(&workspace).contains("a draft"));

        toggle_notes(&mut workspace);
        type_text(&mut workspace, "a note");
        click_label_at(&mut workspace, "Ctrl-s  Save", area);
        wait_for(&mut workspace, |_| {
            fs::read_to_string(profile.notes_path(1)).is_ok_and(|note| note == "a note")
        });

        change_notes_mode(&mut workspace, KeyCode::Right);
        type_text(&mut workspace, "a");
        assert!(screen(&workspace).contains("VIM INSERT"));

        click_label_at(&mut workspace, "a  Actions", area);
        let pdf_menu = screen(&workspace);
        assert!(pdf_menu.contains("Add to queue"));
        assert!(!pdf_menu.contains("Insert link"));
        press(&mut workspace, KeyCode::Esc);

        click_label_at(&mut workspace, "Ctrl-g  Actions", area);
        assert!(screen(&workspace).contains("Insert link to PDF page 1"));
        press(&mut workspace, KeyCode::Esc);
        click_label_at(&mut workspace, "Esc  Normal", area);
        let notes = screen(&workspace);
        assert!(notes.contains("VIM NORMAL"));
        assert!(notes.contains("a note"));
    }
}

#[test]
fn notes_open_for_the_loaded_paper_and_accept_a_multiline_draft() {
    let profile = Profile::new();
    let mut workspace = profile.workspace();
    toggle_notes(&mut workspace);
    assert!(!screen(&workspace).contains("AI Chat"));

    open(&mut workspace, profile.paper(1));
    toggle_notes(&mut workspace);
    let markdown = "# Methods\n\n- **Control** (λ)\n    indented\n";
    assert!(workspace.accepts_paste());
    assert!(workspace.handle_paste(markdown.into()));
    assert!(screen(&workspace).contains("Control (λ)"));

    wait_for(&mut workspace, |_| profile.notes_path(1).exists());
    assert_eq!(fs::read_to_string(profile.notes_path(1)).unwrap(), markdown);
    toggle_notes(&mut workspace);
    assert!(!screen(&workspace).contains("Control"));
}

#[test]
fn reader_actions_preserve_the_source_row_when_bookmarking_after_zoom() {
    let profile = Profile::new();
    let paper = profile.paper(1);
    let mut workspace = profile.workspace();
    open(&mut workspace, paper.clone());
    press(&mut workspace, KeyCode::Right);
    wait_for_text(&mut workspace, "Page 2 / 3");

    press(&mut workspace, KeyCode::Down);
    let anchor = workspace.active_document().unwrap().2;
    assert_eq!(anchor.page, 2);
    assert_eq!(anchor.pdf_scroll_row, 1);

    press(&mut workspace, KeyCode::Char('+'));
    wait_for_text(&mut workspace, "120%");

    press(&mut workspace, KeyCode::Char('a'));
    assert!(screen(&workspace).contains("❯ Bookmark"));
    press(&mut workspace, KeyCode::Enter);
    drop(workspace);

    let library = Library::new(profile.library_dir());
    assert_eq!(library.load().unwrap().position(&paper.id), Some(anchor));
}

#[test]
fn bookmarking_before_the_first_frame_does_not_save_a_pending_page_turn() {
    let profile = Profile::new();
    let paper = profile.paper(1);
    let mut workspace = profile.workspace();
    open(&mut workspace, paper.clone());

    // Request page two and open Actions before drawing any reader frame.
    press(&mut workspace, KeyCode::Right);
    press(&mut workspace, KeyCode::Char('a'));
    assert!(screen(&workspace).contains("❯ Bookmark"));
    press(&mut workspace, KeyCode::Enter);
    drop(workspace);

    let library = Library::new(profile.library_dir());
    let saved = library.load().unwrap();
    assert_eq!(saved.position(&paper.id), Some(ReadingPosition::default()));
}

#[test]
fn first_note_membership_retry_preserves_the_sidecar_and_a_competing_save() {
    let profile = Profile::new();
    let paper = profile.paper(1);
    let library = Library::new(profile.library_dir());
    let mut workspace = profile.workspace();
    open(&mut workspace, paper.clone());
    toggle_notes(&mut workspace);

    let lock = profile.library_dir().join(".lock");
    fs::create_dir_all(&lock).unwrap();
    let note = "# First observation";
    assert!(workspace.handle_paste(note.into()));
    press_control(&mut workspace, 'g');
    assert!(screen(&workspace).contains("❯ Bookmark"));
    assert!(workspace.accepts_paste());
    assert!(!workspace.handle_paste("Do not add this to the note".into()));
    press(&mut workspace, KeyCode::Char('x'));
    press(&mut workspace, KeyCode::Esc);
    press_control(&mut workspace, 's');
    assert_eq!(fs::read_to_string(profile.notes_path(1)).unwrap(), note);
    wait_for(&mut workspace, |workspace| {
        screen(workspace).contains("Note saved locally")
    });
    assert!(library.load().unwrap().entries().is_empty());

    fs::remove_dir(lock).unwrap();
    let updated_note = "# First observation\n\nAn edit in another session.";
    fs::write(profile.notes_path(1), updated_note).unwrap();
    let resume = ReadingPosition {
        page: 2,
        pdf_scroll_row: 4,
        pdf_scroll_page_rows: 24,
    };
    library.save(paper.clone(), resume).unwrap();
    press_control(&mut workspace, 'g');
    assert!(screen(&workspace).contains("Retry adding paper to library"));
    press(&mut workspace, KeyCode::Enter);
    wait_for(&mut workspace, |workspace| {
        let view = screen(workspace);
        view.lines()
            .any(|line| line.contains("astro-ph/0601001v1") && line.contains("Bookmarked"))
            && !view.contains("Note saved locally")
    });

    assert_eq!(library.load().unwrap().position(&paper.id), Some(resume));
    assert_eq!(
        fs::read_to_string(profile.notes_path(1)).unwrap(),
        updated_note
    );
}

#[test]
fn retry_from_browse_saves_the_last_displayed_position_for_the_exact_edition() {
    let (profile, mut workspace, paper) = fail_note_membership_after_browse_back();
    press(&mut workspace, KeyCode::Char('a'));
    assert!(screen(&workspace).contains("Retry adding paper to library"));
    press(&mut workspace, KeyCode::Enter);

    wait_for(&mut workspace, |workspace| {
        let view = screen(workspace);
        view.contains("Saved") && !view.contains("Note saved locally") && !view.contains("Saving")
    });
    let library = Library::new(profile.library_dir());
    assert_eq!(library.load().unwrap().position(&paper.id).unwrap().page, 2);
    assert_eq!(
        fs::read_to_string(profile.notes_path(1)).unwrap(),
        "A note before returning to Browse"
    );
    assert!(
        library
            .load()
            .unwrap()
            .position(&profile.paper(2).id)
            .is_none()
    );

    press(&mut workspace, KeyCode::Enter);
    wait_for_document(&mut workspace, &paper.id);
    assert_eq!(workspace.active_document().unwrap().2.page, 2);
}

#[test]
fn saving_and_queueing_from_browse_resolves_failed_first_note_membership() {
    for competing_position in [
        None,
        Some(ReadingPosition {
            page: 3,
            ..ReadingPosition::default()
        }),
    ] {
        let (profile, mut workspace, paper) = fail_note_membership_after_browse_back();
        let library = Library::new(profile.library_dir());
        if let Some(position) = competing_position {
            library.save(paper.clone(), position).unwrap();
        }

        press(&mut workspace, KeyCode::Char('a'));
        assert!(screen(&workspace).contains("Bookmark & queue"));
        press(&mut workspace, KeyCode::Down);
        press(&mut workspace, KeyCode::Enter);
        wait_for(&mut workspace, |workspace| {
            let view = screen(workspace);
            view.contains("o  Open queue") && !view.contains("Note saved locally")
        });

        let saved = library.load().unwrap();
        assert_eq!(
            saved.position(&paper.id).unwrap().page,
            competing_position.map_or(2, |p| p.page)
        );
        assert_eq!(
            fs::read_to_string(profile.notes_path(1)).unwrap(),
            "A note before returning to Browse"
        );
    }
}

#[test]
fn compact_browse_shows_the_full_note_warning_and_a_clickable_retry() {
    let (profile, mut workspace, paper) = fail_note_membership_after_browse_back();
    let wrapped = screen_at(&workspace, 36, 7);
    assert!(wrapped.contains("Note saved locally."), "{wrapped}");
    assert!(wrapped.contains("paper to library"), "{wrapped}");

    let screen_size = Rect::new(0, 0, 55, 13);
    let view = screen_at(&workspace, screen_size.width, screen_size.height);
    assert_eq!(view.matches("Note saved locally.").count(), 1, "{view}");
    let retry = "Retry adding paper to library";
    let (row, column) = view
        .lines()
        .enumerate()
        .find_map(|(row, line)| line.find(retry).map(|column| (row, column)))
        .expect(&view);
    assert!(view.contains(&paper.title), "{view}");

    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: column as u16,
        row: row as u16,
        modifiers: KeyModifiers::NONE,
    };
    assert!(workspace.handle_mouse(click, screen_size));
    wait_for(&mut workspace, |workspace| {
        let view = screen_at(workspace, screen_size.width, screen_size.height);
        view.contains("Saved") && !view.contains("Note saved locally") && !view.contains("Saving")
    });
    let saved = Library::new(profile.library_dir()).load().unwrap();
    assert!(saved.position(&paper.id).is_some());
}

fn fail_note_membership_after_browse_back() -> (Profile, Workspace, Paper) {
    let profile = Profile::new();
    let paper = profile.paper(1);
    let mut workspace = profile.workspace();
    wait_for(&mut workspace, |workspace| {
        screen(workspace).contains("Choose a subject or search papers")
    });

    press(&mut workspace, KeyCode::Char('/'));
    assert!(workspace.handle_paste("cached".into()));
    press(&mut workspace, KeyCode::Enter);
    let query = workspace.take_discovery_update().unwrap();
    assert!(workspace.finish_discovery(Completion {
        generation: query.generation,
        result: Ok(FeedResults::Papers(vec![paper.clone()])),
    }));
    press(&mut workspace, KeyCode::Enter);
    wait_for_document(&mut workspace, &paper.id);

    toggle_notes(&mut workspace);
    fs::create_dir_all(profile.library_dir()).unwrap();
    let lock = fs::File::create(profile.library_dir().join(".lock")).unwrap();
    lock.lock().unwrap();
    assert!(workspace.handle_paste("A note before returning to Browse".into()));
    press_control(&mut workspace, 's');
    prefix(&mut workspace, 'p');
    press(&mut workspace, KeyCode::Right);
    wait_for(&mut workspace, |workspace| {
        let view = screen(workspace);
        view.contains("Page 2 / 3") && !workspace.pdf_graphics_pending()
    });
    workspace.record_pdf_presentation();

    let record = profile.library_dir().join("astro-ph_0601001v1.json");
    fs::write(&record, "{").unwrap();
    press(&mut workspace, KeyCode::Esc);
    drop(lock);
    wait_for(&mut workspace, |workspace| {
        screen(workspace).contains("Note saved locally")
    });
    assert_eq!(fs::read_to_string(&record).unwrap(), "{");
    fs::remove_file(record).unwrap();

    (profile, workspace, paper)
}

#[test]
fn an_open_save_action_preserves_resume_when_note_membership_fails_mid_picker() {
    let profile = Profile::new();
    let paper = profile.paper(1);
    let library = Library::new(profile.library_dir());
    let mut workspace = profile.workspace();
    open(&mut workspace, paper.clone());
    toggle_notes(&mut workspace);

    let lock = profile.library_dir().join(".lock");
    fs::create_dir_all(&lock).unwrap();
    assert!(workspace.handle_paste("First note while Actions is open".into()));
    press_control(&mut workspace, 'g');
    assert!(screen(&workspace).contains("❯ Bookmark"));
    wait_for(&mut workspace, |workspace| {
        screen(workspace).contains("Note saved locally")
    });

    fs::remove_dir(lock).unwrap();
    let resume = ReadingPosition {
        page: 2,
        pdf_scroll_row: 3,
        pdf_scroll_page_rows: 20,
    };
    library.save(paper.clone(), resume).unwrap();
    press(&mut workspace, KeyCode::Enter);
    drop(workspace);

    assert_eq!(library.load().unwrap().position(&paper.id), Some(resume));
}

#[test]
fn quitting_after_a_first_note_reports_failed_membership_before_exiting() {
    let profile = Profile::new();
    let mut workspace = profile.workspace();
    open(&mut workspace, profile.paper(1));
    toggle_notes(&mut workspace);

    let lock = profile.library_dir().join(".lock");
    fs::create_dir_all(&lock).unwrap();
    let note = "A first note entered immediately before quitting";
    assert!(workspace.handle_paste(note.into()));
    press_control(&mut workspace, 'q');

    wait_for(&mut workspace, |workspace| {
        screen(workspace).contains("Note saved locally")
    });
    assert!(!workspace.quit_confirmed());
    assert_eq!(fs::read_to_string(profile.notes_path(1)).unwrap(), note);
    let compact = screen_at(&workspace, 55, 13);
    assert!(
        compact.contains("Note saved locally. Retry adding paper to library"),
        "{compact}"
    );
    for height in [7, 9, 10] {
        let tiny = screen_at(&workspace, 36, height);
        assert!(tiny.contains("Note saved locally."), "{tiny}");
        assert!(tiny.contains("paper to library"), "{tiny}");
    }

    let quit = KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL);
    assert_eq!(workspace.handle_key(quit), ControlFlow::Break(()));
}

#[test]
fn quitting_after_a_first_note_finishes_when_membership_is_saved() {
    let profile = Profile::new();
    let paper = profile.paper(1);
    let mut workspace = profile.workspace();
    open(&mut workspace, paper.clone());
    toggle_notes(&mut workspace);

    let note = "A first note saved before the terminal closes";
    assert!(workspace.handle_paste(note.into()));
    press_control(&mut workspace, 'q');
    wait_for(&mut workspace, Workspace::quit_confirmed);

    assert_eq!(fs::read_to_string(profile.notes_path(1)).unwrap(), note);
    let library = Library::new(profile.library_dir());
    assert!(library.load().unwrap().position(&paper.id).is_some());
}

#[test]
fn attaching_and_saving_a_blank_note_keeps_the_edition_unsaved() {
    let profile = Profile::new();
    let mut workspace = profile.workspace();
    open(&mut workspace, profile.paper(1));
    toggle_notes(&mut workspace);
    assert!(workspace.handle_paste("  \n".into()));
    press_control(&mut workspace, 's');
    drop(workspace);

    let library = Library::new(profile.library_dir());
    assert!(library.load().unwrap().entries().is_empty());
}

#[test]
fn hybrid_notes_edit_the_active_source_line_and_preserve_blank_lines() {
    let profile = Profile::new();
    let path = profile.notes_path(1);
    let source = "# Methods\n\n**signal** baseline\n\n- [Smith](https://example.org)\n";
    fs::write(&path, source).unwrap();

    let mut workspace = profile.workspace();
    open(&mut workspace, profile.paper(1));
    toggle_notes(&mut workspace);
    change_notes_mode(&mut workspace, KeyCode::Right);
    let view = screen(&workspace);
    assert!(view.contains("VIM NORMAL"));
    assert!(view.contains("# Methods"));
    assert!(view.contains("signal baseline"));
    assert!(view.contains("Smith (https://example.org)"));

    press(&mut workspace, KeyCode::Char('j'));
    let blank = screen(&workspace);
    assert!(!blank.contains("# Methods"));
    assert!(!blank.contains("**signal**"));
    press(&mut workspace, KeyCode::Char('j'));
    assert!(screen(&workspace).contains("**signal** baseline"));

    press(&mut workspace, KeyCode::Home);
    type_text(&mut workspace, "wwbi");
    assert!(screen(&workspace).contains("VIM INSERT"));
    type_text(&mut workspace, "strong ");
    press(&mut workspace, KeyCode::Esc);
    let navigation = screen(&workspace);
    assert!(navigation.contains("**strong signal** baseline"));
    assert!(navigation.contains("VIM NORMAL"));

    press(&mut workspace, KeyCode::Char('k'));
    assert!(screen(&workspace).contains("strong signal baseline"));
    let expected = source.replace("**signal**", "**strong signal**");
    wait_for(&mut workspace, |_| {
        fs::read_to_string(&path).as_deref().ok() == Some(&expected)
    });
    assert!(workspace.active_document().is_some());

    press(&mut workspace, KeyCode::Char('i'));
    change_notes_mode(&mut workspace, KeyCode::Left);
    assert!(!screen(&workspace).contains("VIM "));
    change_notes_mode(&mut workspace, KeyCode::Right);
    assert!(screen(&workspace).contains("VIM NORMAL"));
}

fn run_note_action(workspace: &mut Workspace, label: &str) {
    press_control(workspace, 'g');
    let menu = screen(workspace);
    let selected = menu.find("❯ ").expect("selected action");
    let target = menu
        .find(label)
        .unwrap_or_else(|| panic!("{label}\n{menu}"));

    for _ in 0..menu[selected..target].matches('\n').count() {
        press(workspace, KeyCode::Down);
    }

    assert!(screen(workspace).contains(&format!("❯ {label}")));
    press(workspace, KeyCode::Enter);
}

#[test]
fn page_link_follows_the_displayed_edition_without_moving_the_note_caret() {
    let profile = Profile::new();
    let mut workspace = profile.workspace();
    open(&mut workspace, profile.paper(2));
    wait_for_reader_page(&mut workspace, 1);

    toggle_notes(&mut workspace);
    let before = "Observation λ\n".repeat(40);
    assert!(workspace.handle_paste(format!("{before}β tail")));
    press(&mut workspace, KeyCode::Home);
    press(&mut workspace, KeyCode::Right);
    run_note_action(&mut workspace, "Insert link to PDF page 1");

    prefix(&mut workspace, 'p');
    press(&mut workspace, KeyCode::Right);
    wait_for_reader_page(&mut workspace, 2);
    press_control(&mut workspace, 'j');
    let visible_rows = screen(&workspace).matches("Observation λ").count();
    assert!(visible_rows > 0);
    run_note_action(&mut workspace, "Go to PDF page 1");
    wait_for_reader_page(&mut workspace, 1);

    assert_eq!(
        screen(&workspace).matches("Observation λ").count(),
        visible_rows
    );
    type_text(&mut workspace, "!");
    press_control(&mut workspace, 's');
    let link = "[arXiv astro-ph/0601001v2, p. 1](didakt://arxiv/astro-ph%2F0601001/v2?p=1)";
    let path = profile.notes_path(2);
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        format!("{before}β{link}! tail")
    );

    press_control(&mut workspace, 'u');
    press_control(&mut workspace, 'u');
    press_control(&mut workspace, 's');
    assert_eq!(fs::read_to_string(path).unwrap(), format!("{before}β tail"));
}

#[test]
fn page_link_preserves_vim_mode_and_undo() {
    let profile = Profile::new();
    let path = profile.notes_path(1);
    fs::write(&path, "tail").unwrap();

    let mut workspace = profile.workspace();
    open(&mut workspace, profile.paper(1));
    press(&mut workspace, KeyCode::Right);
    wait_for_reader_page(&mut workspace, 2);
    toggle_notes(&mut workspace);
    change_notes_mode(&mut workspace, KeyCode::Right);

    run_note_action(&mut workspace, "Insert link to PDF page 2");
    let normal = screen(&workspace);
    assert!(normal.contains("VIM NORMAL"));
    assert!(normal.contains("Cached reading paper, p. 2"), "{normal}");
    assert!(!normal.contains("didakt://"));

    prefix(&mut workspace, 'p');
    press(&mut workspace, KeyCode::Left);
    wait_for_reader_page(&mut workspace, 1);
    press_control(&mut workspace, 'j');
    run_note_action(&mut workspace, "Go to PDF page 2");
    wait_for_reader_page(&mut workspace, 2);

    type_text(&mut workspace, "u");
    press_control(&mut workspace, 's');
    assert_eq!(fs::read_to_string(path).unwrap(), "tail");

    type_text(&mut workspace, "iImportant!");
    run_note_action(&mut workspace, "Insert link to PDF page 2");
    assert!(screen(&workspace).contains("VIM INSERT"));
    run_note_action(&mut workspace, "Go to PDF page 2");
    press_control(&mut workspace, 's');
    assert!(
        fs::read_to_string(profile.notes_path(1))
            .unwrap()
            .starts_with("Important! [arXiv")
    );
}

#[test]
fn click_page_links_on_the_editing_line_and_rendered_lines_without_moving_the_caret() {
    let profile = Profile::new();
    let mut workspace = profile.workspace();
    open(&mut workspace, profile.paper(1));
    toggle_notes(&mut workspace);

    let text = concat!(
        "**First** [one](didakt://arxiv/astro-ph%2F0601001/v1?p=1)\n",
        "Next [two](didakt://arxiv/astro-ph%2F0601001/v1?p=2) tail"
    );
    assert!(workspace.handle_paste(text.to_owned()));
    let notes = screen(&workspace);
    assert!(notes.contains("Cached reading paper, p. 1"), "{notes}");
    assert!(notes.contains("Cached reading paper, p. 2"), "{notes}");
    assert!(!notes.contains("didakt://"));

    click_label(&mut workspace, "p. 2");
    wait_for_reader_page(&mut workspace, 2);
    click_label(&mut workspace, "p. 1");
    wait_for_reader_page(&mut workspace, 1);

    type_text(&mut workspace, "!");
    press_control(&mut workspace, 's');
    assert_eq!(
        fs::read_to_string(profile.notes_path(1)).unwrap(),
        format!("{text}!")
    );
}

#[test]
fn compact_page_link_click_reveals_the_pdf_and_preserves_a_vim_insert() {
    let profile = Profile::new();
    let mut paper = profile.paper(1);
    paper.title = "Calibration of deep sky observations across three instruments".into();
    let mut workspace = profile.workspace();
    open(&mut workspace, paper);
    toggle_notes(&mut workspace);
    change_notes_mode(&mut workspace, KeyCode::Right);

    type_text(&mut workspace, "i");
    let text = "Compare with the first survey [two](didakt://arxiv/astro-ph%2F0601001/v1?p=2)";
    assert!(workspace.handle_paste(text.to_owned()));
    let compact = Rect::new(0, 0, 58, 18);
    let notes = screen_at(&workspace, compact.width, compact.height);
    assert!(notes.contains("…"), "{notes}");
    assert!(!notes.contains("didakt://"));

    click_label_at(&mut workspace, "p. 2", compact);
    wait_for(&mut workspace, |app| {
        screen_at(app, compact.width, compact.height).contains("Page 2 / 3")
    });

    press_control(&mut workspace, 'j');
    assert!(screen_at(&workspace, compact.width, compact.height).contains("VIM INSERT"));
    type_text(&mut workspace, "!");
    press_control(&mut workspace, 's');
    assert_eq!(
        fs::read_to_string(profile.notes_path(1)).unwrap(),
        format!("{text}!")
    );
}

#[test]
fn page_link_actions_ignore_invalid_or_unavailable_targets() {
    let profile = Profile::new();
    let mut workspace = profile.workspace();
    open(&mut workspace, profile.paper(1));
    toggle_notes(&mut workspace);

    for text in [
        "[missing page](didakt://arxiv/astro-ph%2F0601001/v1)",
        "[wrong edition](didakt://arxiv/astro-ph%2F0601001/v2?p=2)",
        "[outside](didakt://arxiv/astro-ph%2F0601001/v1?p=99)",
        "[invalid](didakt://arxiv/astro-ph%2F0601001/v1?p=0)",
        "`[code](didakt://arxiv/astro-ph%2F0601001/v1?p=2)`",
    ] {
        assert!(workspace.handle_paste(format!("\n{text}")));
        press(&mut workspace, KeyCode::Left);
        press_control(&mut workspace, 'g');
        let menu = screen(&workspace);
        assert!(menu.contains("Insert link to PDF page 1"));
        assert!(!menu.contains("Go to PDF page"), "{text}");
        press(&mut workspace, KeyCode::Esc);
        press(&mut workspace, KeyCode::End);
    }
}

#[test]
fn hybrid_notes_refresh_after_scrolling_pasting_and_undoing_outside_the_first_window() {
    const EDIT_ROW: usize = 80;

    let profile = Profile::new();
    let path = profile.notes_path(1);
    let source = (0..100)
        .map(|index| format!("## *Row {index:03}*\n"))
        .collect::<String>();
    fs::write(&path, &source).unwrap();

    let mut workspace = profile.workspace();
    open(&mut workspace, profile.paper(1));
    toggle_notes(&mut workspace);
    assert!(screen(&workspace).contains("## *Row 000*"));

    for _ in 0..EDIT_ROW {
        press(&mut workspace, KeyCode::Down);
    }

    assert!(screen_at(&workspace, 100, 20).contains("## *Row 080*"));

    assert!(workspace.handle_paste("**Edited**\n".into()));
    let edited = screen_at(&workspace, 100, 20);
    assert!(edited.contains("Edited"));
    assert!(edited.contains("## *Row 080*"));

    press_control(&mut workspace, 'u');
    press(&mut workspace, KeyCode::Up);
    let restored = screen_at(&workspace, 100, 20);
    assert!(!restored.contains("Edited"));
    assert!(restored.contains("## *Row 079*"));
    assert!(restored.contains("## Row 080"));

    for _ in 0..EDIT_ROW - 1 {
        press(&mut workspace, KeyCode::Up);
    }

    assert!(screen(&workspace).contains("## *Row 000*"));

    press_control(&mut workspace, 's');
    assert_eq!(fs::read_to_string(path).unwrap(), source);
}

#[test]
fn vim_insert_cursor_tracks_wrapped_text_and_hides_outside_insert() {
    let profile = Profile::new();
    let source = format!("{}λ\n", "survey ".repeat(25));
    fs::write(profile.notes_path(1), source).unwrap();

    let mut workspace = profile.workspace();
    open(&mut workspace, profile.paper(1));
    toggle_notes(&mut workspace);
    change_notes_mode(&mut workspace, KeyCode::Right);

    let mut terminal = Terminal::new(TestBackend::new(60, 16)).unwrap();
    let mut render = |workspace: &Workspace| {
        terminal.draw(|frame| workspace.draw(frame)).unwrap();
        let backend = terminal.backend();
        assert_eq!(backend.cursor_visible(), workspace.vim_insert_cursor());
        backend.clone()
    };

    type_text(&mut workspace, "$");
    let normal = render(&workspace);
    assert!(!normal.cursor_visible());
    let block = normal
        .buffer()
        .content()
        .iter()
        .find(|cell| cell.symbol() == "λ")
        .unwrap();
    assert_eq!(block.bg, didakt::theme::FOCUS);

    type_text(&mut workspace, "i");
    let insert = render(&workspace);
    assert!(insert.cursor_visible());
    let caret = &insert.buffer()[insert.cursor_position()];
    assert_eq!(caret.symbol(), "λ");
    assert_eq!(caret.fg, didakt::theme::GREEN);
    assert!(caret.modifier.contains(Modifier::UNDERLINED));

    prefix(&mut workspace, 's');
    assert!(!render(&workspace).cursor_visible());
    press(&mut workspace, KeyCode::Esc);
    assert!(render(&workspace).cursor_visible());

    press(&mut workspace, KeyCode::Esc);
    type_text(&mut workspace, "v");
    assert!(!render(&workspace).cursor_visible());

    press(&mut workspace, KeyCode::Esc);
    type_text(&mut workspace, "ji");
    let blank = render(&workspace);
    assert!(blank.cursor_visible());
    assert_eq!(blank.buffer()[blank.cursor_position()].symbol(), " ");

    change_notes_mode(&mut workspace, KeyCode::Left);
    assert!(!render(&workspace).cursor_visible());
}

#[test]
fn vim_routes_search_changes_and_undo_through_the_paper_draft() {
    let profile = Profile::new();
    let path = profile.notes_path(1);
    let original = "survey one\nsurvey two\nend";
    fs::write(&path, original).unwrap();

    let mut workspace = profile.workspace();
    open(&mut workspace, profile.paper(1));
    toggle_notes(&mut workspace);
    change_notes_mode(&mut workspace, KeyCode::Right);

    type_text(&mut workspace, "/");
    assert!(workspace.handle_paste("two".into()));
    assert!(screen(&workspace).contains("/two"));
    press(&mut workspace, KeyCode::Enter);
    type_text(&mut workspace, "ciwβ");
    press(&mut workspace, KeyCode::Esc);
    type_text(&mut workspace, "k.");
    press_control(&mut workspace, 's');
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "survey β\nsurvey β\nend"
    );

    type_text(&mut workspace, "2u");
    press_control(&mut workspace, 's');
    assert_eq!(fs::read_to_string(&path).unwrap(), original);

    press_control(&mut workspace, 'r');
    press_control(&mut workspace, 'd');
    assert!(screen(&workspace).contains("VIM NORMAL"));
    press_control(&mut workspace, 's');
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "survey one\nsurvey β\nend"
    );

    type_text(&mut workspace, "ggd");
    press(&mut workspace, KeyCode::Esc);
    type_text(&mut workspace, "Vj");
    assert!(screen(&workspace).contains("VIM V-LINE"));
    change_notes_mode(&mut workspace, KeyCode::Left);
    type_text(&mut workspace, "dd");
    press_control(&mut workspace, 's');
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "survey one\nddsurvey β\nend"
    );
}

#[test]
fn standard_notes_type_directly_and_preserve_source_bytes_through_undo() {
    let profile = Profile::new();
    let path = profile.notes_path(1);
    let markdown = "# Methods\r\n\r\n**Control** [PDF p. 2]  \r\n";
    fs::write(&path, markdown).unwrap();
    let mut workspace = profile.workspace();
    open(&mut workspace, profile.paper(1));
    toggle_notes(&mut workspace);

    let notes = screen(&workspace);
    assert!(notes.contains("Control [PDF p. 2]"), "{notes}");
    assert!(!notes.contains("**Control**"), "{notes}");
    assert!(!notes.contains("VIM "));
    assert!(!notes.contains("Ctrl+L  Preview"));

    press(&mut workspace, KeyCode::Right);
    type_text(&mut workspace, "ij");
    assert!(screen(&workspace).contains("#ij Methods"));
    assert!(!screen(&workspace).contains("❯ Bookmark"));

    press_control(&mut workspace, 'u');
    press_control(&mut workspace, 'u');
    assert!(screen(&workspace).contains("# Methods"));
    press_control(&mut workspace, 's');
    assert_eq!(fs::read_to_string(&path).unwrap(), markdown);
}

#[test]
fn notes_tab_preserves_selected_text_and_accepts_shift_tab_as_a_modifier() {
    let profile = Profile::new();
    let path = profile.notes_path(1);
    let markdown = "- Parent\n- 子λ";
    fs::write(&path, markdown).unwrap();

    let mut workspace = profile.workspace();
    open(&mut workspace, profile.paper(1));
    toggle_notes(&mut workspace);
    press(&mut workspace, KeyCode::Down);
    press(&mut workspace, KeyCode::End);

    let select_left = KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT);
    assert_eq!(workspace.handle_key(select_left), ControlFlow::Continue(()));
    press(&mut workspace, KeyCode::Tab);
    press_control(&mut workspace, 's');
    assert_eq!(fs::read_to_string(&path).unwrap(), "- Parent\n    - 子λ");

    let shift_tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::SHIFT);
    assert_eq!(workspace.handle_key(shift_tab), ControlFlow::Continue(()));
    press_control(&mut workspace, 's');
    assert_eq!(fs::read_to_string(&path).unwrap(), markdown);
}

#[test]
fn conflict_keeps_the_draft_and_prevents_switching_papers() {
    let profile = Profile::new();
    let path = profile.notes_path(1);
    fs::write(&path, "# Original").unwrap();
    let mut workspace = profile.workspace();
    open(&mut workspace, profile.paper(1));
    toggle_notes(&mut workspace);

    fs::write(&path, "# External edit").unwrap();
    workspace.handle_paste("Draft ".into());
    let next_paper = profile.paper(2);
    workspace.open(next_paper.clone());
    wait_for_document(&mut workspace, &profile.paper(1).id);

    let view = screen_at(&workspace, 48, 12);
    assert!(view.contains("notes changed on"), "{view}");
    assert!(view.contains("disk"), "{view}");
    assert!(view.contains("Draft # Original"), "{view}");
    assert_eq!(fs::read_to_string(&path).unwrap(), "# External edit");
    assert!(!profile.notes_path(2).exists());

    press_control(&mut workspace, 'z');
    assert!(screen(&workspace).contains("Draft kept"));
    let recovery = fs::read_dir(profile.library_dir().join("notes"))
        .unwrap()
        .filter_map(Result::ok)
        .find(|file| {
            file.file_name()
                .to_string_lossy()
                .starts_with(".didakt-notes-")
        })
        .expect("notes recovery copy");
    assert_eq!(
        fs::read_to_string(recovery.path()).unwrap(),
        "Draft # Original"
    );

    open(&mut workspace, next_paper);
    assert_eq!(fs::read_to_string(&path).unwrap(), "# External edit");
}

#[test]
fn very_short_notes_keep_the_active_draft_visible() {
    let profile = Profile::new();
    let mut workspace = profile.workspace();
    open(&mut workspace, profile.paper(1));
    toggle_notes(&mut workspace);

    assert!(workspace.handle_paste("# Visible draft".into()));
    let editor = screen_at(&workspace, 48, 5);
    assert!(editor.contains("# Visible draft"), "{editor}");
}

#[test]
fn forced_terminal_cleanup_keeps_a_recovery_copy_if_the_sidecar_changed() {
    let profile = Profile::new();
    let path = profile.notes_path(1);
    fs::write(&path, "Original").unwrap();
    let mut workspace = profile.workspace();
    open(&mut workspace, profile.paper(1));
    toggle_notes(&mut workspace);

    assert!(workspace.handle_paste("Local draft ".into()));
    fs::write(&path, "External edit").unwrap();
    let error = workspace.finish_notes().unwrap_err().to_string();

    let (_, recovery_path) = error.rsplit_once("Draft kept at ").expect(&error);
    assert_eq!(
        fs::read_to_string(recovery_path).unwrap(),
        "Local draft Original"
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), "External edit");
}

#[test]
fn toggling_notes_preserves_the_chat_draft_and_a_reply_that_finishes_while_hidden() {
    let profile = Profile::new();
    let (requests, replies) = mpsc::channel();
    let mut workspace = profile
        .workspace()
        .with_assistant_transport(HeldReply(requests));
    open(&mut workspace, profile.paper(1));
    press(&mut workspace, KeyCode::Tab);
    type_text(&mut workspace, "Existing question");

    toggle_notes(&mut workspace);
    toggle_notes(&mut workspace);
    assert!(screen(&workspace).contains("Existing question"));

    press(&mut workspace, KeyCode::Enter);
    let (question, reply) = replies.recv_timeout(TIMEOUT).unwrap();
    assert_eq!(question, "Existing question");
    toggle_notes(&mut workspace);

    reply
        .send(Answer {
            passages: vec![Passage {
                text: "Reply while hidden".into(),
                pages: vec![1],
            }],
            evidence_limit: String::new(),
        })
        .unwrap();
    workspace.poll();
    assert!(screen(&workspace).contains("AI Chat  |  Notes"));
    assert!(!screen(&workspace).contains("Reply while hidden"));

    toggle_notes(&mut workspace);
    wait_for(&mut workspace, |workspace| {
        screen(workspace).contains("Reply while hidden")
    });
    assert!(replies.try_recv().is_err());
}

struct HeldReply(mpsc::Sender<(String, oneshot::Sender<Answer>)>);

impl AssistantTransport for HeldReply {
    fn answer<'a>(&'a self, prompt: &'a AssistantPrompt) -> AnswerFuture<'a> {
        Box::pin(async move {
            let input: serde_json::Value = serde_json::from_str(&prompt.input).unwrap();
            let question = input["question"].as_str().unwrap().to_owned();
            let (reply, response) = oneshot::channel();
            self.0.send((question, reply)).unwrap();

            Ok(response.await.unwrap())
        })
    }
}

#[test]
fn first_notes_access_transfers_all_editions_without_startup_writes() {
    let profile = Profile::new();
    let library = profile.library_dir();
    let cache = profile.cache_dir();
    let saved = profile.paper(1);
    let other = profile.paper(2);
    Library::new(library.clone())
        .save(saved.clone(), ReadingPosition::default())
        .unwrap();

    let first = profile.pdf_path(1).with_extension("notes.md");
    let second = profile.pdf_path(2).with_extension("notes.md");
    let original = "# Exact edition\r\n\r\n[PDF p. 2] λ  \r\n";
    fs::write(&first, original).unwrap();
    fs::write(&second, "Unbookmarked").unwrap();
    fs::remove_file(profile.pdf_path(2)).unwrap();
    fs::write(cache.join("2501.01234v3.notes.md"), " \n").unwrap();
    fs::write(cache.join(".didakt-notes-recovery.md"), "Separate draft").unwrap();

    let mut workspace = profile.workspace();
    open(&mut workspace, saved.clone());
    let store = PaperNotes::with_profile(&library, &cache);
    let expected = [saved.id.clone(), other.id.clone()].into_iter().collect();
    assert_eq!(store.ids().unwrap(), expected);
    assert_eq!(fs::read_dir(library.join("notes")).unwrap().count(), 0);

    toggle_notes(&mut workspace);
    assert!(screen(&workspace).contains("Exact edition"));
    assert_eq!(fs::read_to_string(&first).unwrap(), original);
    assert_eq!(fs::read_to_string(profile.notes_path(1)).unwrap(), original);
    let modified = fs::metadata(&first).unwrap().modified().unwrap();
    assert_eq!(
        fs::metadata(profile.notes_path(1))
            .unwrap()
            .modified()
            .unwrap(),
        modified
    );

    drop(workspace);
    fs::remove_dir_all(&cache).unwrap();
    let restarted = PaperNotes::with_profile(&library, &cache);
    let notes = restarted.list().unwrap();
    assert_eq!(notes.len(), 2);
    assert!(
        notes
            .iter()
            .any(|note| note.paper == saved && note.markdown == original)
    );
    let orphan = notes.iter().find(|note| note.paper.id == other.id).unwrap();
    assert_eq!(orphan.paper.title, other.id.to_string());
    assert_eq!(orphan.markdown, "Unbookmarked");
    assert_eq!(Library::new(library).load().unwrap().entries().len(), 1);
}

#[test]
fn transfer_retains_both_conflicting_versions_and_never_replays_the_cache() {
    let profile = Profile::new();
    let paper = profile.paper(1);
    let sidecar = profile.pdf_path(1).with_extension("notes.md");
    fs::write(&sidecar, "Original sidecar").unwrap();
    fs::write(profile.notes_path(1), "Independent edit").unwrap();

    let store = PaperNotes::with_profile(&profile.library_dir(), &profile.cache_dir());
    assert_eq!(store.read(&paper.id).unwrap().unwrap(), "Independent edit");
    let (_, warnings) = store.list_with_warnings().unwrap();
    assert!(
        warnings
            .iter()
            .any(|warning| warning.contains("notes/conflicts"))
    );
    assert_eq!(fs::read_to_string(&sidecar).unwrap(), "Original sidecar");

    let conflict = profile
        .library_dir()
        .join("notes/conflicts/astro-ph_0601001v1.notes.md");
    assert_eq!(fs::read_to_string(&conflict).unwrap(), "Original sidecar");
    let mut workspace = profile.workspace();
    open(&mut workspace, paper);
    toggle_notes(&mut workspace);
    assert!(screen(&workspace).contains("Conflicting copy"));
    assert!(screen(&workspace).contains("Independent edit"));
    drop(workspace);

    fs::write(&sidecar, "Later cache edit").unwrap();
    fs::write(profile.notes_path(1), "New writing").unwrap();
    let restarted = PaperNotes::with_profile(&profile.library_dir(), &profile.cache_dir());
    assert_eq!(restarted.list().unwrap()[0].markdown, "New writing");
    assert_eq!(fs::read_to_string(conflict).unwrap(), "Original sidecar");
}

#[test]
fn damaged_notes_and_metadata_do_not_hide_other_editions() {
    let profile = Profile::new();
    let store = PaperNotes::with_profile(&profile.library_dir(), &profile.cache_dir());
    let metadata = profile.notes_path(1).with_extension("json");
    fs::write(&metadata, "{broken").unwrap();
    fs::write(profile.notes_path(1), "Keep the Markdown").unwrap();
    let invalid = profile.pdf_path(2).with_extension("notes.md");
    let invalid_utf8 = b"broken\xff";
    fs::write(&invalid, invalid_utf8).unwrap();
    fs::write(profile.notes_path(3), "Still readable").unwrap();

    let (notes, warnings) = store.list_with_warnings().unwrap();
    assert_eq!(notes.len(), 2);
    assert_eq!(store.list().unwrap().len(), 2);
    assert_eq!(store.ids().unwrap().len(), 2);
    assert!(warnings.iter().any(|warning| warning.contains("0601001v1")));
    assert!(warnings.iter().any(|warning| warning.contains("0601001v2")));
    assert_eq!(fs::read(&invalid).unwrap(), invalid_utf8);
    assert_eq!(fs::read(profile.notes_path(2)).unwrap(), invalid_utf8);
    assert_eq!(fs::read_to_string(metadata).unwrap(), "{broken");
}

#[test]
fn writing_survives_project_unlink_archive_and_unbookmark() {
    let profile = Profile::new();
    let paper = profile.paper(1);
    let library = profile.library_dir();
    Library::new(library.clone())
        .save(paper.clone(), ReadingPosition::default())
        .unwrap();

    let research = ResearchStore::new(library.clone());
    let create = |name: &str| {
        research
            .apply_project(ProjectCommand::Create {
                name: name.into(),
                papers: vec![paper.id.clone()],
            })
            .unwrap()
            .id
    };
    let first = create("Survey");
    let second = create("Replication");

    let mut workspace = profile.workspace();
    open(&mut workspace, paper.clone());
    toggle_notes(&mut workspace);
    assert!(workspace.handle_paste("Evidence [PDF p. 2]".into()));
    wait_for(&mut workspace, |_| profile.notes_path(1).exists());
    drop(workspace);

    research
        .apply_project(ProjectCommand::Remove {
            id: first,
            paper: paper.id.clone(),
        })
        .unwrap();
    research
        .apply_project(ProjectCommand::Archive(second))
        .unwrap();
    research.unlink_saved(&paper.id).unwrap();
    fs::remove_dir_all(profile.cache_dir()).unwrap();

    let notes = PaperNotes::new(&library).list().unwrap();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].paper, paper);
    assert_eq!(notes[0].markdown, "Evidence [PDF p. 2]");
    assert!(Library::new(library).load().unwrap().entries().is_empty());
}

#[test]
fn nested_browse_keeps_both_readers_bound_to_the_same_notes_directory() {
    let profile = Profile::new();
    let mut workspace = profile.workspace();
    let first = profile.paper(1);
    let next = profile.paper(2);
    open(&mut workspace, first.clone());
    toggle_notes(&mut workspace);
    assert!(workspace.handle_paste("First edition".into()));

    prefix(&mut workspace, 'p');
    press_control(&mut workspace, 'd');
    press(&mut workspace, KeyCode::Char('/'));
    assert!(workspace.handle_paste("revision".into()));
    press(&mut workspace, KeyCode::Enter);
    let query = workspace.take_discovery_update().unwrap();
    assert!(workspace.finish_discovery(Completion {
        generation: query.generation,
        result: Ok(FeedResults::Papers(vec![next.clone()])),
    }));
    press(&mut workspace, KeyCode::Enter);
    wait_for_document(&mut workspace, &next.id);

    press_control(&mut workspace, 'j');
    assert!(workspace.handle_paste("Second edition".into()));
    press_control(&mut workspace, 's');
    press(&mut workspace, KeyCode::Esc);
    press(&mut workspace, KeyCode::Esc);
    wait_for_document(&mut workspace, &first.id);

    assert!(screen(&workspace).contains("First edition"));
    assert_eq!(
        fs::read_to_string(profile.notes_path(1)).unwrap(),
        "First edition"
    );
    assert_eq!(
        fs::read_to_string(profile.notes_path(2)).unwrap(),
        "Second edition"
    );
}

fn open_all_notes(workspace: &mut Workspace) {
    prefix(workspace, 'r');
    press(workspace, KeyCode::Home);
    press(workspace, KeyCode::Down);
    press(workspace, KeyCode::Down);
    press(workspace, KeyCode::Enter);
    wait_for(workspace, |app| screen(app).contains("All types"));
}

#[test]
fn compact_tree_hides_all_notes_shortcuts_and_their_mouse_targets() {
    let profile = Profile::new();
    fs::write(profile.notes_path(1), "Survey findings").unwrap();
    let mut workspace = profile.workspace();
    open_all_notes(&mut workspace);

    let area = Rect::new(0, 0, 58, 18);
    let notes = screen_at(&workspace, area.width, area.height);
    assert!(notes.contains("Edit"), "{notes}");

    press(&mut workspace, KeyCode::Esc);
    press(&mut workspace, KeyCode::Home);
    let tree = screen_at(&workspace, area.width, area.height);
    assert!(!tree.contains("Edit"), "{tree}");
    assert!(!tree.contains("p  Paper"), "{tree}");

    // Click the former Edit button on the row immediately above the status bar.
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 11,
        row: area.bottom() - 2,
        modifiers: KeyModifiers::NONE,
    };
    workspace.handle_mouse(click, area);
    press(&mut workspace, KeyCode::Char('p'));
    assert_eq!(screen_at(&workspace, area.width, area.height), tree);

    press(&mut workspace, KeyCode::Enter);
    let saved = screen_at(&workspace, area.width, area.height);
    assert!(saved.contains("Show tree"), "{saved}");
    assert!(saved.contains("Saved papers"), "{saved}");
}

#[test]
fn all_notes_enter_without_a_selection_keeps_the_empty_list() {
    let profile = Profile::new();
    let mut workspace = profile.workspace();
    open_all_notes(&mut workspace);

    press(&mut workspace, KeyCode::Enter);
    assert!(!workspace.handle_paste("ignored".into()));
    assert!(screen(&workspace).contains("No notes yet"));
}

#[test]
fn all_notes_enter_edits_the_selected_source_and_escape_restores_preview() {
    let profile = Profile::new();
    let path = profile.notes_path(1);
    let original = "First line that wraps across several rows in compact terminals\nLast line";
    fs::write(&path, original).unwrap();

    // Select the older note so autosave moves it to the top of the list.
    let older_note = fs::File::options().write(true).open(&path).unwrap();
    older_note.set_modified(std::time::UNIX_EPOCH).unwrap();
    fs::write(profile.notes_path(2), "Another note").unwrap();

    let mut workspace = profile.workspace();
    open_all_notes(&mut workspace);
    press(&mut workspace, KeyCode::Down);
    assert!(screen(&workspace).contains("Last line"));
    assert!(!workspace.handle_paste("ignored".into()));
    assert!(!screen(&workspace).contains("2 Last line"));

    press(&mut workspace, KeyCode::Enter);
    for width in [58, 124] {
        let editing = screen_at(&workspace, width, 18);
        assert!(editing.contains("1 First line"), "{editing}");
        assert!(editing.contains("2 Last line"), "{editing}");
    }
    assert_eq!(fs::read_to_string(&path).unwrap(), original);

    press(&mut workspace, KeyCode::Char('e'));
    let updated = format!("e{original}");
    wait_for(&mut workspace, |_| {
        fs::read_to_string(&path).unwrap() == updated
    });

    press(&mut workspace, KeyCode::Esc);
    wait_for(&mut workspace, |app| screen(app).contains("Last line"));
    assert!(!workspace.handle_paste("ignored".into()));
    assert!(!screen(&workspace).contains("2 Last line"));

    drop(workspace);
    let mut reopened = profile.workspace();
    open_all_notes(&mut reopened);
    press(&mut reopened, KeyCode::Enter);
    assert!(screen(&reopened).contains("1 eFirst line"));
}

#[test]
fn all_notes_edits_unbookmarked_writing_without_a_pdf_or_new_membership() {
    let profile = Profile::new();
    let paper = profile.paper(1);
    let library = Library::new(profile.library_dir());
    library
        .save(paper.clone(), ReadingPosition::default())
        .unwrap();
    let mut workspace = profile.workspace();
    open(&mut workspace, paper.clone());
    toggle_notes(&mut workspace);
    assert!(workspace.handle_paste("Orphaned evidence".into()));
    assert!(workspace.flush_notes_before_leaving());
    drop(workspace);

    ResearchStore::new(profile.library_dir())
        .unlink_saved(&paper.id)
        .unwrap();
    fs::remove_file(profile.pdf_path(1)).unwrap();
    let mut workspace = profile.workspace();
    wait_for(&mut workspace, |app| screen(app).contains("Browse"));
    open_all_notes(&mut workspace);
    assert!(screen(&workspace).contains(&paper.title));
    press(&mut workspace, KeyCode::Enter);
    assert!(screen(&workspace).contains("Orphaned evidence"));
    press_control(&mut workspace, 'g');
    assert!(!screen(&workspace).contains("Insert link to PDF page"));
    type_text(&mut workspace, "query? ");
    press(&mut workspace, KeyCode::Esc);

    wait_for(&mut workspace, |app| {
        screen(app).contains("query? Orphaned evidence")
    });
    assert!(!profile.pdf_path(1).exists());
    assert!(library.load().unwrap().entries().is_empty());
}

#[test]
fn all_notes_distinguishes_source_labels_from_editions_and_excerpts() {
    use didakt::theme;

    let profile = Profile::new();
    let project = profile.create_notebook_project();
    let path = profile.notebook_path(project);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, "Survey plan").unwrap();
    fs::write(profile.notes_path(1), "Compare estimates").unwrap();

    let mut workspace = profile.workspace();
    open_all_notes(&mut workspace);

    let mut terminal = Terminal::new(TestBackend::new(144, 28)).unwrap();
    for key in [KeyCode::Home, KeyCode::Down] {
        press(&mut workspace, key);
        terminal.draw(|frame| workspace.draw(frame)).unwrap();
        let buffer = terminal.backend().buffer();

        let locate = |label: &str| {
            let index = buffer
                .content()
                .windows(label.len())
                .position(|cells| {
                    cells.iter().map(|cell| cell.symbol()).collect::<String>() == label
                })
                .unwrap_or_else(|| panic!("Missing {label}"));
            buffer.pos_of(index)
        };

        let (x, y) = locate("Paper  |  astro-ph/0601001v1");
        let edition = x + "Paper  |  ".len() as u16;
        assert_eq!(buffer[(x, y - 1)].fg, theme::TEXT);
        assert_eq!(buffer[(x, y)].fg, theme::LAVENDER);
        assert_eq!(buffer[(edition, y)].fg, theme::REFERENCE_TEXT);
        assert_eq!(buffer[(x, y + 1)].fg, theme::MUTED);
        assert_eq!(buffer[locate("Project notebook")].fg, theme::TEAL);
    }
}

#[test]
fn all_notes_searches_across_types_and_restores_nested_notebook_origins() {
    let profile = Profile::new();
    let paper = profile.paper(1);
    Library::new(profile.library_dir())
        .save(paper.clone(), ReadingPosition::default())
        .unwrap();
    let project = ResearchStore::new(profile.library_dir())
        .apply_project(ProjectCommand::Create {
            name: NOTEBOOK_PROJECT.into(),
            papers: vec![paper.id.clone()],
        })
        .unwrap()
        .id;
    let path = profile.notebook_path(project);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "Shared notebook findings").unwrap();
    fs::write(profile.notes_path(1), "Shared paper findings").unwrap();
    fs::write(profile.notes_path(2), "Other edition").unwrap();

    let mut workspace = profile.workspace();
    wait_for(&mut workspace, |app| screen(app).contains("Notes"));
    open_all_notes(&mut workspace);
    assert!(screen(&workspace).contains("Other edition"));
    type_text(&mut workspace, "/SHARED");
    press(&mut workspace, KeyCode::Enter);
    let results = screen(&workspace);
    assert!(results.contains("Shared paper findings"));
    assert!(results.contains("Shared notebook findings"));
    assert!(!results.contains("Other edition"));

    type_text(&mut workspace, "ftt");
    assert!(!screen(&workspace).contains("Shared paper findings"));
    press(&mut workspace, KeyCode::Char('o'));
    wait_for(&mut workspace, |app| screen(app).contains("Sources"));
    press(&mut workspace, KeyCode::Char('p'));
    wait_for(&mut workspace, |app| {
        screen(app).contains("Shared paper findings")
    });
    assert!(!screen(&workspace).contains("Other edition"));
    let project_notes = screen_at(&workspace, 50, 15);
    assert_notes_heading_gap(&project_notes, "Paper notes  |  Agent audit");
    assert!(project_notes.contains("Esc  Back"));

    press(&mut workspace, KeyCode::Enter);
    assert!(!workspace.handle_paste("ignored".into()));
    assert!(screen(&workspace).contains("e  Edit"));
    press(&mut workspace, KeyCode::Esc);
    assert!(screen(&workspace).contains("Paper notes"));
    press(&mut workspace, KeyCode::Esc);
    wait_for(&mut workspace, |app| screen(app).contains("Sources"));
    press(&mut workspace, KeyCode::Esc);
    wait_for(&mut workspace, |app| {
        screen(app).contains("Shared notebook findings")
    });
    assert!(screen(&workspace).contains("SHARED"));
    assert!(!screen(&workspace).contains("Shared paper findings"));
}

#[test]
fn all_notes_matches_the_footer_rule_below_the_filters() {
    let profile = Profile::new();
    fs::write(profile.notes_path(1), "Field survey").unwrap();

    let mut workspace = profile.workspace();
    open_all_notes(&mut workspace);

    for width in [58, 124] {
        let screen = screen_at(&workspace, width, 18);
        let mut rows = screen.lines().skip_while(|row| !row.contains("All types"));
        let rule = rows.nth(1).unwrap();
        assert!(rule.contains("│  ─"), "{screen}");
        assert!(rows.next().unwrap().contains("Field survey"), "{screen}");

        let footer = rows.find(|row| row.contains("──")).unwrap();
        assert_eq!(rule, footer, "{screen}");
    }
}

#[test]
fn all_notes_selection_and_mouse_targets_start_at_the_filter_rule() {
    use didakt::theme;

    const TEXT_OFFSET: u16 = 2;

    let profile = Profile::new();
    fs::write(profile.notes_path(1), "Survey one").unwrap();
    fs::write(profile.notes_path(2), "Survey two").unwrap();

    let mut workspace = profile.workspace();
    open_all_notes(&mut workspace);

    for width in [58, 136] {
        press(&mut workspace, KeyCode::Home);
        let area = Rect::new(0, 0, width, 18);
        let mut terminal = Terminal::new(TestBackend::new(width, area.height)).unwrap();
        terminal.draw(|frame| workspace.draw(frame)).unwrap();

        let buffer = terminal.backend().buffer();
        let marker = area
            .positions()
            .find(|&p| buffer[p].symbol() == "▌")
            .unwrap();
        let left = marker.x;
        let rule = marker.y - 1;
        assert_eq!(buffer[(left, rule)].symbol(), "─");
        assert_eq!(buffer[(left - 1, rule)].symbol(), " ");
        assert_eq!(buffer[(left - 1, marker.y)].bg, theme::CANVAS);

        let text = left + TEXT_OFFSET;
        let second = (marker.y..area.bottom())
            .filter(|&y| buffer[(text, y)].symbol() == "S")
            .nth(1)
            .expect("both survey excerpts should share the same text column");

        for column in [left - 1, left] {
            let inside_row = column == left;
            let mut mouse = MouseEvent {
                kind: MouseEventKind::Moved,
                row: second,
                column,
                modifiers: KeyModifiers::NONE,
            };
            workspace.handle_mouse(mouse, area);
            terminal.draw(|frame| workspace.draw(frame)).unwrap();

            let buffer = terminal.backend().buffer();
            assert_eq!(buffer[(left - 1, second)].bg, theme::CANVAS);
            assert_eq!(buffer[(left, second)].bg != theme::CANVAS, inside_row);

            mouse.kind = MouseEventKind::Down(MouseButton::Left);
            workspace.handle_mouse(mouse, area);
            terminal.draw(|frame| workspace.draw(frame)).unwrap();

            let buffer = terminal.backend().buffer();
            assert_eq!(buffer[(left, second)].symbol() == "▌", inside_row);
        }
    }
}

#[test]
fn all_notes_keeps_filters_and_scroll_targets_aligned_below_the_heading() {
    let profile = Profile::new();
    for version in 1..=10 {
        let note = profile.notes_path(version);
        fs::write(&note, format!("Survey {version:02}\n\nDetail {version:02}")).unwrap();

        let file = fs::File::options().write(true).open(note).unwrap();
        let modified = std::time::UNIX_EPOCH + Duration::from_secs(u64::from(version));
        file.set_times(fs::FileTimes::new().set_modified(modified))
            .unwrap();
    }

    let mut workspace = profile.workspace();
    open_all_notes(&mut workspace);

    let compact = Rect::new(0, 0, 67, 18);
    let render = |workspace: &Workspace| screen_at(workspace, compact.width, compact.height);
    let initial = render(&workspace);
    assert_notes_heading_gap(&initial, "t  All types");
    assert!(initial.contains("Survey 10"), "{initial}");
    assert!(!initial.contains("Survey 01"), "{initial}");

    click_label_at(&mut workspace, "All types", compact);
    let filtered = render(&workspace);
    assert_notes_heading_gap(&filtered, "t  Paper notes");

    let (first_row, first_line) = filtered
        .lines()
        .enumerate()
        .find(|(_, line)| line.contains("astro-ph/0601001v10"))
        .unwrap();
    assert!(first_line.contains('▐'), "{filtered}");

    let mut wheel = MouseEvent {
        kind: MouseEventKind::ScrollDown,
        row: first_row as u16 - 1,
        column: 2,
        modifiers: KeyModifiers::NONE,
    };
    workspace.handle_mouse(wheel, compact);
    assert_eq!(render(&workspace), filtered);

    wheel.row += 1;
    for _ in 0..10 {
        workspace.handle_mouse(wheel, compact);
        render(&workspace);
    }

    let scrolled = render(&workspace);
    assert!(scrolled.contains("Survey 01"), "{scrolled}");
    click_label_at(&mut workspace, "Survey 01", compact);
    assert!(render(&workspace).contains("Detail 01"));

    press(&mut workspace, KeyCode::Home);
    let short = screen_at(&workspace, 50, 8);
    assert!(
        short
            .lines()
            .any(|row| row.contains('▌') && row.contains("│  Survey 10")),
        "{short}"
    );
}

fn assert_notes_heading_gap(screen: &str, filters: &str) {
    let mut rows = screen.lines().skip_while(|row| !row.contains("All notes"));
    assert!(rows.next().is_some(), "{screen}");

    let gap = rows.next().unwrap();
    assert!(
        gap.trim_matches('"').trim_matches('│').trim().is_empty(),
        "{screen}"
    );
    assert!(
        rows.next().is_some_and(|row| row.contains(filters)),
        "{screen}"
    );
}

#[test]
fn all_notes_keeps_the_paper_title_only_when_the_list_is_hidden() {
    let profile = Profile::new();
    let title = "astro-ph/0601001v1";
    fs::write(
        profile.notes_path(1),
        "# Findings\n\n[Sample](https://example.com)",
    )
    .unwrap();

    let mut workspace = profile.workspace();
    open_all_notes(&mut workspace);

    let check_split = |workspace: &Workspace, heading: &str, body: &str| {
        for width in [138, 67] {
            let split = screen_at(workspace, width, 18);
            let row = split.lines().find(|line| line.contains(title)).unwrap();
            assert!(row.contains(heading), "{split}");
            assert!(split.contains(body), "{split}");
        }
    };

    let check_standalone = |workspace: &Workspace, heading: &str| {
        let standalone = screen_at(workspace, 24, 18);
        assert!(standalone.contains(&format!("│  {title}")), "{standalone}");
        assert!(standalone.contains(heading), "{standalone}");
    };

    // Glow insets Markdown headings one cell beyond the pane padding.
    check_split(&workspace, "│   Findings", "│  Sample");
    press(&mut workspace, KeyCode::Right);
    check_standalone(&workspace, "│   Findings");

    press(&mut workspace, KeyCode::Esc);
    press(&mut workspace, KeyCode::Enter);
    check_split(&workspace, "│  1 # Findings", "│  3 Sample");
    check_standalone(&workspace, "│  1 # Findings");
}

#[test]
fn all_notes_previews_the_first_result_and_updates_the_split_on_selection() {
    let profile = Profile::new();
    let first = profile.notes_path(1);
    let second = profile.notes_path(2);
    fs::write(&first, "First summary\n\nFirst detail").unwrap();
    fs::write(&second, "Second summary\n\nSecond detail").unwrap();
    let older_note = fs::File::options().write(true).open(&second).unwrap();
    older_note
        .set_times(fs::FileTimes::new().set_modified(std::time::UNIX_EPOCH))
        .unwrap();

    let mut workspace = profile.workspace();
    open_all_notes(&mut workspace);

    let first_view = screen(&workspace);
    assert!(
        first_view
            .lines()
            .any(|line| line.contains("All notes") && line.contains("/  Search"))
    );
    assert!(first_view.contains("t  All types"));
    assert!(first_view.contains("First detail"));
    assert!(!first_view.contains("Second detail"));

    press(&mut workspace, KeyCode::Down);
    let second_view = screen_at(&workspace, 50, 15);
    assert!(second_view.contains("Second detail"), "{second_view}");
    assert!(second_view.contains("First summary"), "{second_view}");
    assert!(!second_view.contains("First detail"), "{second_view}");

    press(&mut workspace, KeyCode::Right);
    assert!(screen(&workspace).contains("Second detail"));

    type_text(&mut workspace, "/First");
    let filtered_view = screen(&workspace);
    assert!(filtered_view.contains("First detail"));
    assert!(!filtered_view.contains("Second summary"));
}

#[test]
fn all_notes_opens_the_exact_cached_source_and_returns_to_search() {
    let profile = Profile::new();
    let paper = profile.paper(1);
    Library::new(profile.library_dir())
        .save(paper.clone(), ReadingPosition::default())
        .unwrap();
    fs::write(profile.notes_path(1), "Exact source").unwrap();
    let mut workspace = profile.workspace();
    wait_for(&mut workspace, |app| screen(app).contains("Notes"));
    open_all_notes(&mut workspace);
    type_text(&mut workspace, "/exact");
    press(&mut workspace, KeyCode::Enter);
    let compact = |app: &Workspace| screen_at(app, 67, 18);
    assert!(compact(&workspace).contains("“exact”"));
    press(&mut workspace, KeyCode::Char('p'));
    wait_for_document(&mut workspace, &paper.id);

    let reader_notes = compact(&workspace);
    assert!(reader_notes.contains("Exact source"), "{reader_notes}");
    press(&mut workspace, KeyCode::Esc);
    wait_for(&mut workspace, |app| screen(app).contains("Exact source"));
    assert!(screen(&workspace).contains("“exact”"));
}

fn paper_lists_with_notes(profile: &Profile, queue: bool) -> Workspace {
    use didakt::workspace::research::QueueCommand;

    let library = Library::new(profile.library_dir());
    let research = ResearchStore::new(profile.library_dir());
    for version in [1, 2] {
        let mut paper = profile.paper(version);
        paper.title = format!("Edition {version}");

        library
            .save(paper.clone(), ReadingPosition::default())
            .unwrap();
        research
            .apply_queue(QueueCommand::Add {
                id: paper.id,
                queued_at: OffsetDateTime::UNIX_EPOCH,
                opened_at: None,
            })
            .unwrap();
    }

    fs::write(profile.notes_path(1), "  \n\t ").unwrap();
    fs::write(profile.notes_path(2), "Private observation").unwrap();

    let mut workspace = profile.workspace();
    press(&mut workspace, KeyCode::Tab);
    wait_for_text(&mut workspace, "Edition 1");

    if queue {
        click_label(&mut workspace, "Reading queue");
        wait_for_text(&mut workspace, "Up next");
    }

    click_label(&mut workspace, "Edition 1");
    workspace
}

#[test]
fn note_icon_and_label_open_the_unselected_edition_with_editor_focus() {
    for queue in [false, true] {
        for click_icon in [false, true] {
            let profile = Profile::new();
            let mut workspace = paper_lists_with_notes(&profile, queue);
            let area = Rect::new(0, 0, 120, 28);
            wait_for(&mut workspace, |app| screen(app).contains(" Notes"));

            let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
            terminal.draw(|frame| workspace.draw(frame)).unwrap();
            let buffer = terminal.backend().buffer();

            let links: Vec<_> = area
                .rows()
                .filter_map(|row| {
                    let text: String = row
                        .positions()
                        .map(|point| buffer[point].symbol())
                        .collect();
                    let (prefix, _) = text.split_once(" Notes")?;
                    Some((prefix.chars().count() as u16 + 1, row.y))
                })
                .collect();
            let &[(column, row)] = links.as_slice() else {
                panic!("Expected one Notes link in {}", terminal.backend());
            };

            assert!(!screen(&workspace).contains("Private observation"));
            let icon_and_space = 2;
            let icon = column - icon_and_space;
            assert_ne!(buffer[(icon, row)].symbol(), " ");
            assert_eq!(buffer[(column, row)].symbol(), "N");
            let normal = buffer[(column, row)].fg;

            let mut mouse = MouseEvent {
                kind: MouseEventKind::Moved,
                row,
                column: if click_icon { icon } else { column },
                modifiers: KeyModifiers::NONE,
            };

            workspace.handle_mouse(mouse, area);
            terminal.draw(|frame| workspace.draw(frame)).unwrap();
            assert_ne!(terminal.backend().buffer()[(column, row)].fg, normal);

            mouse.kind = MouseEventKind::Down(MouseButton::Left);
            workspace.handle_mouse(mouse, area);
            let expected = PaperId::new("astro-ph/0601001", 2.try_into().unwrap());
            wait_for_document(&mut workspace, &expected);

            type_text(&mut workspace, "My ");
            assert!(screen(&workspace).contains("My Private observation"));
        }
    }
}

#[test]
fn note_shortcut_creates_a_note_on_a_blank_saved_or_queued_edition() {
    for queue in [false, true] {
        let profile = Profile::new();
        let mut workspace = paper_lists_with_notes(&profile, queue);

        let paper_rows = |app: &Workspace| {
            screen(app)
                .lines()
                .enumerate()
                .filter(|(_, line)| line.contains("Edition "))
                .map(|(row, line)| (row, line.find("Edition ").unwrap()))
                .collect::<Vec<_>>()
        };
        let before = paper_rows(&workspace);
        assert_eq!(before.len(), 2);

        press(&mut workspace, KeyCode::Char('n'));
        type_text(&mut workspace, "Observation");
        press(&mut workspace, KeyCode::Esc);

        wait_for_text(&mut workspace, "Notes  1 word");
        assert!(screen(&workspace).contains("Notes  2 words"));
        assert_eq!(paper_rows(&workspace), before);

        let saved = fs::read_to_string(profile.notes_path(1)).unwrap();
        assert_eq!(saved.trim(), "Observation");
    }
}

#[test]
fn saved_note_shortcut_switches_drafts_safely_after_sidebar_filter_navigation() {
    let profile = Profile::new();
    let library = Library::new(profile.library_dir());
    for version in [1, 2] {
        let mut paper = profile.paper(version);
        paper.title = format!("Edition {version}");
        library.save(paper, ReadingPosition::default()).unwrap();
        fs::write(profile.notes_path(version), format!("Draft {version}")).unwrap();
    }

    let mut workspace = profile.workspace();
    press(&mut workspace, KeyCode::Tab);
    wait_for(&mut workspace, |app| screen(app).contains("n  Notes"));
    press(&mut workspace, KeyCode::Char('n'));
    let first = if screen(&workspace).contains("Draft 1") {
        1
    } else {
        2
    };
    type_text(&mut workspace, "First ");

    prefix(&mut workspace, 'r');
    press(&mut workspace, KeyCode::Home);
    press(&mut workspace, KeyCode::Char('f'));
    press(&mut workspace, KeyCode::Esc);
    wait_for(&mut workspace, |app| screen(app).contains("n  Notes"));
    press(&mut workspace, KeyCode::Down);
    press(&mut workspace, KeyCode::Char('n'));
    let second = if first == 1 { 2 } else { 1 };
    assert!(screen(&workspace).contains(&format!("Draft {second}")));
    type_text(&mut workspace, "Next ");
    press(&mut workspace, KeyCode::Esc);

    assert_eq!(
        fs::read_to_string(profile.notes_path(first)).unwrap(),
        format!("First Draft {first}")
    );
    assert_eq!(
        fs::read_to_string(profile.notes_path(second)).unwrap(),
        format!("Next Draft {second}")
    );
}

#[test]
fn all_notes_opens_notebook_in_edit_mode_and_searches_its_updated_contents() {
    let profile = Profile::new();
    let project = profile.create_notebook_project();
    let path = profile.notebook_path(project);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "Initial finding").unwrap();

    let mut workspace = profile.workspace();
    open_all_notes(&mut workspace);
    type_text(&mut workspace, "/audit");
    press(&mut workspace, KeyCode::Enter);
    let preview = screen_at(&workspace, 67, 18);
    assert_eq!(preview.matches(NOTEBOOK_PROJECT).count(), 1, "{preview}");
    assert!(preview.contains("│  Initial finding"), "{preview}");

    press(&mut workspace, KeyCode::Enter);
    assert_eq!(fs::read_to_string(&path).unwrap(), "Initial finding");

    for width in [58, 124] {
        let editor = screen_at(&workspace, width, 18);
        assert!(editor.contains("1 Initial finding"), "{editor}");
    }

    press(&mut workspace, KeyCode::Char('?'));
    assert!(workspace.handle_paste("New ".into()));
    press(&mut workspace, KeyCode::Esc);
    wait_for(&mut workspace, |app| screen(app).contains("e  Edit"));
    press(&mut workspace, KeyCode::Esc);
    wait_for(&mut workspace, |app| screen(app).contains("“audit”"));

    let text = fs::read_to_string(path).unwrap();
    assert_eq!(text, "?New Initial finding");
}

#[test]
fn all_notes_retries_the_notebook_read_before_editing() {
    let profile = Profile::new();
    let project = profile.create_notebook_project();
    let path = profile.notebook_path(project);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "Catalog snapshot").unwrap();

    let mut workspace = profile.workspace();
    open_all_notes(&mut workspace);
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();

    press(&mut workspace, KeyCode::Enter);
    assert!(screen(&workspace).contains("Could not load notebook"));
    assert!(!workspace.handle_paste("ignored".into()));

    fs::remove_dir(&path).unwrap();
    fs::write(&path, "Fresh source").unwrap();
    press(&mut workspace, KeyCode::Char('r'));
    wait_for(&mut workspace, |app| screen(app).contains("1 Fresh source"));
    assert!(workspace.handle_paste("Updated ".into()));
}

#[test]
fn all_notes_keeps_archived_notebooks_read_only() {
    let profile = Profile::new();
    let project = profile.create_notebook_project();
    let path = profile.notebook_path(project);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "Archived finding").unwrap();
    ResearchStore::new(profile.library_dir())
        .apply_project(ProjectCommand::Archive(project))
        .unwrap();

    let mut workspace = profile.workspace();
    open_all_notes(&mut workspace);
    assert!(screen(&workspace).contains("Enter  Preview"));

    press(&mut workspace, KeyCode::Enter);
    let preview = screen_at(&workspace, 24, 18);
    assert!(preview.contains("Archived finding"), "{preview}");
    assert!(!workspace.handle_paste("ignored".into()));
}

#[test]
fn all_notes_keeps_vim_escape_and_recovers_conflicting_edits() {
    let profile = Profile::new();
    let path = profile.notes_path(1);
    fs::write(&path, "Original").unwrap();
    let mut workspace = profile.workspace();
    open_all_notes(&mut workspace);
    press(&mut workspace, KeyCode::Enter);
    change_notes_mode(&mut workspace, KeyCode::Right);
    type_text(&mut workspace, "iLocal ");
    assert!(workspace.vim_insert_cursor());
    press(&mut workspace, KeyCode::Esc);
    assert!(!workspace.vim_insert_cursor());
    assert!(screen(&workspace).contains("Local Original"));

    fs::write(&path, "External").unwrap();
    press(&mut workspace, KeyCode::Esc);
    let conflict = screen_at(&workspace, 160, 28);
    assert!(conflict.contains("notes changed on disk"), "{conflict}");
    press_control(&mut workspace, 'z');
    press(&mut workspace, KeyCode::Esc);
    wait_for(&mut workspace, |app| screen(app).contains("External"));
    assert_eq!(fs::read_to_string(path).unwrap(), "External");

    let saved_copy = fs::read_dir(profile.library_dir().join("notes"))
        .unwrap()
        .flatten()
        .any(|entry| fs::read_to_string(entry.path()).is_ok_and(|text| text == "Local Original"));
    assert!(saved_copy);
}

struct Profile(TempDir);

impl Profile {
    fn new() -> Self {
        let profile = Self(tempfile::tempdir().unwrap());
        fs::create_dir(profile.cache_dir()).unwrap();
        fs::create_dir_all(profile.library_dir().join("notes")).unwrap();

        profile
    }

    fn paper(&self, version: u32) -> Paper {
        let id = PaperId::new("astro-ph/0601001", version.try_into().unwrap());
        fs::write(self.pdf_path(version), PDF).unwrap();

        Paper {
            id,
            title: "Cached reading paper".into(),
            authors: vec![],
            summary: String::new(),
            categories: vec!["astro-ph.GA".into()],
            pdf_url: "offline".into(),
            published_at: Some(OffsetDateTime::UNIX_EPOCH),
        }
    }

    fn workspace(&self) -> Workspace {
        Workspace::with_profile(self.library_dir(), self.cache_dir()).unwrap()
    }

    fn library_dir(&self) -> PathBuf {
        self.0.path().join("library")
    }

    fn cache_dir(&self) -> PathBuf {
        self.0.path().join("pdf")
    }

    fn pdf_path(&self, version: u32) -> PathBuf {
        self.cache_dir()
            .join(format!("astro-ph_0601001v{version}.pdf"))
    }

    fn notes_path(&self, version: u32) -> PathBuf {
        self.library_dir()
            .join("notes")
            .join(format!("astro-ph_0601001v{version}.notes.md"))
    }

    fn create_notebook_project(&self) -> ProjectId {
        ResearchStore::new(self.library_dir())
            .apply_project(ProjectCommand::Create {
                name: NOTEBOOK_PROJECT.into(),
                papers: Vec::new(),
            })
            .unwrap()
            .id
    }

    fn notebook_path(&self, project: ProjectId) -> PathBuf {
        self.library_dir()
            .join("workspace/projects")
            .join(project.to_string())
            .join("notebook.md")
    }
}

fn open_notebook(workspace: &mut Workspace) {
    let notebook_leaf = "└─ Notebook";
    if !screen_at(
        workspace,
        EXPANDED_TREE_AREA.width,
        EXPANDED_TREE_AREA.height,
    )
    .contains(notebook_leaf)
    {
        click_label_at(workspace, NOTEBOOK_PROJECT, EXPANDED_TREE_AREA);
        prefix(workspace, 'r');
        press(workspace, KeyCode::Right);
    }
    click_label_at(workspace, notebook_leaf, EXPANDED_TREE_AREA);
}

fn click_label(workspace: &mut Workspace, label: &str) {
    click_label_at(workspace, label, Rect::new(0, 0, 120, 28));
}

fn click_label_at(workspace: &mut Workspace, label: &str, area: Rect) {
    let render = |workspace: &Workspace| screen_at(workspace, area.width, area.height);
    wait_for(workspace, |workspace| render(workspace).contains(label));
    let screen = render(workspace);
    let (row, column) = screen
        .lines()
        .enumerate()
        .find_map(|(row, line)| {
            let byte = line.find(label)?;
            let column = ratatui::text::Line::raw(&line[..byte]).width();
            Some((row as u16, column as u16))
        })
        .unwrap();

    workspace.handle_mouse(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            row,
            column,
            modifiers: KeyModifiers::NONE,
        },
        area,
    );
}

fn open(workspace: &mut Workspace, paper: Paper) {
    let id = paper.id.clone();
    workspace.open(paper);
    wait_for_document(workspace, &id);
}

fn wait_for_text(workspace: &mut Workspace, text: &str) {
    wait_for(workspace, |workspace| screen(workspace).contains(text));
}

fn shows_reader_page(screen: &str, page: usize) -> bool {
    screen.contains(&format!("Page {page} / 3")) || screen.contains(&format!("{page}/3  100%"))
}

fn wait_for_reader_page(workspace: &mut Workspace, page: usize) {
    wait_for(workspace, |workspace| {
        shows_reader_page(&screen(workspace), page)
    });
}

fn wait_for_document(workspace: &mut Workspace, id: &PaperId) {
    wait_for(workspace, |workspace| {
        workspace
            .active_document()
            .is_some_and(|(paper, _, _)| &paper.id == id)
    });
}

fn wait_for(workspace: &mut Workspace, is_ready: impl Fn(&Workspace) -> bool) {
    let deadline = Instant::now() + TIMEOUT;

    loop {
        workspace.poll();
        if is_ready(workspace) {
            return;
        }

        assert!(
            Instant::now() < deadline,
            "timed out\n{}",
            screen(workspace)
        );
        thread::sleep(Duration::from_millis(5));
    }
}

fn screen(workspace: &Workspace) -> String {
    screen_at(workspace, 120, 28)
}

fn screen_at(workspace: &Workspace, columns: u16, rows: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(columns, rows)).unwrap();
    terminal.draw(|frame| workspace.draw(frame)).unwrap();

    terminal.backend().to_string()
}

fn change_notes_mode(workspace: &mut Workspace, direction: KeyCode) {
    prefix(workspace, 's');
    assert!(screen(workspace).contains("Input mode"));
    press(workspace, direction);
    press(workspace, KeyCode::Tab);
    press(workspace, KeyCode::Tab);
    press(workspace, KeyCode::Enter);
}

fn toggle_notes(workspace: &mut Workspace) {
    prefix(workspace, 'm');
}

fn prefix(workspace: &mut Workspace, action: char) {
    press_control(workspace, 'x');
    press(workspace, KeyCode::Char(action));
}

fn control(character: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(character), KeyModifiers::CONTROL)
}

fn press_control(workspace: &mut Workspace, character: char) {
    assert_eq!(
        workspace.handle_key(control(character)),
        ControlFlow::Continue(())
    );
}

fn press(workspace: &mut Workspace, key: KeyCode) {
    assert_eq!(
        workspace.handle_key(KeyEvent::from(key)),
        ControlFlow::Continue(())
    );
}

fn type_text(workspace: &mut Workspace, text: &str) {
    for character in text.chars() {
        let key = if character == '\n' {
            KeyCode::Enter
        } else {
            KeyCode::Char(character)
        };
        press(workspace, key);
    }
}

#[test]
fn all_notes_renders_short_page_links_and_opens_the_clicked_page() {
    let profile = Profile::new();
    let paper = profile.paper(1);
    Library::new(profile.library_dir())
        .save(paper.clone(), ReadingPosition::default())
        .unwrap();

    let text = concat!(
        "## Findings\n\n",
        "[arXiv astro-ph/0601001v1, p. 3](didakt://arxiv/astro-ph%2F0601001/v1?p=3)tail\n",
        "[Other](didakt://arxiv/astro-ph%2F0601001/v1?p=2) next"
    );
    let path = profile.notes_path(1);
    fs::write(path, text).unwrap();

    let mut workspace = profile.workspace();
    open_all_notes(&mut workspace);
    for (area, page) in [(Rect::new(0, 0, 124, 28), 3), (Rect::new(0, 0, 58, 18), 2)] {
        let preview = screen_at(&workspace, area.width, area.height);
        if area.width == 124 {
            assert!(
                preview.contains("Cached reading paper, p. 3tail"),
                "{preview}"
            );
        } else {
            assert!(preview.contains("…, p. 2"), "{preview}");
        }
        assert!(!preview.contains("didakt://"), "{preview}");

        click_label_at(&mut workspace, &format!("p. {page}"), area);
        wait_for_document(&mut workspace, &paper.id);
        assert_eq!(workspace.active_document().unwrap().2.page, page);
        wait_for(&mut workspace, |app| {
            shows_reader_page(&screen_at(app, area.width, area.height), page)
        });

        press(&mut workspace, KeyCode::Esc);
        wait_for_text(&mut workspace, "Findings");
    }
    assert_eq!(fs::read_to_string(profile.notes_path(1)).unwrap(), text);
}

#[test]
fn detached_note_links_carry_the_caret_and_undo_history_into_the_reader() {
    let profile = Profile::new();
    let paper = profile.paper(1);
    Library::new(profile.library_dir())
        .save(paper.clone(), ReadingPosition::default())
        .unwrap();

    let text = "tail\n[Reference](didakt://arxiv/astro-ph%2F0601001/v1?p=2)";
    let path = profile.notes_path(1);
    fs::write(&path, text).unwrap();
    let mut workspace = profile.workspace();
    open_all_notes(&mut workspace);
    press(&mut workspace, KeyCode::Enter);
    type_text(&mut workspace, "a");
    assert!(!screen(&workspace).contains("didakt://"));

    click_label(&mut workspace, "p. 2");
    wait_for_document(&mut workspace, &paper.id);
    assert_eq!(workspace.active_document().unwrap().2.page, 2);

    press_control(&mut workspace, 'j');
    type_text(&mut workspace, "b");
    press_control(&mut workspace, 's');
    assert_eq!(fs::read_to_string(&path).unwrap(), format!("ab{text}"));

    press_control(&mut workspace, 'u');
    press_control(&mut workspace, 'u');
    press_control(&mut workspace, 's');
    assert_eq!(fs::read_to_string(path).unwrap(), text);
}

#[test]
fn all_notes_notebook_preview_keeps_the_citation_label_and_target() {
    let profile = Profile::new();
    let paper = profile.paper(1);
    let path = profile.notebook_path(profile.create_notebook_project());
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(
        path,
        "Evidence\n\n[Read two](didakt://arxiv/astro-ph%2F0601001/v1?p=2)",
    )
    .unwrap();

    let mut workspace = profile.workspace();
    open_all_notes(&mut workspace);
    assert!(!screen(&workspace).contains("didakt://"));

    click_label(&mut workspace, "Read two");
    wait_for_document(&mut workspace, &paper.id);
    assert_eq!(workspace.active_document().unwrap().2.page, 2);
}

#[test]
fn note_page_actions_open_the_selected_page_without_bookmarking_detached_edits() {
    let profile = Profile::new();
    let paper = profile.paper(1);
    let text = concat!(
        "Intro\n[One](didakt://arxiv/astro-ph%2F0601001/v1?p=1)\n",
        "[Two](didakt://arxiv/astro-ph%2F0601001/v1?p=2)"
    );
    fs::write(profile.notes_path(1), text).unwrap();

    let mut workspace = profile.workspace();
    open_all_notes(&mut workspace);
    press(&mut workspace, KeyCode::Char('a'));
    press(&mut workspace, KeyCode::Down);
    assert!(screen(&workspace).contains("❯ Go to PDF page 2"));
    press(&mut workspace, KeyCode::Enter);
    wait_for_document(&mut workspace, &paper.id);
    assert_eq!(workspace.active_document().unwrap().2.page, 2);

    press(&mut workspace, KeyCode::Esc);
    wait_for_text(&mut workspace, "Intro");
    press(&mut workspace, KeyCode::Enter);
    type_text(&mut workspace, "New ");
    press(&mut workspace, KeyCode::Down);
    run_note_action(&mut workspace, "Go to PDF page 1");
    wait_for_document(&mut workspace, &paper.id);
    assert_eq!(workspace.active_document().unwrap().2.page, 1);
    press(&mut workspace, KeyCode::Esc);
    wait_for_text(&mut workspace, "New Intro");
    drop(workspace);

    let library = Library::new(profile.library_dir());
    assert!(library.load().unwrap().entries().is_empty());
}

#[test]
fn saved_note_link_returns_to_saved_and_keeps_the_excerpt_short() {
    let profile = Profile::new();
    let paper = profile.paper(1);
    Library::new(profile.library_dir())
        .save(paper.clone(), ReadingPosition::default())
        .unwrap();
    let text = "[arXiv astro-ph/0601001v1, p. 2](didakt://arxiv/astro-ph%2F0601001/v1?p=2)";
    fs::write(profile.notes_path(1), text).unwrap();

    let mut workspace = profile.workspace();
    press(&mut workspace, KeyCode::Tab);
    wait_for_text(&mut workspace, "n  Notes");
    assert!(!screen(&workspace).contains("didakt://"));

    press(&mut workspace, KeyCode::Char('n'));
    click_label(&mut workspace, "p. 2");
    wait_for_document(&mut workspace, &paper.id);
    assert_eq!(workspace.active_document().unwrap().2.page, 2);
    press(&mut workspace, KeyCode::Esc);
    wait_for_text(&mut workspace, "n  Notes");
}
