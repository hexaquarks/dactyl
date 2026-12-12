use std::fs::File;

use reqwest::StatusCode;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, ChildStdout, Command};

use super::{Answer, AssistantError, MAX_REPLY_BYTES, RunningCodex, answer_schema, parse_answer};
use crate::assistant::{AnswerProgress, AssistantPrompt, prompt::PromptKind};

const MAX_RPC_LINE_BYTES: u64 = 256 * 1024;
const MAX_RPC_BYTES: usize = 8 * 1024 * 1024;

pub(super) struct AppServer {
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    _process: RunningCodex,
    next_id: u64,
    remaining_bytes: usize,
}

impl AppServer {
    pub(super) fn spawn(command: Command) -> Result<Self, AssistantError> {
        let mut process = RunningCodex::spawn(command)?;
        let input = process
            .child
            .stdin
            .take()
            .ok_or(AssistantError::Unavailable)?;
        let output = process
            .child
            .stdout
            .take()
            .ok_or(AssistantError::Unavailable)?;

        Ok(Self {
            input,
            output: BufReader::new(output),
            _process: process,
            next_id: 0,
            remaining_bytes: MAX_RPC_BYTES,
        })
    }

    pub(super) async fn answer(
        mut self,
        model: &str,
        prompt: &AssistantPrompt,
        progress: Option<&AnswerProgress>,
        admit: impl FnOnce() -> Result<Option<File>, AssistantError> + Send,
    ) -> Result<Answer, AssistantError> {
        self.initialize().await?;
        self.require_chatgpt_login().await?;
        let mcp_servers = self.disable_configured_mcp_servers().await?;
        let thread = self.start_thread(model, prompt, mcp_servers).await?;
        self.require_disabled_mcp_servers(&thread).await?;

        self.run_turn(&thread, prompt, progress, admit).await
    }

    async fn initialize(&mut self) -> Result<(), AssistantError> {
        self.call(
            "initialize",
            json!({
                "clientInfo": {
                    "name": "dactyl",
                    "title": "Dactyl",
                    "version": env!("CARGO_PKG_VERSION"),
                }
            }),
        )
        .await?;

        self.send(json!({"method": "initialized"})).await
    }

    async fn require_chatgpt_login(&mut self) -> Result<(), AssistantError> {
        let response = self
            .call("account/read", json!({"refreshToken": false}))
            .await?;
        if response["account"]["type"] != "chatgpt" {
            return Err(AssistantError::LoginRequired);
        }

        Ok(())
    }

    async fn disable_configured_mcp_servers(
        &mut self,
    ) -> Result<Map<String, Value>, AssistantError> {
        // App Server loads the existing Codex config with the managed login. Empty config
        // tables merge with it, so explicitly disable each inherited MCP server.
        let response = self
            .call("config/read", json!({"includeLayers": false}))
            .await?;
        let mut disabled = Map::new();
        if let Some(servers) = response["config"]["mcp_servers"].as_object() {
            for name in servers.keys() {
                disabled.insert(name.clone(), json!({"enabled": false}));
            }
        }

        Ok(disabled)
    }

    async fn start_thread(
        &mut self,
        model: &str,
        prompt: &AssistantPrompt,
        mcp_servers: Map<String, Value>,
    ) -> Result<String, AssistantError> {
        let response = self
            .call(
                "thread/start",
                json!({
                    "model": model,
                    "modelProvider": "openai",
                    "baseInstructions": prompt.instructions,
                    "developerInstructions": "",
                    "ephemeral": true,
                    "sandbox": "read-only",
                    "approvalPolicy": "never",
                    "config": {"mcp_servers": mcp_servers},
                }),
            )
            .await?;

        let thread = &response["thread"];
        let ephemeral = thread["ephemeral"] == true && thread.get("path") == Some(&Value::Null);
        if prompt.kind == PromptKind::Findings && !ephemeral {
            return Err(AssistantError::CodexFailed);
        }

        Ok(required_text(&thread["id"])?.to_owned())
    }

    async fn require_disabled_mcp_servers(
        &mut self,
        thread_id: &str,
    ) -> Result<(), AssistantError> {
        // Thread startup rereads config. Check the thread's inventory before sending any excerpts.
        let mut cursor = None;
        loop {
            let response = self
                .call(
                    "mcpServerStatus/list",
                    json!({
                        "threadId": thread_id,
                        "detail": "toolsAndAuthOnly",
                        "cursor": cursor,
                    }),
                )
                .await?;
            let servers = response["data"]
                .as_array()
                .ok_or(AssistantError::CodexFailed)?;
            if servers
                .iter()
                .any(|server| server["runtimeStatus"] != "disabled")
            {
                return Err(AssistantError::CodexFailed);
            }

            let Some(next) = response["nextCursor"].as_str() else {
                return Ok(());
            };
            if Some(next) == cursor.as_deref() {
                return Err(AssistantError::CodexFailed);
            }

            cursor = Some(next.to_owned());
        }
    }

    async fn run_turn(
        &mut self,
        thread_id: &str,
        prompt: &AssistantPrompt,
        progress: Option<&AnswerProgress>,
        admit: impl FnOnce() -> Result<Option<File>, AssistantError> + Send,
    ) -> Result<Answer, AssistantError> {
        let effort = match prompt.kind {
            PromptKind::Chat => "medium",
            PromptKind::Findings => "low",
        };
        let params = json!({
            "threadId": thread_id,
            "input": [{"type": "text", "text": prompt.input, "text_elements": []}],
            "effort": effort,
            "outputSchema": answer_schema(),
        });

        // Hold the profile admission guard through the write that dispatches the prompt.
        let guard = admit()?;
        let request_id = self.request("turn/start", params).await?;
        drop(guard);

        let mut early_events = Vec::new();
        let turn_id = loop {
            let message = self.read().await?;
            if message["id"] == request_id {
                break required_text(&result(&message)?["turn"]["id"])?.to_owned();
            }
            if message["params"]["threadId"] == thread_id {
                early_events.push(message);
            }
        };

        // App Server can send notifications before its turn/start acknowledgement.
        let mut reply = TurnReply::default();
        for message in early_events {
            if let Some(answer) = reply.event(&message, thread_id, &turn_id, progress)? {
                return Ok(answer);
            }
        }
        loop {
            let message = self.read().await?;
            if let Some(answer) = reply.event(&message, thread_id, &turn_id, progress)? {
                return Ok(answer);
            }
        }
    }

    async fn call(&mut self, method: &str, params: Value) -> Result<Value, AssistantError> {
        let id = self.request(method, params).await?;
        loop {
            let message = self.read().await?;
            if message["id"] == id {
                return result(&message).cloned();
            }
        }
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<u64, AssistantError> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({"id": id, "method": method, "params": params}))
            .await?;

        Ok(id)
    }

    async fn send(&mut self, message: Value) -> Result<(), AssistantError> {
        let mut line = message.to_string();
        line.push('\n');

        self.input
            .write_all(line.as_bytes())
            .await
            .map_err(|_| AssistantError::CodexFailed)
    }

    async fn read(&mut self) -> Result<Value, AssistantError> {
        let mut line = Vec::new();
        let bytes = (&mut self.output)
            .take(MAX_RPC_LINE_BYTES)
            .read_until(b'\n', &mut line)
            .await
            .map_err(|_| AssistantError::CodexFailed)?;
        if bytes == 0 {
            return Err(AssistantError::CodexFailed);
        }

        self.remaining_bytes = self
            .remaining_bytes
            .checked_sub(bytes)
            .ok_or(AssistantError::InvalidReply)?;
        if !line.ends_with(b"\n") {
            return Err(AssistantError::InvalidReply);
        }

        let message: Value =
            serde_json::from_slice(&line).map_err(|_| AssistantError::InvalidReply)?;
        if message.get("id").is_some() && message.get("method").is_some() {
            // An unexpected server request must never grant tools, permissions, or external auth.
            return Err(AssistantError::CodexFailed);
        }

        Ok(message)
    }
}

#[derive(Default)]
struct TurnReply {
    preview_item: Option<String>,
    preview_bytes: usize,
    completed_text: Option<String>,
}

impl TurnReply {
    fn event(
        &mut self,
        message: &Value,
        thread_id: &str,
        turn_id: &str,
        progress: Option<&AnswerProgress>,
    ) -> Result<Option<Answer>, AssistantError> {
        let params = &message["params"];
        if params["threadId"] != thread_id {
            return Ok(None);
        }

        let method = message["method"].as_str();
        let turn = &params["turn"];
        if method == Some("turn/completed") && turn["id"] == turn_id {
            if turn["status"] != "completed" {
                return Err(codex_turn_error(&turn["error"]["codexErrorInfo"]));
            }

            let text = self
                .completed_text
                .as_ref()
                .ok_or(AssistantError::InvalidReply)?;

            return parse_answer(text.as_bytes()).map(Some);
        }
        if params["turnId"] != turn_id {
            return Ok(None);
        }

        let item = &params["item"];
        match method {
            Some("item/started")
                if item["type"] == "agentMessage" && item["phase"] != "commentary" =>
            {
                self.preview_item = Some(required_text(&item["id"])?.to_owned());
                self.preview_bytes = 0;
                if let Some(progress) = progress {
                    progress.clear();
                }
            }
            Some("item/agentMessage/delta")
                if self
                    .preview_item
                    .as_ref()
                    .is_some_and(|id| params["itemId"] == *id) =>
            {
                let delta = required_text(&params["delta"])?;
                self.preview_bytes += delta.len();
                if self.preview_bytes > MAX_REPLY_BYTES {
                    return Err(AssistantError::InvalidReply);
                }

                if let Some(progress) = progress {
                    progress.push(delta)?;
                }
            }
            Some("item/completed") if is_final_agent_message(item) => {
                let text = required_text(&item["text"])?;
                if text.len() > MAX_REPLY_BYTES {
                    return Err(AssistantError::InvalidReply);
                }

                self.completed_text = Some(text.to_owned());
            }
            _ => {}
        }

        Ok(None)
    }
}

fn codex_turn_error(info: &Value) -> AssistantError {
    // Only use structured error codes. Provider messages can include credentials or request data.
    let stream_errors = [
        "httpConnectionFailed",
        "responseStreamConnectionFailed",
        "responseStreamDisconnected",
        "responseTooManyFailedAttempts",
    ];
    let unauthorized = u64::from(StatusCode::UNAUTHORIZED.as_u16());
    if info == "unauthorized"
        || stream_errors
            .iter()
            .any(|kind| info[kind]["httpStatusCode"].as_u64() == Some(unauthorized))
    {
        return AssistantError::CodexSessionRejected;
    }

    AssistantError::CodexFailed
}

fn is_final_agent_message(item: &Value) -> bool {
    item["type"] == "agentMessage" && (item["phase"] == "final_answer" || item["phase"].is_null())
}

fn result(message: &Value) -> Result<&Value, AssistantError> {
    message.get("result").ok_or(AssistantError::CodexFailed)
}

fn required_text(value: &Value) -> Result<&str, AssistantError> {
    value.as_str().ok_or(AssistantError::InvalidReply)
}
