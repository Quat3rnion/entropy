//! 6.11: scale profiling of vector ranking and classic recall over 10,000
//! disposable entries. Timings print to stderr; budgets guard against
//! regressions. Fixed-set recall, project isolation and touch semantics are
//! asserted, so an optimization that changes results fails here.

use crate::docs_cache::search::{cosine_similarity, rank_vector_candidates, VECTOR_FETCH_LIMIT};
use crate::docs_cache::store::{CheckState, DocsStore, SourceKind, VersionOrigin, VersionState};
use crate::memory::MemoryStore;
use crate::memory_graph::{
    MemoryEntry, MemoryEvidence, MemoryFilter, MemoryGraphStore, MemoryKind, MemoryScope,
    MemoryStatus,
};
use std::time::{Duration, Instant};
use uuid::Uuid;

// Budgets are calibration guards, not performance claims: they must stay
// below the baseline measurement so a regression fails the suite.
const RANKING_BUDGET: Duration = Duration::from_millis(400);
const RECALL_BUDGET: Duration = Duration::from_millis(1500);
const HISTORY_BUDGET: Duration = Duration::from_millis(1500);

fn report(name: &str, elapsed: Duration) {
    eprintln!("scale611 {name}: {:.1} ms", elapsed.as_secs_f64() * 1e3);
}

/// Deterministic pseudo-random vector, so fixtures never drift between runs.
fn fixture_vector(seed: u32, dim: usize) -> Vec<f32> {
    let mut state = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
    (0..dim)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            ((state >> 8) as f32 / 16_777_216.0) - 1.0
        })
        .collect()
}

fn scratch_dir(name: &str) -> std::path::PathBuf {
    let dir = crate::types::scratch_root().join(format!("scale611-{name}-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct Scratch(std::path::PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// ---------- 6.11a: vector ranking over 10,000 candidates ----------

#[test]
fn vector_ranking_at_10k_matches_the_reference_ranking() {
    let store = DocsStore::open_in_memory().unwrap();
    let library = store
        .add_library("scale", SourceKind::Local, "/nowhere")
        .unwrap();
    let version = store
        .ensure_version(
            library.id,
            "local",
            VersionState::Indexed,
            VersionOrigin::Manual,
        )
        .unwrap();
    // 10,000 one-chunk pages: short unique text so each page yields one
    // chunk, and the fixture stays disposable.
    let seeded = Instant::now();
    for i in 0..10_000usize {
        store
            .store_page(
                version,
                &format!("p{i:05}.md"),
                "text/markdown",
                &format!("Page {i}"),
                &format!("# Page {i}\n\nScale filler text {i} for the ranking fixture.\n"),
                None,
                None,
                CheckState::Ok,
            )
            .unwrap();
    }
    report("docs-seed-10k-pages", seeded.elapsed());
    let chunked = Instant::now();
    let chunks = store
        .chunks_needing_vectors("model-x", library.id, None, 10_000)
        .unwrap();
    assert_eq!(chunks.len(), 10_000, "the fixture must hold 10,000 chunks");
    let query = fixture_vector(12_345, 64);
    let mut candidates: Vec<(i64, Vec<f32>)> = Vec::with_capacity(chunks.len());
    for (ordinal, (chunk_id, _, _)) in chunks.iter().enumerate() {
        // The first 40 chunks point near the query direction, so the fixed
        // set of reachable hits is known and deterministic.
        let vector = if ordinal < 40 {
            let mut aligned: Vec<f32> = query.iter().map(|q| q * 0.95).collect();
            let noise = fixture_vector(ordinal as u32 + 777, 64);
            for (slot, value) in aligned.iter_mut().zip(noise) {
                *slot += value * 0.05;
            }
            aligned
        } else {
            fixture_vector(ordinal as u32 + 1, 64)
        };
        store
            .store_vector(*chunk_id, "model-x", 64, &vector)
            .unwrap();
        candidates.push((*chunk_id, vector));
    }
    report("docs-seed-10k-vectors", chunked.elapsed());

    let ranked = Instant::now();
    let mut best = Vec::new();
    for _ in 0..5 {
        best = rank_vector_candidates(&query, &candidates, VECTOR_FETCH_LIMIT);
    }
    report("vector-rank-10k", ranked.elapsed() / 5);
    assert!(ranked.elapsed() / 5 < RANKING_BUDGET);
    assert_eq!(best.len(), VECTOR_FETCH_LIMIT);

    // The reference is the untouched per-candidate formula: identical
    // ranking proves the optimized path did not reduce recall.
    let mut reference: Vec<(f64, i64)> = candidates
        .iter()
        .map(|(chunk_id, vector)| (cosine_similarity(&query, vector), *chunk_id))
        .collect();
    reference.sort_by(|left, right| {
        right
            .0
            .partial_cmp(&left.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.1.cmp(&right.1))
    });
    let reference: Vec<i64> = reference
        .into_iter()
        .take(VECTOR_FETCH_LIMIT)
        .map(|(_, chunk_id)| chunk_id)
        .collect();
    assert_eq!(best, reference, "ranking must match the reference exactly");
    // Recall on the fixed set: the 40 aligned chunks must fill the top 40.
    let mut aligned: Vec<i64> = chunks.iter().take(40).map(|(id, _, _)| *id).collect();
    aligned.sort();
    let mut top: Vec<i64> = best.iter().take(40).copied().collect();
    top.sort();
    assert_eq!(top, aligned, "the aligned fixed set must rank first");
}

// ---------- 6.11b: classic recall over 10,000 entries ----------

fn graph_entry(
    title: &str,
    body: &str,
    scope: MemoryScope,
    status: MemoryStatus,
    pinned: bool,
    access_count: u64,
) -> MemoryEntry {
    let now = chrono::Utc::now();
    MemoryEntry {
        id: format!("mem-{}", Uuid::new_v4()),
        title: title.to_string(),
        body: body.to_string(),
        kind: MemoryKind::Fact,
        scope,
        tags: Vec::new(),
        source: "session:scale611".to_string(),
        evidence: Vec::<MemoryEvidence>::new(),
        salience: 0.5,
        confidence: 0.5,
        status,
        superseded_by: None,
        pinned,
        access_count,
        created_at: now,
        updated_at: now,
        last_accessed: None,
    }
}

fn seed_graph(path: &std::path::Path, entries: &[MemoryEntry]) {
    let mut conn = rusqlite::Connection::open(path).unwrap();
    conn.execute_batch(
        "PRAGMA journal_mode=WAL;
         CREATE TABLE IF NOT EXISTS memory_entries (
             id TEXT PRIMARY KEY, kind TEXT NOT NULL, scope_kind TEXT NOT NULL,
             scope_id TEXT, status TEXT NOT NULL, title TEXT NOT NULL,
             salience REAL NOT NULL, updated_at TEXT NOT NULL, data TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS memory_links (
             from_id TEXT NOT NULL, to_id TEXT NOT NULL, kind TEXT NOT NULL,
             weight REAL NOT NULL, note TEXT NOT NULL, created_at TEXT NOT NULL,
             PRIMARY KEY (from_id, to_id, kind)
         );
         CREATE TABLE IF NOT EXISTS dream_runs (
             id TEXT PRIMARY KEY, scope TEXT NOT NULL, phase TEXT NOT NULL,
             sources TEXT NOT NULL, created TEXT NOT NULL, proposals TEXT NOT NULL,
             preimages TEXT NOT NULL, applied INTEGER NOT NULL,
             summary TEXT NOT NULL, created_at TEXT NOT NULL
         );",
    )
    .unwrap();
    let tx = conn.transaction().unwrap();
    for entry in entries {
        let kind = serde_json::to_value(entry.kind).unwrap();
        let status = serde_json::to_value(entry.status).unwrap();
        let (scope_kind, scope_id) = match &entry.scope {
            MemoryScope::Global => ("global", None),
            MemoryScope::Project { id } => ("project", Some(id.as_str())),
            MemoryScope::Agent { id } => ("agent", Some(id.as_str())),
            MemoryScope::Session { id } => ("session", Some(id.as_str())),
        };
        tx.execute(
            "INSERT INTO memory_entries (id, kind, scope_kind, scope_id, status, title, salience, updated_at, data)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            rusqlite::params![
                entry.id,
                kind.as_str().unwrap(),
                scope_kind,
                scope_id,
                status.as_str().unwrap(),
                entry.title,
                entry.salience,
                entry.updated_at.to_rfc3339(),
                serde_json::to_string(entry).unwrap(),
            ],
        )
        .unwrap();
    }
    tx.commit().unwrap();
}

#[test]
fn recall_at_10k_keeps_the_fixed_set_isolation_and_touches_once() {
    let scratch = Scratch(scratch_dir("recall"));
    let path = scratch.0.join("memory.db");
    let alpha = MemoryScope::Project {
        id: "proj-alpha".into(),
    };
    let beta = MemoryScope::Project {
        id: "proj-beta".into(),
    };
    let mut entries = Vec::with_capacity(10_000);
    let mut needles = |scope: &MemoryScope, count: usize, status: MemoryStatus| -> Vec<String> {
        (0..count)
            .map(|j| {
                let entry = graph_entry(
                    &format!("zintricate needle {j}"),
                    &format!("zintricate detail text {j}"),
                    scope.clone(),
                    status,
                    false,
                    0,
                );
                let id = entry.id.clone();
                entries.push(entry);
                id
            })
            .collect::<Vec<String>>()
    };
    let mut alpha_needles = needles(&alpha, 8, MemoryStatus::Active);
    let _beta_needles = needles(&beta, 6, MemoryStatus::Active);
    let _global_needles = needles(&MemoryScope::Global, 6, MemoryStatus::Active);
    let _retracted = needles(&alpha, 4, MemoryStatus::Retracted);
    // Fillers: 6,676 alpha, 2,000 beta, 1,000 global, 300 inactive. Some
    // alpha fillers are pinned or frequently accessed so scores vary.
    for i in 0..6_676usize {
        entries.push(graph_entry(
            &format!("alpha filler {i}"),
            &format!("unrelated body text {i}"),
            alpha.clone(),
            MemoryStatus::Active,
            i % 97 == 0,
            (i % 23) as u64,
        ));
    }
    for i in 0..2_000usize {
        entries.push(graph_entry(
            &format!("beta filler {i}"),
            &format!("unrelated body text {i}"),
            beta.clone(),
            MemoryStatus::Active,
            false,
            0,
        ));
    }
    for i in 0..1_000usize {
        entries.push(graph_entry(
            &format!("global filler {i}"),
            &format!("unrelated body text {i}"),
            MemoryScope::Global,
            MemoryStatus::Active,
            false,
            0,
        ));
    }
    for i in 0..150usize {
        entries.push(graph_entry(
            &format!("retracted filler {i}"),
            &format!("unrelated body text {i}"),
            MemoryScope::Global,
            MemoryStatus::Retracted,
            false,
            0,
        ));
        entries.push(graph_entry(
            &format!("superseded filler {i}"),
            &format!("unrelated body text {i}"),
            MemoryScope::Global,
            MemoryStatus::Superseded,
            false,
            0,
        ));
    }
    assert_eq!(entries.len(), 10_000);
    let seeded = Instant::now();
    seed_graph(&path, &entries);
    report("graph-seed-10k", seeded.elapsed());
    let store = MemoryGraphStore::open(&path).unwrap();

    let filter = MemoryFilter {
        scope: Some(alpha.clone()),
        ..MemoryFilter::default()
    };
    let mut first = Vec::new();
    let started = Instant::now();
    for _ in 0..3 {
        first = store.recall("zintricate", &filter).unwrap();
    }
    let elapsed = started.elapsed() / 3;
    report("recall-10k-scoped", elapsed);
    assert!(elapsed < RECALL_BUDGET);

    // Fixed set: exactly the eight active alpha needles, in a stable order.
    alpha_needles.sort();
    let mut recalled: Vec<String> = first.iter().map(|hit| hit.entry.id.clone()).collect();
    recalled.sort();
    assert_eq!(
        recalled, alpha_needles,
        "scoped recall must return exactly the fixed alpha set"
    );
    // Each returned hit is touched exactly once per recall.
    for hit in &first {
        let stored = store.get(&hit.entry.id).unwrap().unwrap();
        assert_eq!(stored.access_count, 3, "each of three recalls touches once");
    }
    // Isolation and inactive exclusion at scale: a wide recall must return
    // every active needle of every scope and never a retracted one.
    let wide = store
        .recall(
            "zintricate",
            &MemoryFilter {
                limit: 50,
                ..MemoryFilter::default()
            },
        )
        .unwrap();
    assert_eq!(
        wide.len(),
        20,
        "all twenty active needles, no retracted ones"
    );
    for hit in &wide {
        assert!(
            hit.entry.title.starts_with("zintricate"),
            "a non-match leaked into recall"
        );
        assert_eq!(hit.entry.status, MemoryStatus::Active);
    }
    // The beta needles must stay unreachable through the alpha scope.
    let scoped_wide = store
        .recall(
            "zintricate",
            &MemoryFilter {
                scope: Some(beta.clone()),
                limit: 50,
                ..MemoryFilter::default()
            },
        )
        .unwrap();
    assert_eq!(
        scoped_wide.len(),
        6,
        "beta scope returns only the beta needles"
    );
}

// ---------- 6.11c: classic history search over 10,000 rows per project ----------

#[test]
fn search_history_at_10k_stays_isolated() {
    let scratch = Scratch(scratch_dir("history"));
    let path = scratch.0.join("memory.db");
    let mut conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS memory_items (
             id TEXT PRIMARY KEY, kind TEXT NOT NULL
                 CHECK (kind IN ('project', 'private', 'global')),
             project TEXT NOT NULL, owner TEXT NOT NULL,
             source TEXT NOT NULL, revision INTEGER NOT NULL, text TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS memory_history (
             id TEXT PRIMARY KEY, project TEXT NOT NULL, owner TEXT NOT NULL,
             session TEXT NOT NULL, revision INTEGER NOT NULL, text TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS memory_history_scope ON memory_history(project, owner);",
    )
    .unwrap();
    let tx = conn.transaction().unwrap();
    for (project, owner) in [("proj-a", "user-a"), ("proj-b", "user-b")] {
        for i in 0..10_000usize {
            let text = if i < 5 {
                format!("qxneedle{project} line {i}")
            } else {
                format!("filler transcript line {project} {i}")
            };
            tx.execute(
                "INSERT INTO memory_history (id, project, owner, session, revision, text)
                 VALUES (?1, ?2, ?3, ?4, 1, ?5)",
                rusqlite::params![
                    Uuid::new_v4().to_string(),
                    project,
                    owner,
                    "session-1",
                    text
                ],
            )
            .unwrap();
        }
    }
    tx.commit().unwrap();
    drop(conn);
    let store = MemoryStore::open(&path).unwrap();
    let view = store.view("proj-a", "user-a");
    let started = Instant::now();
    let hits = view.search_history("qxneedle").unwrap();
    report("history-search-10k", started.elapsed());
    assert!(started.elapsed() < HISTORY_BUDGET);
    assert_eq!(hits.len(), 5, "only project A rows match");
    for hit in &hits {
        assert!(hit.text.contains("proj-a"), "project isolation leaked");
    }
    let peer = store.view("proj-b", "user-b");
    let hits = peer.search_history("qxneedle").unwrap();
    assert_eq!(hits.len(), 5, "only project B rows match");
    for hit in &hits {
        assert!(hit.text.contains("proj-b"), "project isolation leaked");
    }
}
