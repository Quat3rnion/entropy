//! Encode GenAI spans for OTLP/HTTP JSON trace collectors.

use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::Write;
use std::net::Ipv6Addr;
use std::process::{Command, Stdio};

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GenAiSpan {
    pub trace_id: String,
    pub span_id: String,
    pub parent_id: Option<String>,
    pub name: String,
    pub model: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub latency_ms: u64,
    pub status: String,
    pub started_at: DateTime<Utc>,
    pub attributes: BTreeMap<String, String>,
}

/// The caller supplies valid OTLP hex IDs and may set `gen_ai.system` in `attributes`.
/// OTLP integers and timestamps saturate at their wire-format bounds.
pub fn to_otlp_json(spans: &[GenAiSpan]) -> String {
    let spans: Vec<_> = spans.iter().map(encode_span).collect();
    json!({
        "resourceSpans": [{
            "resource": {"attributes": [{"key": "service.name", "value": {"stringValue": "entropy"}}]},
            "scopeSpans": [{"scope": {"name": "entropy.gen_ai"}, "spans": spans}]
        }]
    })
    .to_string()
}

fn encode_span(span: &GenAiSpan) -> Value {
    let mut attributes: BTreeMap<&str, Value> = span
        .attributes
        .iter()
        .map(|(key, value)| (key.as_str(), json!({"stringValue": value})))
        .collect();
    attributes
        .entry("gen_ai.system")
        .or_insert_with(|| json!({"stringValue": "unknown"}));
    attributes.insert("gen_ai.request.model", json!({"stringValue": span.model}));
    attributes.insert("gen_ai.status", json!({"stringValue": span.status}));
    for (key, value) in [
        ("gen_ai.usage.input_tokens", span.input_tokens),
        ("gen_ai.usage.output_tokens", span.output_tokens),
        (
            "gen_ai.usage.cache_read.input_tokens",
            span.cache_read_tokens,
        ),
        (
            "gen_ai.usage.cache_creation.input_tokens",
            span.cache_write_tokens,
        ),
        ("gen_ai.latency_ms", span.latency_ms),
    ] {
        // OTLP AnyValue uses a signed 64-bit integer, encoded as a decimal string.
        attributes.insert(
            key,
            json!({"intValue": value.min(i64::MAX as u64).to_string()}),
        );
    }
    let attributes: Vec<_> = attributes
        .into_iter()
        .map(|(key, value)| json!({"key": key, "value": value}))
        .collect();
    let start = i128::from(span.started_at.timestamp()) * 1_000_000_000
        + i128::from(span.started_at.timestamp_subsec_nanos());
    let end = start + i128::from(span.latency_ms) * 1_000_000;
    let unix_nanos = |nanos: i128| nanos.clamp(0, i128::from(u64::MAX)).to_string();
    let code = match span.status.to_ascii_lowercase().as_str() {
        "ok" | "success" | "succeeded" | "completed" => 1,
        "error" | "fail" | "failed" | "failure" => 2,
        _ => 0,
    };
    let mut value = json!({
        "traceId": span.trace_id,
        "spanId": span.span_id,
        "name": span.name,
        "startTimeUnixNano": unix_nanos(start),
        "endTimeUnixNano": unix_nanos(end),
        "status": {"code": code},
        "attributes": attributes,
    });
    if let Some(parent) = &span.parent_id {
        value["parentSpanId"] = json!(parent);
    }
    value
}

/// Send spans with curl. Bearer authentication requires curl 8.3 or later.
pub struct OtlpExporter {
    pub endpoint: String,
    pub token_env: Option<String>,
}

impl OtlpExporter {
    pub fn new(endpoint: &str, token_env: Option<&str>) -> Result<Self, String> {
        validate_config(endpoint, token_env)?;
        Ok(Self {
            endpoint: endpoint.into(),
            token_env: token_env.map(str::to_owned),
        })
    }

    pub fn command_args(&self) -> Result<Vec<String>, String> {
        validate_config(&self.endpoint, self.token_env.as_deref())?;
        let mut args = [
            "--disable",
            "--silent",
            "--globoff",
            "--max-time",
            "30",
            "-X",
            "POST",
            "--url",
            &self.endpoint,
            "--header",
            "Content-Type: application/json",
            "--data-binary",
            "@-",
            "--output",
            "/dev/null",
            "--write-out",
            "%{http_code}",
        ]
        .map(str::to_owned)
        .to_vec();
        if let Some(name) = &self.token_env {
            // curl 8.3+ expands the environment variable without putting its value in argv.
            args.extend([
                "--variable".into(),
                format!("%{name}"),
                "--expand-header".into(),
                format!("Authorization: Bearer {{{{{name}}}}}"),
            ]);
        }
        Ok(args)
    }

    pub fn export(&self, spans: &[GenAiSpan]) -> Result<(), String> {
        let mut command = Command::new("curl");
        command
            .args(self.command_args()?)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Some(name) = &self.token_env {
            let token = std::env::var(name).map_err(|_| "OTLP token is unavailable")?;
            let bare = token.trim_end_matches('=');
            if bare.is_empty()
                || !bare
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-._~+/".contains(&b))
            {
                return Err("Invalid OTLP bearer token".into());
            }
            command.env(name, token);
        }
        let payload = to_otlp_json(spans);
        let mut child = command.spawn().map_err(|_| "Could not start curl")?;
        // Drop the pipe before waiting so curl receives EOF. Reap it even on write failure.
        let written = child.stdin.take().unwrap().write_all(payload.as_bytes());
        let output = child
            .wait_with_output()
            .map_err(|_| "Could not wait for curl")?;
        match output.status.code() {
            Some(0) => {}
            Some(code) => return Err(format!("curl exited with status {code}")),
            None => return Err("curl did not exit normally".into()),
        }
        written.map_err(|_| "Could not write OTLP payload")?;
        let status = std::str::from_utf8(&output.stdout)
            .ok()
            .and_then(|s| s.parse::<u16>().ok())
            .filter(|code| (100..600).contains(code))
            .ok_or("No OTLP HTTP status")?;
        if !(200..300).contains(&status) {
            return Err(format!("OTLP HTTP status {status}"));
        }
        Ok(())
    }
}

fn validate_config(endpoint: &str, token_env: Option<&str>) -> Result<(), String> {
    if !valid_endpoint(endpoint) {
        return Err("Invalid OTLP HTTP endpoint".into());
    }
    if let Some(name) = token_env {
        let mut bytes = name.bytes();
        if !bytes
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
            || !bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err("Invalid OTLP token environment variable name".into());
        }
    }
    Ok(())
}

fn valid_endpoint(endpoint: &str) -> bool {
    let Some(rest) = endpoint
        .strip_prefix("https://")
        .or_else(|| endpoint.strip_prefix("http://"))
    else {
        return false;
    };
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    if !path
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-._~/%:=+@,".contains(&b))
    {
        return false;
    }
    let valid_port = |port: &str| {
        !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) && port.parse::<u16>().is_ok()
    };
    if let Some(ip) = authority.strip_prefix('[') {
        return ip.split_once(']').is_some_and(|(host, port)| {
            host.parse::<Ipv6Addr>().is_ok()
                && (port.is_empty() || port.strip_prefix(':').is_some_and(valid_port))
        });
    }
    let host = if let Some((host, port)) = authority.split_once(':') {
        if !valid_port(port) {
            return false;
        }
        host
    } else {
        authority
    };
    host.strip_suffix('.')
        .unwrap_or(host)
        .split('.')
        .all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}
