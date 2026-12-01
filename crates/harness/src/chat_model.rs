//! Real HTTP inference for orchestrator chat.
//!
//! One synchronous completion per call. No credential is logged, traced or
//! returned; only the model text and the observed token/latency sample leave
//! this module. Unsupported wire protocols and HTTP failures are reported
//! honestly instead of fabricating an answer.

use crate::provider_config::{ProviderConfig, ProviderProtocol};
use crate::traces::TraceStore;
use crate::usage::UsageSample;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Instant;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatModelError {
    MissingEndpoint,
    NoCredential(String),
    Http(String),
    Decode(String),
}

impl std::fmt::Display for ChatModelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingEndpoint => write!(f, "provider has no endpoint"),
            Self::NoCredential(source) => write!(f, "no credential available from {source}"),
            Self::Http(msg) => write!(f, "model request failed: {msg}"),
            Self::Decode(msg) => write!(f, "model response could not be read: {msg}"),
        }
    }
}
impl std::error::Error for ChatModelError {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

impl ChatMessage {
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: "user".into(),
            content: content.into(),
        }
    }
    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: "assistant".into(),
            content: content.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Completion {
    pub text: String,
    pub sample: UsageSample,
}

fn join_url(base: &str, path: &str) -> String {
    format!(
        "{}/{}",
        base.trim_end_matches('/'),
        path.trim_start_matches('/')
    )
}

/// Result of a live provider probe. Never contains a credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderProbe {
    pub ok: bool,
    pub status: u16,
    pub models: Vec<String>,
    pub error: Option<String>,
}

/// Models endpoint relative to a provider base URL. Bases that already carry
/// a `/v1` segment use `/models`; bare hosts use `/v1/models`.
fn models_path(endpoint: &str) -> &'static str {
    let base = endpoint.trim_end_matches('/');
    if base.rsplit('/').next() == Some("v1") || base.contains("/v1/") {
        "models"
    } else {
        "v1/models"
    }
}

/// Probe a provider with a real models request. Local and unauthenticated
/// engines need no credential; if one is configured, it is sent in the
/// protocol's header. This verifies the endpoint and discovers model IDs.
pub fn probe(provider: &ProviderConfig, secret: Option<&str>) -> ProviderProbe {
    let Some(endpoint) = provider
        .endpoint
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    else {
        return ProviderProbe {
            ok: false,
            status: 0,
            models: Vec::new(),
            error: Some("provider has no endpoint".to_string()),
        };
    };
    let client = match reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
    {
        Ok(client) => client,
        Err(err) => {
            return ProviderProbe {
                ok: false,
                status: 0,
                models: Vec::new(),
                error: Some(err.to_string()),
            }
        }
    };
    let mut request = client.get(join_url(endpoint, models_path(endpoint)));
    if provider.protocol == ProviderProtocol::Anthropic {
        request = request.header("anthropic-version", "2023-06-01");
    }
    if let Some(secret) = secret {
        request = match provider.protocol {
            ProviderProtocol::OpenAI => request.bearer_auth(secret),
            ProviderProtocol::Anthropic => request.header("x-api-key", secret),
            ProviderProtocol::Gemini => request.header("x-goog-api-key", secret),
        };
    }
    let response = match request.send() {
        Ok(response) => response,
        Err(err) => {
            return ProviderProbe {
                ok: false,
                status: 0,
                models: Vec::new(),
                error: Some(TraceStore::redact(&err.to_string())),
            }
        }
    };
    let status = response.status().as_u16();
    let raw = match response.text() {
        Ok(raw) => raw,
        Err(err) => {
            return ProviderProbe {
                ok: false,
                status,
                models: Vec::new(),
                error: Some(err.to_string()),
            }
        }
    };
    if status < 200 || status >= 300 {
        return ProviderProbe {
            ok: false,
            status,
            models: Vec::new(),
            error: Some(status_error(status, &raw, secret).to_string()),
        };
    }
    let parsed: Value = match serde_json::from_str(&raw) {
        Ok(parsed) => parsed,
        Err(err) => {
            return ProviderProbe {
                ok: false,
                status,
                models: Vec::new(),
                error: Some(format!("models response could not be read: {err}")),
            }
        }
    };
    let models = parsed["data"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter_map(|row| row["id"].as_str().map(str::to_string))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    ProviderProbe {
        ok: true,
        status,
        models,
        error: None,
    }
}

fn status_error(status: u16, body: &str, secret: Option<&str>) -> ChatModelError {
    let scrubbed = match secret {
        Some(secret) => body.replace(secret, "[redacted]"),
        None => body.to_string(),
    };
    ChatModelError::Http(format!("HTTP {status}: {}", TraceStore::redact(&scrubbed)))
}

/// Send one completion request to the provider. `secret` is resolved by the
/// controller and is never persisted here.
pub fn complete(
    provider: &ProviderConfig,
    secret: Option<&str>,
    system: &str,
    messages: &[ChatMessage],
) -> Result<Completion, ChatModelError> {
    let endpoint = provider
        .endpoint
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .ok_or(ChatModelError::MissingEndpoint)?;
    // Local and unauthenticated providers need no credential. When one is
    // configured but missing, the endpoint decides: a real 401 is more honest
    // than a locally invented "no credential" failure.
    match provider.protocol {
        ProviderProtocol::OpenAI => complete_openai(provider, endpoint, secret, system, messages),
        ProviderProtocol::Anthropic => {
            complete_anthropic(provider, endpoint, secret, system, messages)
        }
        // Gemini's generateContent is served by the capability tools and the
        // provider's own endpoint; chat completes through the [OI] shape only
        // for Antigravity-compatible hosts. Report honestly otherwise.
        ProviderProtocol::Gemini => {
            complete_gemini_chat(provider, endpoint, secret.unwrap_or(""), system, messages)
        }
    }
}

fn complete_openai(
    provider: &ProviderConfig,
    endpoint: &str,
    secret: Option<&str>,
    system: &str,
    messages: &[ChatMessage],
) -> Result<Completion, ChatModelError> {
    let mut all = Vec::with_capacity(messages.len() + 1);
    all.push(json!({ "role": "system", "content": system }));
    for message in messages {
        all.push(json!({ "role": message.role, "content": message.content }));
    }
    let body = json!({
        "model": provider.model,
        "messages": all,
        "max_tokens": 2048,
        "stream": false,
    });
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .map_err(|err| ChatModelError::Http(err.to_string()))?;
    let started = Instant::now();
    let mut request = client.post(join_url(endpoint, "chat/completions"));
    if let Some(secret) = secret {
        request = request.bearer_auth(secret);
    }
    let response = request
        .json(&body)
        .send()
        .map_err(|err| ChatModelError::Http(err.to_string()))?;
    let status = response.status().as_u16();
    let raw = response
        .text()
        .map_err(|err| ChatModelError::Decode(err.to_string()))?;
    // Floor at 1 ms so a fast local reply still yields a finite tokens/sec
    // value instead of `unknown` from a zero divisor.
    let latency_ms = (started.elapsed().as_millis() as u64).max(1);
    if status < 200 || status >= 300 {
        return Err(status_error(status, &raw, secret));
    }
    let parsed: Value =
        serde_json::from_str(&raw).map_err(|err| ChatModelError::Decode(err.to_string()))?;
    let text = parsed["choices"][0]["message"]["content"]
        .as_str()
        .unwrap_or("")
        .to_string();
    let input = parsed["usage"]["prompt_tokens"].as_u64().unwrap_or(0);
    let output = parsed["usage"]["completion_tokens"].as_u64().unwrap_or(0);
    let cache = parsed["usage"]["prompt_tokens_details"]["cached_tokens"]
        .as_u64()
        .unwrap_or(0);
    Ok(Completion {
        text,
        sample: UsageSample {
            input_tokens: input,
            output_tokens: output,
            cache_read_tokens: cache,
            latency_ms,
            ..UsageSample::default()
        },
    })
}

fn complete_anthropic(
    provider: &ProviderConfig,
    endpoint: &str,
    secret: Option<&str>,
    system: &str,
    messages: &[ChatMessage],
) -> Result<Completion, ChatModelError> {
    let all: Vec<Value> = messages
        .iter()
        .map(|message| json!({ "role": message.role, "content": message.content }))
        .collect();
    let body = json!({
        "model": provider.model,
        "system": system,
        "messages": all,
        "max_tokens": 2048,
        "stream": false,
    });
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .map_err(|err| ChatModelError::Http(err.to_string()))?;
    let started = Instant::now();
    let mut request = client
        .post(join_url(endpoint, "v1/messages"))
        .header("anthropic-version", "2023-06-01");
    if let Some(secret) = secret {
        request = request.header("x-api-key", secret);
    }
    let response = request
        .json(&body)
        .send()
        .map_err(|err| ChatModelError::Http(err.to_string()))?;
    let status = response.status().as_u16();
    let raw = response
        .text()
        .map_err(|err| ChatModelError::Decode(err.to_string()))?;
    // Floor at 1 ms so a fast local reply still yields a finite tokens/sec
    // value instead of `unknown` from a zero divisor.
    let latency_ms = (started.elapsed().as_millis() as u64).max(1);
    if status < 200 || status >= 300 {
        return Err(status_error(status, &raw, secret));
    }
    let parsed: Value =
        serde_json::from_str(&raw).map_err(|err| ChatModelError::Decode(err.to_string()))?;
    let text = parsed["content"]
        .as_array()
        .and_then(|blocks| {
            blocks
                .iter()
                .find(|block| block["type"] == "text")
                .and_then(|block| block["text"].as_str())
        })
        .unwrap_or("")
        .to_string();
    let input = parsed["usage"]["input_tokens"].as_u64().unwrap_or(0);
    let output = parsed["usage"]["output_tokens"].as_u64().unwrap_or(0);
    let cache = parsed["usage"]["cache_read_input_tokens"]
        .as_u64()
        .unwrap_or(0);
    Ok(Completion {
        text,
        sample: UsageSample {
            input_tokens: input,
            output_tokens: output,
            cache_read_tokens: cache,
            latency_ms,
            ..UsageSample::default()
        },
    })
}

/// Gemini generateContent chat. Minimal text-only completion; grounded
/// search and image generation live in provider_capabilities.rs.
fn complete_gemini_chat(
    provider: &ProviderConfig,
    endpoint: &str,
    secret: &str,
    system: &str,
    messages: &[ChatMessage],
) -> Result<Completion, ChatModelError> {
    let model = if provider.model.trim().is_empty() {
        "gemini-2.5-flash"
    } else {
        &provider.model
    };
    let mut contents: Vec<Value> = Vec::new();
    for message in messages {
        contents.push(json!({
            "role": if message.role == "assistant" { "model" } else { "user" },
            "parts": [{"text": message.content}],
        }));
    }
    let body = json!({
        "contents": contents,
        "systemInstruction": {"parts": [{"text": system}]},
        "generationConfig": {"maxOutputTokens": 2048},
    });
    let url = format!("{endpoint}/v1beta/models/{model}:generateContent");
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .map_err(|err| ChatModelError::Http(err.to_string()))?;
    let started = Instant::now();
    let response = client
        .post(url)
        .header("x-goog-api-key", secret)
        .json(&body)
        .send()
        .map_err(|err| ChatModelError::Http(err.to_string()))?;
    let status = response.status().as_u16();
    let raw = response
        .text()
        .map_err(|err| ChatModelError::Decode(err.to_string()))?;
    let latency_ms = (started.elapsed().as_millis() as u64).max(1);
    if status < 200 || status >= 300 {
        return Err(status_error(status, &raw, Some(secret)));
    }
    let parsed: Value =
        serde_json::from_str(&raw).map_err(|err| ChatModelError::Decode(err.to_string()))?;
    let text = parsed["candidates"][0]["content"]["parts"]
        .as_array()
        .and_then(|parts| {
            parts
                .iter()
                .filter_map(|part| part["text"].as_str())
                .collect::<Vec<_>>()
                .first()
                .cloned()
        })
        .unwrap_or_default()
        .to_string();
    let input = parsed["usageMetadata"]["promptTokenCount"]
        .as_u64()
        .unwrap_or(0);
    let output = parsed["usageMetadata"]["candidatesTokenCount"]
        .as_u64()
        .unwrap_or(0);
    Ok(Completion {
        text,
        sample: UsageSample {
            input_tokens: input,
            output_tokens: output,
            latency_ms,
            ..UsageSample::default()
        },
    })
}
