use chrono::{TimeZone, Utc};
use harness::otlp::{to_otlp_json, GenAiSpan, OtlpExporter};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

fn span() -> GenAiSpan {
    GenAiSpan {
        trace_id: "1234567890abcdef1234567890abcdef".into(),
        span_id: "0123456789abcdef".into(),
        parent_id: None,
        name: "chat model".into(),
        model: "example-model".into(),
        input_tokens: 100,
        output_tokens: 25,
        cache_read_tokens: 20,
        cache_write_tokens: 10,
        latency_ms: 125,
        status: "ok".into(),
        started_at: Utc.timestamp_opt(1_700_000_000, 456).unwrap(),
        attributes: BTreeMap::from([
            ("gen_ai.system".into(), "anthropic".into()),
            ("gen_ai.usage.input_tokens".into(), "incorrect".into()),
            ("custom".into(), "quotes \" and \n newlines".into()),
        ]),
    }
}

#[test]
fn serializes_otlp_span_attributes_and_parent_link() {
    let parent = span();
    let mut child = span();
    child.span_id = "fedcba9876543210".into();
    child.parent_id = Some(parent.span_id.clone());
    child.status = "error".into();
    child.attributes.remove("gen_ai.system");
    let payload: Value = serde_json::from_str(&to_otlp_json(&[parent, child])).unwrap();
    let spans = payload["resourceSpans"][0]["scopeSpans"][0]["spans"]
        .as_array()
        .unwrap();
    assert_eq!(spans.len(), 2);
    assert_eq!(spans[0]["traceId"], "1234567890abcdef1234567890abcdef");
    assert_eq!(spans[0]["spanId"], "0123456789abcdef");
    assert_eq!(spans[0]["name"], "chat model");
    assert!(spans[0].get("parentSpanId").is_none());
    assert_eq!(spans[1]["traceId"], spans[0]["traceId"]);
    assert_eq!(spans[1]["spanId"], "fedcba9876543210");
    assert_eq!(spans[1]["parentSpanId"], spans[0]["spanId"]);
    assert_eq!(spans[0]["startTimeUnixNano"], "1700000000000000456");
    assert_eq!(spans[0]["endTimeUnixNano"], "1700000000125000456");
    assert_eq!(spans[0]["status"]["code"], 1);
    assert_eq!(spans[1]["status"]["code"], 2);
    let entries = spans[0]["attributes"].as_array().unwrap();
    let attrs: BTreeMap<_, _> = entries
        .iter()
        .map(|attr| (attr["key"].as_str().unwrap(), &attr["value"]))
        .collect();
    assert_eq!(attrs.len(), entries.len());
    assert_eq!(attrs["gen_ai.system"], &json!({"stringValue": "anthropic"}));
    assert_eq!(
        attrs["gen_ai.request.model"],
        &json!({"stringValue": "example-model"})
    );
    for (key, value) in [
        ("gen_ai.usage.input_tokens", "100"),
        ("gen_ai.usage.output_tokens", "25"),
        ("gen_ai.usage.cache_read.input_tokens", "20"),
        ("gen_ai.usage.cache_creation.input_tokens", "10"),
        ("gen_ai.latency_ms", "125"),
    ] {
        assert_eq!(attrs[key], &json!({"intValue": value}));
    }
    assert_eq!(attrs["gen_ai.status"], &json!({"stringValue": "ok"}));
    assert_eq!(
        attrs["custom"],
        &json!({"stringValue": "quotes \" and \n newlines"})
    );
    assert!(spans[1]["attributes"].as_array().unwrap().contains(&json!({
        "key": "gen_ai.system", "value": {"stringValue": "unknown"}
    })));
}

#[test]
fn validates_endpoint_and_builds_curl_args_without_credentials() {
    let endpoint = "http://localhost:4318/v1/traces";
    let exporter = OtlpExporter::new(endpoint, Some("ENTROPY_TEST_OTLP_TOKEN")).unwrap();
    let args = exporter.command_args().unwrap();
    assert_eq!(args[0], "--disable");
    for expected in [
        ["-X", "POST"],
        ["--url", endpoint],
        ["--header", "Content-Type: application/json"],
        ["--data-binary", "@-"],
    ] {
        assert!(args.windows(2).any(|pair| pair == expected));
    }
    assert!(args
        .windows(2)
        .any(|pair| pair == ["--variable", "%ENTROPY_TEST_OTLP_TOKEN"]));
    assert!(OtlpExporter::new("https://[::1]:4318/v1/traces", None).is_ok());
    for invalid in [
        "ftp://collector/v1/traces",
        "http://",
        "https:///v1/traces",
        "http://:4318/v1/traces",
        "http://collector:bad/v1/traces",
        "http://user@collector/v1/traces",
        "http://collector/v1/traces;echo",
        "http://collector/v1/traces|echo",
        "http://collector/v1/traces&echo",
        "http://collector/v1/traces?query=value",
        "http://collector/$(echo)",
        "http://collector/`echo`",
        "http://collector/{a,b}",
        "http://collector/tr aces",
        "http://collector/\ntraces",
        "http://collector/\u{a0}traces",
        "http://collector/\\traces",
    ] {
        assert!(OtlpExporter::new(invalid, None).is_err(), "{invalid:?}");
        assert!(OtlpExporter {
            endpoint: invalid.into(),
            token_env: None
        }
        .command_args()
        .is_err());
    }
    assert!(OtlpExporter::new(endpoint, Some("TOKEN}}")).is_err());
}

#[test]
fn export_uses_fake_curl_without_leaking_credentials() {
    const SCRATCH_ENV: &str = "ENTROPY_TEST_OTLP_SCRATCH";
    const TOKEN_ENV: &str = "ENTROPY_TEST_OTLP_TOKEN";
    const TOKEN: &str = "synthetic-otlp-secret";
    if env::var_os(SCRATCH_ENV).is_some() {
        let exporter = OtlpExporter::new("https://collector/v1/traces", Some(TOKEN_ENV)).unwrap();
        exporter.export(&[span()]).unwrap();
        let error = exporter.export(&[span()]).unwrap_err();
        assert_eq!(error, "curl exited with status 7");
        let redirect = exporter.export(&[span()]).unwrap_err();
        assert_eq!(redirect, "OTLP HTTP status 302");
        return;
    }

    // Give the test subprocess its own PATH and token, not the other test threads.
    let scratch = format!("/arboretum/entropy-otlp-test-{}", uuid::Uuid::new_v4());
    fs::create_dir(&scratch).unwrap();
    let fake = format!("{scratch}/curl");
    fs::write(
        &fake,
        r#"#!/bin/sh
set -eu
dir=$ENTROPY_TEST_OTLP_SCRATCH
printf '%s\n' "$@" > "$dir/args"
case "${ENTROPY_TEST_OTLP_TOKEN-}" in synthetic-otlp-secret) ;; *) exit 97 ;; esac
printf '%s\n' "$ENTROPY_TEST_OTLP_TOKEN" >&2
cat > "$dir/payload"
if [ -e "$dir/failure" ]; then
    printf '302'
elif [ -e "$dir/success" ]; then
    touch "$dir/failure"
    printf '%s\n' "$ENTROPY_TEST_OTLP_TOKEN"
    exit 7
else
    touch "$dir/success"
    printf '200'
fi
"#,
    )
    .unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o700)).unwrap();
    let mut paths = vec![scratch.clone().into()];
    paths.extend(env::split_paths(&env::var_os("PATH").unwrap_or_default()));
    let output = Command::new(env::current_exe().unwrap())
        .args([
            "--exact",
            "export_uses_fake_curl_without_leaking_credentials",
            "--nocapture",
        ])
        .env("PATH", env::join_paths(paths).unwrap())
        .env(SCRATCH_ENV, &scratch)
        .env(TOKEN_ENV, TOKEN)
        .output()
        .unwrap();
    let args = fs::read_to_string(format!("{scratch}/args"));
    let payload = fs::read_to_string(format!("{scratch}/payload"));
    fs::remove_dir_all(&scratch).unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stdout.contains(TOKEN) && !stderr.contains(TOKEN),
        "token leaked to test output"
    );
    assert!(output.status.success(), "{stdout}\n{stderr}");
    let args = args.unwrap();
    let payload = payload.unwrap();
    assert!(
        !args.contains(TOKEN) && !payload.contains(TOKEN),
        "token leaked to arguments or payload"
    );
    assert!(args.contains("Authorization: Bearer {{ENTROPY_TEST_OTLP_TOKEN}}"));
    let payload: Value = serde_json::from_str(&payload).unwrap();
    assert_eq!(
        payload["resourceSpans"][0]["scopeSpans"][0]["spans"][0]["spanId"],
        "0123456789abcdef"
    );
}
