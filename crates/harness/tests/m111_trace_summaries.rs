//! 6.05: paged, event-free trace summaries stay separate from the complete
//! selected detail and the complete redacted exports, on every storage
//! backend the controller embeds.
use harness::controller::Controller;
use harness::server::Api;
use harness::traces::{TraceEvent, TraceOutcome, TraceStore};
use serde_json::Value;
use std::sync::Arc;

/// One finished session with `events` events, then one unfinished one, then an
/// empty session, in a deterministic start order. Returns the trace ids.
fn seed(store: &TraceStore) -> (String, String, String) {
    let first = store.start("builder", "Run the checks").unwrap();
    let second = store.start("reviewer", "Review the checks").unwrap();
    let third = store.start("builder", "No events").unwrap();
    let mut detail = TraceEvent {
        at: first.started_at,
        session_id: first.id.clone(),
        attempt_id: "attempt-1".into(),
        agent: "builder".into(),
        kind: "tool_finished".into(),
        detail: r#"{"input_tokens":17,"output_tokens":5}"#.into(),
        revision: None,
    };
    store
        .append(&TraceEvent {
            detail: "token=seed-secret".into(),
            ..detail.clone()
        })
        .unwrap();
    detail.detail = r#"{"input_tokens":17,"output_tokens":3}"#.into();
    store.append(&detail).unwrap();
    store.finish(&first.id, TraceOutcome::Completed).unwrap();
    let later = TraceEvent {
        at: second.started_at,
        session_id: second.id.clone(),
        kind: "note".into(),
        detail: "kept".into(),
        ..detail.clone()
    };
    for _ in 0..3 {
        store.append(&later).unwrap();
    }
    store.finish(&second.id, TraceOutcome::Failed).unwrap();
    let _ = &third;
    (first.id, second.id, third.id)
}

/// The summary page reports bounded sizes and event counts, never events.
fn assert_page_shape(page: &Value, expected_counts: &[usize], total: usize) {
    assert_eq!(page["total"], total);
    let sessions = page["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), expected_counts.len());
    for (session, count) in sessions.iter().zip(expected_counts) {
        assert_eq!(session["event_count"], *count);
        assert!(
            session.get("events").is_none(),
            "a summary must not carry events"
        );
        assert!(
            session.get("metadata").is_none(),
            "a summary must not carry materialized metadata"
        );
    }
}

#[test]
fn summaries_are_bounded_pages_without_events() {
    let store = TraceStore::open_in_memory().unwrap();
    let (first, _second, _third) = seed(&store);

    let page = serde_json::to_value(store.list_summaries(2, 0).unwrap()).unwrap();
    assert_page_shape(&page, &[2, 3], 3);
    assert_eq!(page["limit"], 2);
    assert_eq!(page["offset"], 0);
    assert_eq!(page["sessions"][0]["id"], first);

    let page = serde_json::to_value(store.list_summaries(2, 2).unwrap()).unwrap();
    assert_page_shape(&page, &[0], 3);

    // An out-of-range offset is an empty page, never an error or a full list.
    let page = serde_json::to_value(store.list_summaries(2, 99).unwrap()).unwrap();
    assert_page_shape(&page, &[], 3);

    // An oversized request is clamped, so one query cannot return everything.
    let page = store.list_summaries(usize::MAX, 0).unwrap();
    assert!(page.sessions.len() <= 3);
    assert_eq!(page.total, 3);
    assert_eq!(
        page.limit,
        page.limit.min(harness::traces::SUMMARY_LIMIT_MAX)
    );
}

#[test]
fn the_selected_detail_and_redacted_exports_stay_complete() {
    let store = TraceStore::open_in_memory().unwrap();
    let (first, _second, _third) = seed(&store);

    let detail = store.get(&first).unwrap().unwrap();
    assert_eq!(detail.events.len(), 2);
    assert_eq!(detail.events[0].detail, "token=[redacted]");
    assert_eq!(detail.metadata["input_tokens"], 17);

    let jsonl = store.export_jsonl(&first).unwrap();
    let records: Vec<Value> = jsonl
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(records.len(), 3);
    assert_eq!(records[0]["type"], "session");
    assert_eq!(records[1]["detail"], "token=[redacted]");
    assert_eq!(
        records[2]["detail"],
        r#"{"input_tokens":17,"output_tokens":3}"#
    );
    for text in [jsonl, store.export_markdown(&first).unwrap()] {
        assert!(!text.contains("seed-secret"));
        assert!(text.contains("token=[redacted]"));
    }
}

#[test]
fn summaries_route_is_bounded_and_the_full_list_stays_complete() {
    let dir = Controller::scratch("m111-trace-summaries");
    std::fs::create_dir_all(&dir).unwrap();
    let controller = Controller::open_fixture(&dir, 1).unwrap();
    let (first, _second, _third) = seed(&controller.traces);
    let api = Api::new(Arc::new(controller));

    let (status, body) = api.handle("GET", "/api/traces/summaries?limit=2&offset=0", "");
    assert_eq!(status, 200);
    let page: Value = serde_json::from_str(&body).unwrap();
    assert_page_shape(&page, &[2, 3], 3);
    assert_eq!(page["sessions"][0]["id"], first);

    // A missing bound falls back to the default page size.
    let (status, body) = api.handle("GET", "/api/traces/summaries", "");
    assert_eq!(status, 200);
    let page: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(page["limit"], harness::traces::TRACE_SUMMARY_PAGE_SIZE);

    // The pre-existing full list contract is unchanged for existing clients.
    let (status, body) = api.handle("GET", "/api/traces", "");
    assert_eq!(status, 200);
    let traces: Value = serde_json::from_str(&body).unwrap();
    let traces = traces.as_array().unwrap();
    assert_eq!(traces.len(), 3);
    assert_eq!(traces[0]["events"].as_array().unwrap().len(), 2);
}

#[test]
fn a_targeted_lookup_finds_a_trace_beyond_the_first_page() {
    let store = TraceStore::open_in_memory().unwrap();
    // One page holds 50 sessions; the targeted lookup must not depend on it.
    let mut ids = Vec::new();
    for index in 0..=harness::traces::TRACE_SUMMARY_PAGE_SIZE {
        let session = store.start("builder", &format!("goal {index}")).unwrap();
        store.finish(&session.id, TraceOutcome::Unknown).unwrap();
        ids.push(session.id);
    }
    let last = ids.last().unwrap().clone();

    let page = store
        .list_summaries(harness::traces::TRACE_SUMMARY_PAGE_SIZE, 0)
        .unwrap();
    assert_eq!(page.total, ids.len());
    assert!(page.sessions.iter().all(|summary| summary.id != last));

    let found = store.find_summary(&last).unwrap().expect("beyond page one");
    assert_eq!(found.id, last);
    assert_eq!(found.event_count, 0);
    assert!(store.find_summary("missing").unwrap().is_none());
}

#[test]
fn invalid_bounds_are_rejected_and_an_oversized_offset_reads_no_page() {
    let dir = Controller::scratch("m111-trace-summaries-bounds");
    std::fs::create_dir_all(&dir).unwrap();
    let controller = Controller::open_fixture(&dir, 1).unwrap();
    let (first, _second, _third) = seed(&controller.traces);
    let api = Api::new(Arc::new(controller));

    for query in ["offset=abc", "offset=-1", "limit=abc", "limit=0x10"] {
        let (status, _) = api.handle("GET", &format!("/api/traces/summaries?{query}"), "");
        assert_eq!(status, 400, "{query} must not fall back to a first page");
    }

    // An oversized but valid offset is an empty page, never the first one.
    let (status, body) = api.handle("GET", "/api/traces/summaries?limit=50&offset=999999", "");
    assert_eq!(status, 200);
    let page: Value = serde_json::from_str(&body).unwrap();
    assert_page_shape(&page, &[], 3);

    // The targeted lookup answers one session without reading the global page.
    let (status, body) = api.handle("GET", &format!("/api/traces/summaries?session={first}"), "");
    assert_eq!(status, 200);
    let page: Value = serde_json::from_str(&body).unwrap();
    assert_page_shape(&page, &[2], 1);
    assert_eq!(page["sessions"][0]["id"], first);
    let (status, body) = api.handle("GET", "/api/traces/summaries?session=missing", "");
    assert_eq!(status, 200);
    let page: Value = serde_json::from_str(&body).unwrap();
    assert_page_shape(&page, &[], 0);
}

#[cfg(all(feature = "surrealdb", not(target_os = "android")))]
#[test]
fn summaries_are_identical_on_the_embedded_surreal_backend() {
    let dir = Controller::scratch("m111-trace-summaries-surreal");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("storage.toml"), "backend = 'surreal-embedded'\n").unwrap();
    let controller = Arc::new(Controller::open_fixture(&dir, 1).unwrap());
    let (status, body) = Api::new(controller.clone()).handle("GET", "/api/health", "");
    assert_eq!(status, 200);
    let health: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(health["storage"]["backend"], "surreal-embedded");

    let (first, second, third) = seed(&controller.traces);
    let page = controller.traces.list_summaries(2, 0).unwrap();
    assert_eq!(page.total, 3);
    assert_eq!(page.sessions.len(), 2);
    assert_eq!(page.sessions[0].id, first);
    assert_eq!(page.sessions[0].event_count, 2);
    assert_eq!(page.sessions[1].event_count, 3);
    let page = controller.traces.list_summaries(2, 2).unwrap();
    assert_eq!(page.sessions.len(), 1);
    assert_eq!(page.sessions[0].id, third);
    assert_eq!(page.sessions[0].event_count, 0);
    let page = controller.traces.list_summaries(usize::MAX, 0).unwrap();
    assert!(page.sessions.len() <= harness::traces::SUMMARY_LIMIT_MAX);

    // An oversized offset is an empty page with the full total, never page one.
    let page = controller.traces.list_summaries(2, 99).unwrap();
    assert_eq!(page.sessions.len(), 0);
    assert_eq!(page.total, 3);
    // The targeted lookup is independent of the global page and bounded.
    let found = controller
        .traces
        .find_summary(&first)
        .unwrap()
        .expect("target");
    assert_eq!(found.id, first);
    assert_eq!(found.event_count, 2);
    assert!(controller.traces.find_summary(&third).unwrap().is_some());
    assert!(controller.traces.find_summary("missing").unwrap().is_none());

    // Detail and exports stay complete and redacted on this backend too.
    let detail = controller.traces.get(&first).unwrap().unwrap();
    assert_eq!(detail.events.len(), 2);
    assert_eq!(detail.events[0].detail, "token=[redacted]");
    assert_eq!(detail.metadata["input_tokens"], 17);
    let jsonl = controller.traces.export_jsonl(&first).unwrap();
    assert!(!jsonl.contains("seed-secret"));
    let _ = second;
}
