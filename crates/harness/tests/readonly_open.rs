//! `Controller::open_quiet` must not mutate live state: no recovery sweep and
//! no network pricing refresh. Read-only CLI commands and `bugfix --offline`
//! rely on this so inspection never rewrites operator state.

use harness::controller::Controller;
use harness::sessions::SessionStatus;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

fn tripwire() -> (String, std::sync::Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = std::sync::Arc::new(AtomicUsize::new(0));
    let counter = std::sync::Arc::clone(&hits);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else {
                continue;
            };
            counter.fetch_add(1, Ordering::SeqCst);
            let mut buffer = [0u8; 256];
            let _ = stream.read(&mut buffer);
            let _ = stream.write_all(b"HTTP/1.1 503 Service Unavailable\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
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

#[test]
fn quiet_open_keeps_orphaned_running_sessions_untouched() {
    let dir = Controller::scratch("readonly-open");
    let session_id = {
        let controller = Controller::open_fixture(&dir, 1).unwrap();
        // A running session whose project is not on the board is orphaned:
        // the restart recovery sweep marks it unknown and appends a message.
        let session = controller
            .sessions
            .create("worker", "ghost-project", "orphan")
            .unwrap();
        assert_eq!(session.status, SessionStatus::Running);
        session.id
    };

    let quiet = Controller::open_quiet(&dir, 1).unwrap();
    assert_eq!(
        quiet.sessions.get(&session_id).unwrap().unwrap().status,
        SessionStatus::Running,
        "a quiet open must not run the recovery sweep"
    );
    drop(quiet);

    // The normal open over the same state proves the sweep would have fired.
    let normal = Controller::open(&dir, 1).unwrap();
    assert_eq!(
        normal.sessions.get(&session_id).unwrap().unwrap().status,
        SessionStatus::Unknown,
        "the recovery sweep marks an orphaned running session unknown"
    );
}

#[test]
fn quiet_open_never_refreshes_pricing_over_the_network() {
    let (url, hits) = tripwire();
    std::env::set_var("ENTROPY_MODELS_DEV_URL", &url);

    let cold = Controller::scratch("pricing-cold");
    let normal = Controller::open(&cold, 1).unwrap();
    assert!(
        wait_for_hits(&hits, 1, Duration::from_secs(10)),
        "a cold normal open must refresh the stale pricing cache over the network"
    );
    drop(normal);

    let hits_after_normal = hits.load(Ordering::SeqCst);
    let quiet_dir = Controller::scratch("pricing-quiet");
    let quiet = Controller::open_quiet(&quiet_dir, 1).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    drop(quiet);
    assert_eq!(
        hits.load(Ordering::SeqCst),
        hits_after_normal,
        "a quiet open must not contact the pricing service"
    );
    std::env::remove_var("ENTROPY_MODELS_DEV_URL");
}
