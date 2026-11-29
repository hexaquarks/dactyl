use std::fs::File;
use std::future::poll_fn;
use std::pin::pin;
use std::time::Duration;

use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};
use reqwest::{Client, RequestBuilder, Response, StatusCode};
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use zeroize::Zeroizing;

use super::prompt::AssistantPrompt;
use super::provider::{Answer, AssistantError, DEFAULT_CODEX_MODEL, answer_schema, parse_answer};
use super::provider_profile::{Profile, Provider};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(75);
const CATALOG_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_CATALOG_BYTES: usize = 1024 * 1024;
const MAX_ANSWER_BYTES: usize = 1024 * 1024;
const MAX_CATALOG_PAGES: usize = 100;
const ANTHROPIC_PAGE_SIZE: &str = "1000";
const ANTHROPIC_VERSION: &str = "2023-06-01";
const MAX_OUTPUT_TOKENS: u32 = 16_384;
const OPENAI_MODELS: &[&str] = &[
    "gpt-6.1-sol",
    "gpt-6-astra",
    "gpt-6-luna",
    "gpt-6-sol",
    "gpt-5.6-sol",
    "gpt-5.6-terra",
    "gpt-5.6-luna",
];
const ANTHROPIC_MODELS: &[&str] = &[
    "claude-fable-5-1",
    "claude-opus-5-5",
    "claude-sonnet-5-5",
    "claude-haiku-5-5",
];

#[derive(Clone)]
pub(super) struct ApiProviders {
    openai: String,
    anthropic: String,
}

impl Default for ApiProviders {
    fn default() -> Self {
        Self {
            openai: "https://api.openai.com/v1".into(),
            anthropic: "https://api.anthropic.com/v1".into(),
        }
    }
}

pub(super) fn codex_models() -> Vec<String> {
    std::iter::once(DEFAULT_CODEX_MODEL)
        .chain(OPENAI_MODELS.iter().copied())
        .map(str::to_owned)
        .collect()
}

impl ApiProviders {
    #[cfg(test)]
    pub(super) fn for_fixture(base: String) -> Self {
        Self {
            openai: base.clone(),
            anthropic: base,
        }
    }

    fn base_url(&self, provider: Provider) -> Result<&str, AssistantError> {
        match provider {
            Provider::OpenAi => Ok(&self.openai),
            Provider::Anthropic => Ok(&self.anthropic),
            _ => Err(AssistantError::ProviderDisconnected),
        }
    }

    pub(super) async fn models(
        &self,
        provider: Provider,
        key: &SecretString,
        admit_request: impl Fn() -> Result<Option<File>, AssistantError>,
    ) -> Result<Vec<String>, AssistantError> {
        let base = self.base_url(provider)?;
        let client = client(CATALOG_TIMEOUT)?;
        let headers = headers(provider, key)?;
        let curated = if provider == Provider::OpenAi {
            OPENAI_MODELS
        } else {
            ANTHROPIC_MODELS
        };
        let endpoint = format!("{base}/models");

        tokio::time::timeout(CATALOG_TIMEOUT, async {
            let ids = fetch_models(client, provider, &endpoint, headers, admit_request).await?;
            let models: Vec<String> = curated
                .iter()
                .filter(|model| ids.iter().any(|id| id == **model))
                .map(|model| (*model).into())
                .collect();
            if models.is_empty() {
                return Err(AssistantError::NoProviderModels);
            }

            Ok(models)
        })
        .await
        .map_err(|_| AssistantError::ProviderTimeout)?
    }

    pub(super) async fn answer(
        &self,
        profile: &Profile,
        key: &SecretString,
        prompt: &AssistantPrompt,
        admit_request: impl FnOnce() -> Result<Option<File>, AssistantError>,
    ) -> Result<Answer, AssistantError> {
        let base = self.base_url(profile.provider)?;
        let (path, payload) = match profile.provider {
            Provider::OpenAi => ("responses", openai_request(profile, prompt)),
            Provider::Anthropic => ("messages", anthropic_request(profile, prompt)),
            _ => return Err(AssistantError::ProviderDisconnected),
        };

        let request = client(REQUEST_TIMEOUT)?
            .post(format!("{base}/{path}"))
            .headers(headers(profile.provider, key)?)
            .json(&payload);
        let response = send_request(request, admit_request).await?;

        let mut remaining = MAX_ANSWER_BYTES;
        let response = read_json(response, &mut remaining).await?;

        parse_response(profile.provider, &response)
    }
}

async fn send_request(
    request: RequestBuilder,
    admit_request: impl FnOnce() -> Result<Option<File>, AssistantError>,
) -> Result<Response, AssistantError> {
    let mut profile_lock = admit_request()?;
    let mut response = pin!(request.send());

    poll_fn(|context| {
        // Reqwest begins I/O when first polled. Release the lock before waiting for it.
        let result = response.as_mut().poll(context);
        drop(profile_lock.take());
        result
    })
    .await
    .map_err(network_error)
}

async fn fetch_models(
    client: Client,
    provider: Provider,
    endpoint: &str,
    headers: HeaderMap,
    admit_request: impl Fn() -> Result<Option<File>, AssistantError>,
) -> Result<Vec<String>, AssistantError> {
    let mut ids = Vec::new();
    let mut cursor = String::new();
    let mut remaining = MAX_CATALOG_BYTES;

    for _ in 0..MAX_CATALOG_PAGES {
        let mut request = client.get(endpoint).headers(headers.clone());
        if provider == Provider::Anthropic {
            request = request.query(&[("limit", ANTHROPIC_PAGE_SIZE)]);
            if !cursor.is_empty() {
                request = request.query(&[("after_id", cursor.as_str())]);
            }
        }

        let response = send_request(request, &admit_request).await?;
        let page = read_json(response, &mut remaining).await?;
        let data = page["data"]
            .as_array()
            .ok_or(AssistantError::InvalidReply)?;
        ids.extend(
            data.iter()
                .filter_map(|entry| entry["id"].as_str().map(str::to_owned)),
        );

        if provider != Provider::Anthropic || page["has_more"] != true {
            return Ok(ids);
        }
        cursor = page["last_id"]
            .as_str()
            .filter(|id| !id.is_empty() && *id != cursor)
            .ok_or(AssistantError::InvalidReply)?
            .to_owned();
    }

    Err(AssistantError::InvalidReply)
}

fn openai_request(profile: &Profile, prompt: &AssistantPrompt) -> Value {
    json!({
        "model": profile.model,
        "instructions": prompt.instructions,
        "input": prompt.input,
        "store": false,
        "max_output_tokens": MAX_OUTPUT_TOKENS,
        "reasoning": {"effort": "low"},
        "text": {
            "format": {
                "type": "json_schema",
                "name": "paper_answer",
                "strict": true,
                "schema": answer_schema()
            }
        },
    })
}

fn anthropic_request(profile: &Profile, prompt: &AssistantPrompt) -> Value {
    let instructions = format!(
        "{}\n\nReturn only a JSON object matching this schema: {}",
        prompt.instructions,
        answer_schema()
    );

    json!({
        "model": profile.model,
        "system": instructions,
        "max_tokens": MAX_OUTPUT_TOKENS,
        "messages": [{"role": "user", "content": prompt.input}],
    })
}

fn parse_response(provider: Provider, response: &Value) -> Result<Answer, AssistantError> {
    let (blocks, text_type): (Vec<&Value>, &str) = match provider {
        Provider::OpenAi if response["status"] == "completed" => {
            let output = response["output"]
                .as_array()
                .ok_or(AssistantError::InvalidReply)?;
            let blocks = output
                .iter()
                .filter(|item| item["type"] == "message")
                .filter_map(|item| item["content"].as_array())
                .flatten()
                .collect();
            (blocks, "output_text")
        }
        Provider::Anthropic if response["stop_reason"] == "end_turn" => {
            let content = response["content"]
                .as_array()
                .ok_or(AssistantError::InvalidReply)?;
            (content.iter().collect(), "text")
        }
        _ => return Err(AssistantError::InvalidReply),
    };

    let mut text = String::new();
    for block in blocks {
        if block["type"] == "refusal" {
            return Err(AssistantError::InvalidReply);
        }
        if block["type"] == text_type {
            text.push_str(block["text"].as_str().ok_or(AssistantError::InvalidReply)?);
        }
    }

    parse_answer(text.as_bytes())
}

fn client(timeout: Duration) -> Result<Client, AssistantError> {
    Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| AssistantError::ProviderNetwork)
}

fn headers(provider: Provider, key: &SecretString) -> Result<HeaderMap, AssistantError> {
    let mut headers = HeaderMap::new();
    let (name, value) = match provider {
        Provider::OpenAi => (AUTHORIZATION, format!("Bearer {}", key.expose_secret())),
        Provider::Anthropic => (
            reqwest::header::HeaderName::from_static("x-api-key"),
            key.expose_secret().to_owned(),
        ),
        _ => return Err(AssistantError::ProviderDisconnected),
    };
    let value = Zeroizing::new(value);
    let mut header =
        HeaderValue::from_str(&value).map_err(|_| AssistantError::ProviderCredentials)?;
    header.set_sensitive(true);
    headers.insert(name, header);

    if provider == Provider::Anthropic {
        headers.insert(
            "anthropic-version",
            HeaderValue::from_static(ANTHROPIC_VERSION),
        );
    }

    Ok(headers)
}

async fn read_json(mut response: Response, remaining: &mut usize) -> Result<Value, AssistantError> {
    match response.status() {
        status if status.is_success() => {}
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
            return Err(AssistantError::ProviderCredentials);
        }
        StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND => {
            return Err(AssistantError::ProviderModel);
        }
        StatusCode::TOO_MANY_REQUESTS => return Err(AssistantError::ProviderQuota),
        _ => return Err(AssistantError::ProviderNetwork),
    }

    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(network_error)? {
        *remaining = remaining
            .checked_sub(chunk.len())
            .ok_or(AssistantError::InvalidReply)?;
        bytes.extend_from_slice(&chunk);
    }

    serde_json::from_slice(&bytes).map_err(|_| AssistantError::InvalidReply)
}

fn network_error(error: reqwest::Error) -> AssistantError {
    if error.is_timeout() {
        AssistantError::ProviderTimeout
    } else {
        AssistantError::ProviderNetwork
    }
}
