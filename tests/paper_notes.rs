use std::ops::ControlFlow;
use std::path::PathBuf;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};
use std::{fs, io};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use dactyl::assistant::{Answer, AnswerFuture, AssistantPrompt, AssistantTransport, Passage};
use dactyl::paper::{Paper, PaperId};
use dactyl::workspace::{NotesTool, Workspace};
use ratatui::{Terminal, backend::TestBackend};
use tempfile::TempDir;
use time::OffsetDateTime;
use tokio::sync::oneshot;

const PDF: &[u8] = include_bytes!("fixtures/physical-pages.pdf");
const TIMEOUT: Duration = Duration::from_secs(5);

#[test]
fn notes_offer_tools_only_for_the_open_paper_and_keep_chat_paste_private() {
    let profile = Profile::new();
    let mut workspace = profile.workspace();
    toggle_notes(&mut workspace);
    press(&mut workspace, KeyCode::Char('e'));
    assert!(!screen(&workspace).contains("Markdown notes"));
    assert!(workspace.take_notes_request().is_none());

    open(&mut workspace, profile.paper(1));
    toggle_notes(&mut workspace);
    let view = screen(&workspace);
    assert!(view.contains("Neovim"), "{view}");
    assert!(view.contains("Glow"), "{view}");
    assert!(!workspace.handle_paste("Private notes".into()));
    assert!(workspace.take_notes_request().is_none());

    toggle_notes(&mut workspace);
    assert!(!screen(&workspace).contains("Private notes"));
    assert!(!profile.notes_path(1).exists());
}

#[test]
fn note_tools_receive_the_open_paper_version_and_require_notes_focus() {
    let profile = Profile::new();
    let mut workspace = profile.workspace();
    open(&mut workspace, profile.paper(1));
    toggle_notes(&mut workspace);

    press(&mut workspace, KeyCode::Char('e'));
    let request = workspace.take_notes_request().unwrap();
    assert!(matches!(request.tool, NotesTool::Edit));
    assert_eq!(request.path, profile.notes_path(1));

    open(&mut workspace, profile.paper(2));
    press_control(&mut workspace, 'j');
    press(&mut workspace, KeyCode::Char('p'));
    let request = workspace.take_notes_request().unwrap();
    assert!(matches!(request.tool, NotesTool::Preview));
    assert_eq!(request.path, profile.notes_path(2));

    press_control(&mut workspace, 'x');
    press(&mut workspace, KeyCode::Char('?'));
    press(&mut workspace, KeyCode::Char('e'));
    assert!(workspace.take_notes_request().is_none());
}

#[test]
fn a_short_notes_pane_can_scroll_to_the_end_of_recovery_feedback() {
    let profile = Profile::new();
    let mut workspace = profile.workspace();
    open(&mut workspace, profile.paper(1));
    toggle_notes(&mut workspace);

    let feedback = [
        "Could not save notes",
        "Notes changed on disk",
        "Draft kept at",
        "/temporary/profile/",
        "pdf/",
        ".dactyl-notes-test/",
        "draft.notes.md",
    ];
    workspace.finish_notes_request(Err(io::Error::other(feedback.join("\n"))));

    let initial = screen_at(&workspace, 48, 12);
    assert!(initial.contains("Could not save notes"), "{initial}");
    assert!(!initial.contains("draft.notes.md"), "{initial}");

    for _ in &feedback {
        press(&mut workspace, KeyCode::Down);
    }

    let scrolled = screen_at(&workspace, 48, 12);
    assert!(scrolled.contains("draft.notes.md"), "{scrolled}");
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
    assert!(screen(&workspace).contains("Markdown notes"));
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
