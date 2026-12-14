use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use tempfile::TempDir;
use tokio::runtime::{Builder, Runtime};

use super::AnswerProgress;
use super::answer_progress::preview_markdown;
use super::prompt::{AssistantPrompt, PromptKind};
use super::provider::{Answer, AssistantError, AssistantTransport, Codex, Passage, render_answer};
use super::provider_profile::{Profile, Provider};
use super::provider_settings::ProviderBackends;

const WAIT_FOR_FIXTURE: Duration = Duration::from_secs(3);

#[test]
fn codex_receives_structured_paper_evidence_and_runs_with_read_only_flags() {
    let fixture = CliFixture::app_server();
    let result = runtime()
        .block_on(fixture.codex().answer(&prompt()))
        .unwrap();
    let (answer, pages) = render_answer(result, &[3], PromptKind::Chat).unwrap();

    assert_eq!(answer, "The fixture reports ten photons.\n[PDF p. 3]");
    assert_eq!(pages, [3]);
    assert_cli_restrictions(&fixture);
    assert!(fixture.read("arguments").contains("sqlite_home="));
    assert_eq!(fixture.turn()["effort"], "medium");

    let evidence = fixture.read("prompt");
    assert!(
        fixture
            .read("thread")
            .contains("Answer with physical PDF citations.")
    );
    assert!(evidence.contains("Synthetic excerpt for page 3"));
    assert!(!fixture.path.join("cached-paper.pdf").exists());
}

#[test]
fn quick_findings_reuse_the_codex_index_with_temporary_logs_and_an_ephemeral_thread() {
    let fixture = CliFixture::app_server();
    let mut request = prompt();
    request.kind = PromptKind::Findings;

    runtime()
        .block_on(fixture.codex().answer(&request))
        .unwrap();

    assert_cli_restrictions(&fixture);
    assert!(!fixture.read("arguments").contains("sqlite_home="));
    assert_eq!(fixture.turn()["effort"], "low");
}

#[test]
fn codex_uses_the_saved_model_for_chat_and_findings() {
    for kind in [PromptKind::Chat, PromptKind::Findings] {
        let fixture = CliFixture::app_server();
        let backends = ProviderBackends {
            codex: fixture.codex(),
            ..ProviderBackends::default()
        };
        let path = fixture.path.join("provider.json");
        let profile = Profile::new(Provider::Codex, "gpt-6.2-sol");
        profile.stage(&path).unwrap().persist(&path).unwrap();

        let request = AssistantPrompt { kind, ..prompt() };
        let (progress, _updates) = AnswerProgress::channel();
        runtime()
            .block_on(backends.answer(profile, &request, Some(path), progress))
            .unwrap();

        let thread: serde_json::Value = serde_json::from_str(&fixture.read("thread")).unwrap();
        assert_eq!(thread["model"], "gpt-6.2-sol");
    }
}

#[test]
fn findings_withhold_evidence_unless_codex_confirms_an_ephemeral_thread() {
    let mut request = prompt();
    request.kind = PromptKind::Findings;

    for properties in [
        r#"{"ephemeral":false,"path":null}"#,
        r#"{"ephemeral":true,"path":"saved.jsonl"}"#,
        r#"{"ephemeral":true}"#,
        r#"{"path":null}"#,
    ] {
        let fixture = CliFixture::app_server();
        fs::write(fixture.path.join("thread-properties"), properties).unwrap();

        let error = runtime()
            .block_on(fixture.codex().answer(&request))
            .unwrap_err();

        assert_eq!(error, AssistantError::CodexFailed);
        assert!(fixture.path.join("thread").exists());
        assert!(!fixture.path.join("prompt").exists());
    }
}

#[test]
fn codex_app_server_publishes_a_delta_before_the_turn_completes() {
    let fixture = CliFixture::app_server();
    fs::write(fixture.path.join("gate"), "").unwrap();
    let runtime = runtime();
    let provider = fixture.codex();
    let (progress, mut streamed) = AnswerProgress::channel();
    let task = runtime.spawn(async move { provider.answer_streaming(&prompt(), progress).await });

    let partial = runtime.block_on(async {
        tokio::time::timeout(WAIT_FOR_FIXTURE, streamed.changed())
            .await
            .unwrap()
            .unwrap();
        preview_markdown(&streamed.borrow_and_update())
    });
    assert_eq!(partial, "The fixture reports ten photons");
    assert!(!task.is_finished());

    fs::write(fixture.path.join("release"), "").unwrap();
    let answer = runtime.block_on(task).unwrap().unwrap();
    assert_eq!(
        render_answer(answer, &[3], PromptKind::Chat).unwrap().1,
        [3]
    );
}

#[test]
fn codex_rechecks_request_admission_after_starting_the_app_server() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let fixture = CliFixture::app_server();
    let provider = fixture.codex();
    let checks = AtomicUsize::new(0);
    let error = runtime()
        .block_on(provider.request(&prompt(), None, || {
            if checks.fetch_add(1, Ordering::Relaxed) == 0 {
                return Ok(None);
            }

            Err(AssistantError::ProviderPreferencesChanged)
        }))
        .unwrap_err();

    assert_eq!(error, AssistantError::ProviderPreferencesChanged);
    assert!(fixture.path.join("thread").exists());
    assert!(!fixture.path.join("prompt").exists());
}

#[test]
fn codex_withholds_the_paper_if_the_thread_has_an_active_mcp_server() {
    let fixture = CliFixture::app_server();
    fs::write(fixture.path.join("mcp-enabled"), "").unwrap();
    let error = runtime()
        .block_on(fixture.codex().answer(&prompt()))
        .unwrap_err();

    assert_eq!(error, AssistantError::CodexFailed);
    assert!(!fixture.path.join("prompt").exists());
}

#[test]
fn codex_reports_a_rejected_chatgpt_session_without_exposing_provider_details() {
    let fixture = CliFixture::app_server();
    fs::write(fixture.path.join("rejected-session"), "").unwrap();

    let error = runtime()
        .block_on(fixture.codex().answer(&prompt()))
        .unwrap_err();

    assert_eq!(
        error.to_string(),
        "Codex sign-in rejected. In /login, choose Sign in with ChatGPT."
    );
    assert!(!error.to_string().contains("private fixture detail"));
}

#[test]
fn an_api_only_login_does_not_start_exec() {
    let fixture = CliFixture::with_login(
        "Logged in using an API key - synthetic-fixture",
        "touch \"$fixture/started\"",
    );

    let error = runtime()
        .block_on(fixture.codex().answer(&prompt()))
        .unwrap_err();

    assert_eq!(error, AssistantError::LoginRequired);
    assert!(!fixture.path.join("started").exists());
}

#[test]
fn codex_accepts_a_complete_chatgpt_status_line_after_a_warning() {
    let fixture = CliFixture::with_login(
        "Warning: Codex has another command on PATH.\nLogged in using ChatGPT",
        "touch \"$fixture/started\"; exit 19",
    );

    let error = runtime()
        .block_on(fixture.codex().answer(&prompt()))
        .unwrap_err();

    assert_eq!(error, AssistantError::CodexFailed);
    assert!(fixture.path.join("started").exists());
}

#[test]
fn a_longer_status_line_with_the_chatgpt_prefix_does_not_start_exec() {
    let fixture = CliFixture::with_login(
        "Logged in using ChatGPT (unrecognized mode)",
        "touch \"$fixture/started\"",
    );

    let error = runtime()
        .block_on(fixture.codex().answer(&prompt()))
        .unwrap_err();

    assert_eq!(error, AssistantError::LoginRequired);
    assert!(!fixture.path.join("started").exists());
}

#[test]
fn missing_codex_is_recoverable() {
    let fixture = tempfile::tempdir().unwrap();
    let provider = Codex::for_test(fixture.path().join("missing"), WAIT_FOR_FIXTURE);
    let error = runtime().block_on(provider.answer(&prompt())).unwrap_err();

    assert_eq!(error, AssistantError::MissingCodex);
}

#[test]
fn cli_failures_do_not_expose_raw_process_output() {
    let fixture = CliFixture::new("printf 'synthetic private diagnostic' >&2; exit 19");

    let error = runtime()
        .block_on(fixture.codex().answer(&prompt()))
        .unwrap_err();

    assert_eq!(error, AssistantError::CodexFailed);
    assert!(!error.to_string().contains("synthetic private diagnostic"));
}

#[test]
fn a_stalled_cli_times_out() {
    let fixture = CliFixture::new("exec /bin/sleep 20");
    let codex = Codex::for_test(fixture.executable(), Duration::from_millis(120));

    let error = runtime().block_on(codex.answer(&prompt())).unwrap_err();

    assert_eq!(error, AssistantError::TimedOut);
}

#[test]
fn cancellation_kills_the_cli_process_group() {
    let fixture = CliFixture::new(
        r#"
(/bin/sleep 1; printf survived > "$fixture/descendant") &
printf started > "$fixture/started"
wait
"#,
    );
    let runtime = runtime();
    let provider = fixture.codex();
    let task = runtime.spawn(async move { provider.answer(&prompt()).await });
    let started = fixture.path.join("started");

    wait_for(&started);
    task.abort();
    let error = runtime.block_on(task).unwrap_err();
    assert!(error.is_cancelled());

    std::thread::sleep(Duration::from_millis(1100));
    assert!(!fixture.path.join("descendant").exists());
}

#[test]
fn a_malformed_cli_reply_is_recoverable() {
    let fixture = CliFixture::app_server();
    fs::write(fixture.path.join("malformed"), "").unwrap();

    let error = runtime()
        .block_on(fixture.codex().answer(&prompt()))
        .unwrap_err();

    assert_eq!(error, AssistantError::InvalidReply);
}

#[test]
fn findings_validate_and_keep_pages_without_displaying_them() {
    let text = "The two stars were closer together than expected.";
    let finding = |pages| Answer {
        passages: vec![Passage {
            text: text.to_owned(),
            pages,
        }],
        evidence_limit: String::new(),
    };

    let render = |pages| render_answer(finding(pages), &[1, 3], PromptKind::Findings);
    let (paragraph, sources) = render(vec![3, 1]).unwrap();

    assert_eq!(paragraph, text);
    assert_eq!(sources, [1, 3]);
    assert_eq!(render(vec![]), Err(AssistantError::InvalidReply));
    assert_eq!(render(vec![1, 2]), Err(AssistantError::InvalidReply));
}

#[test]
fn renderer_rejects_page_numbers_outside_the_supplied_evidence() {
    let answer = Answer {
        passages: vec![Passage {
            text: "The threshold was 10 photons.".to_owned(),
            pages: vec![11],
        }],
        evidence_limit: String::new(),
    };

    assert_eq!(
        render_answer(answer, &[1, 3], PromptKind::Chat),
        Err(AssistantError::InvalidReply)
    );
}

#[test]
fn renderer_rejects_inline_pdf_citations_in_passages() {
    for space in [' ', '\u{00a0}', '\u{202f}'] {
        let answer = Answer {
            passages: vec![Passage {
                text: format!("Fabricated result [PDF{space}p. 99]."),
                pages: vec![3],
            }],
            evidence_limit: String::new(),
        };

        assert_eq!(
            render_answer(answer, &[1, 3], PromptKind::Chat),
            Err(AssistantError::InvalidReply),
            "inline citation with {space:?}"
        );
    }
}

#[test]
fn renderer_rejects_inline_pdf_citations_in_evidence_limits() {
    for space in [' ', '\u{00a0}', '\u{202f}'] {
        let answer = Answer {
            passages: Vec::new(),
            evidence_limit: format!("Fabricated result [PDF{space}p. 99]."),
        };

        assert_eq!(
            render_answer(answer, &[1, 3], PromptKind::Chat),
            Err(AssistantError::InvalidReply),
            "inline citation with {space:?}"
        );
    }
}

#[test]
fn renderer_accepts_an_evidence_limited_answer_without_citations() {
    let answer = Answer {
        passages: Vec::new(),
        evidence_limit: "The supplied pages do not include the calibration table.".to_owned(),
    };

    let (text, pages) = render_answer(answer, &[3], PromptKind::Chat).unwrap();

    assert_eq!(
        text,
        "Evidence limit\nThe supplied pages do not include the calibration table."
    );
    assert!(pages.is_empty());
}

#[test]
fn rendered_replies_strip_non_printing_terminal_controls() {
    let answer = Answer {
        passages: vec![Passage {
            text: "The threshold was\u{1b} ten photons.\u{7}".to_owned(),
            pages: vec![1],
        }],
        evidence_limit: String::new(),
    };

    let (text, _) = render_answer(answer, &[1], PromptKind::Chat).unwrap();

    assert_eq!(text, "The threshold was ten photons.\n[PDF p. 1]");
}

fn prompt() -> AssistantPrompt {
    AssistantPrompt {
        kind: PromptKind::Chat,
        instructions: "Answer with physical PDF citations.".to_owned(),
        input: "Synthetic excerpt for page 3".to_owned(),
        supplied_pages: vec![3],
    }
}

fn assert_cli_restrictions(fixture: &CliFixture) {
    let args = fixture.read("arguments");
    let expected = [
        "log_dir=",
        r#"model_provider="openai""#,
        "approval_policy=\"never\"",
        "sandbox_mode=\"read-only\"",
        "openai_base_url=\"https://chatgpt.com/backend-api/codex\"",
        "web_search=\"disabled\"",
        "otel.log_user_prompt=false",
        "otel.exporter=\"none\"",
        "otel.trace_exporter=\"none\"",
        "otel.metrics_exporter=\"none\"",
        "--disable\nshell_tool",
        "--disable\nunified_exec",
        "--disable\napps",
        "--disable\nplugins",
        "--disable\nview_image",
        "--disable\nbrowser_use",
        "app-server\n--stdio",
    ];
    for option in expected {
        assert!(args.contains(option), "missing option {option:?}");
    }

    let thread: serde_json::Value = serde_json::from_str(&fixture.read("thread")).unwrap();
    assert_eq!(thread["approvalPolicy"], "never");
    assert_eq!(thread["sandbox"], "read-only");
    assert_eq!(thread["ephemeral"], true);
    assert_eq!(thread["modelProvider"], "openai");
    assert_eq!(thread["model"], "gpt-6.3-astra");
    assert_eq!(
        thread["config"]["mcp_servers"]["fixture-mcp"]["enabled"],
        false
    );

    assert_eq!(
        fixture.turn()["outputSchema"],
        super::provider::answer_schema()
    );

    let cwd = PathBuf::from(fixture.read("cwd").trim());
    assert_ne!(cwd, std::env::current_dir().unwrap());
    assert!(!cwd.exists(), "request directory should be removed");
    assert!(!args.contains("Synthetic excerpt"));
}

struct CliFixture {
    _directory: TempDir,
    path: PathBuf,
}

impl CliFixture {
    fn new(exec: &str) -> Self {
        Self::with_login("Logged in using ChatGPT", exec)
    }

    fn with_login(login: &str, exec: &str) -> Self {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().to_path_buf();
        let script = format!(
            "#!/bin/sh\nfixture=$(/usr/bin/dirname \"$0\")\n\
             if [ \"$1\" = login ]; then printf '%s\\n' '{login}' >&2; exit 0; fi\n\
             {exec}\n"
        );
        let binary = path.join("codex");
        fs::write(&binary, script).unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();

        Self {
            _directory: directory,
            path,
        }
    }

    fn app_server() -> Self {
        let fixture = Self::new(
            r#"
printf '%s\n' "$@" > "$fixture/arguments"
pwd > "$fixture/cwd"
exec python3 "$fixture/codex_app_server.py"
"#,
        );
        fs::write(
            fixture.path.join("codex_app_server.py"),
            include_str!("../../tests/fixtures/assistant/codex_app_server.py"),
        )
        .unwrap();

        fixture
    }

    fn codex(&self) -> Codex {
        Codex::for_test(self.executable(), WAIT_FOR_FIXTURE)
    }

    fn executable(&self) -> PathBuf {
        self.path.join("codex")
    }

    fn turn(&self) -> serde_json::Value {
        serde_json::from_str(&self.read("turn")).unwrap()
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.path.join(name)).unwrap()
    }
}

fn runtime() -> Runtime {
    Builder::new_multi_thread().enable_all().build().unwrap()
}

fn wait_for(path: &Path) {
    let deadline = Instant::now() + WAIT_FOR_FIXTURE;

    while !path.exists() {
        assert!(Instant::now() < deadline, "fake CLI did not start");
        std::thread::sleep(Duration::from_millis(5));
    }
}
