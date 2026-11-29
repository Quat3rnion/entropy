use harness::types::scratch_root;
use harness::usage::{UsageLedger, UsageRecord, UsageSample};
use serde_json::{json, Value};
use uuid::Uuid;

fn record(id: &str, session: &str, agent: &str, sample: UsageSample) -> UsageRecord {
    UsageRecord {
        id: id.into(),
        session_id: session.into(),
        attempt_id: format!("attempt-{id}"),
        agent: agent.into(),
        model: "test-model".into(),
        sample,
        recorded_at: "2026-11-28T12:00:00.123456789Z".parse().unwrap(),
    }
}

#[test]
fn summarizes_multiple_records_and_cache_rate() {
    let ledger = UsageLedger::open_in_memory().unwrap();
    let empty = ledger.summary_all().unwrap();
    assert_eq!(empty.records, 0);
    assert_eq!(empty.cost, None);
    assert_eq!(empty.cache_hit_rate(), 0.0);

    let first = UsageSample {
        input_tokens: 40,
        output_tokens: 7,
        cache_read_tokens: 10,
        cache_write_tokens: 3,
        cost: Some(0.125),
        latency_ms: 120,
    };
    let second = UsageSample {
        input_tokens: 20,
        output_tokens: 5,
        cache_read_tokens: 10,
        cache_write_tokens: 9,
        cost: Some(0.25),
        latency_ms: 180,
    };
    ledger
        .record(&record("one", "session-1", "worker", first))
        .unwrap();
    ledger
        .record(&record("two", "session-1", "worker", second))
        .unwrap();

    let summary = ledger.summary_all().unwrap();
    assert_eq!(summary.records, 2);
    assert_eq!(summary.input_tokens, 60);
    assert_eq!(summary.output_tokens, 12);
    assert_eq!(summary.cache_read_tokens, 20);
    assert_eq!(summary.cache_write_tokens, 12);
    assert_eq!(summary.cost, Some(0.375));
    assert_eq!(summary.latency_ms, 300);
    assert_eq!(summary.cache_hit_rate(), 0.25);
}

#[test]
fn scopes_summaries_and_distinguishes_zero_from_unknown_cost() {
    let ledger = UsageLedger::open_in_memory().unwrap();
    let known = UsageSample {
        input_tokens: 90,
        cost: Some(0.25),
        ..UsageSample::default()
    };
    let unknown = UsageSample {
        input_tokens: 60,
        ..UsageSample::default()
    };
    let free = UsageSample {
        cache_read_tokens: 30,
        cost: Some(0.0),
        ..UsageSample::default()
    };
    for entry in [
        record("one", "session-1", "worker", known),
        record("two", "session-1", "reviewer", unknown),
        record("three", "session-2", "worker", free),
    ] {
        ledger.record(&entry).unwrap();
    }

    let session = ledger.summary_for_session("session-1").unwrap();
    assert_eq!(session.records, 2);
    assert_eq!(session.input_tokens, 150);
    assert_eq!(session.cache_read_tokens, 0);
    assert_eq!(session.cost, None);

    let worker = ledger.summary_for_agent("worker").unwrap();
    assert_eq!(worker.records, 2);
    assert_eq!(worker.input_tokens, 90);
    assert_eq!(worker.cache_read_tokens, 30);
    assert_eq!(worker.cache_hit_rate(), 0.25);
    assert_eq!(worker.cost, Some(0.25));
    assert_eq!(ledger.summary_for_agent("reviewer").unwrap().cost, None);
    assert_eq!(
        ledger.summary_for_session("session-2").unwrap().cost,
        Some(0.0)
    );
    assert_eq!(ledger.summary_all().unwrap().cost, None);
    let missing = ledger.summary_for_session("missing").unwrap();
    assert_eq!(missing.records, 0);
    assert_eq!(missing.cost, None);
}

#[test]
fn combines_samples_without_inventing_cost() {
    let a = UsageSample {
        input_tokens: 30,
        output_tokens: 2,
        cache_read_tokens: 10,
        cache_write_tokens: 11,
        cost: Some(1.25),
        latency_ms: 200,
    };
    let b = UsageSample {
        input_tokens: 40,
        output_tokens: 5,
        cache_read_tokens: 50,
        cache_write_tokens: 20,
        cost: Some(0.25),
        latency_ms: 300,
    };
    let mut combined = a + b;
    assert_eq!(
        combined,
        UsageSample {
            input_tokens: 70,
            output_tokens: 7,
            cache_read_tokens: 60,
            cache_write_tokens: 31,
            cost: Some(1.5),
            latency_ms: 500,
        }
    );
    combined += UsageSample {
        output_tokens: 1,
        ..UsageSample::default()
    };
    assert_eq!(combined.output_tokens, 8);
    assert_eq!(combined.cost, None);
    assert_eq!((combined + UsageSample::default()).cost, None);
}

#[test]
fn exports_records_with_dimensions_and_cost_after_reopen() {
    let root = scratch_root();
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join(format!("m9-usage-{}.db", Uuid::new_v4()));
    let unknown = record(
        "one",
        "persistent",
        "reviewer",
        UsageSample {
            input_tokens: 72,
            output_tokens: 13,
            cache_read_tokens: 25,
            cache_write_tokens: 17,
            cost: None,
            latency_ms: 550,
        },
    );
    let mut known = record(
        "two",
        "persistent",
        "worker",
        UsageSample {
            cost: Some(0.125),
            ..UsageSample::default()
        },
    );
    known.recorded_at = "2026-11-28T12:00:01Z".parse().unwrap();

    {
        let ledger = UsageLedger::open(&path).unwrap();
        assert_eq!(ledger.export_json().unwrap(), "[]");
        ledger.record(&known).unwrap();
        ledger.record(&unknown).unwrap();
        assert!(ledger.record(&unknown).is_err());
    }
    let reopened = UsageLedger::open(&path).unwrap();
    let persistent = reopened.summary_for_session("persistent").unwrap();
    assert_eq!(persistent.records, 2);
    assert_eq!(persistent.input_tokens, 72);
    assert_eq!(persistent.cost, None);
    let export: Value = serde_json::from_str(&reopened.export_json().unwrap()).unwrap();
    assert_eq!(
        export,
        json!([
            {
                "id": "one",
                "session_id": "persistent",
                "attempt_id": "attempt-one",
                "agent": "reviewer",
                "model": "test-model",
                "sample": {
                    "input_tokens": 72,
                    "output_tokens": 13,
                    "cache_read_tokens": 25,
                    "cache_write_tokens": 17,
                    "cost": null,
                    "latency_ms": 550,
                },
                "recorded_at": "2026-11-28T12:00:00.123456789Z"
            },
            {
                "id": "two",
                "session_id": "persistent",
                "attempt_id": "attempt-two",
                "agent": "worker",
                "model": "test-model",
                "sample": {
                    "input_tokens": 0,
                    "output_tokens": 0,
                    "cache_read_tokens": 0,
                    "cache_write_tokens": 0,
                    "cost": 0.125,
                    "latency_ms": 0,
                },
                "recorded_at": "2026-11-28T12:00:01Z"
            }
        ])
    );
    drop(reopened);
    std::fs::remove_file(path).unwrap();
}
