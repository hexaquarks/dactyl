use std::fs;
use std::ops::ControlFlow;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use didakt::assistant::{
    Answer, AnswerFuture, AssistantError, AssistantPrompt, AssistantTransport, Passage,
};
use didakt::library::{Library, ReadingPosition};
use didakt::paper::{Paper, PaperId};
use didakt::workspace::Workspace;
use ratatui::{Terminal, backend::TestBackend, layout::Rect, text::Line};
use serde_json::{Value, json};
use tempfile::TempDir;
use time::OffsetDateTime;
use tokio::sync::oneshot;

const PHYSICAL_PAGES: &[u8] = include_bytes!("fixtures/physical-pages.pdf");
const WAIT_FOR_WORKER: Duration = Duration::from_secs(5);

#[test]
fn login_opens_from_the_open_papers_chat_composer() {
    let profile = tempfile::tempdir().unwrap();
    let root = profile.path();
    let mut workspace = Workspace::with_profile(root.join("library"), root.join("cache")).unwrap();

    workspace.open(cached_paper(&profile, 1));
    wait_for_document(&mut workspace);

    assert_eq!(
        workspace.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL)),
        ControlFlow::Continue(())
    );
    press(&mut workspace, KeyCode::Char('/'));
    let all = render(&workspace, 120);
    assert!(all.contains("› /login"), "{all}");
    assert!(all.contains("/model"), "{all}");
    assert!(all.contains("/logout"), "{all}");

    for character in "log".chars() {
        press(&mut workspace, KeyCode::Char(character));
    }
    let filtered = render(&workspace, 120);
    assert!(filtered.contains("› /login"), "{filtered}");
    assert!(filtered.contains("/logout"), "{filtered}");
    assert!(!filtered.contains("/model"), "{filtered}");

    press(&mut workspace, KeyCode::Down);
    assert!(render(&workspace, 120).contains("› /logout"));
    press(&mut workspace, KeyCode::Up);
    press(&mut workspace, KeyCode::Enter);

    let login = render(&workspace, 120);
    assert!(login.contains("OpenAI / ChatGPT"), "{login}");
    assert!(login.contains("Anthropic / Claude"), "{login}");

    press(&mut workspace, KeyCode::Down);
    press(&mut workspace, KeyCode::Enter);
    let methods = render(&workspace, 120);
    assert!(methods.contains("ANTHROPIC_API_KEY"), "{methods}");
    assert!(methods.contains("Use the saved API key"), "{methods}");

    press(&mut workspace, KeyCode::Esc);
    assert!(!render(&workspace, 120).contains("ANTHROPIC_API_KEY"));
    assert!(!root.join("library/assistant/provider.json").exists());
}

#[test]
fn model_picker_stays_inside_chat_and_cancel_preserves_the_active_model() {
    let profile = tempfile::tempdir().unwrap();
    let (mut workspace, _) = workspace(&profile);
    workspace.open(cached_paper(&profile, 1));
    wait_for_document(&mut workspace);
    press_modified(&mut workspace, KeyCode::Char('j'), KeyModifiers::CONTROL);
    press(&mut workspace, KeyCode::Right);

    for character in "/model".chars() {
        press(&mut workspace, KeyCode::Char(character));
    }
    press(&mut workspace, KeyCode::Enter);
    press(&mut workspace, KeyCode::Down);

    let wide = render_at(&workspace, 120, 28);
    assert!(wide.contains("AI Chat"), "{wide}");
    assert!(wide.contains("GPT-6.3 Astra (current)"), "{wide}");
    assert!(wide.contains("› GPT-6.2 Sol"), "{wide}");
    for line in wide.lines().filter(|line| line.contains("GPT-")) {
        let (left, _) = line.split_once("GPT-").unwrap();
        assert!(left.contains("││"), "{line}");
    }

    for height in [7, 12, 18] {
        let compact = render_at(&workspace, 24, height);
        assert!(compact.contains("› GPT-6.2 Sol"), "{compact}");
        assert!(compact.contains("GPT-6.3 Astra Advanced"), "{compact}");
    }

    press(&mut workspace, KeyCode::Esc);
    let restored = render_at(&workspace, 24, 18);
    assert!(restored.contains("GPT-6.3 Astra Advanced"), "{restored}");
    assert!(!restored.contains("GPT-6.2 Sol"), "{restored}");
    let preferences = profile.path().join("library/assistant/provider.json");
    assert!(!preferences.exists());
}

#[test]
fn assistant_shortcuts_use_the_loaded_pdf_and_all_five_skills() {
    let profile = tempfile::tempdir().unwrap();
    let paper = cached_paper(&profile, 1);

    Library::new(profile.path().join("library"))
        .save(paper, ReadingPosition::default())
        .unwrap();
    let (mut workspace, requests) = workspace(&profile);

    press(&mut workspace, KeyCode::Tab);
    wait_for(&mut workspace, |workspace| {
        render(workspace, 120).contains("Synthetic reading paper")
    });
    press(&mut workspace, KeyCode::Enter);
    wait_for_document(&mut workspace);

    press(&mut workspace, KeyCode::Right);
    press(&mut workspace, KeyCode::Right);
    assert_eq!(workspace.active_document().unwrap().2.page, 3);

    press(&mut workspace, KeyCode::Tab);
    let initial = render_at(&workspace, 60, 20);
    assert!(!initial.contains("Intermediate"), "{initial}");

    press(&mut workspace, KeyCode::Left);
    press(&mut workspace, KeyCode::Left);

    let skills = [
        ("Beginner", "everyday question"),
        ("Novice", "worked example"),
        ("Intermediate", "method, evidence, and assumptions"),
        ("Advanced", "design choices"),
        ("Expert", "alternative interpretations"),
    ];

    for (level, instruction) in skills {
        for (width, height) in [(60, 20), (120, 36)] {
            let screen = render_at(&workspace, width, height);
            let status = screen.lines().find(|line| line.contains("GPT-6.3 Astra"));
            assert!(status.is_some_and(|line| line.contains(level)), "{screen}");
        }

        explain(&mut workspace);
        let request = requests.recv_timeout(WAIT_FOR_WORKER).unwrap();

        assert_eq!(request.input["paper_version"], "2611.01234v1");
        assert_eq!(request.input["task"], "explain_current_page");
        assert_eq!(request.input["current_pdf_page"], 3);
        assert_eq!(request.input["excerpts"][0]["pdf_page"], 3);
        assert!(
            request.input["excerpts"][0]["text"]
                .as_str()
                .unwrap()
                .contains("The third physical page follows a blank page.")
        );
        assert!(request.instructions.contains(instruction));

        let answer = format!("{level} explains this page.");
        request.reply.send(Ok(cited(&answer, 3))).unwrap();
        wait_for(&mut workspace, |workspace| {
            let screen = render(workspace, 40);

            screen.contains(&format!("{level} explains"))
                && screen.contains("page.")
                && screen.contains("[PDF p. 3]")
        });
        press(&mut workspace, KeyCode::Right);
    }

    for character in "j/k question about page 2".chars() {
        press(&mut workspace, KeyCode::Char(character));
    }
    press(&mut workspace, KeyCode::Enter);

    let request = requests.recv_timeout(WAIT_FOR_WORKER).unwrap();
    assert_eq!(request.input["question"], "j/k question about page 2");
    assert_eq!(
        request.input["earlier_dialogue"].as_array().unwrap().len(),
        3
    );
    assert_eq!(request.input["unavailable_requested_pages"], json!([2]));

    let unsupported = Answer {
        passages: Vec::new(),
        evidence_limit: "PDF page 2 has no extractable text.".to_owned(),
    };
    request.reply.send(Ok(unsupported)).unwrap();

    wait_for(&mut workspace, |workspace| {
        render(workspace, 40).contains("Evidence limit")
    });

    let quit = KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL);
    assert_eq!(workspace.handle_key(quit), ControlFlow::Continue(()));
    assert!(render(&workspace, 40).contains("Quit Didakt?"));
    press(&mut workspace, KeyCode::Right);
    assert_eq!(
        workspace.handle_key(KeyEvent::from(KeyCode::Enter)),
        ControlFlow::Break(())
    );
}

#[test]
fn shifted_arrows_change_chat_level_without_moving_the_draft_caret() {
    let profile = tempfile::tempdir().unwrap();
    let (mut workspace, requests) = workspace(&profile);
    workspace.open(cached_paper(&profile, 1));
    wait_for_document(&mut workspace);

    press_modified(&mut workspace, KeyCode::Right, KeyModifiers::ALT);
    assert_eq!(workspace.active_document().unwrap().2.page, 1);
    press_modified(&mut workspace, KeyCode::Right, KeyModifiers::SHIFT);
    assert_eq!(workspace.active_document().unwrap().2.page, 1);
    press(&mut workspace, KeyCode::Right);
    press(&mut workspace, KeyCode::Right);
    assert_eq!(workspace.active_document().unwrap().2.page, 3);

    press(&mut workspace, KeyCode::Tab);
    press(&mut workspace, KeyCode::Left);
    assert!(render(&workspace, 120).contains("Novice"));

    for character in "Caf?".chars() {
        press(&mut workspace, KeyCode::Char(character));
    }
    press(&mut workspace, KeyCode::Left);
    press_modified(&mut workspace, KeyCode::Right, KeyModifiers::SHIFT);
    assert!(render(&workspace, 120).contains("Intermediate"));
    press_modified(&mut workspace, KeyCode::Left, KeyModifiers::SHIFT);
    assert!(render(&workspace, 120).contains("Novice"));

    press_modified(&mut workspace, KeyCode::Left, KeyModifiers::ALT);
    press(&mut workspace, KeyCode::Char('é'));
    explain(&mut workspace);
    let explanation = requests.recv_timeout(WAIT_FOR_WORKER).unwrap();
    assert!(explanation.instructions.contains("worked example"));

    press_modified(&mut workspace, KeyCode::Right, KeyModifiers::SHIFT);
    assert!(render(&workspace, 120).contains("Novice"));
    explanation.reply.send(Ok(cited("Evidence.", 3))).unwrap();
    wait_for(&mut workspace, |workspace| {
        render(workspace, 120).contains("Evidence.")
    });

    press(&mut workspace, KeyCode::Enter);
    let question = requests.recv_timeout(WAIT_FOR_WORKER).unwrap();
    assert_eq!(question.input["question"], "Café?");
    assert!(question.instructions.contains("worked example"));
}

#[test]
fn returning_from_browse_restores_the_existing_assistant_draft() {
    let profile = tempfile::tempdir().unwrap();
    let (mut workspace, requests) = workspace(&profile);

    workspace.open(cached_paper(&profile, 1));
    wait_for_document(&mut workspace);
    press(&mut workspace, KeyCode::Tab);

    for character in "Existing question".chars() {
        press(&mut workspace, KeyCode::Char(character));
    }

    let discover = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL);
    assert_eq!(workspace.handle_key(discover), ControlFlow::Continue(()));
    let browse = render(&workspace, 55);
    assert!(browse.contains("Subjects"), "{browse}");
    assert!(!browse.contains("Existing question"), "{browse}");

    press(&mut workspace, KeyCode::Backspace);
    explain(&mut workspace);
    press(&mut workspace, KeyCode::Tab);
    press(&mut workspace, KeyCode::Enter);
    press(&mut workspace, KeyCode::Esc);

    let assistant = render(&workspace, 55);
    assert!(assistant.contains("AI Chat  |  Notes"), "{assistant}");
    assert!(assistant.contains("Existing question"), "{assistant}");
    assert!(requests.try_recv().is_err());
}

#[test]
fn opening_a_new_version_discards_an_unapplied_reply_for_the_old_version() {
    let profile = tempfile::tempdir().unwrap();
    let (mut workspace, requests) = workspace(&profile);
    let original = cached_paper(&profile, 1);
    let revision = cached_paper(&profile, 2);

    workspace.open(original.clone());
    wait_for_document(&mut workspace);
    press(&mut workspace, KeyCode::Tab);
    explain(&mut workspace);

    let first = requests.recv_timeout(WAIT_FOR_WORKER).unwrap();
    first
        .reply
        .send(Ok(cited("First version evidence.", 1)))
        .unwrap();
    wait_for(&mut workspace, |workspace| {
        render(workspace, 40).contains("First version evidence.")
    });

    explain(&mut workspace);
    let late = requests.recv_timeout(WAIT_FOR_WORKER).unwrap();
    late.reply.send(Ok(cited("Stale answer.", 1))).unwrap();

    workspace.open(revision);
    wait_for_document(&mut workspace);
    press(&mut workspace, KeyCode::Tab);
    explain(&mut workspace);

    let current = requests.recv_timeout(WAIT_FOR_WORKER).unwrap();
    assert_eq!(current.input["paper_version"], "2611.01234v2");
    assert_eq!(current.input["earlier_dialogue"], json!([]));
    current
        .reply
        .send(Ok(cited("Revised evidence.", 1)))
        .unwrap();
    wait_for(&mut workspace, |workspace| {
        render(workspace, 40).contains("Revised evidence.")
    });

    workspace.open(original);
    wait_for_document(&mut workspace);
    press(&mut workspace, KeyCode::Tab);
    let screen = render(&workspace, 40);

    assert!(screen.contains("First version evidence."));
    assert!(!screen.contains("Stale answer."));
    assert!(!screen.contains("Revised evidence."));
}

#[test]
fn escape_in_the_assistant_cancels_the_request_and_keeps_the_pdf_open() {
    let profile = tempfile::tempdir().unwrap();
    let (mut workspace, requests) = workspace(&profile);
    let paper = cached_paper(&profile, 1);

    workspace.open(paper.clone());
    wait_for_document(&mut workspace);

    // Start the request from the inactive Chat pane to check mouse routing.
    let area = Rect::new(0, 0, 120, 28);
    let reader = render_at(&workspace, area.width, area.height);
    let (row, column) = reader
        .lines()
        .enumerate()
        .find_map(|(row, line)| {
            let (before, _) = line.trim_start_matches('"').split_once("Ctrl-e  Explain")?;
            Some((row as u16, Line::raw(before).width() as u16))
        })
        .expect("Chat footer");

    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };
    assert!(workspace.handle_mouse(click, area));

    let pending = render_at(&workspace, area.width, area.height);
    assert_eq!(pending.matches("Esc  Cancel").count(), 1, "{pending}");
    assert!(!pending.contains("Ctrl-e  Explain"));

    let compact = render_at(&workspace, 30, 18);
    assert!(compact.contains("Cancel"), "{compact}");

    let request = requests.recv_timeout(WAIT_FOR_WORKER).unwrap();
    request
        .reply
        .send(Ok(cited("Cancelled answer.", 1)))
        .unwrap();
    press(&mut workspace, KeyCode::Esc);
    workspace.poll();

    let screen = render(&workspace, 40);
    assert_eq!(workspace.active_document().unwrap().0.id, paper.id);
    assert!(screen.contains("Request cancelled."));
    assert!(!screen.contains("Cancelled answer."));
}

#[test]
fn compact_draft_shows_the_full_question_before_submission() {
    let profile = tempfile::tempdir().unwrap();
    let (mut workspace, requests) = workspace(&profile);
    workspace.open(cached_paper(&profile, 1));
    wait_for_document(&mut workspace);
    press(&mut workspace, KeyCode::Tab);

    let question = concat!(
        "Explain how subtracting the background changes the photon count and why ",
        "the study weights each bin before summing the result."
    );
    for character in question.chars() {
        press(&mut workspace, KeyCode::Char(character));
    }

    // Shrinking the pane can scroll the draft. Restoring it must reveal the first row again.
    let short = render_at(&workspace, 60, 16);
    assert!(short.contains("summing the result."), "{short}");

    let screen = render_at(&workspace, 60, 20);
    assert!(screen.contains("› Explain how subtracting"), "{screen}");
    assert!(screen.contains("photon count and why"), "{screen}");
    assert!(screen.contains("before summing the result."), "{screen}");

    let mut rows = screen.lines().rev();
    rows.find(|row| row.contains("Esc  Back"))
        .expect("local shortcuts");
    assert!(rows.next().unwrap().contains("────"), "{screen}");
    assert!(requests.try_recv().is_err());

    press(&mut workspace, KeyCode::Enter);
    let request = requests.recv_timeout(WAIT_FOR_WORKER).unwrap();
    assert_eq!(request.input["question"], question);
}

#[test]
fn clicking_before_a_word_in_the_compact_composer_inserts_there() {
    let profile = tempfile::tempdir().unwrap();
    let (mut workspace, _) = workspace(&profile);
    workspace.open(cached_paper(&profile, 1));
    wait_for_document(&mut workspace);
    press(&mut workspace, KeyCode::Tab);

    for character in "Count photons".chars() {
        press(&mut workspace, KeyCode::Char(character));
    }

    let screen = Rect::new(0, 0, 60, 20);
    let rendered = render_at(&workspace, screen.width, screen.height);
    let (row, prefix) = rendered
        .lines()
        .enumerate()
        .find_map(|(row, line)| {
            let (prefix, _) = line.trim_start_matches('"').split_once("photons")?;
            Some((row, prefix))
        })
        .expect("The compact composer shows the draft");

    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: Line::raw(prefix).width() as u16,
        row: row as u16,
        modifiers: KeyModifiers::NONE,
    };
    workspace.handle_mouse(click, screen);
    for character in "only ".chars() {
        press(&mut workspace, KeyCode::Char(character));
    }

    let screen = render_at(&workspace, 60, 20);
    assert!(screen.contains("› Count only photons"), "{screen}");
}

#[test]
fn short_assistant_shows_the_question_draft_before_sending() {
    let profile = tempfile::tempdir().unwrap();
    let (mut workspace, _) = workspace(&profile);

    workspace.open(cached_paper(&profile, 1));
    wait_for_document(&mut workspace);
    press(&mut workspace, KeyCode::Tab);
    press(&mut workspace, KeyCode::Char('q'));

    assert!(render_at(&workspace, 40, 5).contains("› q"));
    assert!(render_at(&workspace, 40, 3).contains("› q"));
}

#[test]
fn short_chat_keeps_the_selected_command_above_the_draft() {
    let profile = tempfile::tempdir().unwrap();
    let (mut workspace, _) = workspace(&profile);

    workspace.open(cached_paper(&profile, 1));
    wait_for_document(&mut workspace);
    press(&mut workspace, KeyCode::Tab);
    press(&mut workspace, KeyCode::Char('/'));
    press(&mut workspace, KeyCode::Down);

    for height in [5, 6] {
        let screen = render_at(&workspace, 40, height);
        assert!(screen.contains("› /logout"), "{screen}");
        assert_eq!(screen.matches("› /").count(), 2, "{screen}");
    }
}

#[test]
fn short_assistant_shows_complete_provider_recovery_guidance() {
    let profile = tempfile::tempdir().unwrap();
    let (mut workspace, requests) = workspace(&profile);

    workspace.open(cached_paper(&profile, 1));
    wait_for_document(&mut workspace);
    press(&mut workspace, KeyCode::Tab);
    explain(&mut workspace);
    let request = requests.recv_timeout(WAIT_FOR_WORKER).unwrap();
    request
        .reply
        .send(Err(AssistantError::CodexSessionRejected))
        .unwrap();

    wait_for(&mut workspace, |workspace| {
        render(workspace, 40).contains("Codex sign-in rejected.")
    });
    for height in 6..=12 {
        let screen = render_at(&workspace, 40, height);
        let words: Vec<_> = screen
            .split(|character: char| character.is_whitespace() || matches!(character, '│' | '"'))
            .filter(|word| !word.is_empty())
            .collect();
        let text = words.join(" ");

        assert!(text.contains("Codex sign-in rejected."), "{screen}");
        assert!(
            text.contains("In /login, choose Sign in with ChatGPT."),
            "height {height}: {screen}"
        );
        assert!(screen.contains("›   Type a question"), "{screen}");
    }
}

struct Request {
    input: Value,
    instructions: String,
    reply: oneshot::Sender<Result<Answer, AssistantError>>,
}

struct FixtureTransport(mpsc::Sender<Request>);

impl AssistantTransport for FixtureTransport {
    fn answer<'a>(&'a self, prompt: &'a AssistantPrompt) -> AnswerFuture<'a> {
        Box::pin(async move {
            let (reply, response) = oneshot::channel();
            let request = Request {
                input: serde_json::from_str(&prompt.input).unwrap(),
                instructions: prompt.instructions.clone(),
                reply,
            };
            self.0.send(request).unwrap();

            response.await.unwrap()
        })
    }
}

fn workspace(profile: &TempDir) -> (Workspace, mpsc::Receiver<Request>) {
    let (sender, receiver) = mpsc::channel();
    let root = profile.path();
    let workspace = Workspace::with_profile(root.join("library"), root.join("cache"))
        .unwrap()
        .with_assistant_transport(FixtureTransport(sender));

    (workspace, receiver)
}

fn cached_paper(profile: &TempDir, version: u32) -> Paper {
    let id = PaperId::new("2611.01234", version.try_into().unwrap());
    let cache = profile.path().join("cache");
    fs::create_dir_all(&cache).unwrap();
    fs::write(cache.join(format!("{id}.pdf")), PHYSICAL_PAGES).unwrap();

    Paper {
        id,
        title: "Synthetic reading paper".into(),
        authors: vec!["Fixture Author".into()],
        summary: "This metadata abstract is not PDF evidence.".into(),
        categories: vec!["astro-ph.GA".into()],
        pdf_url: "offline".into(),
        published_at: Some(OffsetDateTime::UNIX_EPOCH),
    }
}

fn press(workspace: &mut Workspace, code: KeyCode) {
    press_modified(workspace, code, KeyModifiers::NONE);
}

fn press_modified(workspace: &mut Workspace, code: KeyCode, modifiers: KeyModifiers) {
    let result = workspace.handle_key(KeyEvent::new(code, modifiers));

    assert_eq!(
        result,
        ControlFlow::Continue(()),
        "unexpected exit for {code:?}"
    );
}

fn explain(workspace: &mut Workspace) {
    let event = KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL);
    assert_eq!(workspace.handle_key(event), ControlFlow::Continue(()));
}

fn cited(text: &str, page: usize) -> Answer {
    Answer {
        passages: vec![Passage {
            text: text.to_owned(),
            pages: vec![page],
        }],
        evidence_limit: String::new(),
    }
}

fn render(workspace: &Workspace, width: u16) -> String {
    render_at(workspace, width, 20)
}

fn render_at(workspace: &Workspace, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| workspace.draw(frame)).unwrap();

    terminal.backend().to_string()
}

fn wait_for_document(workspace: &mut Workspace) {
    wait_for(workspace, |workspace| workspace.active_document().is_some());
}

fn wait_for(workspace: &mut Workspace, ready: impl Fn(&Workspace) -> bool) {
    let deadline = Instant::now() + WAIT_FOR_WORKER;

    loop {
        workspace.poll();

        if ready(workspace) {
            return;
        }

        assert!(
            Instant::now() < deadline,
            "workspace did not reach the expected state\n{}",
            render(workspace, 40)
        );
        thread::sleep(Duration::from_millis(5));
    }
}
