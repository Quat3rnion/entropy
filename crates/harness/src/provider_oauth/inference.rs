//! Inference request details attached to an OAuth provider. The credential
//! itself stays inside the controller's HTTP adapters.
use super::{jwt, Spec, Vendor};
use crate::provider_config::{AuthSource, ProviderConfig};
use serde_json::{json, Value};

pub(crate) fn vendor(provider: &ProviderConfig) -> Option<Vendor> {
    provider
        .auth
        .oauth_preset()
        .and_then(Spec::get)
        .map(|spec| spec.vendor)
}

fn headers(provider: &ProviderConfig, credential: &str) -> Vec<(&'static str, String)> {
    match vendor(provider) {
        Some(Vendor::Claude) => vec![
            ("Authorization", format!("Bearer {credential}")),
            ("anthropic-beta", "oauth-2025-04-20".into()),
        ],
        Some(Vendor::Codex) => {
            let account = jwt(credential)["https://api.openai.com/auth"]["chatgpt_account_id"]
                .as_str()
                .map(str::to_string);
            let mut headers = vec![
                ("Authorization", format!("Bearer {credential}")),
                ("originator", "entropy".into()),
            ];
            if let Some(account) = account {
                headers.push(("ChatGPT-Account-ID", account));
            }
            headers
        }
        Some(Vendor::Copilot) => vec![
            ("Authorization", format!("Bearer {credential}")),
            ("Openai-Organization", "github-copilot".into()),
            ("Copilot-Integration-Id", "vscode-chat".into()),
            ("X-Initiator", "user".into()),
        ],
        Some(_) => vec![("Authorization", format!("Bearer {credential}"))],
        None => {
            use crate::provider_config::ProviderProtocol::*;
            match provider.protocol {
                Anthropic => vec![("x-api-key", credential.into())],
                Gemini => vec![("x-goog-api-key", credential.into())],
                OpenAI
                    if provider
                        .endpoint
                        .as_deref()
                        .and_then(|endpoint| url::Url::parse(endpoint).ok())
                        .and_then(|url| url.host_str().map(str::to_owned))
                        .is_some_and(|host| host.ends_with(".openai.azure.com")) =>
                {
                    vec![("api-key", credential.into())]
                }
                OpenAI => vec![("Authorization", format!("Bearer {credential}"))],
            }
        }
    }
}

macro_rules! authenticate {
    ($name:ident, $builder:path) => {
        pub(crate) fn $name(
            mut request: $builder,
            provider: &ProviderConfig,
            secret: &str,
        ) -> $builder {
            for (name, text) in headers(provider, secret) {
                if let Ok(mut value) = reqwest::header::HeaderValue::from_str(&text) {
                    if matches!(
                        name,
                        "Authorization" | "x-api-key" | "x-goog-api-key" | "api-key"
                    ) {
                        value.set_sensitive(true);
                    }
                    request = request.header(name, value);
                } else {
                    // Let the request fail as an invalid header. Never send a
                    // credentialed request without its authentication.
                    request = request.header(name, text);
                }
            }
            request
        }
    };
}
authenticate!(authenticate_async, reqwest::RequestBuilder);
authenticate!(authenticate, reqwest::blocking::RequestBuilder);

pub(crate) fn gemini_request(
    provider: &ProviderConfig,
    endpoint: &str,
    model: &str,
    body: Value,
) -> (String, Value) {
    let project = match &provider.auth {
        AuthSource::OAuth { context, .. } => context.as_deref(),
        _ => None,
    };
    let endpoint = endpoint.trim_end_matches('/');
    match vendor(provider) {
        Some(Vendor::Vertex) => {
            let project = project.unwrap_or_default();
            (format!("{endpoint}/v1/projects/{project}/locations/us-central1/publishers/google/models/{model}:generateContent"), body)
        }
        Some(Vendor::Gemini | Vendor::Antigravity) => (
            format!("{endpoint}/v1internal:generateContent"),
            json!({"model":model, "project":project, "request":body, "user_prompt_id":uuid::Uuid::new_v4().to_string()}),
        ),
        _ if endpoint == "https://aiplatform.googleapis.com" => (
            format!("{endpoint}/v1/publishers/google/models/{model}:generateContent"),
            body,
        ),
        _ => (
            format!("{endpoint}/v1beta/models/{model}:generateContent"),
            body,
        ),
    }
}

pub(crate) fn gemini_response<'a>(provider: &ProviderConfig, value: &'a Value) -> &'a Value {
    if matches!(vendor(provider), Some(Vendor::Gemini | Vendor::Antigravity)) {
        &value["response"]
    } else {
        value
    }
}

pub(crate) fn safe_response<'a>(
    provider: &ProviderConfig,
    value: &'a str,
    secret: Option<&str>,
) -> std::borrow::Cow<'a, str> {
    match secret.filter(|s| !s.is_empty()) {
        Some(secret) if provider.auth.oauth_preset().is_some() && value.contains(secret) => {
            value.replace(secret, "[redacted]").into()
        }
        _ => value.into(),
    }
}

pub(crate) fn scrub_values(value: &mut Value, secret: &str) {
    match value {
        Value::String(text) => *text = text.replace(secret, "[redacted]"),
        Value::Array(items) => items.iter_mut().for_each(|item| scrub_values(item, secret)),
        Value::Object(fields) => {
            let old = std::mem::take(fields);
            fields.extend(old.into_iter().map(|(key, mut value)| {
                scrub_values(&mut value, secret);
                (key.replace(secret, "[redacted]"), value)
            }));
        }
        _ => {}
    }
}
