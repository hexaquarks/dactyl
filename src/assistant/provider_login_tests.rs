use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::{
    Terminal,
    backend::TestBackend,
    layout::{Position, Rect},
};
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};

use crate::assistant::prompt::{AssistantPrompt, PromptKind};
use crate::assistant::provider::answer_schema;
use crate::assistant::provider_api::ApiProviders;
use crate::assistant::provider_profile::{KeySource, Profile, Provider, SecretStore};
use crate::assistant::{AssistantError, PaperEvidence, ReplyUpdate};
use crate::paper::PaperId;

use super::Assistant;

const DEADLINE: Duration = Duration::from_secs(5);
const OPENAI_KEY: &str = "openai-fixture-key";
const ANTHROPIC_KEY: &str = "anthropic-fixture-key";
const OPENAI_MODEL: &str = "gpt-6.3-astra";
const OPENAI_LABEL: &str = "GPT-6.3 Astra";
const ANTHROPIC_MODEL: &str = "claude-fable-5-2";
const ANTHROPIC_LABEL: &str = "Claude Fable 5.2";
const SCREEN: Rect = Rect::new(0, 0, 100, 20);

#[test]
fn control_navigation_clamps_slash_suggestions() {
    let profile = tempfile::tempdir().unwrap();
    let mut assistant = Assistant::with_profile(profile.path().join("provider.json"));
    type_text(&mut assistant, "/", None);

    control(&mut assistant, 'p');
    assert!(render_suggestions(&assistant).contains("› /login"));
    control(&mut assistant, 'n');
    assert!(render_suggestions(&assistant).contains("› /logout"));
    control(&mut assistant, 'n');
    control(&mut assistant, 'n');
    assert!(render_suggestions(&assistant).contains("› /model"));

    press(&mut assistant, KeyCode::Up, None);
    control(&mut assistant, 'p');
    assert!(render_suggestions(&assistant).contains("› /login"));
    press(&mut assistant, KeyCode::Esc, None);
    assert!(!assistant.handle_key(
        KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL),
        None
    ));
    assert!(!render_suggestions(&assistant).contains("/login"));
}

#[test]
fn control_navigation_clamps_provider_and_method_selections_and_leaves_key_entry_alone() {
    let profile = tempfile::tempdir().unwrap();
    let mut assistant = Assistant::with_profile(profile.path().join("provider.json"));
    submit(&mut assistant, "/login", None);
    control(&mut assistant, 'p');
    assert!(render_dialog(&assistant).contains("› OpenAI / ChatGPT"));
    control(&mut assistant, 'n');
    control(&mut assistant, 'n');
    assert!(render_dialog(&assistant).contains("› Anthropic / Claude"));
    press(&mut assistant, KeyCode::Enter, None);
    assert!(render_dialog(&assistant).contains("› Sign in with a new API key"));

    control(&mut assistant, 'p');
    assert!(render_dialog(&assistant).contains("› Sign in with a new API key"));
    for _ in 0..3 {
        control(&mut assistant, 'n');
    }
    assert!(render_dialog(&assistant).contains("› Use ANTHROPIC_API_KEY"));

    control(&mut assistant, 'p');
    press(&mut assistant, KeyCode::Up, None);
    press(&mut assistant, KeyCode::Enter, None);
    let navigation_letters = "jkhlnp";
    type_text(&mut assistant, navigation_letters, None);
    control(&mut assistant, 'n');
    control(&mut assistant, 'p');

    let dialog = render_dialog(&assistant);
    assert!(dialog.contains("Enter an API key"));
    assert!(dialog.contains("› ****** "));
    assert!(!dialog.contains(navigation_letters));
}

#[test]
fn the_method_picker_scrollbar_consumes_clicks_without_starting_sign_in() {
    let profile = tempfile::tempdir().unwrap();
    let mut assistant = Assistant::with_profile(profile.path().join("provider.json"));
    submit(&mut assistant, "/login", None);
    press(&mut assistant, KeyCode::Enter, None);

    let screen = Rect::new(0, 0, 64, 4);
    let mut terminal = Terminal::new(TestBackend::new(screen.width, screen.height)).unwrap();
    terminal
        .draw(|frame| assistant.draw_provider_dialog(frame, frame.area()))
        .unwrap();
    let track = scrollbar_point(&terminal, "▕");
    let click = mouse_at(track, MouseEventKind::Down(MouseButton::Left));
    assert!(assistant.handle_provider_dialog(Event::Mouse(click)));

    terminal
        .draw(|frame| assistant.draw_provider_dialog(frame, frame.area()))
        .unwrap();
    let image = terminal.backend().to_string();
    assert!(image.contains("Choose a sign-in method"), "{image}");
    assert!(image.contains("Use the existing Codex login"), "{image}");
    assert_eq!(terminal.backend().buffer()[track].symbol(), "▐");

    let mut tall_terminal = Terminal::new(TestBackend::new(64, 16)).unwrap();
    tall_terminal
        .draw(|frame| assistant.draw_provider_dialog(frame, frame.area()))
        .unwrap();
    let image = tall_terminal.backend().to_string();
    assert!(!image.contains(['▐', '▕']), "{image}");
}

#[test]
fn a_compact_slash_list_reserves_its_track_and_accepts_the_wheel() {
    let mut assistant = Assistant::default();
    type_text(&mut assistant, "/", None);

    let chat = Rect::new(0, 0, 45, 3);
    let mut terminal = Terminal::new(TestBackend::new(chat.width, chat.height)).unwrap();
    terminal
        .draw(|frame| assistant.draw_command_suggestions(frame, chat))
        .unwrap();
    let track = scrollbar_point(&terminal, "▕");
    assert!(assistant.handle_command_mouse(mouse_at(track, MouseEventKind::ScrollDown)));
    terminal
        .draw(|frame| assistant.draw_command_suggestions(frame, chat))
        .unwrap();
    let scrolled = terminal.backend().to_string();
    assert!(scrolled.contains("/logout"));
    assert!(!scrolled.contains("› /logout"));
    assert_eq!(
        assistant.suggestions.selected("/").unwrap().name(),
        "/login"
    );

    press(&mut assistant, KeyCode::Down, None);
    terminal
        .draw(|frame| assistant.draw_command_suggestions(frame, chat))
        .unwrap();
    assert!(terminal.backend().to_string().contains("› /logout"));

    assert!(
        assistant.handle_command_mouse(mouse_at(track, MouseEventKind::Down(MouseButton::Left)))
    );
    terminal
        .draw(|frame| assistant.draw_command_suggestions(frame, chat))
        .unwrap();
    assert_eq!(terminal.backend().buffer()[track].symbol(), "▐");
    assert!(terminal.backend().to_string().contains("/model"));
}

fn scrollbar_point(terminal: &Terminal<TestBackend>, glyph: &str) -> Position {
    let buffer = terminal.backend().buffer();
    buffer
        .area
        .positions()
        .find(|&position| buffer[position].symbol() == glyph)
        .unwrap()
}

fn mouse_at(position: Position, kind: MouseEventKind) -> MouseEvent {
    MouseEvent {
        kind,
        column: position.x,
        row: position.y,
        modifiers: KeyModifiers::NONE,
    }
}

#[test]
fn control_navigation_clamps_model_selection_and_enter_persists_it() {
    let profile = tempfile::tempdir().unwrap();
    let path = profile.path().join("provider.json");
    let models = crate::assistant::provider_api::codex_models();
    Profile::new(Provider::Codex, &models[0])
        .stage(&path)
        .unwrap()
        .persist(&path)
        .unwrap();
    let mut assistant = Assistant::with_profile(path.clone());
    submit(&mut assistant, "/model", None);

    control(&mut assistant, 'p');
    assert!(render_dialog(&assistant).contains("› GPT-6.3 Astra"));
    for _ in &models {
        control(&mut assistant, 'n');
    }
    assert!(render_dialog(&assistant).contains("› GPT-5.6 Luna"));

    control(&mut assistant, 'p');
    assert!(render_dialog(&assistant).contains("› GPT-6 Luna"));
    press(&mut assistant, KeyCode::Enter, None);
    wait_for(
        &mut assistant,
        |assistant| !assistant.provider_dialog_open(),
        "model chooser to close after saving",
    );
    assert_eq!(assistant.model_label(), "GPT-6 Luna");
    assert_eq!(Profile::load(&path).unwrap().model, "gpt-6-luna");
}

#[test]
fn scrolling_the_inline_picker_keeps_enter_on_a_visible_choice() {
    let profile = tempfile::tempdir().unwrap();
    let path = profile.path().join("provider.json");
    let mut assistant = Assistant::with_profile(path.clone());
    submit(&mut assistant, "/model", None);

    let chat = Rect::new(40, 2, 22, 6);
    let mut terminal = Terminal::new(TestBackend::new(64, 10)).unwrap();
    terminal
        .draw(|frame| assistant.draw_provider_dialog(frame, chat))
        .unwrap();

    let wheel = mouse_at(
        Position::new(chat.x + 1, chat.bottom() - 2),
        MouseEventKind::ScrollDown,
    );
    assert!(assistant.handle_provider_dialog(Event::Mouse(wheel)));
    terminal
        .draw(|frame| assistant.draw_provider_dialog(frame, chat))
        .unwrap();
    let screen = terminal.backend().to_string();
    assert!(screen.contains("› GPT-6.2 Sol"), "{screen}");
    assert!(screen.contains("GPT-6.3 Astra"), "{screen}");

    press(&mut assistant, KeyCode::Enter, None);
    wait_for(
        &mut assistant,
        |assistant| !assistant.provider_dialog_open(),
        "scrolled selection to save",
    );
    assert_eq!(Profile::load(&path).unwrap().model, "gpt-6.2-sol");
}

#[test]
fn a_failed_model_save_keeps_the_choice_and_recovery_visible() {
    let profile = tempfile::tempdir().unwrap();
    let path = profile.path().join("provider.json");
    let mut assistant = Assistant::with_profile(path.clone());
    submit(&mut assistant, "/model", None);
    press(&mut assistant, KeyCode::Down, None);

    // Another window changed the profile while this picker was open.
    Profile::new(Provider::Codex, "gpt-6-luna")
        .stage(&path)
        .unwrap()
        .persist(&path)
        .unwrap();
    press(&mut assistant, KeyCode::Enter, None);
    wait_screen(&mut assistant, "changed in another window");

    let mut terminal = Terminal::new(TestBackend::new(22, 10)).unwrap();
    terminal
        .draw(|frame| assistant.draw_provider_dialog(frame, frame.area()))
        .unwrap();
    let screen = terminal.backend().to_string();
    assert!(screen.contains("› GPT-6.2 Sol"), "{screen}");
    assert!(screen.contains("/login"), "{screen}");
    assert!(screen.contains("reconnect."), "{screen}");
}

#[test]
fn openai_new_key_login_sends_grounded_questions_and_can_be_reused_after_restart() {
    let profile = tempfile::tempdir().unwrap();
    let path = profile.path().join("provider.json");
    let store = Arc::new(MemoryStore::default());
    let catalog = json!({
        "data": [
            {"id": "unlisted"},
            {"id": "gpt-6.2-sol"},
            {"id": OPENAI_MODEL}
        ]
    });
    let (endpoint, requests) = http_fixture(vec![
        json_response(200, catalog.clone()),
        reply(Provider::OpenAi),
        json_response(200, catalog.clone()),
        json_response(200, catalog),
    ]);
    let mut assistant = local(&path, &endpoint, &store);

    submit(&mut assistant, "/login", None);
    press(&mut assistant, KeyCode::Enter, None);
    press(&mut assistant, KeyCode::Down, None);
    press(&mut assistant, KeyCode::Enter, None);
    type_text(&mut assistant, OPENAI_KEY, None);
    let dialog = render_dialog(&assistant);
    assert!(dialog.contains("Enter an API key"));
    assert!(dialog.contains(&"*".repeat(OPENAI_KEY.len())));
    assert!(!dialog.contains(OPENAI_KEY));

    press(&mut assistant, KeyCode::Enter, None);
    wait_screen(&mut assistant, &format!("› {OPENAI_LABEL}"));
    assert!(!render_dialog(&assistant).contains("unlisted"));
    assert!(!path.exists());
    press(&mut assistant, KeyCode::Enter, None);
    wait_screen(&mut assistant, "Connected to OpenAI API");
    assert_eq!(Profile::load(&path).unwrap().key_source, KeySource::Saved);
    assert!(!std::fs::read_to_string(&path).unwrap().contains(OPENAI_KEY));
    assert_eq!(assistant.model_label(), OPENAI_LABEL);
    press(&mut assistant, KeyCode::Esc, None);

    ask_about_paper(&mut assistant);
    let catalog = requests.recv_timeout(DEADLINE).unwrap();
    assert!(catalog.headers.starts_with("get /models "));
    assert!(
        catalog
            .headers
            .contains("authorization: bearer openai-fixture-key")
    );
    assert!(!catalog.headers.contains("x-api-key:"));
    let question = requests.recv_timeout(DEADLINE).unwrap();
    assert!(question.headers.starts_with("post /responses "));
    assert_eq!(question.body["model"], OPENAI_MODEL);
    assert_eq!(question.body["store"], false);
    assert!(question.body.get("tools").is_none());

    assert_grounded(question.body["input"].as_str().unwrap());
    assert_chat_instructions(question.body["instructions"].as_str().unwrap());
    assert_eq!(question.body["text"]["format"]["schema"], answer_schema());

    let mut reopened = local(&path, &endpoint, &store);
    assert_eq!(reopened.model_label(), OPENAI_LABEL);
    let revision = Profile::load(&path).unwrap().credential_revision;
    assert!(revision.is_some());
    submit(&mut reopened, "/model", None);
    wait_screen(&mut reopened, &format!("› {OPENAI_LABEL}"));
    press(&mut reopened, KeyCode::Esc, None);
    submit(&mut reopened, "/login", None);
    press(&mut reopened, KeyCode::Enter, None);
    press(&mut reopened, KeyCode::Down, None);
    press(&mut reopened, KeyCode::Down, None);
    press(&mut reopened, KeyCode::Enter, None);
    wait_screen(&mut reopened, &format!("› {OPENAI_LABEL}"));
    press(&mut reopened, KeyCode::Enter, None);
    wait_screen(&mut reopened, "Connected to OpenAI API");
    assert_ne!(Profile::load(&path).unwrap().credential_revision, revision);
    press(&mut reopened, KeyCode::Esc, None);
    submit(&mut reopened, "/logout", None);
    wait_screen(&mut reopened, "Disconnected from the provider");
    assert!(store.get(Provider::OpenAi).unwrap().is_none());
    assert_eq!(
        Profile::load(&path).unwrap().provider,
        Provider::Disconnected
    );
}

#[test]
fn anthropic_environment_login_paginates_without_using_the_saved_key() {
    let profile = tempfile::tempdir().unwrap();
    let path = profile.path().join("provider.json");
    let store = Arc::new(MemoryStore::default());
    store
        .set(Provider::Anthropic, &"different-saved-key".into())
        .unwrap();
    let (endpoint, requests) = http_fixture(vec![
        json_response(
            200,
            json!({"data": [{"id": "unlisted"}], "has_more": true, "last_id": "unlisted"}),
        ),
        json_response(
            200,
            json!({
                "data": [
                    {"id": "claude-opus-5-5"},
                    {"id": ANTHROPIC_MODEL}
                ],
                "has_more": false
            }),
        ),
        reply(Provider::Anthropic),
    ]);
    let mut assistant = local(&path, &endpoint, &store);

    submit(&mut assistant, "/login", None);
    press(&mut assistant, KeyCode::Down, None);
    press(&mut assistant, KeyCode::Enter, None);
    press(&mut assistant, KeyCode::Down, None);
    press(&mut assistant, KeyCode::Down, None);
    press(&mut assistant, KeyCode::Enter, None);
    wait_screen(&mut assistant, &format!("› {ANTHROPIC_LABEL}"));
    press(&mut assistant, KeyCode::Enter, None);
    wait_screen(&mut assistant, "Connected to Anthropic API");
    assert_eq!(assistant.model_label(), ANTHROPIC_LABEL);
    assert_eq!(
        Profile::load(&path).unwrap().key_source,
        KeySource::Environment
    );
    assert!(
        !std::fs::read_to_string(&path)
            .unwrap()
            .contains(ANTHROPIC_KEY)
    );
    press(&mut assistant, KeyCode::Esc, None);

    ask_about_paper(&mut assistant);
    let first = requests.recv_timeout(DEADLINE).unwrap();
    assert!(first.headers.starts_with("get /models?limit=1000 "));
    let second = requests.recv_timeout(DEADLINE).unwrap();
    assert!(second.headers.contains("after_id=unlisted"));
    let question = requests.recv_timeout(DEADLINE).unwrap();
    assert!(question.headers.starts_with("post /messages "));
    assert_eq!(question.body["model"], ANTHROPIC_MODEL);
    assert!(question.body.get("tools").is_none());

    let system = question.body["system"].as_str().unwrap();
    assert_grounded(question.body["messages"][0]["content"].as_str().unwrap());
    assert_chat_instructions(system);
    assert!(system.ends_with(&answer_schema().to_string()));

    for request in [first, second, question] {
        assert!(request.headers.contains("x-api-key: anthropic-fixture-key"));
        assert!(request.headers.contains("anthropic-version: 2023-06-01"));
        assert!(!request.headers.contains("authorization:"));
    }

    submit(&mut assistant, "/logout", None);
    wait_screen(&mut assistant, "Disconnected from the provider");
    let saved = store.get(Provider::Anthropic).unwrap().unwrap();
    assert_eq!(saved.expose_secret(), "different-saved-key");
}

#[test]
fn a_restricted_catalog_keeps_the_saved_model_selected() {
    let directory = tempfile::tempdir().unwrap();
    let path = stream_profile(directory.path(), Provider::Anthropic, "claude-sonnet-5-5");
    let catalog = json!({
        "data": [
            {"id": "claude-haiku-5-5"},
            {"id": "claude-sonnet-5-5"},
            {"id": "claude-opus-5-5"}
        ],
        "has_more": false
    });
    let (endpoint, _requests) = http_fixture(vec![json_response(200, catalog)]);
    let mut assistant = local(&path, &endpoint, &Arc::new(MemoryStore::default()));

    submit(&mut assistant, "/model", None);
    wait_screen(&mut assistant, "› Claude Sonnet 5.5");
    let dialog = render_dialog(&assistant);
    assert!(dialog.contains("Claude Opus 5.5"));
    assert!(dialog.contains("Claude Haiku 5.5"));
    assert!(!dialog.contains("Fable"));

    press(&mut assistant, KeyCode::Esc, None);
    assert_eq!(Profile::load(&path).unwrap().model, "claude-sonnet-5-5");
}

#[test]
fn findings_send_the_saved_api_id_instead_of_the_display_name() {
    for (provider, model) in [
        (Provider::OpenAi, OPENAI_MODEL),
        (Provider::Anthropic, ANTHROPIC_MODEL),
        (Provider::OpenAi, "gpt-6.1-sol"),
        (Provider::Anthropic, "claude-fable-5-1"),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let path = stream_profile(directory.path(), provider, model);
        let (endpoint, requests) = http_fixture(vec![reply(provider)]);
        let mut assistant = local(&path, &endpoint, &Arc::new(MemoryStore::default()));

        let prompt = AssistantPrompt {
            kind: PromptKind::Findings,
            instructions: "Summarize the findings.".into(),
            input: "The peak is 500 nanometers.".into(),
            supplied_pages: vec![1],
        };
        let _job = assistant
            .start_findings(std::future::ready(Ok(prompt)))
            .unwrap();

        let request = requests.recv_timeout(DEADLINE).unwrap();
        assert_eq!(request.body["model"], model);
    }
}

#[test]
fn failed_catalog_login_is_redacted_and_preserves_the_active_profile() {
    let profile = tempfile::tempdir().unwrap();
    let path = profile.path().join("provider.json");
    let store = Arc::new(MemoryStore::default());
    let (endpoint, _) = http_fixture(vec![json_response(
        401,
        json!({"error": "secret-from-provider"}),
    )]);
    let mut assistant = local(&path, &endpoint, &store);

    submit(&mut assistant, "/login", None);
    press(&mut assistant, KeyCode::Enter, None);
    press(&mut assistant, KeyCode::Down, None);
    press(&mut assistant, KeyCode::Enter, None);
    submit(&mut assistant, OPENAI_KEY, None);
    wait_screen(&mut assistant, "invalid or rejected");

    let dialog = render_dialog(&assistant);
    assert!(!dialog.contains("secret-from-provider"));
    assert!(!dialog.contains(OPENAI_KEY));
    assert_eq!(assistant.model_label(), OPENAI_LABEL);
    assert!(!path.exists());
    assert!(store.get(Provider::OpenAi).unwrap().is_none());
}

#[test]
fn reconnecting_to_the_same_provider_keeps_the_transcript_and_starts_fresh_context() {
    let profile = tempfile::tempdir().unwrap();
    let path = profile.path().join("provider.json");
    let store = Arc::new(MemoryStore::default());
    let catalog = json!({"data": [{"id": OPENAI_MODEL}]});
    let (endpoint, requests) = http_fixture(vec![
        json_response(200, catalog.clone()),
        reply(Provider::OpenAi),
        json_response(200, catalog),
        reply(Provider::OpenAi),
    ]);
    let mut assistant = local(&path, &endpoint, &store);

    connect_new_openai_key(&mut assistant, OPENAI_KEY);
    ask_about_paper(&mut assistant);
    connect_new_openai_key(&mut assistant, "replacement-fixture-key");
    ask_about_paper(&mut assistant);

    let requests: Vec<_> = (0..4)
        .map(|_| requests.recv_timeout(DEADLINE).unwrap())
        .collect();
    let second_question = &requests[3];
    let evidence: Value =
        serde_json::from_str(second_question.body["input"].as_str().unwrap()).unwrap();
    assert!(evidence["earlier_dialogue"].as_array().unwrap().is_empty());
    assert_eq!(assistant.turns().len(), 2);
    assert!(
        second_question
            .headers
            .contains("authorization: bearer replacement-fixture-key")
    );
}

#[test]
fn a_replaced_saved_key_cannot_be_used_by_a_stale_window() {
    let profile = tempfile::tempdir().unwrap();
    let path = profile.path().join("provider.json");
    let store = Arc::new(MemoryStore::default());
    let catalog = json!({"data": [{"id": OPENAI_MODEL}]});
    let (endpoint, _) = http_fixture(vec![
        json_response(200, catalog.clone()),
        json_response(200, catalog),
    ]);

    let mut first = local(&path, &endpoint, &store);
    connect_new_openai_key(&mut first, OPENAI_KEY);
    let mut other = local(&path, &endpoint, &store);
    connect_new_openai_key(&mut other, "replacement-fixture-key");

    submit_paper_question(&mut first);
    wait_for(
        &mut first,
        |assistant| {
            assistant
                .notice()
                .is_some_and(|notice| notice.to_string().contains("changed in another window"))
        },
        "stale provider error",
    );
    assert!(first.turns().is_empty());
}

#[test]
fn a_stale_environment_key_window_cannot_send_after_a_profile_disconnect() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("provider.json");
    let mut profile = Profile::new(Provider::OpenAi, OPENAI_MODEL);
    profile.key_source = KeySource::Environment;
    profile.stage(&path).unwrap().persist(&path).unwrap();

    let store = Arc::new(MemoryStore::default());
    let (endpoint, requests) = http_fixture(vec![reply(Provider::OpenAi), reply(Provider::OpenAi)]);
    let mut first = local(&path, &endpoint, &store);
    ask_about_paper(&mut first);
    ask_about_paper(&mut first);

    let _first_request = requests.recv_timeout(DEADLINE).unwrap();
    let follow_up = requests.recv_timeout(DEADLINE).unwrap();
    let evidence: Value = serde_json::from_str(follow_up.body["input"].as_str().unwrap()).unwrap();
    assert_eq!(evidence["earlier_dialogue"].as_array().unwrap().len(), 1);

    let mut other = local(&path, &endpoint, &store);
    submit(&mut other, "/logout", None);
    wait_screen(&mut other, "Disconnected from the provider");

    submit_paper_question(&mut first);
    wait_for(
        &mut first,
        |assistant| !assistant.is_pending(),
        "request completion",
    );
    assert!(matches!(
        first.notice(),
        Some(super::Notice::Failed(
            AssistantError::ProviderPreferencesChanged
        ))
    ));
    assert_eq!(first.turns().len(), 2);
}

#[cfg(unix)]
#[test]
fn a_codex_browser_login_in_another_profile_cannot_carry_earlier_dialogue() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use crate::assistant::Codex;

    let directory = tempfile::tempdir().unwrap();
    let auth = directory.path().join("account");
    fs::write(&auth, "A").unwrap();
    let executable = directory.path().join("codex");
    fs::write(
        &executable,
        r#"#!/bin/sh
fixture=$(/usr/bin/dirname "$0")
if [ "$1" = login ]; then
    if [ "$2" = status ]; then
        if [ -f "$fixture/pause-status" ] && [ ! -f "$fixture/status-waiting" ]; then
            /usr/bin/touch "$fixture/status-waiting"
            while [ -f "$fixture/pause-status" ]; do
                /bin/sleep 0.01
            done
        fi
        printf 'Logged in using ChatGPT\n' >&2
    else
        printf B > "$fixture/account"
    fi
    exit 0
fi
exec python3 "$fixture/codex_app_server.py"
"#,
    )
    .unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(
        directory.path().join("codex_app_server.py"),
        include_str!("../../tests/fixtures/assistant/codex_app_server.py"),
    )
    .unwrap();
    let codex = Codex::for_test(executable, DEADLINE);

    let path_a = directory.path().join("profile-a").join("provider.json");
    let mut first = Assistant::with_profile(path_a.clone());
    first.providers.backends.codex = codex.clone();
    ask_about_paper(&mut first);
    assert!(directory.path().join("prompt-A").exists());

    let path_b = directory.path().join("profile-b").join("provider.json");
    let mut other = Assistant::with_profile(path_b);
    other.providers.backends.codex = codex.clone();
    connect_codex_in_browser(&mut other);

    ask_about_paper(&mut first);
    let input = fs::read_to_string(directory.path().join("prompt-B")).unwrap();
    let thread = fs::read_to_string(directory.path().join("thread")).unwrap();
    let thread: Value = serde_json::from_str(&thread).unwrap();

    assert_grounded(&input);
    assert_chat_instructions(thread["baseInstructions"].as_str().unwrap());

    let evidence: Value = serde_json::from_str(&input).unwrap();
    assert!(evidence["earlier_dialogue"].as_array().unwrap().is_empty());
    assert_eq!(first.turns().len(), 2);

    let gate = directory.path().join("pause-status");
    let waiting = directory.path().join("status-waiting");
    fs::File::create(&gate).unwrap();

    let prompt_b = directory.path().join("prompt-B");
    fs::remove_file(&prompt_b).unwrap();
    submit_paper_question(&mut first);
    wait_for(&mut first, |_| waiting.exists(), "paused CLI login status");

    let mut same_profile = Assistant::with_profile(path_a);
    same_profile.providers.backends.codex = codex;
    connect_codex_in_browser(&mut same_profile);
    fs::remove_file(gate).unwrap();

    wait_for(
        &mut first,
        |assistant| !assistant.is_pending(),
        "request completion",
    );
    assert!(matches!(
        first.notice(),
        Some(super::Notice::Failed(
            AssistantError::ProviderPreferencesChanged
        ))
    ));
    assert!(!prompt_b.exists());
}

#[cfg(unix)]
fn connect_codex_in_browser(assistant: &mut Assistant) {
    submit(assistant, "/login", None);
    press(assistant, KeyCode::Enter, None);
    press(assistant, KeyCode::Enter, None);
    wait_screen(assistant, "Connected to ChatGPT / Codex");
}

#[test]
fn a_held_profile_lock_returns_control_without_waiting_for_its_owner() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("provider.json");
    let mut assistant = Assistant::with_profile(path.clone());
    let lock = std::fs::File::create(directory.path().join("provider.lock")).unwrap();
    lock.lock().unwrap();

    submit(&mut assistant, "/logout", None);
    wait_screen(&mut assistant, "Provider preferences are busy");

    assert!(!path.exists());
    drop(assistant);
    drop(lock);
}

#[test]
fn an_interrupted_saved_key_update_requires_reconnect_before_sending_a_question() {
    let profile = tempfile::tempdir().unwrap();
    let path = profile.path().join("provider.json");
    let marker = path.with_file_name("provider-key-update");
    let store = Arc::new(MemoryStore::default());
    let catalog = json!({"data": [{"id": OPENAI_MODEL}]});
    let (endpoint, _) = http_fixture(vec![
        json_response(200, catalog.clone()),
        json_response(200, catalog),
    ]);
    let mut assistant = local(&path, &endpoint, &store);
    connect_new_openai_key(&mut assistant, OPENAI_KEY);

    std::fs::File::create(&marker).unwrap();
    store
        .set(Provider::OpenAi, &"replacement-fixture-key".into())
        .unwrap();
    submit_paper_question(&mut assistant);
    wait_for(
        &mut assistant,
        |assistant| {
            assistant
                .notice()
                .is_some_and(|notice| notice.to_string().contains("update was interrupted"))
        },
        "interrupted key update error",
    );
    assert!(assistant.turns().is_empty());

    connect_new_openai_key(&mut assistant, "replacement-fixture-key");
    assert!(!marker.exists());
}

#[test]
fn a_multiline_key_paste_is_rejected_as_one_masked_operation() {
    let mut assistant = Assistant::default();
    open_new_openai_key(&mut assistant);
    assert!(assistant.handle_provider_dialog(Event::Paste("fixture\nsecret".into())));

    let dialog = render_dialog(&assistant);
    assert!(dialog.contains("Enter an API key"));
    assert!(dialog.contains("without spaces or line breaks"));
    assert!(!dialog.contains("fixture"));
    assert!(!dialog.contains("secret"));
}

fn open_new_openai_key(assistant: &mut Assistant) {
    submit(assistant, "/login", None);
    press(assistant, KeyCode::Enter, None);
    press(assistant, KeyCode::Down, None);
    press(assistant, KeyCode::Enter, None);
}

fn connect_new_openai_key(assistant: &mut Assistant, key: &str) {
    open_new_openai_key(assistant);
    submit(assistant, key, None);
    wait_screen(assistant, &format!("› {OPENAI_LABEL}"));
    press(assistant, KeyCode::Enter, None);
    wait_screen(assistant, "Connected to OpenAI API");
    press(assistant, KeyCode::Esc, None);
}

fn local(path: &std::path::Path, base: &str, store: &Arc<MemoryStore>) -> Assistant {
    let mut assistant = Assistant::with_profile(path.to_owned());
    assistant.providers.backends.api = ApiProviders::for_fixture(base.into());
    assistant.providers.backends.store = store.clone();
    assistant.providers.backends.environment = |variable| match variable {
        "ANTHROPIC_API_KEY" => Some(ANTHROPIC_KEY.into()),
        "OPENAI_API_KEY" => Some(OPENAI_KEY.into()),
        _ => None,
    };

    assistant
}

fn press(assistant: &mut Assistant, code: KeyCode, paper: Option<PaperEvidence<'_>>) {
    let key = KeyEvent::from(code);
    if !assistant.handle_provider_dialog(Event::Key(key)) {
        assert!(assistant.handle_key(key, paper));
    }
}

fn control(assistant: &mut Assistant, character: char) {
    let key = KeyEvent::new(KeyCode::Char(character), KeyModifiers::CONTROL);
    if !assistant.handle_provider_dialog(Event::Key(key)) {
        assert!(assistant.handle_key(key, None));
    }
}

fn type_text(assistant: &mut Assistant, text: &str, paper: Option<PaperEvidence<'_>>) {
    for character in text.chars() {
        press(assistant, KeyCode::Char(character), paper);
    }
}

fn submit(assistant: &mut Assistant, text: &str, paper: Option<PaperEvidence<'_>>) {
    type_text(assistant, text, paper);
    press(assistant, KeyCode::Enter, paper);
}

fn render_dialog(assistant: &Assistant) -> String {
    let mut terminal = Terminal::new(TestBackend::new(SCREEN.width, SCREEN.height)).unwrap();
    terminal
        .draw(|frame| assistant.draw_provider_dialog(frame, frame.area()))
        .unwrap();
    terminal.backend().to_string()
}

fn render_suggestions(assistant: &Assistant) -> String {
    let mut terminal = Terminal::new(TestBackend::new(SCREEN.width, SCREEN.height)).unwrap();
    terminal
        .draw(|frame| assistant.draw_command_suggestions(frame, SCREEN))
        .unwrap();
    terminal.backend().to_string()
}

fn wait_screen(assistant: &mut Assistant, expected: &str) {
    wait_for(
        assistant,
        |assistant| render_dialog(assistant).contains(expected),
        expected,
    );
}

fn wait_for(assistant: &mut Assistant, ready: impl Fn(&Assistant) -> bool, description: &str) {
    let started = Instant::now();
    while !ready(assistant) {
        assert!(
            started.elapsed() < DEADLINE,
            "Waiting for {description}: {}",
            render_dialog(assistant)
        );
        assistant.poll();
        thread::sleep(Duration::from_millis(5));
    }
}

fn ask_about_paper(assistant: &mut Assistant) {
    let previous_turns = assistant
        .conversations
        .values()
        .map(|conversation| conversation.turns.len())
        .sum::<usize>();
    submit_paper_question(assistant);
    wait_for(
        assistant,
        |assistant| assistant.turns().len() > previous_turns,
        "grounded answer",
    );

    let turn = assistant.turns().last().unwrap();
    assert!(turn.answer.contains("500 nanometers"));
    assert_eq!(turn.cited_pages, vec![1]);
}

fn submit_paper_question(assistant: &mut Assistant) {
    let id = PaperId::new("2611.01234", 2.try_into().unwrap());
    let pages = vec!["The measured spectrum peaks at 500 nanometers.".into()];
    let paper = PaperEvidence {
        id: &id,
        title: "Fixture spectrum",
        current_page: 1,
        pages: &pages,
    };
    submit(assistant, "What peak did they measure?", Some(paper));
}

fn assert_chat_instructions(instructions: &str) {
    assert!(instructions.contains("Answer the question directly"));
    assert!(instructions.contains("narrow terminal pane"));
}

fn assert_grounded(input: &str) {
    let evidence: Value = serde_json::from_str(input).unwrap();
    assert_eq!(evidence["paper_version"], "2611.01234v2");
    assert_eq!(evidence["excerpts"][0]["pdf_page"], 1);
    assert_eq!(evidence["question"], "What peak did they measure?");
}

#[test]
fn native_http_streams_show_text_while_the_completion_is_held() {
    for (provider, model) in [
        (Provider::OpenAi, OPENAI_MODEL),
        (Provider::Anthropic, ANTHROPIC_MODEL),
    ] {
        let profile = tempfile::tempdir().unwrap();
        let path = stream_profile(profile.path(), provider, model);

        let (initial, terminal) = reply_events(provider, 1);
        let (release, response) = held_stream(initial, terminal);
        let (endpoint, requests) = http_fixture(vec![response]);
        let mut assistant = local(&path, &endpoint, &Arc::new(MemoryStore::default()));
        submit_paper_question(&mut assistant);

        let request = requests.recv_timeout(DEADLINE).unwrap();
        assert_eq!(request.body["stream"], true, "{provider:?}");
        assert_eq!(await_partial(&mut assistant), "The peak is 500");
        assert!(assistant.is_pending());
        assert!(assistant.turns().is_empty());

        let mut terminal = Terminal::new(TestBackend::new(SCREEN.width, SCREEN.height)).unwrap();
        terminal
            .draw(|frame| {
                assistant.draw(
                    frame,
                    SCREEN,
                    Some(1),
                    true,
                    ratatui::style::Color::Blue,
                    ratatui::style::Color::Gray,
                );
            })
            .unwrap();
        let screen = terminal.backend().to_string();
        assert!(
            screen.contains("The peak is 500") && screen.contains("Working ("),
            "{screen}"
        );
        assert!(!screen.contains("[PDF p. 1]"), "{screen}");

        release.send(()).unwrap();
        wait_for(
            &mut assistant,
            |assistant| !assistant.is_pending(),
            "native completion",
        );
        assert_eq!(
            assistant.turns()[0].answer,
            "The peak is 500 nanometers.\n[PDF p. 1]"
        );
    }
}

#[test]
fn native_http_streams_require_the_providers_terminal_event() {
    for (provider, model, completion) in [
        (Provider::OpenAi, OPENAI_MODEL, "response.completed"),
        (Provider::Anthropic, ANTHROPIC_MODEL, "message_stop"),
    ] {
        let profile = tempfile::tempdir().unwrap();
        let path = stream_profile(profile.path(), provider, model);
        let (initial, terminal) = reply_events(provider, 1);
        let event = format!("event: {completion}");
        let (answer, _) = terminal.split_once(&event).unwrap();
        let visible = initial + answer;
        let (release, response) = held_stream(visible, ": end of stream\r\n\r\n".to_owned());
        let (endpoint, _requests) = http_fixture(vec![response]);
        let mut assistant = local(&path, &endpoint, &Arc::new(MemoryStore::default()));
        submit_paper_question(&mut assistant);

        assert!(await_partial(&mut assistant).contains("The peak is 500"));
        assert!(assistant.turns().is_empty());

        release.send(()).unwrap();
        wait_for(
            &mut assistant,
            |assistant| !assistant.is_pending(),
            "stream EOF",
        );
        assert!(matches!(
            assistant.notice(),
            Some(super::Notice::Failed(AssistantError::InvalidReply))
        ));
        assert!(assistant.turns().is_empty());
        assert!(assistant.pending_answer().is_none());
        assert_eq!(
            assistant.conversation().unwrap().draft,
            "What peak did they measure?"
        );
    }
}

#[test]
fn a_native_http_error_clears_partial_text_and_preserves_the_question() {
    let openai = json!({
        "type": "response.incomplete",
        "response": {"status": "incomplete", "incomplete_details": {"reason": "max_output_tokens"}},
    });
    let anthropic = json!({
        "type": "error",
        "error": {"type": "overloaded_error", "message": "private fixture diagnostic"},
    });

    for (provider, model, event, expected) in [
        (
            Provider::OpenAi,
            OPENAI_MODEL,
            openai,
            AssistantError::InvalidReply,
        ),
        (
            Provider::Anthropic,
            ANTHROPIC_MODEL,
            anthropic,
            AssistantError::ProviderQuota,
        ),
    ] {
        let profile = tempfile::tempdir().unwrap();
        let path = stream_profile(profile.path(), provider, model);
        let (initial, _) = reply_events(provider, 1);
        let (release, response) = held_stream(initial, sse(vec![event]));
        let (endpoint, _requests) = http_fixture(vec![response]);
        let mut assistant = local(&path, &endpoint, &Arc::new(MemoryStore::default()));
        submit_paper_question(&mut assistant);
        assert_eq!(await_partial(&mut assistant), "The peak is 500");

        release.send(()).unwrap();
        wait_for(
            &mut assistant,
            |assistant| !assistant.is_pending(),
            "native stream error",
        );
        assert!(
            matches!(assistant.notice(), Some(super::Notice::Failed(error)) if error == expected)
        );
        assert!(assistant.turns().is_empty());
        assert!(assistant.pending_answer().is_none());
        assert_eq!(
            assistant.conversation().unwrap().draft,
            "What peak did they measure?"
        );
    }
}

#[test]
fn a_late_http_completion_cannot_finalize_a_cancelled_request() {
    let provider = Provider::OpenAi;
    let profile = tempfile::tempdir().unwrap();
    let path = stream_profile(profile.path(), provider, OPENAI_MODEL);
    let (initial, terminal) = reply_events(provider, 99);
    let (release, response) = held_stream(initial, terminal);
    let (endpoint, _requests) = http_fixture(vec![response, reply(provider)]);
    let mut assistant = local(&path, &endpoint, &Arc::new(MemoryStore::default()));
    submit_paper_question(&mut assistant);
    assert_eq!(await_partial(&mut assistant), "The peak is 500");

    let id = PaperId::new("2611.01234", 2.try_into().unwrap());
    let pages = vec!["The measured spectrum peaks at 500 nanometers.".into()];
    let paper = PaperEvidence {
        id: &id,
        title: "Fixture spectrum",
        current_page: 1,
        pages: &pages,
    };
    press(&mut assistant, KeyCode::Esc, Some(paper));
    let mut updates = Vec::new();
    assistant.poll_with_reply_updates(|update| updates.push(update));
    assert_eq!(
        updates,
        [ReplyUpdate::Cancelled {
            paper_id: id.clone()
        }]
    );
    assert!(assistant.pending_answer().is_none());

    release.send(()).unwrap();
    press(&mut assistant, KeyCode::Enter, Some(paper));
    wait_for(
        &mut assistant,
        |assistant| !assistant.is_pending(),
        "completed retry",
    );
    assert_eq!(assistant.turns().len(), 1);
    assert_eq!(assistant.turns()[0].cited_pages, [1]);
}

fn stream_profile(
    directory: &std::path::Path,
    provider: Provider,
    model: &str,
) -> std::path::PathBuf {
    let path = directory.join("provider.json");
    let mut preferences = Profile::new(provider, model);
    preferences.key_source = KeySource::Environment;
    preferences.stage(&path).unwrap().persist(&path).unwrap();

    path
}

fn held_stream(initial: String, terminal: String) -> (mpsc::Sender<()>, FixtureResponse) {
    let (release, hold) = mpsc::channel();
    let mut response = sse_response(initial, terminal);
    response.hold = Some(hold);

    (release, response)
}

fn await_partial(assistant: &mut Assistant) -> String {
    let started = Instant::now();

    loop {
        let mut partial = None;
        assistant.poll_with_reply_updates(|update| {
            if let ReplyUpdate::Partial { markdown, .. } = update {
                partial = Some(markdown);
            }
        });
        if let Some(partial) = partial {
            return partial;
        }

        assert!(
            started.elapsed() < DEADLINE,
            "No partial answer from provider"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

fn reply_events(provider: Provider, page: usize) -> (String, String) {
    let prefix = r#"{"passages":[{"text":"The peak is 500"#;
    let suffix = format!(r#" nanometers.","pages":[{page}]}}],"evidence_limit":""}}"#);
    let (initial, terminal) = if provider == Provider::OpenAi {
        let text = format!("{prefix}{suffix}");
        let initial = vec![
            json!({"type": "response.created"}),
            json!({"type": "response.output_text.delta", "delta": prefix}),
        ];
        let terminal = vec![
            json!({"type": "response.output_text.delta", "delta": suffix}),
            json!({
                "type": "response.completed",
                "response": {
                    "status": "completed",
                    "output": [{"type": "message", "content": [{"type": "output_text", "text": text}]}]
                },
            }),
        ];
        (initial, terminal)
    } else {
        let initial = vec![
            json!({"type": "message_start"}),
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": prefix}}),
        ];
        let terminal = vec![
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": suffix}}),
            json!({"type": "content_block_stop", "index": 0}),
            json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}}),
            json!({"type": "message_stop"}),
        ];
        (initial, terminal)
    };

    (sse(initial), sse(terminal))
}

fn sse(events: Vec<Value>) -> String {
    events
        .into_iter()
        .map(|event| {
            format!(
                "event: {}\r\ndata: {event}\r\n\r\n",
                event["type"].as_str().unwrap()
            )
        })
        .collect()
}

fn reply(provider: Provider) -> FixtureResponse {
    let (initial, terminal) = reply_events(provider, 1);

    sse_response(initial, terminal)
}

fn sse_response(initial: String, terminal: String) -> FixtureResponse {
    FixtureResponse {
        status: 200,
        content_type: "text/event-stream",
        initial,
        terminal,
        hold: None,
    }
}

#[derive(Default)]
struct MemoryStore(Mutex<Vec<(Provider, SecretString)>>);

impl SecretStore for MemoryStore {
    fn get(&self, provider: Provider) -> Result<Option<SecretString>, AssistantError> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .iter()
            .find(|(owner, _)| *owner == provider)
            .map(|(_, key)| key.clone()))
    }

    fn set(&self, provider: Provider, key: &SecretString) -> Result<(), AssistantError> {
        let mut keys = self.0.lock().unwrap();
        keys.retain(|(owner, _)| *owner != provider);
        keys.push((provider, key.clone()));

        Ok(())
    }

    fn delete(&self, provider: Provider) -> Result<(), AssistantError> {
        self.0
            .lock()
            .unwrap()
            .retain(|(owner, _)| *owner != provider);
        Ok(())
    }
}

struct Request {
    headers: String,
    body: Value,
}

struct FixtureResponse {
    status: u16,
    content_type: &'static str,
    initial: String,
    terminal: String,
    hold: Option<mpsc::Receiver<()>>,
}

fn json_response(status: u16, response: Value) -> FixtureResponse {
    FixtureResponse {
        status,
        content_type: "application/json",
        initial: response.to_string(),
        terminal: String::new(),
        hold: None,
    }
}

fn http_fixture(responses: Vec<FixtureResponse>) -> (String, mpsc::Receiver<Request>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        for response in responses {
            let mut stream = accept(&listener);
            let request = read_request(&mut stream);
            let length = response.initial.len() + response.terminal.len();

            write!(
                stream,
                "HTTP/1.1 {} Fixture\r\n\
                Content-Type: {}\r\n\
                Content-Length: {length}\r\n\
                Connection: close\r\n\r\n{}",
                response.status, response.content_type, response.initial
            )
            .unwrap();
            let _ = sender.send(request);

            if let Some(hold) = response.hold
                && hold.recv_timeout(DEADLINE).is_err()
            {
                continue;
            }

            let _ = stream.write_all(response.terminal.as_bytes());
        }
    });

    (endpoint, receiver)
}

fn accept(listener: &TcpListener) -> TcpStream {
    let started = Instant::now();
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                stream.set_nonblocking(false).unwrap();
                stream.set_read_timeout(Some(DEADLINE)).unwrap();
                return stream;
            }
            Err(error)
                if error.kind() == std::io::ErrorKind::WouldBlock
                    && started.elapsed() < DEADLINE =>
            {
                thread::sleep(Duration::from_millis(5));
            }
            Err(error) => panic!("Mock provider did not receive a request: {error}"),
        }
    }
}

fn read_request(stream: &mut TcpStream) -> Request {
    let mut reader = BufReader::new(stream);
    let mut headers = String::new();
    loop {
        let mut line = String::new();
        assert_ne!(reader.read_line(&mut line).unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        headers.push_str(&line.to_ascii_lowercase());
    }
    let length = headers
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "))
        .map_or(0, |value| value.parse().unwrap());
    let mut bytes = vec![0; length];
    reader.read_exact(&mut bytes).unwrap();
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };

    Request { headers, body }
}
