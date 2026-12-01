use std::fs;
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use dactyl::assistant::{Answer, AnswerFuture, AssistantPrompt, AssistantTransport, Passage};
use dactyl::library::{Library, ReadingPosition};
use dactyl::paper::{Paper, PaperId};
use dactyl::workspace::Workspace;
use ratatui::{Terminal, backend::TestBackend};
use tempfile::TempDir;
use time::OffsetDateTime;
use tokio::sync::oneshot;

const PDF: &[u8] = include_bytes!("fixtures/physical-pages.pdf");
const TIMEOUT: Duration = Duration::from_secs(5);

#[test]
fn autosave_writes_markdown_beside_the_pdf_after_a_pause() {
    let profile = Profile::new();
    let mut workspace = profile.workspace();
    open(&mut workspace, profile.paper(1));

    toggle_notes(&mut workspace);
    assert!(screen(&workspace).contains("Markdown notes"));
    type_text(&mut workspace, "# Observations\n\n- λ is small\n");

    workspace.poll();
    let notes = profile.notes_path(1);
    assert!(!notes.exists(), "the first edit was saved immediately");

    wait_for(&mut workspace, |_| notes.exists());
    assert_eq!(
        fs::read_to_string(notes).unwrap(),
        "# Observations\n\n- λ is small\n"
    );
    assert_eq!(fs::read(profile.pdf_path(1)).unwrap(), PDF);
}

#[test]
fn markdown_paste_autosaves_at_the_caret_as_one_edit() {
    let profile = Profile::new();
    let notes = profile.notes_path(1);
    fs::write(&notes, "# Existing suffix").unwrap();
    let mut workspace = profile.workspace();
    open(&mut workspace, profile.paper(1));
    toggle_notes(&mut workspace);
    press(&mut workspace, KeyCode::Right);
    press(&mut workspace, KeyCode::Right);

    // Terminals can send LF, CRLF, or CR for a clipboard line break.
    let clipboard = "Café review\r\n\r\tIndented λ note\n\n- Check page 2\r\n\r\n";
    let expected = "# Café review\n\n\tIndented λ note\n\n- Check page 2\n\nExisting suffix";
    assert!(workspace.accepts_paste());
    assert!(workspace.handle_paste(clipboard.into()));
    press_control(&mut workspace, 'u');
    let after_undo = screen(&workspace);
    assert!(!after_undo.contains("Café review"));
    assert!(after_undo.contains("# Existing suffix"));
    press_control(&mut workspace, 'r');

    assert_eq!(fs::read(&notes).unwrap(), b"# Existing suffix");
    wait_for(&mut workspace, |_| {
        fs::read(&notes).unwrap() == expected.as_bytes()
    });
}

#[test]
fn notes_paste_requires_a_loaded_editor_with_focus_and_no_overlay() {
    let profile = Profile::new();
    let mut workspace = profile.workspace();
    toggle_notes(&mut workspace);
    assert!(!workspace.accepts_paste());

    let notes = profile.notes_path(1);
    fs::write(&notes, [0xff]).unwrap();
    open(&mut workspace, profile.paper(1));
    press_control(&mut workspace, 'j');
    assert!(screen(&workspace).contains("Could not load notes"));
    assert!(!workspace.accepts_paste());

    fs::remove_file(&notes).unwrap();
    press_control(&mut workspace, 's');
    assert!(workspace.accepts_paste());

    press(&mut workspace, KeyCode::Tab);
    assert!(!workspace.accepts_paste());
    assert!(!workspace.handle_paste("Paste outside Notes".into()));

    press_control(&mut workspace, 'j');
    press_control(&mut workspace, 'x');
    press(&mut workspace, KeyCode::Char('?'));
    assert!(screen(&workspace).contains("Keybindings"));
    assert!(!workspace.accepts_paste());
    assert!(!workspace.handle_paste("Paste under Help".into()));

    press(&mut workspace, KeyCode::Esc);
    assert!(workspace.accepts_paste());
    workspace.flush_pending_notes().unwrap();
    assert!(!notes.exists());
}

#[test]
fn markdown_paste_discards_non_markdown_control_characters() {
    let profile = Profile::new();
    let mut workspace = profile.workspace();
    open(&mut workspace, profile.paper(1));
    toggle_notes(&mut workspace);

    let clipboard = "# Observations\n\tλ\x1b\x07\u{009b}\x00\x7f note\n";
    assert!(workspace.handle_paste(clipboard.into()));
    press_control(&mut workspace, 's');

    let saved = fs::read(profile.notes_path(1)).unwrap();
    assert_eq!(saved, "# Observations\n\tλ note\n".as_bytes());
}

#[test]
fn switching_versions_and_quitting_flush_pending_edits_for_an_offline_restart() {
    let profile = Profile::new();
    let first = profile.paper(1);
    let second = profile.paper(2);
    let library = Library::new(profile.library_dir());
    library
        .save(first.clone(), ReadingPosition::default())
        .unwrap();
    library
        .save(second.clone(), ReadingPosition::default())
        .unwrap();
    let mut workspace = profile.workspace();
    open(&mut workspace, first.clone());

    toggle_notes(&mut workspace);
    type_text(&mut workspace, "Version one");
    workspace.open(second.clone());
    assert_eq!(
        fs::read_to_string(profile.notes_path(1)).unwrap(),
        "Version one"
    );

    wait_for_document(&mut workspace, &second.id);
    assert!(!screen(&workspace).contains("Version one"));
    press(&mut workspace, KeyCode::Tab);
    type_text(&mut workspace, "Version two");
    toggle_notes(&mut workspace);
    assert_eq!(workspace.handle_key(control('q')), ControlFlow::Break(()));
    assert_eq!(
        fs::read_to_string(profile.notes_path(2)).unwrap(),
        "Version two"
    );
    drop(workspace);

    let mut restarted = profile.workspace();
    wait_for(&mut restarted, |workspace| {
        screen(workspace).contains("astro-ph/0601001v1")
    });
    press(&mut restarted, KeyCode::Tab);
    press(&mut restarted, KeyCode::Enter);
    wait_for_document(&mut restarted, &first.id);

    toggle_notes(&mut restarted);
    assert!(screen(&restarted).contains("Version one"));
    assert!(!screen(&restarted).contains("Version two"));

    open(&mut restarted, second);
    assert!(screen(&restarted).contains("Version two"));
    assert!(!screen(&restarted).contains("Version one"));
}

#[test]
fn returning_to_the_library_flushes_pending_notes() {
    let profile = Profile::new();
    let mut workspace = profile.workspace();
    open(&mut workspace, profile.paper(1));

    toggle_notes(&mut workspace);
    type_text(&mut workspace, "Keep this on return");
    press(&mut workspace, KeyCode::Esc);

    assert!(workspace.active_document().is_none());
    assert_eq!(
        fs::read_to_string(profile.notes_path(1)).unwrap(),
        "Keep this on return"
    );
}

#[test]
fn a_write_failure_keeps_edits_and_blocks_leaving_until_they_can_be_saved() {
    let profile = Profile::new();
    let first = profile.paper(1);
    let second = profile.paper(2);
    let mut workspace = profile.workspace();
    open(&mut workspace, first.clone());

    toggle_notes(&mut workspace);
    type_text(&mut workspace, "Keep this draft");
    let notes = profile.notes_path(1);
    fs::create_dir(&notes).unwrap();
    wait_for(&mut workspace, |workspace| {
        screen(workspace).contains("Could not save notes")
    });

    workspace.open(second.clone());
    assert_eq!(workspace.active_document().unwrap().0.id, first.id);
    assert_eq!(
        workspace.handle_key(control('q')),
        ControlFlow::Continue(())
    );
    assert!(screen(&workspace).contains("Keep this draft"));
    assert!(screen(&workspace).contains("Could not save notes"));

    fs::remove_dir(&notes).unwrap();
    assert_eq!(
        workspace.handle_key(control('s')),
        ControlFlow::Continue(())
    );
    assert_eq!(fs::read_to_string(notes).unwrap(), "Keep this draft");
    assert!(!screen(&workspace).contains("Could not save notes"));
    open(&mut workspace, second);
}

#[test]
fn unreadable_notes_are_preserved_until_the_read_can_be_retried() {
    let profile = Profile::new();
    let paper = profile.paper(1);
    let path = profile.notes_path(1);
    let invalid_utf8 = [0xff];
    fs::write(&path, invalid_utf8).unwrap();
    let mut workspace = profile.workspace();
    open(&mut workspace, paper);

    toggle_notes(&mut workspace);
    assert!(screen(&workspace).contains("Could not load notes"));
    type_text(&mut workspace, "Would overwrite existing content");
    assert_eq!(
        workspace.handle_key(control('s')),
        ControlFlow::Continue(())
    );
    assert_eq!(fs::read(&path).unwrap(), invalid_utf8);

    fs::write(&path, "Recovered original").unwrap();
    assert_eq!(
        workspace.handle_key(control('s')),
        ControlFlow::Continue(())
    );
    assert!(screen(&workspace).contains("Recovered original"));
}

#[test]
fn a_second_workspace_does_not_overwrite_notes_saved_by_the_first() {
    let profile = Profile::new();
    let paper = profile.paper(1);
    let path = profile.notes_path(1);
    let mut first = profile.workspace();
    let mut second = profile.workspace();
    open(&mut first, paper.clone());
    open(&mut second, paper);
    toggle_notes(&mut first);
    toggle_notes(&mut second);

    type_text(&mut first, "First workspace");
    assert_eq!(first.handle_key(control('s')), ControlFlow::Continue(()));
    type_text(&mut second, "B");
    assert_eq!(second.handle_key(control('s')), ControlFlow::Continue(()));

    assert_eq!(fs::read_to_string(&path).unwrap(), "First workspace");
    let feedback = screen(&second);
    assert!(feedback.contains("notes changed on disk"), "{feedback}");

    press(&mut second, KeyCode::Backspace);
    assert_eq!(second.handle_key(control('q')), ControlFlow::Break(()));
    assert_eq!(fs::read_to_string(path).unwrap(), "First workspace");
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
    type_text(&mut workspace, "Private notes");
    toggle_notes(&mut workspace);
    assert!(screen(&workspace).contains("Existing question"));
    assert!(!screen(&workspace).contains("Private notes"));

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
    wait_for(&mut workspace, |_| profile.notes_path(1).exists());
    assert!(screen(&workspace).contains("Private notes"));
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
            published_at: OffsetDateTime::UNIX_EPOCH,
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
    let mut terminal = Terminal::new(TestBackend::new(120, 28)).unwrap();
    terminal.draw(|frame| workspace.draw(frame)).unwrap();

    terminal.backend().to_string()
}

fn toggle_notes(workspace: &mut Workspace) {
    assert_eq!(
        workspace.handle_key(control('x')),
        ControlFlow::Continue(())
    );
    press(workspace, KeyCode::Char('m'));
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
