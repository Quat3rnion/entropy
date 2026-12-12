//! Disposable-CLI-fixture regressions for the audit-cli findings: read/list
//! commands must not run restart recovery, `bugfix --offline` must not touch
//! the network, and `todos --ready` must not silently return nothing without
//! a plan. Each test drives the real `entropy-cli` binary over a throwaway
//! controller state directory seeded through the harness.

use harness::controller::Controller;
use harness::knowledge::Todo;
use harness::sessions::SessionStatus;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_entropy-cli"))
}

/// A local HTTP tripwire that counts every accepted connection.
fn tripwire() -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&hits);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else {
                continue;
            };
            counter.fetch_add(1, Ordering::SeqCst);
            let mut buffer = [0u8; 512];
            let _ = stream.read(&mut buffer);
            let _ = stream
                .write_all(b"HTTP/1.1 503 Service Unavailable\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
        }
    });
    (format!("http://127.0.0.1:{port}/api.json"), hits)
}

fn wait_for_hits(hits: &AtomicUsize, at_least: usize, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if hits.load(Ordering::SeqCst) >= at_least {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    hits.load(Ordering::SeqCst) >= at_least
}

/// Seed a state dir with one running session whose project is not on the
/// board, so the restart recovery sweep would mark it unknown.
fn seed_orphan_running_session(dir: &std::path::Path) -> (Controller, String) {
    let controller = Controller::open_fixture(dir, 1).unwrap();
    let session = controller
        .sessions
        .create("worker", "ghost-project", "orphan")
        .unwrap();
    assert_eq!(session.status, SessionStatus::Running);
    (controller, session.id)
}

#[test]
fn read_only_sessions_command_does_not_run_recovery() {
    let dir = Controller::scratch("cli-readonly-sessions");
    let (running, session_id) = seed_orphan_running_session(&dir);

    let output = bin()
        .args(["sessions", "--dir", dir.to_str().unwrap()])
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("no_proxy", "127.0.0.1,localhost")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "sessions failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    // The read path must leave live state untouched.
    assert_eq!(
        running.sessions.get(&session_id).unwrap().unwrap().status,
        SessionStatus::Running,
        "a read-only CLI command must not mark a live session unknown"
    );
    drop(running);

    // Control: a normal open over the same state proves the sweep would fire.
    let normal = Controller::open(&dir, 1).unwrap();
    assert_eq!(
        normal.sessions.get(&session_id).unwrap().unwrap().status,
        SessionStatus::Unknown,
    );
}

#[test]
fn bugfix_offline_contacts_no_pricing_service() {
    let (url, hits) = tripwire();
    let dir = Controller::scratch("cli-bugfix-offline");
    let output = bin()
        .args([
            "bugfix",
            "--dir",
            dir.to_str().unwrap(),
            "--adapter",
            "scripted",
            "--offline",
        ])
        .env("ENTROPY_MODELS_DEV_URL", &url)
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("no_proxy", "127.0.0.1,localhost")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "bugfix --offline failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "bugfix --offline must not refresh pricing over the network"
    );
}

#[test]
fn bugfix_online_control_does_contact_pricing_service() {
    // Control for the previous test: the same command without --offline is
    // expected to refresh the cold pricing cache at least once, so a zero-hit
    // result is meaningful rather than trivially true.
    let (url, hits) = tripwire();
    let dir = Controller::scratch("cli-bugfix-online");
    let output = bin()
        .args([
            "bugfix",
            "--dir",
            dir.to_str().unwrap(),
            "--adapter",
            "scripted",
        ])
        .env("ENTROPY_MODELS_DEV_URL", &url)
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("no_proxy", "127.0.0.1,localhost")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "bugfix failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        wait_for_hits(&hits, 1, Duration::from_secs(10)),
        "bugfix without --offline should refresh pricing over the network"
    );
}

#[test]
fn todos_ready_requires_an_explicit_plan() {
    let dir = Controller::scratch("cli-todos-ready");
    let plan_id = {
        let controller = Controller::open_fixture(&dir, 1).unwrap();
        let plan = controller
            .knowledge
            .create_plan("proj", "Plan", "# plan")
            .unwrap();
        let todo = Todo {
            id: String::new(),
            project_id: "proj".into(),
            text: "ready item".into(),
            done: false,
            plan_id: Some(plan.id.clone()),
            dependencies: vec![],
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        };
        controller.knowledge.upsert_todo(&todo).unwrap();
        plan.id
    };

    // Without --plan the ready filter must refuse, not return a misleading [].
    let missing = bin()
        .args([
            "todos",
            "--dir",
            dir.to_str().unwrap(),
            "--project",
            "proj",
            "--ready",
        ])
        .output()
        .unwrap();
    assert!(
        !missing.status.success(),
        "todos --ready without --plan should fail"
    );
    let stderr = String::from_utf8_lossy(&missing.stderr);
    assert!(
        stderr.contains("--plan"),
        "error should point at --plan, got: {stderr}"
    );

    // With --plan the ready filter returns the ready todo.
    let ok = bin()
        .args([
            "todos",
            "--dir",
            dir.to_str().unwrap(),
            "--project",
            "proj",
            "--ready",
            "--plan",
            &plan_id,
        ])
        .output()
        .unwrap();
    assert!(
        ok.status.success(),
        "todos --ready --plan failed: {}",
        String::from_utf8_lossy(&ok.stderr)
    );
    let stdout = String::from_utf8_lossy(&ok.stdout);
    assert!(
        stdout.contains("ready item"),
        "ready todo should be listed, got: {stdout}"
    );
}
