use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use tempfile::TempDir;
use tokio::runtime::{Builder, Runtime};

use super::prompt::AssistantPrompt;
use super::provider::{Answer, AssistantError, AssistantTransport, Codex, Passage, render_answer};

const WAIT_FOR_FIXTURE: Duration = Duration::from_secs(3);

#[test]
fn codex_receives_structured_paper_evidence_and_runs_with_read_only_flags() {
    let fixture = CliFixture::new(
        r#"
printf '%s\n' "$@" > "$fixture/arguments"
pwd > "$fixture/cwd"
/bin/cat > "$fixture/prompt"
while [ "$1" != "--output-last-message" ]; do shift; done
printf '%s' '{"passages":[{"text":"There were ten photons.","pages":[3]}],"evidence_limit":""}' > "$2"
"#,
    );
    let result = runtime()
        .block_on(fixture.codex().answer(&prompt()))
        .unwrap();
    let (answer, pages) = render_answer(result, &[3]).unwrap();

    assert_eq!(answer, "There were ten photons.\n[PDF p. 3]");
    assert_eq!(pages, [3]);
    assert_cli_restrictions(&fixture);

    let evidence = fixture.read("prompt");
    assert!(evidence.contains("Answer with physical PDF citations."));
    assert!(evidence.contains("Synthetic excerpt for page 3"));
    assert!(!fixture.path.join("cached-paper.pdf").exists());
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
    let fixture = CliFixture::new(
        r#"
while [ "$1" != "--output-last-message" ]; do shift; done
printf '%s' 'not a structured reply' > "$2"
"#,
    );

    let error = runtime()
        .block_on(fixture.codex().answer(&prompt()))
        .unwrap_err();

    assert_eq!(error, AssistantError::InvalidReply);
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
        render_answer(answer, &[1, 3]),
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
            render_answer(answer, &[1, 3]),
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
            render_answer(answer, &[1, 3]),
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

    let (text, pages) = render_answer(answer, &[3]).unwrap();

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

    let (text, _) = render_answer(answer, &[1]).unwrap();

    assert_eq!(text, "The threshold was ten photons.\n[PDF p. 1]");
}

fn prompt() -> AssistantPrompt {
    AssistantPrompt {
        instructions: "Answer with physical PDF citations.".to_owned(),
        input: "Synthetic excerpt for page 3".to_owned(),
        supplied_pages: vec![3],
    }
}

fn assert_cli_restrictions(fixture: &CliFixture) {
    let args = fixture.read("arguments");
    let expected = [
        "--ask-for-approval\nnever",
        "--sandbox\nread-only",
        "--model\ngpt-6.2-sol",
        "model_reasoning_effort=\"medium\"",
        "web_search=\"disabled\"",
        "mcp_servers={}",
        "--disable\nshell_tool",
        "--disable\nunified_exec",
        "--disable\napps",
        "--disable\nplugins",
        "--disable\nview_image",
        "--disable\nbrowser_use",
        "--ignore-user-config",
        "--ignore-rules",
        "--ephemeral",
        "--output-schema",
    ];
    for option in expected {
        assert!(args.contains(option), "missing option {option:?}");
    }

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

    fn codex(&self) -> Codex {
        Codex::for_test(self.executable(), WAIT_FOR_FIXTURE)
    }

    fn executable(&self) -> PathBuf {
        self.path.join("codex")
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
