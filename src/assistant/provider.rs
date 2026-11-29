use std::env;
use std::fmt;
use std::fs::{self, File};
use std::future::Future;
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use tokio::process::{Child, ChildStderr, Command};
use tokio::time::timeout;

use super::prompt::AssistantPrompt;

pub(super) const DEFAULT_CODEX_MODEL: &str = "gpt-6.2-sol";
const LOGIN_STATUS_PREFIX: &[u8] = b"Logged in using ";
const CHATGPT_LOGIN_STATUS: &[u8] = b"Logged in using ChatGPT";
const MAX_LOGIN_STATUS_BYTES: u64 = 4 * 1024;
const LOGIN_STATUS_TIMEOUT: Duration = Duration::from_secs(5);
const BROWSER_LOGIN_TIMEOUT: Duration = Duration::from_secs(300);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(75);
const MAX_PROMPT_BYTES: usize = 64 * 1024;
const MAX_REPLY_BYTES: u64 = 64 * 1024;
const PDF_CITATION_LABEL: &str = "PDF";
const PDF_CITATION_PAGE_MARKER: &str = "p.";

const CODEX_ENVIRONMENT: &[&str] = &[
    "PATH",
    "HOME",
    "CODEX_HOME",
    "USER",
    "USERNAME",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "SystemRoot",
    "WINDIR",
    "TMPDIR",
    "TMP",
    "TEMP",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
];

const DISABLED_FEATURES: &[&str] = &[
    "shell_tool",
    "shell_snapshot",
    "unified_exec",
    "view_image",
    "apps",
    "plugins",
    "hooks",
    "browser_use",
    "browser_use_external",
    "computer_use",
    "image_generation",
    "multi_agent",
    "multi_agent_v2",
    "auth_elicitation",
    "skill_mcp_dependency_install",
    "skill_search",
    "goals",
];

pub type AnswerFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Answer, AssistantError>> + Send + 'a>>;

pub trait AssistantTransport: Send + Sync + 'static {
    fn answer<'a>(&'a self, prompt: &'a AssistantPrompt) -> AnswerFuture<'a>;

    fn allows_history(&self) -> bool {
        true
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Answer {
    pub passages: Vec<Passage>,
    pub evidence_limit: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Passage {
    pub text: String,
    pub pages: Vec<usize>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AssistantError {
    MissingCodex,
    LoginRequired,
    CodexFailed,
    TimedOut,
    InvalidReply,
    ContextTooLarge,
    Unavailable,
    ProviderDisconnected,
    ProviderPreferences,
    ProviderPreferencesBusy,
    ProviderPreferencesChanged,
    InterruptedKeyUpdate,
    MissingApiKey,
    ProviderCredentials,
    CredentialStore,
    NoProviderModels,
    ProviderModel,
    ProviderQuota,
    ProviderTimeout,
    ProviderNetwork,
}

impl fmt::Display for AssistantError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingCodex => {
                formatter.write_str("Install the Codex CLI and put it on your PATH.")
            }
            Self::LoginRequired => {
                formatter.write_str("Sign in with ChatGPT using codex login, then retry.")
            }
            Self::CodexFailed => formatter.write_str(
                "Codex could not answer. Check your connection and Codex access, then retry.",
            ),
            Self::TimedOut => formatter.write_str("Codex timed out. Try again."),
            Self::InvalidReply => formatter
                .write_str("The provider returned an invalid reply or page reference. Try again."),
            Self::ContextTooLarge => {
                formatter.write_str("The question and excerpts exceed the assistant context limit.")
            }
            Self::Unavailable => {
                formatter.write_str("The assistant could not start the request. Try again.")
            }
            Self::ProviderDisconnected => formatter.write_str("Choose a provider with /login."),
            Self::ProviderPreferences => formatter
                .write_str("Could not load or save provider preferences. Use /login to reconnect."),
            Self::ProviderPreferencesBusy => {
                formatter.write_str("Provider preferences are busy in another window. Try again.")
            }
            Self::ProviderPreferencesChanged => formatter.write_str(
                "Provider preferences changed in another window. Use /login to reconnect.",
            ),
            Self::InterruptedKeyUpdate => formatter
                .write_str("A saved API key update was interrupted. Use /login to reconnect."),
            Self::MissingApiKey => {
                formatter.write_str("The selected API key is missing. Use /login to reconnect.")
            }
            Self::ProviderCredentials => formatter
                .write_str("The API key was invalid or rejected. Check the key and try again."),
            Self::CredentialStore => formatter.write_str(
                "Could not access the OS credential store. Try the environment variable in /login.",
            ),
            Self::NoProviderModels => {
                formatter.write_str("No supported models are available for this account.")
            }
            Self::ProviderModel => formatter
                .write_str("The provider rejected the request. Try another model with /model."),
            Self::ProviderQuota => formatter.write_str(
                "The provider reported a rate limit or quota. Check API billing or retry later.",
            ),
            Self::ProviderTimeout => formatter.write_str("The provider timed out. Try again."),
            Self::ProviderNetwork => formatter
                .write_str("Could not reach the provider. Check your connection and retry."),
        }
    }
}

#[derive(Clone)]
pub struct Codex {
    executable: PathBuf,
    request_timeout: Duration,
    model: String,
}

impl Default for Codex {
    fn default() -> Self {
        Self {
            executable: PathBuf::from("codex"),
            request_timeout: REQUEST_TIMEOUT,
            model: DEFAULT_CODEX_MODEL.into(),
        }
    }
}

impl AssistantTransport for Codex {
    fn answer<'a>(&'a self, prompt: &'a AssistantPrompt) -> AnswerFuture<'a> {
        Box::pin(self.request(prompt, || Ok(None)))
    }

    fn allows_history(&self) -> bool {
        // CLI login status reports the method. Exec can see a different account at startup.
        false
    }
}

impl Codex {
    #[cfg(all(test, unix))]
    pub(super) fn for_test(executable: PathBuf, request_timeout: Duration) -> Self {
        Self {
            executable,
            request_timeout,
            ..Self::default()
        }
    }

    pub(super) fn with_model(mut self, model: String) -> Self {
        self.model = model;

        self
    }

    pub(super) async fn connect(&self, browser: bool) -> Result<(), AssistantError> {
        let workspace = tempfile::tempdir().map_err(|_| AssistantError::Unavailable)?;
        if browser {
            let mut command = self.command(workspace.path());
            command.arg("login");
            let mut process = RunningCodex::spawn(command)?;
            let status = timeout(BROWSER_LOGIN_TIMEOUT, process.child.wait())
                .await
                .map_err(|_| AssistantError::ProviderTimeout)?
                .map_err(|_| AssistantError::LoginRequired)?;
            if !status.success() {
                return Err(AssistantError::LoginRequired);
            }
        }

        self.check_login(workspace.path()).await
    }

    pub(super) async fn request(
        &self,
        prompt: &AssistantPrompt,
        admit_request: impl FnOnce() -> Result<Option<File>, AssistantError>,
    ) -> Result<Answer, AssistantError> {
        let workspace = tempfile::tempdir().map_err(|_| AssistantError::Unavailable)?;
        let input = prompt_input(prompt)?;
        let schema = workspace.path().join("answer-schema.json");
        let reply = workspace.path().join("answer.json");

        self.check_login(workspace.path()).await?;
        fs::write(&schema, answer_schema().to_string()).map_err(|_| AssistantError::Unavailable)?;

        self.run(workspace.path(), input, &schema, &reply, admit_request)
            .await?;

        read_reply(&reply)
    }

    async fn check_login(&self, workspace: &Path) -> Result<(), AssistantError> {
        let mut command = self.command(workspace);
        command.args(["login", "status"]).stderr(Stdio::piped());
        let mut process = RunningCodex::spawn(command)?;

        let check = async {
            let output = process
                .child
                .stderr
                .take()
                .ok_or(AssistantError::Unavailable)?;

            let chatgpt_login = reports_chatgpt_login(output).await;
            let status = process
                .child
                .wait()
                .await
                .map_err(|_| AssistantError::LoginRequired)?;

            if status.success() && chatgpt_login {
                Ok(())
            } else {
                Err(AssistantError::LoginRequired)
            }
        };

        timeout(LOGIN_STATUS_TIMEOUT, check)
            .await
            .map_err(|_| AssistantError::LoginRequired)?
    }

    async fn run(
        &self,
        workspace: &Path,
        input: File,
        schema: &Path,
        reply: &Path,
        admit_request: impl FnOnce() -> Result<Option<File>, AssistantError>,
    ) -> Result<(), AssistantError> {
        let mut command = self.command(workspace);
        command.args([
            "--ask-for-approval",
            "never",
            "--no-daemon",
            "exec",
            "--ignore-user-config",
            "--ignore-rules",
            "--sandbox",
            "read-only",
            "--skip-git-repo-check",
            "--ephemeral",
            "--color",
            "never",
            "--model",
            &self.model,
        ]);

        let log_dir = json!(workspace.join("logs"));
        command.args([
            "-c",
            "model_reasoning_effort=\"medium\"",
            "-c",
            "web_search=\"disabled\"",
            "-c",
            "mcp_servers={}",
            "-c",
            "project_doc_max_bytes=0",
            "-c",
            "analytics.enabled=false",
            "-c",
            &format!("log_dir={log_dir}"),
            "--enable",
            "skip_host_skill_discovery",
        ]);

        for feature in DISABLED_FEATURES {
            command.args(["--disable", feature]);
        }

        command
            .arg("--output-schema")
            .arg(schema)
            .arg("--output-last-message")
            .arg(reply)
            .arg("-")
            .stdin(input);

        let mut process = {
            // The login check can outlast the profile. Keep it current through spawn.
            let _profile_lock = admit_request()?;
            RunningCodex::spawn(command)?
        };
        let status = timeout(self.request_timeout, process.child.wait())
            .await
            .map_err(|_| AssistantError::TimedOut)?
            .map_err(|_| AssistantError::CodexFailed)?;

        if status.success() {
            Ok(())
        } else {
            Err(AssistantError::CodexFailed)
        }
    }

    fn command(&self, workspace: &Path) -> Command {
        let mut command = Command::new(&self.executable);
        command.env_clear();

        for variable in CODEX_ENVIRONMENT {
            if let Some(value) = env::var_os(variable) {
                command.env(variable, value);
            }
        }

        command
            .current_dir(workspace)
            .env("RUST_LOG", "off")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        command
    }
}

async fn reports_chatgpt_login(output: ChildStderr) -> bool {
    let mut output = output.take(MAX_LOGIN_STATUS_BYTES);
    let mut line = Vec::new();

    while let Ok(byte) = output.read_u8().await {
        if byte == b'\n' {
            let status = line.strip_suffix(b"\r").unwrap_or(&line);
            if status == CHATGPT_LOGIN_STATUS {
                return true;
            }

            line.clear();
            continue;
        }

        line.push(byte);
        let status = line.strip_suffix(b"\r").unwrap_or(&line);

        // Stop at the first different login type, before Codex can report a key excerpt.
        if status.starts_with(LOGIN_STATUS_PREFIX) && !CHATGPT_LOGIN_STATUS.starts_with(status) {
            return false;
        }
    }

    false
}

fn prompt_input(prompt: &AssistantPrompt) -> Result<File, AssistantError> {
    if prompt.instructions.len() + prompt.input.len() > MAX_PROMPT_BYTES {
        return Err(AssistantError::ContextTooLarge);
    }

    let mut input = tempfile::tempfile().map_err(|_| AssistantError::Unavailable)?;
    let content = format!(
        "{}\n\nPaper request JSON\n{}",
        prompt.instructions, prompt.input
    );

    input
        .write_all(content.as_bytes())
        .map_err(|_| AssistantError::Unavailable)?;
    input.rewind().map_err(|_| AssistantError::Unavailable)?;

    Ok(input)
}

fn read_reply(path: &Path) -> Result<Answer, AssistantError> {
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take(MAX_REPLY_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|_| AssistantError::InvalidReply)?;

    if bytes.len() as u64 > MAX_REPLY_BYTES {
        return Err(AssistantError::InvalidReply);
    }

    parse_answer(&bytes)
}

pub(super) fn parse_answer(bytes: &[u8]) -> Result<Answer, AssistantError> {
    serde_json::from_slice(bytes).map_err(|_| AssistantError::InvalidReply)
}

pub(super) fn answer_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "passages": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "text": {"type": "string"},
                        "pages": {"type": "array", "items": {"type": "integer"}}
                    },
                    "required": ["text", "pages"],
                    "additionalProperties": false
                }
            },
            "evidence_limit": {"type": "string"}
        },
        "required": ["passages", "evidence_limit"],
        "additionalProperties": false
    })
}

struct RunningCodex {
    child: Child,
}

impl RunningCodex {
    fn spawn(mut command: Command) -> Result<Self, AssistantError> {
        // A package-manager launcher may fork Codex. Give both processes a private group.
        #[cfg(unix)]
        command.process_group(0);
        command.kill_on_drop(true);

        let child = command.spawn().map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                AssistantError::MissingCodex
            } else {
                AssistantError::Unavailable
            }
        })?;

        Ok(Self { child })
    }
}

impl Drop for RunningCodex {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = self.child.id() {
            use nix::sys::signal::{Signal, killpg};
            use nix::unistd::Pid;

            let _ = killpg(Pid::from_raw(pid as i32), Signal::SIGKILL);
        }
    }
}

pub(super) fn render_answer(
    answer: Answer,
    supplied_pages: &[usize],
) -> Result<(String, Vec<usize>), AssistantError> {
    let mut paragraphs = Vec::new();
    let mut cited_pages = Vec::new();

    for passage in answer.passages {
        let text = terminal_text(passage.text);
        let text = text.trim();
        let mut pages = passage.pages;

        if text.is_empty()
            || has_inline_pdf_citation(text)
            || pages.is_empty()
            || pages.iter().any(|page| !supplied_pages.contains(page))
        {
            return Err(AssistantError::InvalidReply);
        }

        pages.sort_unstable();
        pages.dedup();

        let labels: Vec<_> = pages
            .iter()
            .map(|page| format!("[{PDF_CITATION_LABEL} {PDF_CITATION_PAGE_MARKER} {page}]"))
            .collect();
        paragraphs.push(format!("{text}\n{}", labels.join(" ")));
        cited_pages.extend(pages);
    }

    let evidence_limit = terminal_text(answer.evidence_limit);
    let evidence_limit = evidence_limit.trim();
    if has_inline_pdf_citation(evidence_limit) {
        return Err(AssistantError::InvalidReply);
    }
    if !evidence_limit.is_empty() {
        paragraphs.push(format!("Evidence limit\n{evidence_limit}"));
    }

    if paragraphs.is_empty() {
        return Err(AssistantError::InvalidReply);
    }

    cited_pages.sort_unstable();
    cited_pages.dedup();

    Ok((paragraphs.join("\n\n"), cited_pages))
}

pub(super) fn has_inline_pdf_citation(text: &str) -> bool {
    // The application reserves this citation format for page numbers checked against its excerpts.
    text.split('[').skip(1).any(|bracketed| {
        let mut words = bracketed.split_whitespace();
        let document_label = words.next().unwrap_or_default();
        let page_marker = words
            .next()
            .and_then(|word| word.get(..PDF_CITATION_PAGE_MARKER.len()))
            .unwrap_or_default();

        document_label.eq_ignore_ascii_case(PDF_CITATION_LABEL)
            && page_marker.eq_ignore_ascii_case(PDF_CITATION_PAGE_MARKER)
    })
}

fn terminal_text(mut text: String) -> String {
    // Model output is untrusted. Keep line breaks but remove terminal escape and control codes.
    text.retain(|character| character == '\n' || !character.is_control());

    text
}
