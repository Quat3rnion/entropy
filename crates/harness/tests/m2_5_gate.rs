//! M2.5 gate: blocked, tied and higher-priority cards; client disconnect;
//! controller crash and restart; one effective run per claim; cancellation
//! releases capacity; no duplicate side effects.

use harness::board::CardStatus;
use harness::controller::Controller;

#[test]
fn fixture_refuses_outbound_pricing_refreshes() {
    let dir = Controller::scratch("m2-5-offline");
    let controller = Controller::open_fixture(&dir, 1).unwrap();
    assert_eq!(controller.pricing.status().providers_known, 1);
    assert!(controller.pricing.refresh().is_err());
    drop(controller);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn integration_tests_open_offline_controller_fixtures() {
    let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap();
    // The specific intentional production opens: each test contrasts the
    // normal open with a quiet or read-only surface, so only these call
    // sites may use Controller::open. Any other use stays a violation.
    let intentional: &[(&str, &str)] = &[
        (
            "harness/tests/readonly_open.rs",
            "quiet_open_keeps_orphaned_running_sessions_untouched",
        ),
        (
            "harness/tests/readonly_open.rs",
            "quiet_open_never_refreshes_pricing_over_the_network",
        ),
        (
            "cli/tests/cli_guards.rs",
            "read_only_sessions_command_does_not_run_recovery",
        ),
    ];
    fn check(
        path: &std::path::Path,
        root: &std::path::Path,
        intentional: &[(&str, &str)],
        violations: &mut Vec<std::path::PathBuf>,
    ) {
        if path.is_dir() {
            for item in std::fs::read_dir(path).unwrap() {
                check(&item.unwrap().path(), root, intentional, violations);
            }
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            let production_open = ["Controller::", "open("].concat();
            let relative = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            let mut current_fn = String::new();
            for line in std::fs::read_to_string(path).unwrap().lines() {
                if let Some(name) = line
                    .trim_start()
                    .strip_prefix("fn ")
                    .and_then(|rest| rest.split('(').next())
                {
                    current_fn = name.to_owned();
                }
                if line.contains(&production_open)
                    && !intentional.contains(&(relative.as_str(), current_fn.as_str()))
                {
                    violations.push(path.to_owned());
                    break;
                }
            }
        }
    }
    let mut violations = Vec::new();
    for entry in std::fs::read_dir(crates).unwrap() {
        let tests = entry.unwrap().path().join("tests");
        if tests.is_dir() {
            check(&tests, &crates, intentional, &mut violations);
        }
    }
    check(
        &crates.join("cli/src/m100_tui.rs"),
        &crates,
        intentional,
        &mut violations,
    );
    check(
        &crates.join("cli/src/tui/tests.rs"),
        &crates,
        intentional,
        &mut violations,
    );
    assert!(
        violations.is_empty(),
        "use Controller::open_fixture: {violations:?}"
    );
}

#[test]
fn dropping_controller_cancels_and_joins_a_slow_price_refresh() {
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::time::Duration;

    let dir = Controller::scratch("m2-5-refresh");
    let http = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", http.local_addr().unwrap());
    let (accepted, wait_for_request) = mpsc::channel();
    let responder = std::thread::spawn(move || {
        let (socket, _) = http.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(15)))
            .unwrap();
        let mut reader = BufReader::new(socket);
        let mut line = String::new();
        loop {
            assert!(reader.read_line(&mut line).unwrap() > 0);
            if line == "\r\n" {
                break;
            }
            line.clear();
        }
        accepted.send(()).unwrap();
        line.clear();
        reader.read_line(&mut line)
    });
    let mut controller = Controller::open_fixture(&dir, 1).unwrap();
    let pricing = harness::pricing::Pricing::open_with_url(&dir, endpoint).unwrap();
    controller.pricing = pricing.clone();
    assert!(pricing.refresh().unwrap());
    wait_for_request
        .recv_timeout(Duration::from_secs(15))
        .unwrap();

    // Do not reply until the controller drop completes. On the old code
    // drop returned without joining, so the refresh was still in flight.
    let (dropped, wait) = mpsc::channel();
    let dropper = std::thread::spawn(move || {
        drop(controller);
        dropped.send(()).unwrap();
    });
    let joined = wait.recv_timeout(Duration::from_secs(15));
    let closed = responder.join().unwrap();
    dropper.join().unwrap();
    assert!(joined.is_ok(), "drop waited for the stalled HTTP response");
    assert_eq!(closed.unwrap(), 0, "the refresh connection stayed open");
    assert!(
        pricing.refresh().is_err(),
        "the refresh service can restart after shutdown"
    );
    assert_eq!(pricing.status().providers_known, 1);
    drop(pricing);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn dispatch_and_recovery_gate() {
    let dir = Controller::scratch("m2-5");
    let project_id;
    let high_id;
    let tie_old_id;
    let tie_new_id;
    let blocked_id;
    {
        let controller = Controller::open_fixture(&dir, 1).unwrap();
        assert_eq!(
            controller.pricing.status().providers_known,
            1,
            "the dispatch fixture must use its local catalog rather than start a download"
        );
        let project = controller.board.create_project("gate").unwrap();
        project_id = project.id.clone();
        let high = controller
            .board
            .create_card(&project.id, "high", "", 9, &[])
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let tie_old = controller
            .board
            .create_card(&project.id, "tie-old", "", 5, &[])
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let tie_new = controller
            .board
            .create_card(&project.id, "tie-new", "", 5, &[])
            .unwrap();
        let blocked = controller
            .board
            .create_card(&project.id, "blocked", "", 100, &[&high.id])
            .unwrap();
        for card in [&high, &tie_old, &tie_new, &blocked] {
            controller.board.ready(&card.id).unwrap();
        }
        high_id = high.id.clone();
        tie_old_id = tie_old.id.clone();
        tie_new_id = tie_new.id.clone();
        blocked_id = blocked.id.clone();

        let first = controller.tick_external(&project.id).unwrap();
        println!(
            "TICK 1 reserved={:?} waiting={:?}",
            first.reserved, first.waiting
        );
        assert_eq!(first.reserved, vec![high.id.clone()]);
        assert_eq!(
            controller.board.card(&high.id).unwrap().status,
            CardStatus::Running
        );
        // Client disconnect and controller crash: drop without a clean stop.
    }

    {
        let restarted = Controller::open_fixture(&dir, 1).unwrap();
        assert_eq!(restarted.pricing.status().providers_known, 1);
        let second = restarted.tick_external(&project_id).unwrap();
        println!(
            "TICK 2 after restart reserved={:?} waiting={:?}",
            second.reserved, second.waiting
        );
        assert!(
            second.reserved.is_empty(),
            "no second run for the same claim"
        );
        assert_eq!(restarted.board.attempts(&high_id).unwrap().len(), 1);
        assert_eq!(
            restarted
                .board
                .card(&blocked_id)
                .unwrap()
                .dependencies
                .len(),
            1
        );

        restarted.cancel(&high_id).unwrap();
        let third = restarted.tick_external(&project_id).unwrap();
        println!(
            "TICK 3 after cancel reserved={:?} waiting={:?}",
            third.reserved, third.waiting
        );
        assert_eq!(third.reserved, vec![tie_old_id.clone()], "oldest tie wins");
        assert_eq!(restarted.board.attempts(&tie_old_id).unwrap().len(), 1);
        assert!(restarted.board.attempts(&tie_new_id).unwrap().is_empty());

        let dispatched: Vec<_> = restarted
            .board
            .all_events()
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == "card.dispatched")
            .collect();
        println!("DISPATCH EVENTS {}", dispatched.len());
        assert_eq!(dispatched.len(), 2, "one dispatch event per effective run");

        let outcome = format!(
            "# M2.5 dispatch and crash-recovery gate\n\n\
             Ordering: high priority reserved first, tied cards ordered oldest first, \
             blocked card waited on its dependency.\n\
             TICK 1 reserved {high_id}; TICK 2 after crash reserved nothing; \
             TICK 3 after cancel reserved {tie_old_id}.\n\
             Attempts for the first claim: 1. Dispatch events: {}. \
             The client disconnected before TICK 2; no duplicate run or side effect occurred.\n",
            dispatched.len()
        );
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../docs/evidence/M2.5-gate.txt");
        std::fs::write(path, outcome).unwrap();
    }
}
