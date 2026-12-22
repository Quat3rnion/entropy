//! A second controller on live state changes no session, heartbeat or build.

use harness::controller::Controller;
use harness::sessions::SessionStatus;
use rusqlite::Connection;

#[test]
fn a_second_opener_runs_no_recovery_and_the_next_start_does() {
    let dir = Controller::scratch("second-opener");
    let first = Controller::open_fixture(&dir, 1).unwrap();
    // A running session without a project is what recovery marks unknown.
    let session = first
        .sessions
        .create("worker", "no-such-project", "live work")
        .unwrap();
    let schedules = Connection::open(dir.join("schedules.db")).unwrap();
    schedules
        .execute(
            "INSERT INTO goal_heartbeats(id,goal_id,started_at) VALUES('h','g','2026-01-01')",
            [],
        )
        .unwrap();
    let environments = Connection::open(dir.join("environments/state.db")).unwrap();
    environments
        .execute(
            "INSERT INTO builds(key,environment,revision,state) VALUES('k','e','r','building')",
            [],
        )
        .unwrap();
    let permissions = Connection::open(dir.join("permissions.db")).unwrap();
    permissions
        .execute(
            "INSERT INTO tool_approval_requests_v2(id,agent,tool,arguments_hash,state,created_at)
             VALUES('a','worker','request_install','h','pending','2026-01-01')",
            [],
        )
        .unwrap();
    let approval = || -> String {
        permissions
            .query_row(
                "SELECT state FROM tool_approval_requests_v2 WHERE id='a'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };
    let upkeep = Connection::open(dir.join("upkeep.db")).unwrap();
    upkeep
        .execute(
            "INSERT INTO upkeep_jobs(id,project,profile,work,status) VALUES('u','p','f','w','running')",
            [],
        )
        .unwrap();
    let job = || -> String {
        upkeep
            .query_row("SELECT status FROM upkeep_jobs WHERE id='u'", [], |r| {
                r.get(0)
            })
            .unwrap()
    };
    let heartbeat = || -> Option<i64> {
        schedules
            .query_row("SELECT ok FROM goal_heartbeats WHERE id='h'", [], |r| {
                r.get(0)
            })
            .unwrap()
    };
    let build = || -> String {
        environments
            .query_row("SELECT state FROM builds WHERE key='k'", [], |r| r.get(0))
            .unwrap()
    };

    // The same open that a second server or a writing command used.
    let second = Controller::open_fixture(&dir, 1).unwrap();
    let status = |c: &Controller| c.sessions.get(&session.id).unwrap().unwrap().status;
    assert_eq!(status(&second), SessionStatus::Running);
    assert_eq!(heartbeat(), None);
    assert_eq!(build(), "building");
    drop(second);
    drop(Controller::open_quiet(&dir, 1).unwrap());
    assert_eq!(build(), "building");
    assert_eq!(approval(), "pending");
    assert_eq!(job(), "running");
    drop(first);

    let restarted = Controller::open_fixture(&dir, 1).unwrap();
    assert_eq!(status(&restarted), SessionStatus::Unknown);
    assert_eq!(heartbeat(), Some(0));
    assert_eq!(build(), "unknown");
    assert_eq!(approval(), "denied");
    assert_eq!(job(), "failed");
    drop(restarted);
    std::fs::remove_dir_all(dir).unwrap();
}
