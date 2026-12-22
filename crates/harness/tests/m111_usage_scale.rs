//! 6.06: usage aggregation and export must stay bounded at scale while
//! preserving totals, unpriced counts, cache metrics and export facts.
//!
//! The scale benchmark runs only with ENTROPY_USAGE_SCALE=1. It seeds a
//! disposable controller with a known record count, then measures the stats
//! report and the usage export in child processes so each peak memory is the
//! operation's own high-water mark. Set ENTROPY_USAGE_SCALE_DUMP_DIR to keep
//! the response bodies for before/after comparison.

use harness::controller::Controller;
use harness::server::Api;
use harness::usage::{ToolCount, UsageDetails, UsageKind, UsageRecord, UsageSample};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Instant;

const BASE: &str = "2026-01-01T00:00:00Z";

#[test]
fn export_limit_includes_the_closing_bracket() {
    use harness::usage::UsageLedger;
    let ledger = UsageLedger::open_in_memory().unwrap();
    let (mut row, _) = mixed_record(0);
    row.agent.clear();
    row.id = "0000".into();
    ledger.record(&row).unwrap();
    let empty_size = ledger.export_json().unwrap().len() - 2;
    // 1024 rows, 1023 commas and two brackets: one byte over 64 MiB.
    for i in 1..1024 {
        row.id = format!("{i:04}");
        let padding = 65536 - empty_size - 1;
        row.agent = "a".repeat(if i == 1 { 2 * padding } else { padding });
        ledger.record(&row).unwrap();
    }
    assert!(matches!(ledger.export_json(), Err(message) if message.contains("67108864")));
}

fn catalog(dir: &std::path::Path) {
    std::fs::write(
        dir.join("models-dev.json"),
        json!({"openai":{"name":"OpenAI","models":{"priced":{"cost":{
            "input":2,"output":10,"cache_read":0.5,"cache_write":3
        }}}}})
        .to_string(),
    )
    .unwrap();
}

fn mixed_record(i: usize) -> (UsageRecord, UsageDetails) {
    let base: chrono::DateTime<chrono::Utc> = BASE.parse().unwrap();
    let span = chrono::Duration::days(300).num_seconds();
    let recorded_at = base + chrono::Duration::seconds(i as i64 * span / 100_000);
    let mut details = UsageDetails {
        project_id: None,
        provider_id: None,
        model_id: None,
        phase: None,
        kind: UsageKind::Chat,
        card_id: None,
        parent_session_id: None,
        estimated: false,
        reasoning_tokens: 0,
        tool_calls: 0,
        tool_errors: 0,
        requests: 1,
        errors: 0,
        ttft_ms: None,
        tools: Default::default(),
    };
    let (provider, model, sample) = match i % 5 {
        // Priced with cache reads.
        0 => (
            Some("openai".to_string()),
            Some("priced".to_string()),
            UsageSample {
                input_tokens: 1000,
                output_tokens: 100,
                cache_read_tokens: 500,
                cache_write_tokens: 0,
                cost: None,
                latency_ms: 100 + (i % 50) as u64,
            },
        ),
        // Unknown provider: the cost must stay unpriced, not zero.
        1 => (
            Some("ghost".to_string()),
            Some("ghost-model".to_string()),
            UsageSample {
                input_tokens: 1000,
                output_tokens: 100,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                cost: None,
                latency_ms: 100,
            },
        ),
        // Provider-reported cost.
        2 => (
            Some("openai".to_string()),
            Some("priced".to_string()),
            UsageSample {
                input_tokens: 1000,
                output_tokens: 100,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                cost: Some(0.05),
                latency_ms: 100,
            },
        ),
        // Known tariff but no measured tokens: unpriced, not free.
        3 => (
            Some("openai".to_string()),
            Some("priced".to_string()),
            UsageSample {
                input_tokens: 0,
                output_tokens: 0,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                cost: None,
                latency_ms: 0,
            },
        ),
        // Estimated row with tool counters.
        _ => {
            details.estimated = true;
            details.reasoning_tokens = 10;
            details.tool_calls = 2;
            details.tool_errors = 1;
            details.tools = BTreeMapTools::new();
            (
                Some("openai".to_string()),
                Some("priced".to_string()),
                UsageSample {
                    input_tokens: 1000,
                    output_tokens: 100,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                    cost: None,
                    latency_ms: 100,
                },
            )
        }
    };
    details.provider_id = provider;
    details.model_id = model;
    details.kind = match i % 4 {
        1 => UsageKind::Card,
        2 => UsageKind::Schedule,
        3 => UsageKind::Subagent,
        _ => UsageKind::Chat,
    };
    if i % 3 == 0 {
        details.phase = Some(harness::model_routing::RunPhase::Planner);
    } else if i % 3 == 1 {
        details.phase = Some(harness::model_routing::RunPhase::Editor);
    }
    (
        UsageRecord {
            id: format!("request-{i}"),
            session_id: format!("session-{}", i % 500),
            attempt_id: format!("attempt-{i}"),
            agent: "worker".into(),
            model: format!("openai:{}", details.model_id.clone().unwrap_or_default()),
            sample,
            recorded_at,
        },
        details,
    )
}

struct BTreeMapTools;

impl BTreeMapTools {
    fn new() -> std::collections::BTreeMap<String, ToolCount> {
        let mut tools = std::collections::BTreeMap::new();
        tools.insert(
            "edit".to_string(),
            ToolCount {
                calls: 1,
                errors: 0,
            },
        );
        tools.insert(
            "read".to_string(),
            ToolCount {
                calls: 1,
                errors: 1,
            },
        );
        tools
    }
}

fn peak_kb() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .unwrap()
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))
        .and_then(|value| value.trim().strip_suffix(" kB"))
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(0)
}

fn open(dir: &std::path::Path) -> Api {
    if let Ok(backend) = std::env::var("ENTROPY_USAGE_SCALE_BACKEND") {
        std::fs::write(dir.join("storage.toml"), format!("backend = '{backend}'\n")).unwrap();
    }
    let api = Api::new(Arc::new(Controller::open_fixture(dir, 1).unwrap()));
    // The fixture catalog prices openai models; price lookup only consults
    // the catalog for a configured provider.
    api.controller
        .providers
        .upsert(
            &serde_json::from_value(json!({
                "id":"openai","name":"OpenAI","kind":"hosted","model":"priced",
                "protocol":"openai","endpoint":"https://api.openai.com/v1",
                "auth":{"type":"none"},"enabled":true
            }))
            .unwrap(),
        )
        .unwrap();
    api
}

#[test]
fn usage_scale_bounds() {
    // Child mode: measure exactly one operation against an already-seeded dir.
    if let Ok(op) = std::env::var("ENTROPY_USAGE_SCALE_OP") {
        let dir = std::path::PathBuf::from(std::env::var("ENTROPY_USAGE_SCALE_DIR").unwrap());
        let api = open(&dir);
        let (path, dump) = match op.as_str() {
            "stats" => ("/api/stats?range=all", "stats"),
            "export" => ("/api/usage/export", "export"),
            other => panic!("unknown operation: {other}"),
        };
        let start = Instant::now();
        let (code, body) = api.handle("GET", path, "");
        assert_eq!(code, 200, "{path}");
        if let Some(dir) = std::env::var("ENTROPY_USAGE_SCALE_DUMP_DIR").ok() {
            std::fs::write(
                std::path::Path::new(&dir).join(format!("{dump}.json")),
                body,
            )
            .unwrap();
        }
        println!(
            "OP={op} ELAPSED_MS={} PEAK_KB={}",
            start.elapsed().as_millis(),
            peak_kb()
        );
        return;
    }
    if std::env::var("ENTROPY_USAGE_SCALE").is_err() {
        return;
    }
    let count: usize = std::env::var("ENTROPY_USAGE_SCALE_COUNT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(100_000);
    let dir = match std::env::var("ENTROPY_USAGE_SCALE_REUSE") {
        Ok(dir) => std::path::PathBuf::from(dir),
        _ => {
            let dir = std::env::temp_dir().join(format!("m111-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            catalog(&dir);
            let start = Instant::now();
            {
                // The child processes measure each operation in their own
                // process; embedded SurrealDB allows only one opener, so
                // release the store before measuring.
                let api = open(&dir);
                for i in 0..count {
                    let (record, details) = mixed_record(i);
                    api.controller
                        .usage
                        .record_with_details(&record, &details)
                        .unwrap();
                }
            }
            println!("SEEDED={count} SEED_MS={}", start.elapsed().as_millis());
            dir
        }
    };
    let dump = std::env::var("ENTROPY_USAGE_SCALE_DUMP_DIR").unwrap_or_default();
    if !dump.is_empty() {
        std::fs::create_dir_all(&dump).unwrap();
    }
    for op in ["stats", "export"] {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "usage_scale_bounds", "--nocapture"])
            .env("ENTROPY_USAGE_SCALE_OP", op)
            .env("ENTROPY_USAGE_SCALE_DIR", &dir)
            .env("ENTROPY_USAGE_SCALE_DUMP_DIR", &dump)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "child {op} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            println!("CHILD {line}");
        }
    }
    if std::env::var("ENTROPY_USAGE_SCALE_REUSE").is_err()
        && std::env::var("ENTROPY_USAGE_SCALE_KEEP").is_err()
    {
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[test]
fn usage_scale_snapshot_holds_across_pages() {
    assert_snapshot_holds_across_pages(false);
}

#[cfg(all(feature = "surrealdb", not(target_os = "android")))]
#[test]
fn usage_scale_snapshot_holds_across_pages_embedded() {
    assert_snapshot_holds_across_pages(true);
}

/// 25k rows share one timestamp and insert in reverse ID order, so the pages
/// straddle equal-timestamp boundaries with a different order than insertion.
/// A writer inserting older rows mid-report must not shift, skip or duplicate
/// a page: the report comes from one consistent snapshot, the writer finishes
/// without deadlock, and the later export sees every row exactly once.
fn assert_snapshot_holds_across_pages(embedded: bool) {
    let dir = std::env::temp_dir().join(format!("m111-snap-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    catalog(&dir);
    if embedded {
        std::fs::write(dir.join("storage.toml"), "backend = 'surreal-embedded'\n").unwrap();
    }
    let api = open(&dir);
    let base: chrono::DateTime<chrono::Utc> = "2026-01-01T00:00:00Z".parse().unwrap();
    let count = 25_000;
    for i in (0..count).rev() {
        api.controller
            .usage
            .record_with_details(
                &UsageRecord {
                    id: format!("request-eq-{i:05}"),
                    session_id: "session-eq".into(),
                    attempt_id: format!("attempt-eq-{i:05}"),
                    agent: "worker".into(),
                    model: "openai:priced".into(),
                    sample: UsageSample {
                        input_tokens: 10,
                        output_tokens: 1,
                        ..Default::default()
                    },
                    recorded_at: base,
                },
                &UsageDetails {
                    provider_id: Some("openai".into()),
                    model_id: Some("priced".into()),
                    ..Default::default()
                },
            )
            .unwrap();
    }
    // Either side can win the race to open the snapshot. Give each insert
    // a distinct bit so the report must contain a prefix of the commits.
    let start = Arc::new(std::sync::Barrier::new(2));
    let writer_start = Arc::clone(&start);
    let (done, writer_done) = std::sync::mpsc::channel();
    let controller = Arc::clone(&api.controller);
    std::thread::spawn(move || {
        writer_start.wait();
        for j in 0..5 {
            controller
                .usage
                .record_with_details(
                    &UsageRecord {
                        id: format!("request-writer-{j}"),
                        session_id: "session-writer".into(),
                        attempt_id: format!("attempt-writer-{j}"),
                        agent: "writer".into(),
                        model: "openai:priced".into(),
                        sample: UsageSample {
                            input_tokens: 1 << j,
                            ..Default::default()
                        },
                        recorded_at: base - chrono::Duration::days(1),
                    },
                    &UsageDetails {
                        provider_id: Some("openai".into()),
                        model_id: Some("priced".into()),
                        ..Default::default()
                    },
                )
                .unwrap();
        }
        done.send(()).unwrap();
    });
    start.wait();
    let (code, body) = api.handle("GET", "/api/stats?range=all", "");
    assert_eq!(code, 200, "{body}");
    let stats: Value = serde_json::from_str(&body).unwrap();
    let agents = stats["by_agent"].as_array().unwrap();
    let seeded = agents.iter().find(|a| a["agent"] == "worker").unwrap();
    assert_eq!(
        seeded["requests"],
        json!(count),
        "lost or repeated seed rows"
    );
    assert_eq!(seeded["tokens"], json!(count * 11));
    let mut committed = 0;
    if let Some(writer) = agents.iter().find(|a| a["agent"] == "writer") {
        committed = writer["requests"].as_u64().unwrap();
        assert!((1..=5).contains(&committed));
        assert_eq!(writer["tokens"], json!((1_u64 << committed) - 1));
    }
    assert_eq!(
        stats["totals"]["requests"],
        json!(count as u64 + committed),
        "the report must count every seeded row and the same writer prefix"
    );
    assert_eq!(
        writer_done.recv_timeout(std::time::Duration::from_secs(120)),
        Ok(()),
        "the writer must finish after the report without deadlock"
    );
    let (code, body) = api.handle("GET", "/api/usage/export", "");
    assert_eq!(code, 200, "{body}");
    let export: Value = serde_json::from_str(&body).unwrap();
    let rows = export["records"].as_array().unwrap();
    assert_eq!(rows.len(), count + 5);
    let mut ids: Vec<_> = rows.iter().map(|row| row["id"].as_str().unwrap()).collect();
    let unique = ids.len();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), unique, "the export must list every row once");
    assert!(ids.contains(&"request-writer-0"));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn usage_scale_other_series_folds_non_top_models() {
    let dir = std::env::temp_dir().join(format!("m111-other-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut models = serde_json::Map::new();
    for m in 0..8 {
        models.insert(format!("m{m}"), json!({"cost": {"input": 1, "output": 0}}));
    }
    std::fs::write(
        dir.join("models-dev.json"),
        json!({"openai":{"name":"OpenAI","models": models}}).to_string(),
    )
    .unwrap();
    let api = open(&dir);
    let base: chrono::DateTime<chrono::Utc> = "2026-01-01T00:00:00Z".parse().unwrap();
    // Eight models, distinct token counts: the six largest are the top series;
    // m6 and m7 must fold into "other".
    for m in 0..8 {
        let tokens = (8 - m) * 1000;
        api.controller
            .usage
            .record_with_details(
                &UsageRecord {
                    id: format!("request-m{m}"),
                    session_id: format!("session-m{m}"),
                    attempt_id: format!("attempt-m{m}"),
                    agent: "worker".into(),
                    model: format!("openai:m{m}"),
                    sample: UsageSample {
                        input_tokens: tokens,
                        ..Default::default()
                    },
                    recorded_at: base,
                },
                &UsageDetails {
                    provider_id: Some("openai".into()),
                    model_id: Some(format!("m{m}")),
                    ..Default::default()
                },
            )
            .unwrap();
    }
    let (code, body) = api.handle("GET", "/api/stats?range=all", "");
    assert_eq!(code, 200, "{body}");
    let stats: Value = serde_json::from_str(&body).unwrap();
    let total = stats["totals"]["cost"]["total"].as_f64().unwrap();
    assert!((total - 0.036).abs() < 1e-9, "total: {total}");
    let series = stats["series_by_model"].as_array().unwrap();
    let other = series
        .iter()
        .find(|row| row["model"] == "other")
        .expect("other series");
    let point = other["points"][0].as_object().unwrap();
    let other_cost = point["cost"].as_f64().unwrap();
    // m6: 0.002 + m7: 0.001.
    assert!((other_cost - 0.003).abs() < 1e-9, "other: {other_cost}");
    for m in 0..6 {
        let row = series
            .iter()
            .find(|row| row["model"] == format!("OpenAI:m{m}"))
            .expect("top model series");
        let cost = row["points"][0]["cost"].as_f64().unwrap();
        let expected = (8 - m) as f64 * 0.001;
        assert!((cost - expected).abs() < 1e-9, "m{m}: {cost}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn usage_scale_preserves_reported_facts() {
    let dir = std::env::temp_dir().join(format!("m111-small-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    catalog(&dir);
    let api = open(&dir);
    // One priced row with cache reads, one unpriced provider, one reported
    // cost, one zero-token request and one estimated row with tools.
    let records = [
        mixed_record(0),
        mixed_record(1),
        mixed_record(2),
        mixed_record(3),
        mixed_record(4),
    ];
    for (record, details) in &records {
        api.controller
            .usage
            .record_with_details(record, details)
            .unwrap();
    }
    let (code, body) = api.handle("GET", "/api/stats?range=all", "");
    assert_eq!(code, 200, "{body}");
    let stats: Value = serde_json::from_str(&body).unwrap();
    let totals = &stats["totals"];
    assert_eq!(totals["requests"], json!(5));
    assert_eq!(totals["unpriced_requests"], json!(2));
    assert_eq!(totals["priced_requests"], json!(3));
    // 0.00325 priced row (0.002 input + 0.001 output + 0.00025 cache reads)
    // + 0.05 reported + 0.003 estimated row; tariffs are per million tokens.
    let cost = totals["cost"]["total"].as_f64().unwrap();
    assert!((cost - 0.05625).abs() < 1e-9, "cost: {cost}");
    assert_eq!(totals["cache_read"], json!(500));
    let hit = totals["cache_hit_rate"].as_f64().unwrap();
    // 500 cache-read tokens over 4,000 input + 500 cache-read tokens.
    assert!((hit - 1.0 / 9.0).abs() < 1e-9, "hit rate: {hit}");
    assert_eq!(totals["api_equivalent_cost"], Value::Null);
    let tools = stats["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 2);
    let (code, body) = api.handle("GET", "/api/usage/export", "");
    assert_eq!(code, 200, "{body}");
    let export: Value = serde_json::from_str(&body).unwrap();
    let rows = export["records"].as_array().unwrap();
    assert_eq!(rows.len(), 5);
    assert!(rows
        .iter()
        .filter(|row| row["id"] != "request-4")
        .all(|row| row.get("estimated").is_none()));
    let estimated = rows.iter().find(|row| row["id"] == "request-4").unwrap();
    assert_eq!(estimated["estimated"], json!(true));
    assert!(rows.iter().all(|row| row.get("kind").is_none()));
    std::fs::remove_dir_all(&dir).unwrap();
}
