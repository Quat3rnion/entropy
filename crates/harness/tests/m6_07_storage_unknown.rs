//! 6.07: a failed storage read reports unknown state, never an empty list.
//!
//! Fault fixtures are disposable: a corrupt SQLite row, a failing claim store.
//! No external access.

use harness::attribution::reconstruct;
use harness::controller::Controller;
use harness::server::Api;
use harness::store::{ClaimStore, MemoryStore};
use harness::types::{ClaimError, FileClaim};
use harness::workspace::Workspace;
use std::sync::Arc;

fn parsed(body: &str) -> serde_json::Value {
    serde_json::from_str(body).unwrap_or(serde_json::Value::Null)
}

/// A claim store whose list read fails: the claims are unknown, not absent.
#[derive(Debug)]
struct FaultyList(Arc<MemoryStore>);

impl ClaimStore for FaultyList {
    fn insert(&self, claim: &FileClaim) -> Result<(), ClaimError> {
        self.0.insert(claim)
    }
    fn get(&self, path: &str) -> Result<Option<FileClaim>, ClaimError> {
        self.0.get(path)
    }
    fn cas(&self, path: &str, expected: u64, claim: FileClaim) -> Result<(), ClaimError> {
        self.0.cas(path, expected, claim)
    }
    fn remove(&self, path: &str, expected: u64) -> Result<(), ClaimError> {
        self.0.remove(path, expected)
    }
    fn list(&self) -> Result<Vec<FileClaim>, ClaimError> {
        Err(ClaimError::Io("claims table unavailable".to_string()))
    }
}

/// A faulted claim list is reported, not answered as "nothing is claimed".
#[test]
fn faulted_claim_list_is_reported_not_empty() {
    let repo = harness::fixture::DisposableRepo::new("m607-claims");
    let ws = Workspace::with_store(
        repo.root.clone(),
        Arc::new(FaultyList(Arc::new(MemoryStore::new()))),
    );
    assert!(
        matches!(ws.claims(), Err(ClaimError::Io(_))),
        "claims() must report the storage failure"
    );
    assert!(harness::execution::claimed_paths(&ws).is_err());
}

/// Reconstruction must fail loudly on a faulted claim read instead of
/// treating every file as unclaimed.
#[test]
fn faulted_claim_read_fails_reconstruct() {
    let repo = harness::fixture::DisposableRepo::new("m607-reconstruct");
    repo.write("app.rs", "pub fn a() -> i32 { 1 }\n");
    let ws = Workspace::with_store(
        repo.root.clone(),
        Arc::new(FaultyList(Arc::new(MemoryStore::new()))),
    );
    ws.edit("card-1", "app.rs", "A", "pub fn a() -> i32 { 2 }\n")
        .unwrap();
    let checkout = repo.path("checkout");
    std::fs::create_dir_all(&checkout).unwrap();
    let err = reconstruct(&ws, "card-1", &checkout).unwrap_err();
    assert!(
        matches!(
            err,
            harness::attribution::AttributionError::Claim(ClaimError::Io(_))
        ),
        "reconstruct must surface the claim read failure, got: {err}"
    );
}

/// A wrong owner is an owner conflict, not a stale generation: the error must
/// name the holder instead of repeating one generation as both expected and actual.
#[test]
fn rebase_reports_owner_conflict_not_stale_generation() {
    let repo = harness::fixture::DisposableRepo::new("m607-rebase");
    let ws = Workspace::new(repo.root.clone());
    ws.claim("app.rs", "A").unwrap();

    let err = ws.rebase("app.rs", "B").unwrap_err();
    assert!(
        matches!(&err, ClaimError::Conflict { path, owner } if path == "app.rs" && owner == "A"),
        "owner mismatch must be a Conflict naming the holder, got: {err}"
    );
    // The claim is untouched and the true owner can still rebase.
    let state = ws.claim_state("app.rs").unwrap().unwrap();
    assert_eq!(state.owner, "A");
    assert_eq!(state.generation, 0);
}

/// A faulted override read must fail the request, not answer "no overrides".
#[test]
fn faulted_lsp_override_read_reports_error_not_empty_list() {
    let dir = Controller::scratch("m607-lsp");
    let controller = Arc::new(Controller::open_fixture(&dir, 1).unwrap());
    let api = Api::new(controller.clone());

    let (status, body) = api.handle("GET", "/api/lsp", "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body)["overrides"].as_array().unwrap().len(), 0);

    // Fault: an override row rusqlite cannot deserialize (blob in an INTEGER column).
    let conn = rusqlite::Connection::open(dir.join("lsp.db")).unwrap();
    conn.execute(
        "INSERT INTO lsp_overrides (language, command, enabled) VALUES ('rust', NULL, x'00')",
        [],
    )
    .unwrap();

    let (status, body) = api.handle("GET", "/api/lsp", "");
    assert_eq!(
        status, 500,
        "a faulted override read must report unknown state, got {status}: {body}"
    );
    assert!(parsed(&body)["error"].is_string(), "{body}");
}

/// A faulted item read must fail the request, not answer "zero queued items"
/// while the depth says otherwise.
#[test]
fn faulted_queue_item_read_reports_error_not_empty_items() {
    let dir = Controller::scratch("m607-queue");
    let controller = Arc::new(Controller::open_fixture(&dir, 1).unwrap());
    let api = Api::new(controller.clone());

    controller
        .queue
        .enqueue("prov-test", "card", "card-1", "prj-1")
        .unwrap();
    let (status, body) = api.handle("GET", "/api/queue", "");
    assert_eq!(status, 200, "{body}");
    let rows = parsed(&body).as_array().unwrap().clone();
    assert_eq!(rows[0]["depth"], 1);
    assert_eq!(rows[0]["items"].as_array().unwrap().len(), 1);

    // Fault: a queued row rusqlite cannot deserialize (blob in a TEXT column).
    let conn = rusqlite::Connection::open(dir.join("queue.db")).unwrap();
    conn.execute(
        "UPDATE provider_queue SET enqueued_at = x'00' WHERE provider_id = 'prov-test'",
        [],
    )
    .unwrap();

    let (status, body) = api.handle("GET", "/api/queue", "");
    assert_eq!(
        status, 500,
        "a faulted item read must report unknown state, got {status}: {body}"
    );
    assert!(parsed(&body)["error"].is_string(), "{body}");
}
