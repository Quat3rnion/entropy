//! M1.2 acceptance: atomic whole-file claims, concurrent distinct claims,
//! stale-generation rejection, fresh read on handoff, and durable storage.

use harness::fixture::DisposableRepo;
use harness::store::{ClaimStore, SqliteStore};
use harness::types::{file_revision, ClaimError};
use harness::workspace::Workspace;
use std::sync::Arc;
use std::thread;

#[test]
fn eight_workers_claiming_one_file_produce_exactly_one_owner() {
    let repo = DisposableRepo::new("m1-2-race");
    let ws = Arc::new(repo.workspace());
    let mut handles = Vec::new();
    for i in 0..8 {
        let ws = Arc::clone(&ws);
        handles.push(thread::spawn(move || {
            ws.claim("app.rs", &format!("worker-{i}"))
        }));
    }
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(
        results.iter().filter(|r| r.is_ok()).count(),
        1,
        "exactly one atomic claim may win"
    );
    assert!(results
        .iter()
        .any(|r| matches!(r, Err(ClaimError::Conflict { .. }))));
    assert_eq!(ws.claims().unwrap().len(), 1);
}

#[test]
fn distinct_files_can_be_claimed_at_the_same_time() {
    let repo = DisposableRepo::new("m1-2-distinct");
    let ws = Arc::new(repo.workspace());
    let a = Arc::clone(&ws);
    let b = Arc::clone(&ws);
    let ta = thread::spawn(move || a.claim("app.rs", "A"));
    let tb = thread::spawn(move || b.claim("parser.rs", "B"));
    assert!(ta.join().unwrap().is_ok());
    assert!(tb.join().unwrap().is_ok());
    assert_eq!(ws.claims().unwrap().len(), 2);
}

#[test]
fn stale_generation_is_rejected_on_handoff() {
    let repo = DisposableRepo::new("m1-2-stale");
    let ws = repo.workspace();
    let claim = ws.claim("app.rs", "A").unwrap();
    assert_eq!(claim.generation, 0);

    let stale = ws.handoff("app.rs", "B", 7);
    assert!(matches!(
        stale,
        Err(ClaimError::StaleGeneration {
            expected: 7,
            actual: 0,
            ..
        })
    ));

    let fresh = ws.handoff("app.rs", "B", claim.generation).unwrap();
    assert_eq!(fresh.generation, 1);
    assert_eq!(fresh.owner, "B");
    assert_eq!(ws.claim_state("app.rs").unwrap().unwrap().owner, "B");
}

#[test]
fn handoff_takes_a_fresh_read_of_the_file() {
    let repo = DisposableRepo::new("m1-2-fresh");
    let ws = repo.workspace();
    let claim = ws.claim("app.rs", "A").unwrap();
    let old_revision = claim.base_revision.clone();

    repo.write("app.rs", "pub fn add(a: i32, b: i32) -> i32 { a * b }\n");
    let on_disk = file_revision(&repo.root, "app.rs").unwrap();
    assert_ne!(on_disk, old_revision);

    let next = ws.handoff("app.rs", "B", claim.generation).unwrap();
    assert_eq!(
        next.base_revision, on_disk,
        "successor must start from disk"
    );
}

#[test]
fn sqlite_store_keeps_claims_across_reopen() {
    let repo = DisposableRepo::new("m1-2-durable");
    let db = repo.path("claims.db");
    let store = Arc::new(SqliteStore::open(&db).unwrap());
    let ws = Workspace::with_store(repo.root.clone(), store.clone());
    let claim = ws.claim("app.rs", "A").unwrap();

    let reopened = SqliteStore::open(&db).unwrap();
    assert_eq!(reopened.get("app.rs").unwrap().unwrap(), claim);
    assert!(reopened
        .insert(&claim)
        .is_err_and(|e| matches!(e, ClaimError::Conflict { .. })));

    let second_ws = Workspace::with_store(repo.root.clone(), Arc::new(reopened));
    assert!(matches!(
        second_ws.handoff("app.rs", "B", claim.generation + 9),
        Err(ClaimError::StaleGeneration { .. })
    ));
}

#[test]
fn sqlite_store_guards_same_path_inserts() {
    let repo = DisposableRepo::new("m1-2-sqlite-race");
    let store = Arc::new(SqliteStore::open_in_memory().unwrap());
    let ws = Arc::new(Workspace::with_store(repo.root.clone(), store));
    let mut handles = Vec::new();
    for i in 0..6 {
        let ws = Arc::clone(&ws);
        handles.push(thread::spawn(move || ws.claim("app.rs", &format!("w{i}"))));
    }
    let wins: usize = handles
        .into_iter()
        .map(|h| h.join().unwrap().is_ok() as usize)
        .sum();
    assert_eq!(wins, 1);
}
