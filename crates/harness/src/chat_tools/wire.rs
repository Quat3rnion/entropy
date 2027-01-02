//! Request details that differ per provider: the output limit, prompt-cache
//! marks, the note of one request, stop reasons and credential redaction.

use crate::agent::StopKind;
use crate::provider_config::{host_is, ProviderConfig, ProviderProtocol};
use crate::provider_oauth::{inference as oauth, Vendor};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// What one adapter keeps between the requests of a run.
#[derive(Clone, Default)]
pub(crate) struct Wire {
    /// The provider refused the current request form: use the earlier one.
    pub plain: bool,
    /// The last message of this request is a note for this request only.
    pub note: bool,
    /// Stable cache key of the chat or card session.
    pub session: Option<String>,
    /// Codex sticky routing, for the requests of one turn.
    pub turn_state: Option<String>,
    /// The field that the provider refused in this request.
    pub refused: Option<String>,
    /// The adapter sends one request only: no cache marks.
    pub one_shot: bool,
    /// Known output limit of the model.
    pub output_limit: Option<u64>,
    /// The output limit was raised after a reply that reached it.
    pub raised: bool,
    /// Estimated size of the prompt of a raised request.
    pub prompt: u64,
    /// Omit `stream_options` for OpenAI-compatible servers that reject it.
    pub no_stream_options: bool,
    /// Coalesce adjacent same-role text messages for strict local Jinja templates.
    pub merge_roles: bool,
    /// The provider refused replayed items for this target.
    pub replay_refused: bool,
}

impl Wire {
    /// Whether the request states an output limit that can rise.
    pub fn sends_limit(&self, provider: &ProviderConfig) -> bool {
        !self.plain && oauth::vendor(provider) != Some(Vendor::Codex)
    }

    pub fn budget(&self, provider: &ProviderConfig) -> u64 {
        let window = provider.context_window(&provider.model);
        // Without a limit in the request, keep the smaller reserve.
        if !self.sends_limit(provider) {
            return crate::agent::reply_budget(window);
        }
        let large = matches!(
            oauth::vendor(provider),
            Some(Vendor::Claude | Vendor::Vertex | Vendor::Gemini | Vendor::Antigravity)
        ) || provider.endpoint.as_deref().is_some_and(|endpoint| {
            host_is(endpoint, "anthropic.com") || host_is(endpoint, "googleapis.com")
        });
        // Leave three quarters of the window for history, tools and
        // instructions. Without a window, assume a small local model.
        let base = match window {
            // A small window keeps its room for history and tools.
            Some(window) if window <= 32_768 => crate::agent::reply_budget(Some(window)),
            Some(window) => (window / 4).min(65_536),
            None if large || self.output_limit.is_some() => 16_384,
            None => 4096,
        };
        let budget = if self.raised {
            (base * 2)
                .min(window.map_or(u64::MAX, |window| {
                    (window / 2).min(window.saturating_sub(self.prompt))
                }))
                .max(base)
        } else {
            base
        };
        self.output_limit
            .map_or(budget, |limit| budget.min(limit.max(1)))
    }
}

/// A UUID-shaped key that does not show the local identifier.
pub(crate) fn session_key(scope: &str, id: &str) -> String {
    let digest = Sha256::digest(format!("entropy\n{scope}\n{id}").as_bytes());
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest[..16]);
    uuid::Builder::from_random_bytes(bytes)
        .into_uuid()
        .to_string()
}

/// Tool arguments as an object, which most protocols require.
pub(crate) fn object_arguments(arguments: &Value) -> Value {
    match arguments {
        Value::Object(_) => arguments.clone(),
        Value::Null => json!({}),
        other => json!({ "_raw": other.to_string() }),
    }
}

/// Whether a tool result reports a failure.
pub(crate) fn failed_result(output: &str) -> bool {
    output.starts_with("error: ")
}

// ------------------------------------------------------------- Anthropic --

/// Mark the end of the latest two user turns (the stable history and the end
/// that the request before marked), and the previous message of the operator:
/// the next turn reads the history up to there. `operators` holds the message
/// and block where each message of the operator ends.
pub(crate) fn mark_history(messages: &mut [Value], operators: &[(usize, usize)]) {
    let mark = |messages: &mut [Value], at: usize, end: Option<usize>| {
        let Some(content) = messages[at]["content"].as_array_mut() else {
            return;
        };
        // Context blocks after the message of the operator are not in a saved
        // history: the mark goes before them.
        let end = end
            .filter(|end| content[*end..].iter().all(|block| block["type"] == "text"))
            .unwrap_or(content.len());
        if let Some(block) = content.get_mut(end.saturating_sub(1)) {
            block["cache_control"] = json!({"type": "ephemeral"});
        }
    };
    if let Some(&(at, end)) = operators.iter().rev().nth(1) {
        mark(messages, at, Some(end));
    }
    let users: Vec<usize> = (0..messages.len())
        .filter(|at| messages[*at]["role"] == "user")
        .collect();
    for at in users.into_iter().rev().take(2) {
        let end = operators
            .iter()
            .find(|turn| turn.0 == at)
            .map(|turn| turn.1);
        mark(messages, at, end);
    }
}

/// Whether the reply stopped at a limit, and why it stopped otherwise.
pub(crate) fn anthropic_stop(reason: Option<&str>) -> (bool, StopKind) {
    let stop = match reason {
        Some("max_tokens") => return (true, StopKind::Truncated),
        Some("model_context_window_exceeded") => return (false, StopKind::ContextExceeded),
        Some("server_timeout") => return (false, StopKind::ServerTimeout),
        None | Some("end_turn" | "stop_sequence" | "tool_use") => StopKind::Final,
        Some("pause_turn") => StopKind::Commentary,
        Some("refusal") => StopKind::Refused,
        Some(_) => StopKind::Unknown,
    };
    (false, stop)
}

// ---------------------------------------------------------------- Gemini --

pub(crate) fn gemini_stop(response: &Value) -> (bool, StopKind) {
    let stop = match response["candidates"][0]["finishReason"].as_str() {
        Some("MAX_TOKENS" | "CONTINUATION") => return (true, StopKind::Truncated),
        None if response["promptFeedback"]["blockReason"].is_string() => StopKind::Refused,
        None | Some("STOP" | "FINISH_REASON_UNSPECIFIED") => StopKind::Final,
        Some(
            "SAFETY"
            | "RECITATION"
            | "LANGUAGE"
            | "BLOCKLIST"
            | "PROHIBITED_CONTENT"
            | "SPII"
            | "IMAGE_SAFETY"
            | "IMAGE_PROHIBITED_CONTENT"
            | "IMAGE_RECITATION"
            | "ESCALATION"
            | "PUP_LIMITED_DISABLED",
        ) => StopKind::Refused,
        // The call was not usable: ask again, a limited number of times.
        Some(
            "MALFORMED_FUNCTION_CALL"
            | "UNEXPECTED_TOOL_CALL"
            | "MALFORMED_RESPONSE"
            | "TOO_MANY_TOOL_CALLS",
        ) => StopKind::Empty,
        Some(_) => StopKind::Unknown,
    };
    (false, stop)
}

// ------------------------------------------------------ Chat completions --

/// Reasoning and answer text of a message content: a string, or an array of
/// typed parts.
pub(crate) fn content_parts(content: &Value) -> (String, String) {
    if let Some(text) = content.as_str() {
        return (String::new(), text.to_owned());
    }
    let (mut thinking, mut text) = (String::new(), String::new());
    for part in content.as_array().into_iter().flatten() {
        match part["type"].as_str() {
            Some("thinking") => {
                for inner in part["thinking"].as_array().into_iter().flatten() {
                    thinking.push_str(inner["text"].as_str().unwrap_or_default());
                }
            }
            Some("text") => text.push_str(part["text"].as_str().unwrap_or_default()),
            _ => {}
        }
    }
    (thinking, text)
}

/// OpenRouter passes explicit cache marks to these model families.
pub(crate) fn takes_cache_marks(endpoint: &str, model: &str) -> bool {
    host_is(endpoint, "openrouter.ai")
        && ["anthropic/", "qwen/", "alibaba/"]
            .iter()
            .any(|family| model.trim_start_matches('~').starts_with(family))
}

/// Mark the system message and the latest two stable user or tool messages.
pub(crate) fn mark_chat(messages: &mut [Value], note: bool) {
    let stable = messages.len().saturating_sub(usize::from(note));
    let (history, _) = messages.split_at_mut(stable);
    let mark = |message: &mut Value| {
        let text = message["content"].take();
        message["content"] = match text {
            Value::String(text) => json!([{"type": "text", "text": text,
                "cache_control": {"type": "ephemeral"}}]),
            Value::Array(mut parts) => {
                if let Some(part) = parts.iter_mut().rfind(|part| part["type"] == "text") {
                    part["cache_control"] = json!({"type": "ephemeral"});
                }
                Value::Array(parts)
            }
            other => other,
        };
    };
    if let Some(system) = history.first_mut().filter(|m| m["role"] == "system") {
        mark(system);
    }
    history
        .iter_mut()
        .rev()
        .filter(|message| matches!(message["role"].as_str(), Some("user" | "tool")))
        .take(2)
        .for_each(mark);
}

/// Whether an API-key provider takes the Responses API: OpenAI and Azure on
/// their standard paths. A custom path keeps chat completions.
pub(crate) fn takes_responses(provider: &ProviderConfig, endpoint: &str) -> bool {
    if provider.protocol != ProviderProtocol::OpenAI || provider.auth.oauth_preset().is_some() {
        return false;
    }
    let Ok(url) = url::Url::parse(endpoint) else {
        return false;
    };
    let path = url.path().trim_end_matches('/');
    let azure = [
        "openai.azure.com",
        "services.ai.azure.com",
        "cognitiveservices.azure.com",
    ]
    .iter()
    .any(|domain| host_is(endpoint, domain));
    url.host_str() == Some("api.openai.com") && path == "/v1" || azure && path == "/openai/v1"
}

// ------------------------------------------------------------- Redaction --

/// Removes a credential from streamed text. It holds back only an end that
/// can be the start of the credential.
pub(crate) struct Redactor<'a> {
    secret: &'a str,
    held: String,
}

impl<'a> Redactor<'a> {
    pub fn new(secret: &'a str) -> Self {
        Self {
            secret,
            held: String::new(),
        }
    }

    pub fn push(&mut self, text: &str) -> String {
        self.held.push_str(text);
        self.held = self.held.replace(self.secret, "[redacted]");
        let from = self.held.len().saturating_sub(self.secret.len() - 1);
        let keep = (from..self.held.len())
            .filter(|at| self.held.is_char_boundary(*at))
            .find(|at| self.secret.starts_with(&self.held[*at..]))
            .unwrap_or(self.held.len());
        let rest = self.held.split_off(keep);
        std::mem::replace(&mut self.held, rest)
    }

    /// The end of the stream: the held text is not the credential.
    pub fn finish(&mut self) -> String {
        std::mem::take(&mut self.held)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider_config::{AuthSource, ProviderKind, ProviderStore};

    fn provider(endpoint: &str) -> ProviderConfig {
        ProviderStore::open_in_memory()
            .unwrap()
            .create(
                "fixture",
                ProviderKind::Hosted,
                "m",
                Some(endpoint),
                AuthSource::None,
            )
            .unwrap()
    }

    #[test]
    fn only_standard_openai_and_azure_paths_take_responses() {
        for (endpoint, expected) in [
            ("https://api.openai.com/v1", true),
            ("https://api.openai.com/v1/", true),
            ("https://r.openai.azure.com/openai/v1", true),
            ("https://r.services.ai.azure.com/openai/v1", true),
            ("https://api.openai.com/proxy/v1", false),
            ("https://r.openai.azure.com/openai/deployments/d", false),
            ("https://example.com/v1", false),
            ("http://127.0.0.1:1/v1", false),
        ] {
            assert_eq!(
                takes_responses(&provider(endpoint), endpoint),
                expected,
                "{endpoint}"
            );
        }
    }

    #[test]
    fn a_known_output_limit_caps_the_budget() {
        let mut provider = provider("https://example.com/v1");
        provider.context_windows.insert("m".into(), 200_000);
        let mut wire = Wire {
            output_limit: Some(32_000),
            ..Default::default()
        };
        assert_eq!(wire.budget(&provider), 32_000);
        wire.raised = true;
        assert_eq!(wire.budget(&provider), 32_000);
        wire.plain = true;
        assert_eq!(wire.budget(&provider), 16_384);
    }

    #[test]
    fn cache_marks_skip_the_note() {
        assert!(takes_cache_marks(
            "https://openrouter.ai/api/v1",
            "anthropic/claude-x"
        ));
        assert!(!takes_cache_marks(
            "https://openrouter.ai/api/v1",
            "openai/gpt-x"
        ));
        let mut messages = vec![
            json!({"role":"system","content":"s"}),
            json!({"role":"user","content":"u"}),
            json!({"role":"assistant","content":null}),
            json!({"role":"tool","content":"r"}),
            json!({"role":"user","content":"note"}),
        ];
        mark_chat(&mut messages, true);
        for index in [0, 1, 3] {
            assert_eq!(
                messages[index]["content"][0]["cache_control"]["type"],
                "ephemeral"
            );
        }
        assert_eq!(messages[4]["content"], "note");
    }

    #[test]
    fn a_split_credential_never_leaves_the_redactor() {
        let mut redactor = Redactor::new("abcdef");
        let mut out = redactor.push("xx ab");
        assert_eq!(out, "xx ");
        out += &redactor.push("cde");
        out += &redactor.push("f yy abc");
        out += &redactor.finish();
        assert_eq!(out, "xx [redacted] yy abc");
    }
}
