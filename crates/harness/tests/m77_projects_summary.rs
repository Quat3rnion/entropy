//! M7.36: GET /api/projects/summary returns one row per project with card
//! counts, running and stalled cards, active sessions, pending interactions,
//! repository state and sandbox settings. A part that cannot be read is null,
//! never zero.

use harness::controller::Controller;
use harness::git_projects::locate;
use harness::server::Api;
use harness::types::scratch_root;
use serde_json::Value;
use std::process::Command;
use std::sync::{Arc, Mutex};

// Api::new reads ENTROPY_REQUIRE_AUTH; the tests in this file must not overlap.
static ENV_LOCK: Mutex<()> = Mutex::new(());
use uuid::Uuid;

fn git(dir: &std::path::Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn make_repo() -> std::path::PathBuf {
    let root = scratch_root().join(format!("m77-checkout-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q", "-b", "trunk"]);
    git(&root, &["config", "user.email", "test@entropy.local"]);
    git(&root, &["config", "user.name", "Entropy Test"]);
    std::fs::write(root.join("README.md"), "hello\n").unwrap();
    git(&root, &["add", "README.md"]);
    git(&root, &["commit", "-q", "-m", "init"]);
    root
}

fn summary(api: &Api) -> Vec<Value> {
    let (status, body) = api.handle("GET", "/api/projects/summary", "");
    assert_eq!(status, 200, "{body}");
    serde_json::from_str::<Vec<Value>>(&body).unwrap()
}

fn row<'a>(rows: &'a [Value], id: &str) -> &'a Value {
    rows.iter().find(|r| r["id"] == id).expect("project row")
}

#[test]
fn summary_counts_cards_sessions_and_repo_state_per_project() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m77-summary"), 1).unwrap());
    let api = Api::new(controller.clone());

    // Project A: a checkout, a running card, a ready card, a draft and a live session.
    let a = controller.board.create_project("alpha").unwrap();
    let checkout = make_repo();
    locate(&controller.board, &a.id, checkout.to_str().unwrap()).unwrap();
    let run = controller
        .board
        .create_card(&a.id, "run me", "body", 3, &[])
        .unwrap();
    controller.board.ready(&run.id).unwrap();
    let tick = controller.tick_external(&a.id).unwrap();
    assert!(tick.reserved.contains(&run.id));
    let ready = controller
        .board
        .create_card(&a.id, "waits", "body", 1, &[])
        .unwrap();
    let _ = ready;
    controller
        .board
        .create_card(&a.id, "draft", "body", 1, &[])
        .unwrap();
    let live = controller.sessions.create("coder", &a.id, "goal").unwrap();
    let ended = controller.sessions.create("coder", &a.id, "older").unwrap();
    controller
        .sessions
        .set_status(&ended.id, harness::sessions::SessionStatus::Completed)
        .unwrap();
    let _ = live;

    // Project B: nothing at all, no directory.
    let b = controller.board.create_project("beta").unwrap();

    let rows = summary(&api);
    let ra = row(&rows, &a.id);
    assert_eq!(ra["name"], "alpha");
    assert!(ra["directory"].as_str().unwrap().contains("m77-checkout"));
    assert_eq!(ra["repo"]["branch"], "trunk");
    assert_eq!(ra["repo"]["dirty"], false);
    let by_status = ra["cards"]["by_status"].as_object().unwrap();
    assert_eq!(by_status["running"], 1, "{by_status:?}");
    let total: u64 = by_status.values().map(|v| v.as_u64().unwrap()).sum();
    assert_eq!(total, 3, "{by_status:?}");
    assert_eq!(ra["running"], 1);
    // The reserved attempt has no worker, but it is inside the 10 minute window.
    assert_eq!(ra["stalled"], 0);
    assert_eq!(ra["sessions_active"], 1);
    assert_eq!(ra["interactions_pending"], 0);
    assert!(ra["last_activity_at"].is_string(), "{ra}");
    assert_eq!(ra["sandbox"]["mode"], "required");
    assert_eq!(ra["sandbox"]["network"], "none");
    assert!(ra["errors"].as_object().unwrap().is_empty(), "{ra}");

    let rb = row(&rows, &b.id);
    assert!(rb["directory"].is_null());
    // No directory: repository state is unknown (null), not a clean tree.
    assert!(rb["repo"].is_null());
    assert!(rb["cards"]["by_status"].as_object().unwrap().is_empty());
    assert_eq!(rb["running"], 0);
    assert_eq!(rb["sessions_active"], 0);
    assert!(rb["last_activity_at"].is_null());

    // A dirty checkout is reported as dirty.
    std::fs::write(checkout.join("new.txt"), "x\n").unwrap();
    let rows = summary(&api);
    let ra = row(&rows, &a.id);
    assert_eq!(ra["repo"]["dirty"], true);
    assert_eq!(ra["repo"]["changed_files"], 1);

    // A directory that is no longer a Git checkout: null with the reason.
    std::fs::remove_dir_all(checkout.join(".git")).unwrap();
    let rows = summary(&api);
    let ra = row(&rows, &a.id);
    assert!(ra["repo"].is_null());
    assert!(ra["errors"]["repo"].is_string(), "{ra}");
    std::fs::remove_dir_all(&checkout).ok();
}

#[test]
fn summary_is_a_viewer_read() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("ENTROPY_REQUIRE_AUTH", "1");
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m77-role"), 1).unwrap());
    controller
        .auth
        .set_password("viewer", harness::auth::Role::Viewer, "viewer-secret")
        .unwrap();
    let viewer = controller
        .auth
        .authenticate("viewer", "viewer-secret")
        .unwrap()
        .unwrap();
    let api = Api::new(controller);
    let (status, _) = api.handle_with_auth("GET", "/api/projects/summary", "", None);
    assert_eq!(status, 401);
    let (status, body) =
        api.handle_with_auth("GET", "/api/projects/summary", "", Some(&viewer.token));
    std::env::remove_var("ENTROPY_REQUIRE_AUTH");
    assert_eq!(status, 200, "{body}");
    assert_eq!(body, "[]");
}
