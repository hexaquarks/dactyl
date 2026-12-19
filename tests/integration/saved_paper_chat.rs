use std::fs;
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use didakt::assistant::{
    Answer, AnswerFuture, AnswerProgress, AssistantError, AssistantPrompt, AssistantTransport,
    Passage,
};
use didakt::conversation_storage::{CompletedTurn, ConversationStorage};
use didakt::library::{Library, ReadingPosition};
use didakt::paper::{Paper, PaperId};
use didakt::projects::ProjectCommand;
use didakt::workspace::{Workspace, research::ResearchStore};
use ratatui::{Terminal, backend::TestBackend, layout::Rect, text::Line};
use serde_json::{Value, json};
use tempfile::TempDir;
use time::OffsetDateTime;
use tokio::sync::oneshot;

const PDF: &[u8] = include_bytes!("../fixtures/physical-pages.pdf");
const TIMEOUT: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(5);
const SCREEN_WIDTH: u16 = 132;
const SCREEN_HEIGHT: u16 = 32;
const QUESTION: &str = "What does the PDF show?";
const ANSWER: &str = "The **measured signal** rises.";

#[test]
fn notebook_copies_the_chosen_answer_and_opens_its_exact_physical_pages() {
    let profile = TestProfile::new();
    let paper = profile.notebook_paper();
    let project = ResearchStore::new(profile.library_dir())
        .apply_project(ProjectCommand::Create {
            name: "Agent evaluations".into(),
            papers: Vec::new(),
        })
        .unwrap()
        .id;
    let path = profile
        .library_dir()
        .join("workspace/projects")
        .join(project.to_string())
        .join("notebook.md");
    Library::new(profile.library_dir())
        .save(
            paper.clone(),
            ReadingPosition {
                page: 12,
                ..Default::default()
            },
        )
        .unwrap();
    let turns = [
        CompletedTurn {
            question: "How were budgets matched?".into(),
            answer: "Both studies used the same token ceiling.\n\nEvidence limit: only two trials are shown.".into(),
            cited_pages: vec![2, 7],
        },
        CompletedTurn {
            question: "How does it generalize?".into(),
            answer: "The available evidence is insufficient.".into(),
            cited_pages: vec![],
        },
    ];
    profile.storage().checkpoint(&paper.id, &turns).unwrap();

    let mut workspace = profile.offline_workspace();
    open(&mut workspace, &paper);
    assert_eq!(workspace.active_document().unwrap().2.page, 12);
    focus_chat(&mut workspace);
    wait_for_screen(&mut workspace, "How does it generalize?");

    start_notebook_capture(&mut workspace);
    press(&mut workspace, KeyCode::Char('k'), KeyModifiers::NONE);
    append_answer(&mut workspace);
    wait_for_screen(&mut workspace, "Open notebook");
    assert_eq!(workspace.active_document().unwrap().2.page, 12);
    let markdown = fs::read_to_string(&path).unwrap();
    assert!(markdown.contains("Evidence limit"));
    assert!(!markdown.contains("generalize"));
    for page in [2, 7] {
        assert!(markdown.contains(&format!("didakt://arxiv/2610.90002/v1?p={page}")));
    }

    start_notebook_capture(&mut workspace);
    append_answer(&mut workspace);
    wait_for(&mut workspace, |_| {
        fs::read_to_string(&path).unwrap().contains("generalize")
    });

    // The first append leaves the shortcut visible behind the second transfer dialog.
    wait_for(&mut workspace, |workspace| {
        let screen = render(workspace);
        screen.contains("Open notebook") && !screen.contains("To Agent evaluations")
    });

    let markdown = fs::read_to_string(&path).unwrap();
    assert_eq!(markdown.matches("<!-- didakt-transfer:").count(), 2);
    assert!(markdown.contains("](didakt://arxiv/2610.90002/v1)"));

    press(&mut workspace, KeyCode::Char('o'), KeyModifiers::CONTROL);
    wait_for_screen(&mut workspace, "Agent evaluations / Notebook");
    wait_for_screen(&mut workspace, "same token ceiling");
    press(&mut workspace, KeyCode::Char('g'), KeyModifiers::NONE);
    wait_for_screen(&mut workspace, "2610.90002v1  p. 2");
    press(&mut workspace, KeyCode::Enter, KeyModifiers::NONE);
    wait_for(&mut workspace, |workspace| {
        workspace
            .active_document()
            .is_some_and(|(_, _, position)| position.page == 2)
    });
    press(&mut workspace, KeyCode::Esc, KeyModifiers::NONE);
    wait_for_screen(&mut workspace, "2610.90002v1  p. 2");
    press(&mut workspace, KeyCode::Down, KeyModifiers::NONE);
    press(&mut workspace, KeyCode::Enter, KeyModifiers::NONE);
    wait_for(&mut workspace, |workspace| {
        workspace
            .active_document()
            .is_some_and(|(_, _, position)| position.page == 7)
    });
    press(&mut workspace, KeyCode::Esc, KeyModifiers::NONE);
    wait_for_screen(&mut workspace, "2610.90002v1  p. 7");
    press(&mut workspace, KeyCode::Esc, KeyModifiers::NONE);
    wait_for_screen(&mut workspace, "same token ceiling");
    press(&mut workspace, KeyCode::Esc, KeyModifiers::NONE);
    wait_for_screen(&mut workspace, "How does it generalize?");
    assert_eq!(workspace.active_document().unwrap().2.page, 12);
}

fn start_notebook_capture(workspace: &mut Workspace) {
    press(workspace, KeyCode::Char('g'), KeyModifiers::CONTROL);
    let label = "Send answer to notebook";
    wait_for_screen(workspace, label);
    let screen = render(workspace);
    let (row, column) = screen
        .lines()
        .enumerate()
        .find_map(|(row, line)| {
            let byte = line.find(label)?;
            Some((row as u16, Line::raw(&line[..byte]).width() as u16))
        })
        .unwrap();
    assert!(workspace.handle_mouse(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            row,
            column,
            modifiers: KeyModifiers::NONE,
        },
        Rect::new(0, 0, SCREEN_WIDTH, SCREEN_HEIGHT),
    ));
    wait_for_screen(workspace, "Completed answers");
}

fn append_answer(workspace: &mut Workspace) {
    press(workspace, KeyCode::Enter, KeyModifiers::NONE);
    press(workspace, KeyCode::Enter, KeyModifiers::NONE);
    wait_for_screen(workspace, "To Agent evaluations");
    press(workspace, KeyCode::Tab, KeyModifiers::NONE);
    press(workspace, KeyCode::Enter, KeyModifiers::NONE);
}

#[test]
fn saving_after_an_answer_restores_markdown_and_references_offline_after_restart() {
    let profile = TestProfile::new();
    let paper = profile.paper(1);
    let (mut workspace, requests) = profile.workspace();

    open(&mut workspace, &paper);
    ask(&mut workspace, QUESTION);
    answer(&requests, ANSWER, 1);
    wait_for_screen(&mut workspace, "measured signal");
    assert!(!profile.transcript_path(&paper.id).exists());

    // The save should drain through shutdown even if no new frame is polled.
    save(&mut workspace);
    drop(workspace);

    let turns = profile.storage().load(&paper.id).unwrap();
    assert_eq!(turns, [completed_turn(QUESTION, ANSWER, 1)]);

    let mut restarted = profile.offline_workspace();
    wait_for_screen(&mut restarted, &paper.title);
    press(&mut restarted, KeyCode::Tab, KeyModifiers::NONE);
    press(&mut restarted, KeyCode::Down, KeyModifiers::NONE);
    press(&mut restarted, KeyCode::Enter, KeyModifiers::NONE);

    wait_for_screen(&mut restarted, "[p. 1]");
    let screen = render(&restarted);
    assert!(screen.contains(QUESTION), "{screen}");
    assert!(screen.contains("measured signal"), "{screen}");
    assert_eq!(
        restarted.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL)),
        ControlFlow::Break(())
    );
}

#[test]
fn saved_chat_citations_follow_physical_pages_without_losing_the_draft_or_scroll() {
    let profile = TestProfile::new();
    let paper = profile.paper(1);
    profile.save_record(&paper);

    let turn = CompletedTurn {
        question: QUESTION.to_owned(),
        answer: format!(
            "{}\n\nCompare both pages.\n[PDF p. 1] [PDF p. 3]",
            "A long observation.\n\n".repeat(18)
        ),
        cited_pages: vec![1, 3],
    };
    profile
        .storage()
        .checkpoint(&paper.id, std::slice::from_ref(&turn))
        .unwrap();

    let (mut workspace, requests) = profile.workspace();
    open(&mut workspace, &paper);
    focus_chat(&mut workspace);
    wait_for_screen(&mut workspace, QUESTION);
    assert!(workspace.handle_paste("Draft".into()));
    assert!(!render(&workspace).contains("[p. 3]"));

    press(&mut workspace, KeyCode::Char('f'), KeyModifiers::CONTROL);
    press(&mut workspace, KeyCode::Right, KeyModifiers::NONE);
    let focused = render(&workspace);
    assert!(focused.contains("[p. 1] [p. 3]"), "{focused}");

    let shorter = render_at_height(&workspace, SCREEN_HEIGHT - 8);
    assert!(shorter.contains("[p. 1] [p. 3]"), "{shorter}");
    let focused = render(&workspace);

    press(&mut workspace, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(workspace.active_document().unwrap().2.page, 3);
    let jumped = render(&workspace);
    assert!(jumped.contains("› Draft"), "{jumped}");
    assert_eq!(citation_location(&jumped), citation_location(&focused));
    assert!(requests.try_recv().is_err());

    let (column, row) = citation_location(&jumped);
    let screen = Rect::new(0, 0, SCREEN_WIDTH, SCREEN_HEIGHT);
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };
    let release = MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        ..click
    };

    workspace.handle_mouse(click, screen);
    workspace.handle_mouse(
        MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            ..click
        },
        screen,
    );
    workspace.handle_mouse(release, screen);
    assert_eq!(workspace.active_document().unwrap().2.page, 3);

    workspace.handle_mouse(click, screen);
    workspace.handle_mouse(release, screen);
    assert_eq!(workspace.active_document().unwrap().2.page, 1);
    assert_eq!(citation_location(&render(&workspace)), (column, row));

    press(&mut workspace, KeyCode::Char('f'), KeyModifiers::CONTROL);
    press(&mut workspace, KeyCode::Esc, KeyModifiers::NONE);
    press(&mut workspace, KeyCode::Char('!'), KeyModifiers::NONE);
    assert!(render(&workspace).contains("Draft!"));
    assert_eq!(profile.storage().load(&paper.id).unwrap(), [turn]);
}

fn citation_location(screen: &str) -> (u16, u16) {
    screen
        .lines()
        .enumerate()
        .find_map(|(row, line)| {
            let (before, _) = line.split_once("[p. 1]")?;
            // TestBackend encloses each rendered row in quotes.
            let column = Line::raw(before.trim_start_matches('"')).width();
            Some((column as u16, row as u16))
        })
        .expect("first citation is visible")
}

#[test]
fn ordinary_paper_chat_does_not_create_a_project_question() {
    let profile = TestProfile::new();
    let paper = profile.paper(1);
    profile.save_record(&paper);
    let store = ResearchStore::new(profile.library_dir());
    let project = store
        .apply_project(ProjectCommand::Create {
            name: "Ordinary chat fixture".into(),
            papers: vec![paper.id.clone()],
        })
        .unwrap()
        .id;
    let (mut workspace, requests) = profile.workspace();

    open(&mut workspace, &paper);
    ask(&mut workspace, QUESTION);
    answer(&requests, ANSWER, 1);
    wait_for_screen(&mut workspace, "measured signal");
    drop(workspace);

    assert_eq!(profile.storage().load(&paper.id).unwrap().len(), 1);
    let records = store.load_projects().unwrap();
    assert!(records.get(project).unwrap().questions().is_empty());
}

#[test]
fn a_failed_paper_save_never_checkpoints_its_chat() {
    let profile = TestProfile::new();
    let paper = profile.paper(1);
    let (mut workspace, requests) = profile.workspace();
    open(&mut workspace, &paper);

    let record = profile.library_dir().join(format!("{}.json", paper.id));
    fs::create_dir_all(&record).unwrap();
    ask(&mut workspace, QUESTION);
    answer(&requests, ANSWER, 1);
    wait_for_screen(&mut workspace, "measured signal");

    save(&mut workspace);
    wait_for_screen(&mut workspace, "Bookmark failed");
    drop(workspace);

    assert!(!profile.transcript_path(&paper.id).exists());
}

#[test]
fn restored_history_stays_local_across_providers() {
    let profile = TestProfile::new();
    let paper = profile.paper(1);
    profile.save_record(&paper);
    profile
        .storage()
        .checkpoint(&paper.id, &[completed_turn(QUESTION, ANSWER, 1)])
        .unwrap();

    for (provider, model) in [("open_ai", "gpt-5.4"), ("anthropic", "claude-sonnet-4-6")] {
        profile.set_provider(provider, model);
        let (mut workspace, requests) = profile.workspace();
        open(&mut workspace, &paper);

        wait_for_screen(&mut workspace, "measured signal");
        ask(&mut workspace, "Does the method generalize?");
        let request = requests.recv_timeout(TIMEOUT).unwrap();

        assert_eq!(request.input["earlier_dialogue"], json!([]));
        assert!(!request.input.to_string().contains("measured signal"));
    }
}

#[test]
fn saved_versions_restore_their_own_turns_without_duplication_on_switch() {
    let profile = TestProfile::new();
    let first = profile.paper(1);
    let second = profile.paper(2);
    profile.save_record(&first);
    profile.save_record(&second);
    profile
        .storage()
        .checkpoint(&first.id, &[completed_turn(QUESTION, "First result.", 1)])
        .unwrap();
    profile
        .storage()
        .checkpoint(&second.id, &[completed_turn(QUESTION, "Second result.", 3)])
        .unwrap();

    let mut workspace = profile.offline_workspace();
    for (paper, expected, other) in [
        (&first, "First result.", "Second result."),
        (&second, "Second result.", "First result."),
        (&first, "First result.", "Second result."),
    ] {
        open(&mut workspace, paper);
        wait_for_screen(&mut workspace, expected);
        let screen = render(&workspace);
        assert_eq!(screen.matches(expected).count(), 1, "{screen}");
        assert!(!screen.contains(other), "{screen}");
    }
}

#[test]
fn reopening_a_saved_paper_refreshes_its_history_from_disk() {
    let profile = TestProfile::new();
    let paper = profile.paper(1);
    profile.save_record(&paper);
    let first = completed_turn(QUESTION, ANSWER, 1);
    profile
        .storage()
        .checkpoint(&paper.id, std::slice::from_ref(&first))
        .unwrap();

    let mut workspace = profile.offline_workspace();
    open(&mut workspace, &paper);
    wait_for_screen(&mut workspace, "measured signal");

    let second = completed_turn("What is on page three?", "The third page has text.", 3);
    profile
        .storage()
        .checkpoint(&paper.id, &[first, second])
        .unwrap();

    open(&mut workspace, &paper);
    wait_for_screen(&mut workspace, "The third page has text.");
    assert_eq!(render(&workspace).matches("measured signal").count(), 1);
}

#[test]
fn broken_saved_chat_leaves_the_pdf_open_and_can_be_retried_after_repair() {
    let profile = TestProfile::new();
    let paper = profile.paper(1);
    profile.save_record(&paper);
    let path = profile.transcript_path(&paper.id);
    profile
        .storage()
        .checkpoint(&paper.id, &[completed_turn(QUESTION, "Future page.", 4)])
        .unwrap();
    let invalid = fs::read(&path).unwrap();

    let mut workspace = profile.offline_workspace();
    open(&mut workspace, &paper);
    wait_for_screen(&mut workspace, "Could not load saved chat");
    assert!(!render(&workspace).contains("Future page."));
    assert_eq!(fs::read(&path).unwrap(), invalid);

    fs::remove_file(&path).unwrap();
    profile
        .storage()
        .checkpoint(&paper.id, &[completed_turn(QUESTION, ANSWER, 1)])
        .unwrap();
    press(&mut workspace, KeyCode::Char('s'), KeyModifiers::NONE);

    wait_for_screen(&mut workspace, "[p. 1]");
    let screen = render(&workspace);
    assert!(!screen.contains("Could not load saved chat"), "{screen}");
    assert_eq!(screen.matches("measured signal").count(), 1, "{screen}");
}

#[test]
fn failed_chat_write_can_be_retried_without_duplicating_a_turn() {
    let profile = TestProfile::new();
    let paper = profile.paper(1);
    profile.save_record(&paper);
    let (mut workspace, requests) = profile.workspace();
    open(&mut workspace, &paper);

    let lock = profile.transcript_path(&paper.id).with_file_name(".lock");
    fs::create_dir_all(&lock).unwrap();
    ask(&mut workspace, QUESTION);
    answer(&requests, ANSWER, 1);
    wait_for_screen(&mut workspace, "Could not save chat");
    assert!(profile.storage().load(&paper.id).unwrap().is_empty());

    fs::remove_dir(lock).unwrap();
    save(&mut workspace);
    drop(workspace);
    let turns = profile.storage().load(&paper.id).unwrap();
    assert_eq!(turns, [completed_turn(QUESTION, ANSWER, 1)]);

    let mut workspace = profile.offline_workspace();
    open(&mut workspace, &paper);
    wait_for_screen(&mut workspace, "measured signal");
    save(&mut workspace);
    drop(workspace);
    let turns = profile.storage().load(&paper.id).unwrap();
    assert_eq!(turns, [completed_turn(QUESTION, ANSWER, 1)]);
}

#[test]
fn retry_reloads_concurrent_history_and_preserves_both_windows_turns() {
    let profile = TestProfile::new();
    let paper = profile.paper(1);
    profile.save_record(&paper);
    profile.set_provider("open_ai", "gpt-5.4");
    let original = completed_turn(QUESTION, ANSWER, 1);
    profile
        .storage()
        .checkpoint(&paper.id, std::slice::from_ref(&original))
        .unwrap();

    let (mut first, first_requests) = profile.workspace();
    let (mut second, second_requests) = profile.workspace();
    for workspace in [&mut first, &mut second] {
        open(workspace, &paper);
        wait_for_screen(workspace, "measured signal");
    }

    let first_turn = completed_turn("What is the first result?", "First window.", 1);
    ask(&mut first, &first_turn.question);
    answer(&first_requests, "First window.", 1);
    wait_for_screen(&mut first, "First window.");
    drop(first);

    let second_turn = completed_turn("What is the second result?", "Second window.", 1);
    ask(&mut second, &second_turn.question);
    answer(&second_requests, "Second window.", 1);
    wait_for_screen(&mut second, "Could not save chat");

    save(&mut second);
    wait_for_screen(&mut second, "First window.");
    wait_for(&mut second, |_| {
        profile.storage().load(&paper.id).unwrap()
            == [original.clone(), first_turn.clone(), second_turn.clone()]
    });
    let screen = render(&second);
    assert!(screen.contains("Second window."), "{screen}");

    ask(&mut second, "What does my latest result imply?");
    let follow_up = second_requests.recv_timeout(TIMEOUT).unwrap();
    assert_eq!(
        follow_up.input["earlier_dialogue"],
        json!([{"question": second_turn.question, "answer": second_turn.answer}])
    );
}

#[test]
fn a_first_save_loads_an_archive_created_by_another_window() {
    let profile = TestProfile::new();
    let paper = profile.paper(1);
    let (mut workspace, requests) = profile.workspace();
    open(&mut workspace, &paper);

    ask(&mut workspace, QUESTION);
    answer(&requests, ANSWER, 1);
    wait_for_screen(&mut workspace, "measured signal");

    profile.save_record(&paper);
    let archive = [
        completed_turn(QUESTION, ANSWER, 1),
        completed_turn("What else is known?", "Earlier archive detail.", 1),
    ];
    profile.storage().checkpoint(&paper.id, &archive).unwrap();
    assert!(!render(&workspace).contains("Earlier archive detail."));

    save(&mut workspace);
    wait_for_screen(&mut workspace, "Earlier archive detail.");
    let screen = render(&workspace);
    assert_eq!(screen.matches("measured signal").count(), 1, "{screen}");
    assert_eq!(profile.storage().load(&paper.id).unwrap(), archive);
}

#[test]
fn a_busy_chat_checkpoint_reports_a_retriable_error() {
    let profile = TestProfile::new();
    let paper = profile.paper(1);
    profile.save_record(&paper);
    profile
        .storage()
        .checkpoint(&paper.id, &[completed_turn(QUESTION, ANSWER, 1)])
        .unwrap();
    let (mut workspace, requests) = profile.workspace();
    open(&mut workspace, &paper);
    wait_for_screen(&mut workspace, "measured signal");

    let path = profile.transcript_path(&paper.id).with_file_name(".lock");
    let lock = fs::File::options().write(true).open(path).unwrap();
    lock.lock().unwrap();
    ask(&mut workspace, "Does the result generalize?");
    answer(&requests, "The sample is limited.", 1);
    wait_for_screen(&mut workspace, "Could not save chat");
    drop(lock);

    save(&mut workspace);
    wait_for(&mut workspace, |_| {
        profile.storage().load(&paper.id).unwrap().len() == 2
    });
}

#[test]
fn streamed_cancelled_and_invalid_replies_leave_the_previous_checkpoint_intact() {
    let profile = TestProfile::new();
    let paper = profile.paper(1);
    profile.save_record(&paper);
    let existing = [completed_turn(QUESTION, ANSWER, 1)];
    profile.storage().checkpoint(&paper.id, &existing).unwrap();
    let (mut workspace, requests) = profile.workspace();
    open(&mut workspace, &paper);

    ask(&mut workspace, "Will this request finish?");
    let cancelled = requests.recv_timeout(TIMEOUT).unwrap();
    cancelled.preview(r#"{"passages":[{"text":"Visible partial"#);
    wait_for_screen(&mut workspace, "Visible partial");

    save(&mut workspace);
    wait_for_screen(&mut workspace, "Writing ");
    assert_eq!(profile.storage().load(&paper.id).unwrap(), existing);

    focus_chat(&mut workspace);
    press(&mut workspace, KeyCode::Esc, KeyModifiers::NONE);
    wait_for_screen(&mut workspace, "Request cancelled");
    assert!(!render(&workspace).contains("Visible partial"));
    let _ = cancelled.reply.send(Ok(cited("Too late.", 1)));

    press(&mut workspace, KeyCode::Enter, KeyModifiers::NONE);
    let invalid = requests.recv_timeout(TIMEOUT).unwrap();
    invalid.preview(r#"{"passages":[{"text":"Unvalidated detail"#);
    wait_for_screen(&mut workspace, "Unvalidated detail");
    invalid
        .reply
        .send(Ok(cited("Unsupported citation.", 99)))
        .unwrap();
    wait_for_screen(&mut workspace, "invalid reply");
    assert_eq!(profile.storage().load(&paper.id).unwrap(), existing);

    press(&mut workspace, KeyCode::Enter, KeyModifiers::NONE);
    answer(&requests, "Validated retry.", 1);
    wait_for_screen(&mut workspace, "Validated retry.");
    drop(workspace);

    let turns = profile.storage().load(&paper.id).unwrap();
    assert_eq!(
        turns,
        [
            existing[0].clone(),
            completed_turn("Will this request finish?", "Validated retry.", 1),
        ]
    );
}

struct TestProfile(TempDir);

impl TestProfile {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn library_dir(&self) -> PathBuf {
        self.0.path().join("library")
    }

    fn cache_dir(&self) -> PathBuf {
        self.0.path().join("cache")
    }

    fn notebook_paper(&self) -> Paper {
        let paper = Paper {
            id: PaperId::new("2610.90002", 1.try_into().unwrap()),
            title: "Measuring inference under constraints".into(),
            ..self.paper(1)
        };
        fs::write(
            self.cache_dir().join(format!("{}.pdf", paper.id)),
            include_bytes!("../fixtures/notebook-pages.pdf"),
        )
        .unwrap();

        paper
    }

    fn offline_workspace(&self) -> Workspace {
        Workspace::with_profile(self.library_dir(), self.cache_dir()).unwrap()
    }

    fn workspace(&self) -> (Workspace, Receiver<Request>) {
        let (sender, receiver) = mpsc::channel();
        let workspace = self
            .offline_workspace()
            .with_assistant_transport(FixtureTransport(sender));

        (workspace, receiver)
    }

    fn paper(&self, version: u32) -> Paper {
        let id = PaperId::new("2611.01234", version.try_into().unwrap());
        let cache = self.cache_dir();
        fs::create_dir_all(&cache).unwrap();
        fs::write(cache.join(format!("{id}.pdf")), PDF).unwrap();

        Paper {
            id,
            title: format!("Synthetic signal paper v{version}"),
            authors: vec!["Fixture Author".into()],
            summary: String::new(),
            categories: vec!["astro-ph.GA".into()],
            pdf_url: "offline".into(),
            published_at: Some(OffsetDateTime::UNIX_EPOCH),
        }
    }

    fn save_record(&self, paper: &Paper) {
        Library::new(self.library_dir())
            .save(paper.clone(), ReadingPosition::default())
            .unwrap();
    }

    fn storage(&self) -> ConversationStorage {
        ConversationStorage::new(&self.library_dir())
    }

    fn transcript_path(&self, id: &PaperId) -> PathBuf {
        self.library_dir()
            .join("conversations")
            .join(format!("{id}.json"))
    }

    fn set_provider(&self, provider: &str, model: &str) {
        let directory = self.library_dir().join("assistant");
        fs::create_dir_all(&directory).unwrap();
        let preferences = json!({
            "provider": provider,
            "model": model,
            "key_source": "environment",
        });
        fs::write(directory.join("provider.json"), preferences.to_string()).unwrap();
    }
}

struct Request {
    input: Value,
    progress: Option<AnswerProgress>,
    reply: oneshot::Sender<Result<Answer, AssistantError>>,
}

impl Request {
    fn preview(&self, chunk: &str) {
        self.progress.as_ref().unwrap().push(chunk).unwrap();
    }
}

struct FixtureTransport(mpsc::Sender<Request>);

impl AssistantTransport for FixtureTransport {
    fn answer<'a>(&'a self, prompt: &'a AssistantPrompt) -> AnswerFuture<'a> {
        self.request(prompt, None)
    }

    fn answer_streaming<'a>(
        &'a self,
        prompt: &'a AssistantPrompt,
        progress: AnswerProgress,
    ) -> AnswerFuture<'a> {
        self.request(prompt, Some(progress))
    }
}

impl FixtureTransport {
    fn request<'a>(
        &'a self,
        prompt: &'a AssistantPrompt,
        progress: Option<AnswerProgress>,
    ) -> AnswerFuture<'a> {
        Box::pin(async move {
            let (reply, response) = oneshot::channel();
            let input = serde_json::from_str(&prompt.input).unwrap();
            let request = Request {
                input,
                progress,
                reply,
            };
            self.0.send(request).unwrap();

            response.await.unwrap()
        })
    }
}

fn completed_turn(question: &str, markdown: &str, page: usize) -> CompletedTurn {
    CompletedTurn {
        question: question.into(),
        answer: format!("{markdown}\n[PDF p. {page}]"),
        cited_pages: vec![page],
    }
}

fn cited(text: &str, page: usize) -> Answer {
    Answer {
        passages: vec![Passage {
            text: text.into(),
            pages: vec![page],
        }],
        evidence_limit: String::new(),
    }
}

fn answer(requests: &Receiver<Request>, text: &str, page: usize) {
    let request = requests.recv_timeout(TIMEOUT).unwrap();
    request.reply.send(Ok(cited(text, page))).unwrap();
}

fn open(workspace: &mut Workspace, paper: &Paper) {
    workspace.open(paper.clone());
    wait_for(workspace, |workspace| {
        workspace
            .active_document()
            .is_some_and(|(active, _, _)| active.id == paper.id)
    });
}

fn focus_chat(workspace: &mut Workspace) {
    press(workspace, KeyCode::Char('j'), KeyModifiers::CONTROL);
}

fn ask(workspace: &mut Workspace, question: &str) {
    focus_chat(workspace);
    for character in question.chars() {
        press(workspace, KeyCode::Char(character), KeyModifiers::NONE);
    }
    press(workspace, KeyCode::Enter, KeyModifiers::NONE);
}

fn save(workspace: &mut Workspace) {
    press(workspace, KeyCode::Char('x'), KeyModifiers::CONTROL);
    press(workspace, KeyCode::Char('p'), KeyModifiers::NONE);
    press(workspace, KeyCode::Char('s'), KeyModifiers::NONE);
}

fn press(workspace: &mut Workspace, code: KeyCode, modifiers: KeyModifiers) {
    assert_eq!(
        workspace.handle_key(KeyEvent::new(code, modifiers)),
        ControlFlow::Continue(())
    );
}

fn render(workspace: &Workspace) -> String {
    render_at_height(workspace, SCREEN_HEIGHT)
}

fn render_at_height(workspace: &Workspace, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(SCREEN_WIDTH, height)).unwrap();
    terminal.draw(|frame| workspace.draw(frame)).unwrap();

    terminal.backend().to_string()
}

fn wait_for_screen(workspace: &mut Workspace, text: &str) {
    wait_for(workspace, |workspace| render(workspace).contains(text));
}

fn wait_for(workspace: &mut Workspace, ready: impl Fn(&Workspace) -> bool) {
    let deadline = Instant::now() + TIMEOUT;

    loop {
        workspace.poll();
        if ready(workspace) {
            return;
        }

        assert!(Instant::now() < deadline, "{}", render(workspace));
        thread::sleep(POLL_INTERVAL);
    }
}

#[test]
fn streaming_keeps_completed_links_available_and_partial_labels_inert() {
    let profile = TestProfile::new();
    let paper = profile.paper(1);
    profile.save_record(&paper);
    let previous = completed_turn(QUESTION, ANSWER, 3);
    profile
        .storage()
        .checkpoint(&paper.id, &[previous])
        .unwrap();

    let (mut workspace, requests) = profile.workspace();
    open(&mut workspace, &paper);
    wait_for_screen(&mut workspace, "[p. 3]");

    ask(&mut workspace, "Compare the results.");
    let pending = requests.recv_timeout(TIMEOUT).unwrap();
    pending.preview(r#"{"passages":[{"text":"Unverified [p. 1]"#);
    wait_for_screen(&mut workspace, "Unverified");
    assert!(!render(&workspace).contains("[p. 1]"));

    press(&mut workspace, KeyCode::Char('f'), KeyModifiers::CONTROL);
    press(&mut workspace, KeyCode::Right, KeyModifiers::NONE);
    press(&mut workspace, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(workspace.active_document().unwrap().2.page, 3);
    assert!(render(&workspace).contains("Unverified"));

    pending.reply.send(Ok(cited("Confirmed.", 1))).unwrap();
    wait_for_screen(&mut workspace, "Confirmed.");
    assert!(render(&workspace).contains("[p. 1]"));
}
