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

/// Probe a provider with a real authenticated models request. This verifies
/// the endpoint and credential and discovers the available model IDs.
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
    let Some(secret) = secret else {
        return ProviderProbe {
            ok: false,
            status: 0,
            models: Vec::new(),
            error: Some(format!("no credential available from {}", provider.name)),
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
    request = match provider.protocol {
        ProviderProtocol::OpenAI => request.bearer_auth(secret),
        ProviderProtocol::Anthropic => request
            .header("x-api-key", secret)
            .header("anthropic-version", "2023-06-01"),
    };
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

fn status_error(status: u16, body: &str, secret: &str) -> ChatModelError {
    let scrubbed = body.replace(secret, "[redacted]");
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
    let secret = secret.ok_or_else(|| ChatModelError::NoCredential(provider.name.clone()))?;
    match provider.protocol {
        ProviderProtocol::OpenAI => complete_openai(provider, endpoint, secret, system, messages),
        ProviderProtocol::Anthropic => {
            complete_anthropic(provider, endpoint, secret, system, messages)
        }
    }
}

fn complete_openai(
    provider: &ProviderConfig,
    endpoint: &str,
    secret: &str,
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
    let response = client
        .post(join_url(endpoint, "chat/completions"))
        .bearer_auth(secret)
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
    secret: &str,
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
    let response = client
        .post(join_url(endpoint, "v1/messages"))
        .header("x-api-key", secret)
        .header("anthropic-version", "2023-06-01")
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
