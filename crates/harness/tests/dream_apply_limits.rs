//! An applied sweep stays inside the entry limits and always records its run.

use chrono::Utc;
use harness::dream::{sweep, DreamOptions};
use harness::memory_graph::{
    MemoryEntry, MemoryFilter, MemoryGraphStore, MemoryKind, MemoryScope, MemoryStatus,
};

fn add(store: &MemoryGraphStore, title: &str, body: String, tags: Vec<String>) -> String {
    let now = Utc::now();
    store
        .upsert(&MemoryEntry {
            id: String::new(),
            title: title.into(),
            body,
            kind: MemoryKind::Fact,
            scope: MemoryScope::Global,
            tags,
            source: "test".into(),
            evidence: vec![],
            salience: 0.9,
            confidence: 0.9,
            status: MemoryStatus::Active,
            superseded_by: None,
            pinned: false,
            access_count: 0,
            created_at: now,
            updated_at: now,
            last_accessed: None,
        })
        .unwrap()
        .id
}

#[test]
fn applied_sweep_bounds_long_sources_and_records_the_run() {
    let store = MemoryGraphStore::open_in_memory().unwrap();
    let tags = |prefix: &str| (0..12).map(|n| format!("{prefix}{n}")).collect::<Vec<_>>();
    let mut ids = Vec::new();
    for n in 0..3 {
        ids.push(add(
            &store,
            &format!("short {n}"),
            format!("kernel dispatch timing note {n}"),
            vec![],
        ));
    }
    for (n, prefix) in ["left", "right"].into_iter().enumerate() {
        ids.push(add(
            &store,
            &format!("long {n}"),
            format!("orchard harvest {}", "x".repeat(1180)),
            tags(prefix),
        ));
    }
    let report = sweep(
        &store,
        &DreamOptions {
            min_score: 0.0,
            min_recall: 0,
            apply: true,
            ..DreamOptions::default()
        },
    )
    .expect("the sweep applies");
    assert_eq!(report.created.len(), 1, "{}", report.summary);
    let runs = store.dreams(0).unwrap();
    assert_eq!(runs.len(), 1);
    let mut preimages: Vec<&str> = runs[0].preimages.iter().map(|e| e.id.as_str()).collect();
    preimages.sort_unstable();
    let mut fitted = ids[..3].to_vec();
    fitted.sort_unstable();
    assert_eq!(preimages, fitted);
    for id in &report.created {
        let entry = store.get(id).unwrap().unwrap();
        assert!(entry.body.chars().count() <= 2000);
        assert!(entry.tags.len() <= 16);
        assert!(entry
            .evidence
            .iter()
            .all(|e| e.quote.chars().count() <= 1000));
        assert!(entry
            .evidence
            .iter()
            .all(|e| entry.body.contains(&e.source)));
    }
    // A second sweep finds no active source to consolidate again.
    assert_eq!(store.list(&MemoryFilter::default()).unwrap().len(), 3);
}

#[test]
fn a_source_is_superseded_only_when_its_text_fits() {
    let store = MemoryGraphStore::open_in_memory().unwrap();
    let ids: Vec<String> = (0..3)
        .map(|n| {
            let body = format!("orchard harvest {} end{n}", "x".repeat(800));
            add(&store, &format!("long {n}"), body, vec![])
        })
        .collect();
    let options = DreamOptions {
        min_score: 0.0,
        min_recall: 0,
        apply: true,
        ..DreamOptions::default()
    };
    let report = sweep(&store, &options).unwrap();
    assert_eq!(report.created.len(), 1, "{}", report.summary);
    let merged = store.get(&report.created[0]).unwrap().unwrap();
    assert!(merged.body.chars().count() <= 2000);
    let mut superseded = 0;
    for id in &ids {
        let source = store.get(id).unwrap().unwrap();
        if source.status == MemoryStatus::Superseded {
            superseded += 1;
            assert!(merged.body.contains(&source.body), "text was lost");
            assert!(merged.evidence.iter().any(|e| &e.source == id));
        } else {
            assert!(merged.evidence.iter().all(|e| &e.source != id));
        }
    }
    assert_eq!(superseded, 2);
    // The group that is left does not fit together, so nothing changes.
    assert!(sweep(&store, &options).unwrap().created.is_empty());
}
