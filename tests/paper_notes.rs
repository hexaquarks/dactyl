use std::fs;
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use dactyl::arxiv::{Completion, FeedResults};
use dactyl::assistant::{Answer, AnswerFuture, AssistantPrompt, AssistantTransport, Passage};
use dactyl::library::{Library, ReadingPosition};
use dactyl::paper::{Paper, PaperId};
use dactyl::workspace::Workspace;
use ratatui::{Terminal, backend::TestBackend, layout::Rect};
use tempfile::TempDir;
use time::OffsetDateTime;
use tokio::sync::oneshot;

const PDF: &[u8] = include_bytes!("fixtures/physical-pages.pdf");
const TIMEOUT: Duration = Duration::from_secs(5);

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
    assert!(screen(&workspace).contains("**Control**"));

    wait_for(&mut workspace, |_| profile.notes_path(1).exists());
    assert_eq!(fs::read_to_string(profile.notes_path(1)).unwrap(), markdown);
    toggle_notes(&mut workspace);
    assert!(!screen(&workspace).contains("Control"));
}

#[test]
fn reader_actions_saves_the_current_page_for_a_new_library_record() {
    let profile = Profile::new();
    let paper = profile.paper(1);
    let mut workspace = profile.workspace();
    open(&mut workspace, paper.clone());
    press(&mut workspace, KeyCode::Right);
    assert_eq!(workspace.active_document().unwrap().2.page, 2);

    prefix(&mut workspace, 'a');
    assert!(screen(&workspace).contains("Save to library"));
    press(&mut workspace, KeyCode::Enter);
    drop(workspace);

    let library = Library::new(profile.library_dir());
    assert_eq!(library.load().unwrap().position(&paper.id).unwrap().page, 2);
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
    prefix(&mut workspace, 'a');
    assert!(screen(&workspace).contains("Save to library"));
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
    prefix(&mut workspace, 'a');
    assert!(screen(&workspace).contains("Retry adding paper to library"));
    press(&mut workspace, KeyCode::Enter);
    wait_for(&mut workspace, |workspace| {
        let view = screen(workspace);
        view.lines()
            .any(|line| line.contains("astro-ph/0601001v1") && line.contains("Saved"))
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
    prefix(&mut workspace, 'a');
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

        prefix(&mut workspace, 'a');
        assert!(screen(&workspace).contains("Save & queue"));
        press(&mut workspace, KeyCode::Down);
        press(&mut workspace, KeyCode::Enter);
        wait_for(&mut workspace, |workspace| {
            let view = screen(workspace);
            view.contains("Added to reading queue") && !view.contains("Note saved locally")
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
    assert!(view.contains("Note saved locally."), "{view}");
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
    prefix(&mut workspace, 'a');
    assert!(screen(&workspace).contains("Save to library"));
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
fn preview_preserves_bytes_caret_and_undo_without_interpreting_pdf_citations() {
    let profile = Profile::new();
    let path = profile.notes_path(1);
    let markdown = "# Methods\r\n\r\n**Control** [PDF p. 2]  \r\n";
    fs::write(&path, markdown).unwrap();
    let mut workspace = profile.workspace();
    open(&mut workspace, profile.paper(1));

    prefix(&mut workspace, 'v');
    let chat = screen(&workspace);
    assert!(chat.contains("AI Chat | Notes"));
    assert!(chat.contains("Ctrl-x m  Notes"));
    assert!(!chat.contains("Ctrl-x m  AI Chat"));
    toggle_notes(&mut workspace);

    press(&mut workspace, KeyCode::Right);
    prefix(&mut workspace, 'v');
    let preview = screen(&workspace);
    assert!(preview.contains("Control [PDF p. 2]"), "{preview}");
    assert!(!preview.contains("**Control**"), "{preview}");
    assert!(!workspace.handle_paste("Ignored in preview".into()));
    assert_eq!(fs::read_to_string(&path).unwrap(), markdown);

    press(&mut workspace, KeyCode::Esc);
    press(&mut workspace, KeyCode::Char('!'));
    assert!(screen(&workspace).contains("#! Methods"));
    prefix(&mut workspace, 'v');
    prefix(&mut workspace, 'v');
    press_control(&mut workspace, 'u');
    assert!(screen(&workspace).contains("# Methods"));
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

    prefix(&mut workspace, 'S');
    assert!(screen(&workspace).contains("Draft kept"));
    let recovery = fs::read_dir(profile.cache_dir())
        .unwrap()
        .filter_map(Result::ok)
        .find(|file| {
            file.file_name()
                .to_string_lossy()
                .starts_with(".dactyl-notes-")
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
fn very_short_notes_keep_the_draft_and_preview_visible() {
    let profile = Profile::new();
    let mut workspace = profile.workspace();
    open(&mut workspace, profile.paper(1));
    toggle_notes(&mut workspace);

    assert!(workspace.handle_paste("# Visible draft".into()));
    let editor = screen_at(&workspace, 48, 5);
    assert!(editor.contains("# Visible draft"), "{editor}");

    prefix(&mut workspace, 'v');
    let preview = screen_at(&workspace, 48, 5);
    assert!(preview.contains("Visible draft"), "{preview}");
    assert!(!preview.contains("# Visible draft"), "{preview}");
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
    assert!(screen(&workspace).contains("Ctrl-x m  AI Chat"));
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

struct Profile(TempDir);

impl Profile {
    fn new() -> Self {
        let profile = Self(tempfile::tempdir().unwrap());
        fs::create_dir(profile.cache_dir()).unwrap();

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
        self.cache_dir()
            .join(format!("astro-ph_0601001v{version}.notes.md"))
    }
}

fn open(workspace: &mut Workspace, paper: Paper) {
    let id = paper.id.clone();
    workspace.open(paper);
    wait_for_document(workspace, &id);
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
