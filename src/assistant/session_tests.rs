use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::Value;
use tokio::sync::oneshot;

use crate::paper::PaperId;

use super::prompt::MAX_QUESTION_BYTES;
use super::{
    Answer, AnswerFuture, AnswerProgress, Assistant, AssistantError, AssistantPrompt,
    AssistantTransport, PaperEvidence, Passage, Provider, ReplyUpdate,
};

const FIXTURE_TIMEOUT: Duration = Duration::from_secs(3);

struct Request {
    input: Value,
    instructions: String,
    reply: oneshot::Sender<Result<Answer, AssistantError>>,
    progress: Option<AnswerProgress>,
}

struct FakeTransport(mpsc::Sender<Request>);

impl AssistantTransport for FakeTransport {
    fn answer<'a>(&'a self, prompt: &'a AssistantPrompt) -> AnswerFuture<'a> {
        self.answer_request(prompt, None)
    }

    fn answer_streaming<'a>(
        &'a self,
        prompt: &'a AssistantPrompt,
        progress: AnswerProgress,
    ) -> AnswerFuture<'a> {
        self.answer_request(prompt, Some(progress))
    }
}

impl FakeTransport {
    fn answer_request<'a>(
        &'a self,
        prompt: &'a AssistantPrompt,
        progress: Option<AnswerProgress>,
    ) -> AnswerFuture<'a> {
        Box::pin(async move {
            let (reply, response) = oneshot::channel();
            let request = Request {
                input: serde_json::from_str(&prompt.input).unwrap(),
                instructions: prompt.instructions.clone(),
                reply,
                progress,
            };
            self.0.send(request).unwrap();

            response.await.unwrap()
        })
    }
}

#[test]
fn pasted_question_preserves_whitespace_and_normalizes_terminal_line_breaks() {
    let (mut assistant, requests) = fake_assistant();
    let id = version(1);
    let pages = ["A telescope detected photons.".to_owned()];
    let paper = evidence(&id, &pages, 1);
    assistant.select_paper(Some(&id));

    assistant.paste_into_draft("  α\r\n\tβ\rγ\u{7}\n");
    let expected = "  α\n\tβ\nγ\n";
    let conversation = assistant.conversation().unwrap();
    assert_eq!(conversation.draft, expected);
    assert_eq!(conversation.caret, expected.len());

    key(&mut assistant, paper, KeyCode::Enter, KeyModifiers::NONE);
    let request = requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();
    assert_eq!(request.input["question"], expected);
}

#[test]
fn rejecting_an_oversized_paste_leaves_the_chat_draft_and_caret_intact() {
    let (mut assistant, _) = fake_assistant();
    let id = version(1);
    assistant.select_paper(Some(&id));

    let draft = "λ";
    assistant.paste_into_draft(draft);
    assistant.paste_into_draft(&"x".repeat(MAX_QUESTION_BYTES));

    let conversation = assistant.conversation().unwrap();
    assert_eq!(conversation.draft, draft);
    assert_eq!(conversation.caret, draft.len());
}

#[test]
fn a_pending_delta_renders_before_completion_and_disappears_on_switch() {
    use ratatui::{Terminal, backend::TestBackend, style::Color};

    let (mut assistant, requests) = fake_assistant();
    let first = version(1);
    let second = version(2);
    let pages = ["A telescope detected photons.".to_owned()];
    let mut terminal = Terminal::new(TestBackend::new(68, 24)).unwrap();
    let mut updates = Vec::new();

    let paper = evidence(&first, &pages, 1);
    key(
        &mut assistant,
        paper,
        KeyCode::Char('?'),
        KeyModifiers::NONE,
    );
    key(&mut assistant, paper, KeyCode::Enter, KeyModifiers::NONE);
    let held = requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();

    let later = Instant::now() + Duration::from_secs(26);
    assert!(assistant.advance_progress(later));
    let seconds = assistant.pending_reply().unwrap().reply.elapsed_seconds();
    assert!(seconds >= 26);

    let progress = held.progress.unwrap();
    progress
        .push(r#"{"passages":[{"text":"A telescope saw 10 photons"#)
        .unwrap();

    assert!(assistant.poll_with_reply_updates(|update| updates.push(update)));
    assert_eq!(
        updates,
        [ReplyUpdate::Partial {
            paper_id: first.clone(),
            markdown: "A telescope saw 10 photons".into(),
        }]
    );
    terminal
        .draw(|frame| {
            assistant.draw(frame, frame.area(), Some(1), true, Color::Blue, Color::Gray);
        })
        .unwrap();
    let screen = terminal.backend().to_string();
    assert!(screen.contains("A telescope saw 10 photons"), "{screen}");
    assert!(
        screen.contains(&format!("Writing {seconds}s  Context from 1 page")),
        "{screen}"
    );
    assert!(!screen.contains("Esc"), "{screen}");
    assert!(!screen.contains("Waiting"), "{screen}");
    assert!(assistant.turns().is_empty());

    assert!(!assistant.advance_progress(later));
    assert!(assistant.advance_progress(later + Duration::from_secs(1)));

    terminal
        .draw(|frame| {
            assistant.draw(
                frame,
                frame.area(),
                Some(1),
                false,
                Color::Blue,
                Color::Gray,
            );
        })
        .unwrap();
    let unfocused = terminal.backend().to_string();
    assert!(
        unfocused.contains(&format!("Writing {}s", seconds + 1)),
        "{unfocused}"
    );
    assert!(!unfocused.contains("Esc"), "{unfocused}");

    updates.clear();
    assistant.select_paper(Some(&second));
    progress.push(" and this stale text").unwrap();
    let _ = held.reply.send(Ok(supported("Stale completion.", 1)));

    assert!(assistant.poll_with_reply_updates(|update| updates.push(update)));
    assert_eq!(updates, [ReplyUpdate::Cancelled { paper_id: first }]);
    assert_eq!(assistant.pending_answer(), None);
    assert!(assistant.turns().is_empty());
}

#[test]
fn finalizing_a_stream_preserves_the_readers_scroll_position() {
    use ratatui::{Terminal, backend::TestBackend, style::Color};

    let (mut assistant, requests) = fake_assistant();
    let id = version(1);
    let pages = ["A telescope detected photons.".to_owned()];
    let paper = evidence(&id, &pages, 1);
    let mut terminal = Terminal::new(TestBackend::new(68, 20)).unwrap();
    key(
        &mut assistant,
        paper,
        KeyCode::Char('?'),
        KeyModifiers::NONE,
    );
    key(&mut assistant, paper, KeyCode::Enter, KeyModifiers::NONE);
    let held = requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();

    let answer = "The telescope detected photons.\n\n".repeat(24);
    let raw =
        serde_json::json!({"passages": [{"text": &answer, "pages": [1]}], "evidence_limit": ""});
    held.progress.unwrap().push(&raw.to_string()).unwrap();
    assert!(assistant.poll());
    terminal
        .draw(|frame| {
            assistant.draw(frame, frame.area(), Some(1), true, Color::Blue, Color::Gray);
        })
        .unwrap();

    for _ in 0..3 {
        key(&mut assistant, paper, KeyCode::Down, KeyModifiers::NONE);
    }
    let offset = assistant.conversation().unwrap().scroll.get();
    assert_eq!(offset, Some(3));

    held.reply.send(Ok(supported(&answer, 1))).unwrap();
    finish(&mut assistant);

    assert_eq!(assistant.conversation().unwrap().scroll.get(), offset);
}

#[test]
fn lifecycle_reports_only_validated_turns_and_identifies_the_dispatch_provider() {
    let (mut assistant, requests) = fake_assistant();
    let id = version(1);
    let pages = ["The paper sets a photon threshold.".to_owned()];
    let paper = evidence(&id, &pages, 1);
    let mut updates = Vec::new();

    key(
        &mut assistant,
        paper,
        KeyCode::Char('q'),
        KeyModifiers::NONE,
    );
    key(&mut assistant, paper, KeyCode::Enter, KeyModifiers::NONE);
    requests
        .recv_timeout(FIXTURE_TIMEOUT)
        .unwrap()
        .reply
        .send(Ok(supported("Fabricated reference.", 2)))
        .unwrap();

    finish_with_updates(&mut assistant, &mut updates);
    assert_eq!(
        updates.pop(),
        Some(ReplyUpdate::Failed {
            paper_id: id.clone(),
            error: AssistantError::InvalidReply,
        })
    );
    assert!(updates.is_empty());
    assert!(assistant.turns().is_empty());

    key(&mut assistant, paper, KeyCode::Enter, KeyModifiers::NONE);
    requests
        .recv_timeout(FIXTURE_TIMEOUT)
        .unwrap()
        .reply
        .send(Ok(supported("**The threshold**", 1)))
        .unwrap();

    finish_with_updates(&mut assistant, &mut updates);
    let [
        ReplyUpdate::Finalized {
            paper_id,
            provider,
            turn,
        },
    ] = updates.as_slice()
    else {
        panic!("expected one validated turn, got {updates:?}");
    };
    assert_eq!(paper_id, &id);
    assert_eq!(*provider, Provider::Codex);
    assert_eq!(turn.question, "q");
    assert_eq!(turn.answer, "**The threshold**\n[PDF p. 1]");
    assert_eq!(turn.cited_pages, [1]);
    assert_eq!(assistant.turns(), std::slice::from_ref(turn));
}

#[test]
fn a_switch_reports_cancellation_for_the_paper_that_owned_the_request() {
    let (mut assistant, requests) = fake_assistant();
    let old_id = version(1);
    let new_id = version(2);
    let pages = ["The paper sets a photon threshold.".to_owned()];
    let paper = evidence(&old_id, &pages, 1);

    key(
        &mut assistant,
        paper,
        KeyCode::Char('q'),
        KeyModifiers::NONE,
    );
    key(&mut assistant, paper, KeyCode::Enter, KeyModifiers::NONE);
    let held = requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();

    assistant.select_paper(Some(&new_id));
    let _ = held.reply.send(Ok(supported("Stale text.", 1)));
    let mut updates = Vec::new();
    assistant.poll_with_reply_updates(|update| updates.push(update));

    assert_eq!(updates, [ReplyUpdate::Cancelled { paper_id: old_id }]);
    assert!(assistant.turns().is_empty());
    assert!(!assistant.is_pending());
}

fn finish_with_updates(assistant: &mut Assistant, updates: &mut Vec<ReplyUpdate>) {
    let started = Instant::now();
    while assistant.is_pending() {
        assert!(started.elapsed() < FIXTURE_TIMEOUT);
        assistant.poll_with_reply_updates(|update| updates.push(update));
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn question_keys_send_the_typed_draft_and_same_version_history() {
    let (mut assistant, requests) = fake_assistant();
    let id = version(1);
    let pages = [
        "A telescope saw ten photons.".to_owned(),
        "The calibration removed noise.".to_owned(),
    ];
    let paper = evidence(&id, &pages, 1);

    key(
        &mut assistant,
        paper,
        KeyCode::Char('q'),
        KeyModifiers::NONE,
    );
    key(
        &mut assistant,
        paper,
        KeyCode::Char('λ'),
        KeyModifiers::NONE,
    );
    key(&mut assistant, paper, KeyCode::Enter, KeyModifiers::NONE);
    let request = requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();

    assert_eq!(request.input["question"], "qλ");
    assert_eq!(request.input["earlier_dialogue"], serde_json::json!([]));

    request
        .reply
        .send(Ok(supported("Ten photons.", 1)))
        .unwrap();
    finish(&mut assistant);

    let paper = evidence(&id, &pages, 2);
    key(
        &mut assistant,
        paper,
        KeyCode::Char('y'),
        KeyModifiers::NONE,
    );
    key(&mut assistant, paper, KeyCode::Enter, KeyModifiers::NONE);
    let request = requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();

    assert_eq!(request.input["question"], "y");
    assert_eq!(request.input["current_pdf_page"], 2);
    assert_eq!(
        request.input["earlier_dialogue"][0]["answer"],
        "Ten photons.\n[PDF p. 1]"
    );
}

#[test]
fn explain_requires_an_explicit_key_and_uses_the_selected_skill() {
    let (mut assistant, requests) = fake_assistant();
    let id = version(1);
    let pages = ["The paper sets a photon threshold.".to_owned()];
    let paper = evidence(&id, &pages, 1);

    key(&mut assistant, paper, KeyCode::Right, KeyModifiers::NONE);
    key(&mut assistant, paper, KeyCode::Enter, KeyModifiers::NONE);
    assert!(requests.try_recv().is_err());

    key(
        &mut assistant,
        paper,
        KeyCode::Char('e'),
        KeyModifiers::CONTROL,
    );
    let request = requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();

    assert_eq!(request.input["task"], "explain_current_page");
    assert!(request.instructions.contains("design choices"));
}

#[test]
fn switching_versions_drops_pending_replies_and_preserves_completed_turns() {
    let (mut assistant, requests) = fake_assistant();
    let old_id = version(1);
    let new_id = version(2);
    let old_pages = ["The first version saw ten photons.".to_owned()];
    let new_pages = ["The revised version saw twelve photons.".to_owned()];
    let old = evidence(&old_id, &old_pages, 1);
    let new = evidence(&new_id, &new_pages, 1);

    key(
        &mut assistant,
        old,
        KeyCode::Char('e'),
        KeyModifiers::CONTROL,
    );
    let request = requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();
    request
        .reply
        .send(Ok(supported("Ten photons.", 1)))
        .unwrap();
    finish(&mut assistant);

    key(
        &mut assistant,
        old,
        KeyCode::Char('e'),
        KeyModifiers::CONTROL,
    );
    let stale = requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();
    stale.reply.send(Ok(supported("Stale reply.", 1))).unwrap();

    assistant.select_paper(Some(&new_id));
    key(
        &mut assistant,
        new,
        KeyCode::Char('e'),
        KeyModifiers::CONTROL,
    );
    let request = requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();

    assert_eq!(request.input["paper_version"], "2611.01234v2");
    assert_eq!(request.input["earlier_dialogue"], serde_json::json!([]));

    request
        .reply
        .send(Ok(supported("Twelve photons.", 1)))
        .unwrap();
    finish(&mut assistant);
    assert_eq!(assistant.turns()[0].answer, "Twelve photons.\n[PDF p. 1]");

    assistant.select_paper(Some(&old_id));
    assert_eq!(assistant.turns().len(), 1);
    assert_eq!(assistant.turns()[0].answer, "Ten photons.\n[PDF p. 1]");
}

#[test]
fn escape_discards_the_pending_reply_without_discarding_the_draft() {
    let (mut assistant, requests) = fake_assistant();
    let id = version(1);
    let pages = ["The paper sets a photon threshold.".to_owned()];
    let paper = evidence(&id, &pages, 1);

    key(
        &mut assistant,
        paper,
        KeyCode::Char('x'),
        KeyModifiers::NONE,
    );
    key(&mut assistant, paper, KeyCode::Enter, KeyModifiers::NONE);
    let first = requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();
    first
        .reply
        .send(Ok(supported("Cancelled reply.", 1)))
        .unwrap();
    key(&mut assistant, paper, KeyCode::Esc, KeyModifiers::NONE);
    assistant.poll();

    assert!(!assistant.is_pending());
    assert!(assistant.turns().is_empty());

    key(&mut assistant, paper, KeyCode::Enter, KeyModifiers::NONE);
    let retry = requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();

    assert_eq!(retry.input["question"], "x");
}

#[test]
fn missing_provider_is_recoverable_with_the_same_draft() {
    let (mut assistant, requests) = fake_assistant();
    let id = version(1);
    let pages = ["The paper sets a photon threshold.".to_owned()];
    let paper = evidence(&id, &pages, 1);

    key(
        &mut assistant,
        paper,
        KeyCode::Char('x'),
        KeyModifiers::NONE,
    );
    key(&mut assistant, paper, KeyCode::Enter, KeyModifiers::NONE);
    let failed = requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();
    failed
        .reply
        .send(Err(AssistantError::LoginRequired))
        .unwrap();
    finish(&mut assistant);

    assert_eq!(
        assistant.notice().unwrap().to_string(),
        "Sign in with ChatGPT using codex login, then retry."
    );
    assert!(assistant.turns().is_empty());

    key(&mut assistant, paper, KeyCode::Enter, KeyModifiers::NONE);
    let retry = requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();
    retry.reply.send(Ok(supported("Recovered.", 1))).unwrap();
    finish(&mut assistant);

    assert_eq!(assistant.turns()[0].question, "x");
    assert!(assistant.notice().is_none());
}

#[test]
fn empty_pdf_text_shows_an_evidence_limit_without_calling_the_provider() {
    let (mut assistant, requests) = fake_assistant();
    let id = version(1);
    let pages = [String::new()];
    let paper = evidence(&id, &pages, 1);

    key(
        &mut assistant,
        paper,
        KeyCode::Char('e'),
        KeyModifiers::CONTROL,
    );

    assert!(!assistant.is_pending());
    assert!(
        assistant
            .notice()
            .unwrap()
            .to_string()
            .contains("no extractable text")
    );
    assert!(requests.try_recv().is_err());
}

fn fake_assistant() -> (Assistant, mpsc::Receiver<Request>) {
    let (sender, receiver) = mpsc::channel();

    (Assistant::new(FakeTransport(sender)), receiver)
}

fn version(version: u32) -> PaperId {
    PaperId::new("2611.01234", version.try_into().unwrap())
}

fn evidence<'a>(id: &'a PaperId, pages: &'a [String], current_page: usize) -> PaperEvidence<'a> {
    PaperEvidence {
        id,
        title: "Synthetic observations",
        current_page,
        pages,
    }
}

fn key(
    assistant: &mut Assistant,
    paper: PaperEvidence<'_>,
    code: KeyCode,
    modifiers: KeyModifiers,
) {
    assert!(assistant.handle_key(KeyEvent::new(code, modifiers), Some(paper)));
}

fn supported(text: &str, page: usize) -> Answer {
    Answer {
        passages: vec![Passage {
            text: text.to_owned(),
            pages: vec![page],
        }],
        evidence_limit: String::new(),
    }
}

fn finish(assistant: &mut Assistant) {
    let deadline = Instant::now() + FIXTURE_TIMEOUT;

    while assistant.is_pending() && Instant::now() < deadline {
        assistant.poll();
        thread::sleep(Duration::from_millis(2));
    }

    assert!(!assistant.is_pending(), "assistant reply did not complete");
}

#[test]
fn compact_pane_shows_the_question_draft_and_physical_page_citation() {
    use ratatui::{Terminal, backend::TestBackend, style::Color};

    let (mut assistant, requests) = fake_assistant();
    let id = version(1);
    let pages = ["The paper sets a photon threshold.".to_owned()];
    let paper = evidence(&id, &pages, 1);
    let mut terminal = Terminal::new(TestBackend::new(22, 12)).unwrap();

    key(
        &mut assistant,
        paper,
        KeyCode::Char('e'),
        KeyModifiers::CONTROL,
    );
    let request = requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();
    request
        .reply
        .send(Ok(supported("**Ten photons.**", 1)))
        .unwrap();
    finish(&mut assistant);
    key(
        &mut assistant,
        paper,
        KeyCode::Char('q'),
        KeyModifiers::NONE,
    );

    terminal
        .draw(|frame| {
            assistant.draw(frame, frame.area(), Some(1), true, Color::Blue, Color::Gray);
        })
        .unwrap();

    let screen = terminal.backend().to_string();
    assert!(screen.contains("Intermediate"));
    assert!(screen.contains("[p. 1]"));
    assert!(screen.contains("• Ten photons."));
    assert!(!screen.contains("**Ten photons.**"));
    assert!(screen.contains("› q"));
    assert!(screen.contains("GPT-6.3 Astra"));

    let caret = terminal.get_cursor_position().unwrap();
    assert_eq!(
        terminal.backend().buffer()[(caret.x - 1, caret.y)].symbol(),
        "q"
    );
}

#[test]
fn transcript_reaches_the_composer_without_coaching_rows() {
    use ratatui::{Terminal, backend::TestBackend, style::Color};

    for (width, height, composer_padding) in [(22, 12, 0), (68, 24, 1)] {
        let (mut assistant, requests) = fake_assistant();
        let id = version(1);
        let pages = ["The paper sets a photon threshold.".to_owned()];
        let paper = evidence(&id, &pages, 1);
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();

        key(&mut assistant, paper, KeyCode::Right, KeyModifiers::NONE);
        for character in "Draft".chars() {
            key(
                &mut assistant,
                paper,
                KeyCode::Char(character),
                KeyModifiers::NONE,
            );
        }
        key(
            &mut assistant,
            paper,
            KeyCode::Char('e'),
            KeyModifiers::CONTROL,
        );
        let request = requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();
        let reply = (1..=24)
            .map(|line| format!("Reply row {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        request.reply.send(Ok(supported(&reply, 1))).unwrap();
        finish(&mut assistant);

        let draw = |terminal: &mut Terminal<TestBackend>, assistant: &Assistant| {
            terminal
                .draw(|frame| {
                    assistant.draw(frame, frame.area(), Some(1), true, Color::Blue, Color::Gray);
                })
                .unwrap();
            terminal.backend().to_string()
        };
        let screen = draw(&mut terminal, &assistant);
        let caret = terminal.get_cursor_position().unwrap();
        let last_transcript_row = usize::from(caret.y - composer_padding - 1);
        let last_visible_line = screen.lines().nth(last_transcript_row).unwrap();

        assert!(screen.contains("Advanced"), "{screen}");
        assert!(screen.contains("› Draft"), "{screen}");
        assert!(screen.contains("GPT-6.3 Astra"), "{screen}");
        for hint in ["prefix+", "Level:", "Ctrl+E", "Enter", "Ask", "Read"] {
            assert!(!screen.contains(hint), "{width}x{height}: {screen}");
        }
        assert!(
            last_visible_line.contains("Reply row"),
            "{width}x{height}: {last_visible_line}"
        );

        key(&mut assistant, paper, KeyCode::Down, KeyModifiers::NONE);
        let scrolled = draw(&mut terminal, &assistant);
        assert_ne!(
            scrolled.lines().nth(last_transcript_row),
            Some(last_visible_line)
        );
        key(&mut assistant, paper, KeyCode::Up, KeyModifiers::NONE);
        assert_eq!(draw(&mut terminal, &assistant), screen);
    }
}

#[test]
fn prompt_padding_and_trailing_cells_use_texos_prompt_background() {
    use ratatui::{Terminal, backend::TestBackend, style::Color};

    let (mut assistant, requests) = fake_assistant();
    let id = version(1);
    let pages = ["The paper sets a photon threshold.".to_owned()];
    let paper = evidence(&id, &pages, 1);
    let mut terminal = Terminal::new(TestBackend::new(68, 24)).unwrap();

    key(
        &mut assistant,
        paper,
        KeyCode::Char('q'),
        KeyModifiers::NONE,
    );
    key(&mut assistant, paper, KeyCode::Enter, KeyModifiers::NONE);
    let request = requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();
    request
        .reply
        .send(Ok(supported("Ten photons.", 1)))
        .unwrap();
    finish(&mut assistant);

    terminal
        .draw(|frame| {
            assistant.draw(frame, frame.area(), Some(1), true, Color::Blue, Color::Gray);
        })
        .unwrap();

    let buffer = terminal.backend().buffer();
    let prompt_cell = buffer
        .content
        .iter()
        .position(|cell| cell.symbol() == ">")
        .unwrap();
    let prompt_row = prompt_cell / usize::from(buffer.area.width);
    let final_column = buffer.area.right() - crate::theme::PANEL_PADDING - 1;
    for row in [prompt_row - 1, prompt_row, prompt_row + 1] {
        assert_eq!(
            buffer[(final_column, row as u16)].bg,
            crate::theme::ELEVATED
        );
    }

    let screen = terminal.backend().to_string();
    let input_row = screen
        .lines()
        .position(|line| line.contains("Type a question"))
        .unwrap();
    let padding_row = input_row + 1;
    let status_row = padding_row + 1;
    let status = screen.lines().nth(status_row).unwrap();

    assert!(status.contains("GPT-6.3 Astra"), "{status}");
    assert_eq!(
        buffer[(final_column, padding_row as u16)].bg,
        crate::theme::ELEVATED
    );
    assert_eq!(
        buffer[(final_column, status_row as u16)].bg,
        crate::theme::BACKGROUND
    );
}

#[test]
fn markdown_rendering_cannot_turn_model_text_into_a_physical_citation() {
    use ratatui::{Terminal, backend::TestBackend, style::Color};

    let (mut assistant, requests) = fake_assistant();
    let id = version(1);
    let pages = ["The paper sets a photon threshold.".to_owned()];
    let paper = evidence(&id, &pages, 1);
    let mut terminal = Terminal::new(TestBackend::new(68, 24)).unwrap();

    key(
        &mut assistant,
        paper,
        KeyCode::Char('e'),
        KeyModifiers::CONTROL,
    );
    let request = requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();
    let encoded_claim = "A claim &#91;**PDF** p. 99&#93;.";
    request.reply.send(Ok(supported(encoded_claim, 1))).unwrap();
    finish(&mut assistant);

    terminal
        .draw(|frame| {
            assistant.draw(frame, frame.area(), Some(1), true, Color::Blue, Color::Gray);
        })
        .unwrap();

    let screen = terminal.backend().to_string();
    assert!(screen.contains(encoded_claim));
    assert!(screen.contains("[p. 1]"));
    assert!(!screen.contains("[PDF p. 99]"));
    assert!(!screen.contains("[p. 99]"));
}

#[test]
fn the_chat_edits_graphemes_in_place() {
    let (mut assistant, requests) = fake_assistant();
    let id = version(1);
    let pages = ["The paper sets a photon threshold.".to_owned()];
    let paper = evidence(&id, &pages, 1);

    for character in "hotonss\u{0301}".chars() {
        key(
            &mut assistant,
            paper,
            KeyCode::Char(character),
            KeyModifiers::NONE,
        );
    }

    key(&mut assistant, paper, KeyCode::Left, KeyModifiers::NONE);
    key(&mut assistant, paper, KeyCode::Delete, KeyModifiers::NONE);
    key(&mut assistant, paper, KeyCode::Home, KeyModifiers::NONE);
    key(
        &mut assistant,
        paper,
        KeyCode::Char('P'),
        KeyModifiers::SHIFT,
    );
    key(&mut assistant, paper, KeyCode::End, KeyModifiers::NONE);
    key(
        &mut assistant,
        paper,
        KeyCode::Char('?'),
        KeyModifiers::SHIFT,
    );
    key(&mut assistant, paper, KeyCode::Enter, KeyModifiers::NONE);

    let request = requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();
    assert_eq!(request.input["question"], "Photons?");
}

#[test]
fn a_submitted_question_appears_in_history_and_cancel_restores_the_draft() {
    use ratatui::{Terminal, backend::TestBackend, style::Color};

    let (mut assistant, requests) = fake_assistant();
    let id = version(1);
    let pages = ["The paper sets a photon threshold.".to_owned()];
    let paper = evidence(&id, &pages, 1);
    let mut terminal = Terminal::new(TestBackend::new(68, 24)).unwrap();

    key(
        &mut assistant,
        paper,
        KeyCode::Char('q'),
        KeyModifiers::NONE,
    );
    key(&mut assistant, paper, KeyCode::Enter, KeyModifiers::NONE);
    let _held_request = requests.recv_timeout(FIXTURE_TIMEOUT).unwrap();

    terminal
        .draw(|frame| {
            assistant.draw(frame, frame.area(), Some(1), true, Color::Blue, Color::Gray);
        })
        .unwrap();

    let pending = terminal.backend().to_string();
    assert!(pending.contains("> q"));
    assert!(!pending.contains("› q"));
    assert!(pending.contains("Waiting 0s  Context from 1 page"));

    let activity = assistant.pending_reply().unwrap();
    assert_eq!(activity.activity_label(20), "⠋ Waiting 0s");
    assert_eq!(activity.activity_label(8), "0s");

    key(&mut assistant, paper, KeyCode::Esc, KeyModifiers::NONE);
    terminal
        .draw(|frame| {
            assistant.draw(frame, frame.area(), Some(1), true, Color::Blue, Color::Gray);
        })
        .unwrap();

    let cancelled = terminal.backend().to_string();
    assert!(!cancelled.contains("Waiting"));
    assert!(cancelled.contains("› q"));
    assert!(cancelled.contains("Request cancelled."));
}
