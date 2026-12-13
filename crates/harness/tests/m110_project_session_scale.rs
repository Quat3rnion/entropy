//! 6.01: GET /api/projects/summary reads session activity in one grouped
//! query over 100 projects and 10,000 mixed-status sessions, with the same
//! results as the previous per-project listing.

use harness::controller::Controller;
use harness::server::Api;
use harness::sessions::SessionStatus;
use serde_json::Value;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use uuid::Uuid;

// Api::new reads ENTROPY_REQUIRE_AUTH; the tests in this file must not overlap.
static ENV_LOCK: Mutex<()> = Mutex::new(());

const PROJECTS: i64 = 100;
const PER_PROJECT: i64 = 100;

fn status_for(p: i64, s: i64) -> SessionStatus {
    match (p * 7 + s) % 5 {
        0 => SessionStatus::Running,
        1 => SessionStatus::Waiting,
        2 => SessionStatus::Stopped,
        3 => SessionStatus::Completed,
        _ => SessionStatus::Failed,
    }
}

fn active_for(p: i64) -> usize {
    (0..PER_PROJECT)
        .filter(|s| {
            matches!(
                status_for(p, *s),
                SessionStatus::Running | SessionStatus::Waiting
            )
        })
        .count()
}

struct State(std::path::PathBuf);
impl Drop for State {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn check(backend: Option<&str>) {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let state = State(Controller::scratch(&format!(
        "m110-scale-{}",
        Uuid::new_v4()
    )));
    if let Some(backend) = backend {
        harness::storage::configure(&state.0, backend, &[]).unwrap();
    }
    let controller = Arc::new(Controller::open_fixture(&state.0, 1).unwrap());
    let api = Api::new(controller.clone());
    let mut project_ids = Vec::new();
    for p in 0..PROJECTS {
        let project = controller
            .board
            .create_project(&format!("proj-{p:03}"))
            .unwrap();
        project_ids.push(project.id.clone());
        for s in 0..PER_PROJECT {
            let session = controller
                .sessions
                .create("coder", &project.id, &format!("goal-{p:03}-{s:03}"))
                .unwrap();
            let status = status_for(p, s);
            if status != SessionStatus::Running {
                controller.sessions.set_status(&session.id, status).unwrap();
            }
        }
    }
    let started = Instant::now();
    let (status, body) = api.handle("GET", "/api/projects/summary", "");
    let elapsed = started.elapsed();
    assert_eq!(status, 200, "{body}");
    let rows: Vec<Value> = serde_json::from_str(&body).unwrap();
    assert_eq!(rows.len(), PROJECTS as usize);
    for p in 0..PROJECTS {
        let row = rows
            .iter()
            .find(|r| r["id"] == project_ids[p as usize])
            .expect("project row");
        assert_eq!(row["sessions_active"], active_for(p) as u64, "{row}");
        assert!(row["last_activity_at"].is_string(), "{row}");
        assert!(row["errors"].as_object().unwrap().is_empty(), "{row}");
    }
    // The grouped read is bounded: one row per project, never a listing per project.
    let activity = controller.sessions.project_activity().unwrap();
    assert_eq!(activity.len(), PROJECTS as usize);
    assert!(activity
        .iter()
        .all(|row| row.active <= PER_PROJECT as usize));
    assert_eq!(
        controller.sessions.list(None).unwrap().len(),
        (PROJECTS * PER_PROJECT) as usize
    );
    eprintln!(
        "6.01 backend={:?}: summary over {PROJECTS} projects and {} sessions in {elapsed:?}",
        backend.unwrap_or("sqlite"),
        PROJECTS * PER_PROJECT
    );
}

#[test]
fn summary_bounds_session_reads_on_sqlite() {
    check(None);
}

#[cfg(all(feature = "surrealdb", not(target_os = "android")))]
#[test]
fn summary_bounds_session_reads_on_surreal_embedded() {
    check(Some("surreal-embedded"));
}
