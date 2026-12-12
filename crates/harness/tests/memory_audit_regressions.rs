//! Regressions for the memory audit findings: dream scope isolation, recall
//! ranking before the result limit, atomic SQLite touch, and honest restore
//! reporting. Each test drives the real memory API and fails on 658c703.

use chrono::Utc;
use harness::controller::Controller;
use harness::dream::{self, DreamOptions, DreamReport};
use harness::memory_graph::{
    DreamRun, MemoryEntry, MemoryEvidence, MemoryFilter, MemoryGraphStore, MemoryKind, MemoryScope,
    MemoryStatus,
};
use harness::server::Api;
use serde_json::Value;
use std::sync::Arc;

fn entry(title: &str, body: &str, scope: MemoryScope, access_count: u64) -> MemoryEntry {
    let now = Utc::now();
    MemoryEntry {
        id: String::new(),
        title: title.to_string(),
        body: body.to_string(),
        kind: MemoryKind::Fact,
        scope,
        tags: Vec::new(),
        source: "session:test".to_string(),
        evidence: vec![MemoryEvidence {
            quote: body.to_string(),
            source: "msg:1".to_string(),
        }],
        salience: 0.9,
        confidence: 0.9,
        status: MemoryStatus::Active,
        superseded_by: None,
        pinned: false,
        access_count,
        created_at: now,
        updated_at: now,
        last_accessed: None,
    }
}

fn parsed(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

/// Every proposal must keep its sources inside one exact scope.
fn proposals_are_scope_pure(report: &DreamReport, store: &MemoryGraphStore) -> Vec<String> {
    let mut impure = Vec::new();
    for proposal in &report.proposals {
        let mut scopes: Vec<MemoryScope> = Vec::new();
        for id in &proposal.sources {
            if let Ok(Some(item)) = store.get(id) {
                scopes.push(item.scope);
            }
        }
        if let Some(first) = scopes.first() {
            if scopes.iter().any(|scope| scope != first) {
                impure.push(format!("{}: {:?}", proposal.id, scopes));
            }
        }
    }
    impure
}

// t_5a01d541: dream consolidations must not mix scopes.
#[test]
fn dream_partitions_clusters_by_exact_scope() {
    let store = MemoryGraphStore::open_in_memory().unwrap();
    let scopes = [
        MemoryScope::Project {
            id: "p1".to_string(),
        },
        MemoryScope::Project {
            id: "p2".to_string(),
        },
        MemoryScope::Global,
    ];
    // Keep the two original ids per scope so the applied result can be checked
    // against the exact entries each scope contributed.
    let mut originals: Vec<(MemoryScope, Vec<String>)> = Vec::new();
    for (i, scope) in scopes.iter().enumerate() {
        let mut pair = Vec::new();
        for suffix in ["a", "b"] {
            let saved = store
                .upsert(&entry(
                    &format!("alpha beta {i}{suffix}"),
                    "alpha beta rollback plan",
                    scope.clone(),
                    3,
                ))
                .unwrap();
            pair.push(saved.id);
        }
        originals.push((scope.clone(), pair));
    }
    let options = DreamOptions {
        min_score: 0.5,
        min_recall: 2,
        ..DreamOptions::default()
    };

    // Preview must already keep each scope isolated.
    let preview = dream::sweep(&store, &options).unwrap();
    assert!(!preview.applied);
    let impure = proposals_are_scope_pure(&preview, &store);
    assert!(impure.is_empty(), "preview mixes scopes: {impure:#?}");

    // Apply must keep the same isolation and never supersede across scopes.
    let applied = dream::sweep(
        &store,
        &DreamOptions {
            apply: true,
            ..options
        },
    )
    .unwrap();
    assert!(applied.applied);
    let impure = proposals_are_scope_pure(&applied, &store);
    assert!(impure.is_empty(), "apply mixes scopes: {impure:#?}");

    // One consolidation per scope, each gathering exactly its own two
    // originals, and each original superseded only by its own scope's
    // consolidation.
    assert_eq!(
        applied.created.len(),
        originals.len(),
        "expected one consolidation per scope: {:?}",
        applied.created
    );
    for (scope, pair) in &originals {
        let consolidation = applied
            .created
            .iter()
            .find(|id| {
                store.get(id).ok().flatten().is_some_and(|created| {
                    let mut sources: Vec<String> =
                        created.evidence.iter().map(|e| e.source.clone()).collect();
                    let mut want = pair.clone();
                    sources.sort();
                    want.sort();
                    sources == want
                })
            })
            .unwrap_or_else(|| panic!("no consolidation for scope {scope:?}"));
        let created = store.get(consolidation).unwrap().expect("created entry");
        assert_eq!(
            created.scope, *scope,
            "consolidation {consolidation} left its scope"
        );
        assert_eq!(
            created.evidence.len(),
            2,
            "consolidation must gather exactly two sources"
        );
        for original in pair {
            let item = store
                .get(original)
                .unwrap()
                .unwrap_or_else(|| panic!("original {original}"));
            assert_eq!(
                item.superseded_by.as_ref(),
                Some(consolidation),
                "original {original} was not superseded by its own scope's consolidation"
            );
            assert_eq!(item.status, MemoryStatus::Superseded);
        }
    }
}

// t_046eabd4: recall must rank all matches before applying the result limit.
#[test]
fn recall_ranks_matches_before_limit() {
    let store = MemoryGraphStore::open_in_memory().unwrap();
    // The only match is inserted first so it is the oldest entry.
    let needle = store
        .upsert(&entry(
            "needle hidden",
            "the needle is in the haystack",
            MemoryScope::Global,
            0,
        ))
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(5));
    // Eight newer, non-matching entries fill the default limit of eight.
    for i in 0..8 {
        store
            .upsert(&entry(
                &format!("filler {i}"),
                "unrelated content",
                MemoryScope::Global,
                0,
            ))
            .unwrap();
    }
    let hits = store.recall("needle", &MemoryFilter::default()).unwrap();
    assert!(
        hits.iter().any(|hit| hit.entry.id == needle.id),
        "older exact match was dropped by the pre-ranking limit"
    );
}

// t_046eabd4: an explicit limit and the default cap still apply after ranking.
#[test]
fn recall_applies_explicit_and_default_limits() {
    let store = MemoryGraphStore::open_in_memory().unwrap();
    for i in 0..10 {
        store
            .upsert(&entry(
                &format!("keyword match {i}"),
                "keyword content",
                MemoryScope::Global,
                0,
            ))
            .unwrap();
    }
    let limited = store
        .recall(
            "keyword",
            &MemoryFilter {
                limit: 3,
                ..MemoryFilter::default()
            },
        )
        .unwrap();
    assert_eq!(limited.len(), 3, "explicit limit must cap results");
    assert!(limited
        .iter()
        .all(|hit| hit.entry.title.contains("keyword")));
    let defaulted = store.recall("keyword", &MemoryFilter::default()).unwrap();
    assert_eq!(defaulted.len(), 8, "default cap of eight still applies");
}

// t_efe01e23: concurrent touches must not lose counter updates.
#[test]
fn touch_counter_is_atomic_under_contention() {
    let store = Arc::new(MemoryGraphStore::open_in_memory().unwrap());
    let saved = store
        .upsert(&entry("counter", "body", MemoryScope::Global, 0))
        .unwrap();
    let id = saved.id.clone();
    let threads = 6;
    let touches = 500;
    let mut handles = Vec::new();
    for _ in 0..threads {
        let store = Arc::clone(&store);
        let id = id.clone();
        handles.push(std::thread::spawn(move || {
            for _ in 0..touches {
                store.touch(&id).unwrap();
            }
        }));
    }
    for handle in handles {
        handle.join().unwrap();
    }
    let final_count = store.get(&id).unwrap().unwrap().access_count;
    assert_eq!(
        final_count,
        (threads * touches) as u64,
        "touch lost updates under contention"
    );
}

// t_efe01e23: two independent connections on one file must not lose updates
// or resurrect stale rows through a read-modify-write window.
#[test]
fn touch_is_atomic_across_connections() {
    let dir = Controller::scratch("mem-touch-file");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("memory.db");
    let a = Arc::new(MemoryGraphStore::open(&path).unwrap());
    let b = Arc::new(MemoryGraphStore::open(&path).unwrap());
    let saved = a
        .upsert(&entry("counter", "body", MemoryScope::Global, 0))
        .unwrap();
    let id = saved.id.clone();

    // Two separate stores (connections) hammering the same row: no update
    // may be lost and neither connection may overwrite the other's writes.
    let mut handles = Vec::new();
    for store in [Arc::clone(&a), Arc::clone(&b)] {
        let id = id.clone();
        handles.push(std::thread::spawn(move || {
            for _ in 0..1500 {
                store.touch(&id).unwrap();
            }
        }));
    }
    for handle in handles {
        handle.join().unwrap();
    }
    let final_count = b.get(&id).unwrap().unwrap().access_count;
    assert_eq!(
        final_count, 3000,
        "touch lost updates across independent connections"
    );

    // Retraction safety: a later touch must not resurrect a retracted entry.
    b.retract(&id).unwrap();
    a.touch(&id).unwrap();
    let after = b.get(&id).unwrap().unwrap();
    assert_eq!(
        after.status,
        MemoryStatus::Retracted,
        "touch resurrected a retracted entry"
    );
    assert_eq!(after.access_count, 3001);
}

// t_b0a25b4c: restore must report actual successes and failures.
#[test]
fn restore_reports_actual_results() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("mem-restore"), 1).unwrap());
    let api = Api::new(controller.clone());

    // One real entry is a valid retract target for the run's `created` list.
    let live = controller
        .memory
        .upsert(&entry("live", "body", MemoryScope::Global, 0))
        .unwrap();
    // A valid preimage that restores cleanly.
    let good_preimage = entry("good", "restore me", MemoryScope::Global, 0);
    // An invalid preimage: empty title fails validation on upsert.
    let mut bad_preimage = entry("", "restore me", MemoryScope::Global, 0);
    bad_preimage.id = "mem-bad".to_string();

    let run = DreamRun {
        id: "dream-honest".to_string(),
        scope: MemoryScope::Global,
        phase: "full".to_string(),
        sources: vec![],
        created: vec![live.id.clone(), "mem-missing".to_string()],
        proposals: vec![],
        preimages: vec![good_preimage.clone(), bad_preimage.clone()],
        applied: true,
        summary: String::new(),
        created_at: Utc::now(),
    };
    controller.memory.record_dream(&run).unwrap();

    let (status, body) = api.handle(
        "POST",
        &format!("/api/memory/dreams/{}/restore", run.id),
        "",
    );
    assert_eq!(status, 200, "{body}");
    let result = parsed(&body);
    assert_eq!(
        result["restored"], 1,
        "only the valid preimage should be reported restored"
    );
    assert_eq!(
        result["retracted"], 1,
        "only the existing entry should be reported retracted"
    );
    let failed = result["failed"].as_array().expect("failed list");
    assert_eq!(
        failed.len(),
        2,
        "both failures must be reported: {failed:#?}"
    );
    assert!(
        failed.iter().any(|f| f["id"] == bad_preimage.id),
        "invalid preimage failure missing: {failed:#?}"
    );
    assert!(
        failed.iter().any(|f| f["id"] == "mem-missing"),
        "missing created entry failure missing: {failed:#?}"
    );
    // The invalid entry must not have been written.
    assert!(controller.memory.get("mem-bad").unwrap().is_none());
    // The live entry must actually be retracted.
    assert_eq!(
        controller.memory.get(&live.id).unwrap().unwrap().status,
        MemoryStatus::Retracted
    );
}
