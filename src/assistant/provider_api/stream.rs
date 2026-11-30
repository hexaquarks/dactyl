use eventsource_stream::{EventStreamError, Eventsource};
use futures_util::{StreamExt, pin_mut};
use reqwest::{Response, header};
use serde_json::Value;

use crate::assistant::AnswerProgress;
use crate::assistant::answer_progress::MAX_ANSWER_BYTES;
use crate::assistant::provider::{Answer, AssistantError, parse_answer};
use crate::assistant::provider_profile::Provider;

use super::{check_status, network_error};

pub(super) const CONTENT_TYPE: &str = "text/event-stream";
// Native events wrap each token in JSON. Bound the wire separately from the answer.
const MAX_STREAM_BYTES: usize = 8 * 1024 * 1024;

pub(super) async fn read_answer(
    response: Response,
    provider: Provider,
    progress: &AnswerProgress,
) -> Result<Answer, AssistantError> {
    check_status(response.status())?;
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|header| header.to_str().ok())
        .and_then(|header| header.split(';').next());
    if !content_type.is_some_and(|value| value.trim().eq_ignore_ascii_case(CONTENT_TYPE)) {
        return Err(AssistantError::InvalidReply);
    }

    let mut remaining = MAX_STREAM_BYTES;
    let chunks = response.bytes_stream().map(|chunk| {
        let chunk = chunk.map_err(network_error)?;
        remaining = remaining
            .checked_sub(chunk.len())
            .ok_or(AssistantError::InvalidReply)?;

        Ok(chunk)
    });
    let events = chunks.eventsource();
    pin_mut!(events);
    let mut anthropic = AnthropicStream::default();

    while let Some(event) = events.next().await {
        let event = event.map_err(|error| match error {
            EventStreamError::Transport(error) => error,
            _ => AssistantError::InvalidReply,
        })?;
        let value: Value =
            serde_json::from_str(&event.data).map_err(|_| AssistantError::InvalidReply)?;
        let answer = match provider {
            Provider::OpenAi => openai_event(&value, progress)?,
            Provider::Anthropic => anthropic.event(&value, progress)?,
            _ => return Err(AssistantError::ProviderDisconnected),
        };

        if let Some(answer) = answer {
            return Ok(answer);
        }
    }

    Err(AssistantError::InvalidReply)
}

fn openai_event(
    event: &Value,
    progress: &AnswerProgress,
) -> Result<Option<Answer>, AssistantError> {
    match event["type"].as_str() {
        Some("response.output_text.delta") => progress.push(required_text(&event["delta"])?)?,
        Some("response.completed") => return parse_openai_answer(&event["response"]).map(Some),
        Some("response.incomplete" | "response.refusal.delta" | "response.refusal.done") => {
            return Err(AssistantError::InvalidReply);
        }
        Some("response.failed") => return Err(stream_error(&event["response"]["error"])),
        Some("error") => return Err(stream_error(event)),
        _ => {}
    }

    Ok(None)
}

fn parse_openai_answer(response: &Value) -> Result<Answer, AssistantError> {
    if response["status"] != "completed" {
        return Err(AssistantError::InvalidReply);
    }

    let output = response["output"]
        .as_array()
        .ok_or(AssistantError::InvalidReply)?;
    let blocks = output
        .iter()
        .filter(|item| item["type"] == "message")
        .filter_map(|item| item["content"].as_array())
        .flatten();

    let mut text = String::new();
    for block in blocks {
        match block["type"].as_str() {
            Some("refusal") => return Err(AssistantError::InvalidReply),
            Some("output_text") => append_text(&mut text, required_text(&block["text"])?)?,
            _ => {}
        }
    }

    parse_answer(text.as_bytes())
}

#[derive(Default)]
struct AnthropicStream {
    text: String,
    text_block: Option<u64>,
    ended: bool,
}

impl AnthropicStream {
    fn event(
        &mut self,
        event: &Value,
        progress: &AnswerProgress,
    ) -> Result<Option<Answer>, AssistantError> {
        match event["type"].as_str() {
            Some("content_block_start") if event["content_block"]["type"] == "text" => {
                if self.text_block.is_some() || self.ended {
                    return Err(AssistantError::InvalidReply);
                }

                self.text_block = Some(block_index(event)?);
                self.append(required_text(&event["content_block"]["text"])?, progress)?;
            }
            Some("content_block_delta") if event["delta"]["type"] == "text_delta" => {
                if self.text_block != Some(block_index(event)?) || self.ended {
                    return Err(AssistantError::InvalidReply);
                }

                self.append(required_text(&event["delta"]["text"])?, progress)?;
            }
            Some("content_block_stop") if self.text_block == Some(block_index(event)?) => {
                self.text_block = None;
            }
            Some("message_delta") if !event["delta"]["stop_reason"].is_null() => {
                if self.text_block.is_some() || event["delta"]["stop_reason"] != "end_turn" {
                    return Err(AssistantError::InvalidReply);
                }

                self.ended = true;
            }
            Some("message_stop") if self.ended => {
                return parse_answer(self.text.as_bytes()).map(Some);
            }
            Some("message_stop") => return Err(AssistantError::InvalidReply),
            Some("error") => return Err(stream_error(&event["error"])),
            _ => {}
        }

        Ok(None)
    }

    fn append(&mut self, delta: &str, progress: &AnswerProgress) -> Result<(), AssistantError> {
        append_text(&mut self.text, delta)?;
        progress.push(delta)
    }
}

fn block_index(event: &Value) -> Result<u64, AssistantError> {
    event["index"].as_u64().ok_or(AssistantError::InvalidReply)
}

fn required_text(value: &Value) -> Result<&str, AssistantError> {
    value.as_str().ok_or(AssistantError::InvalidReply)
}

fn append_text(text: &mut String, addition: &str) -> Result<(), AssistantError> {
    if text.len() + addition.len() > MAX_ANSWER_BYTES {
        return Err(AssistantError::InvalidReply);
    }

    text.push_str(addition);
    Ok(())
}

fn stream_error(error: &Value) -> AssistantError {
    match error["code"].as_str().or_else(|| error["type"].as_str()) {
        Some("invalid_api_key" | "authentication_error" | "permission_error") => {
            AssistantError::ProviderCredentials
        }
        Some(
            "rate_limit_exceeded" | "insufficient_quota" | "rate_limit_error" | "overloaded_error",
        ) => AssistantError::ProviderQuota,
        Some("model_not_found" | "not_found_error" | "invalid_request_error") => {
            AssistantError::ProviderModel
        }
        _ => AssistantError::ProviderNetwork,
    }
}
