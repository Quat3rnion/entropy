//! SSH project location (t_0a559844): the remote checkout is a distinct
//! project state. The local `directory` is NULL while SSH is enrolled and
//! never holds a remote path. Transitions and relocation are guarded against
//! active runs; relocation needs the old location to match and keeps the
//! board and history. The controller never falls back to a local workspace
//! for an SSH project.

use harness::board::{Attempt, Board, BoardError, SshLocation};
use harness::controller::Controller;
use harness::server::Api;
use serde_json::Value;
use std::sync::Arc;

fn loc(profile: &str, directory: &str) -> SshLocation {
    SshLocation {
        profile_id: profile.into(),
        directory: directory.into(),
    }
}

fn is_busy(err: &BoardError) -> bool {
    matches!(err, BoardError::ProjectBusy(_))
}

fn is_conflict(err: &BoardError) -> bool {
    matches!(err, BoardError::LocationConflict(_))
}

#[test]
fn ssh_attach_replaces_local_directory_and_round_trips() {
    let board = Board::open_in_memory().unwrap();
    let project = board.create_project("remote").unwrap();
    board
        .set_project_location(&project.id, "/local/checkout", None, None)
        .unwrap();
    let attached = board
        .attach_ssh_location(&project.id, &loc("prof-1", "/srv/checkout"))
        .unwrap();
    assert_eq!(
        attached.directory, None,
        "the local directory must be NULL on SSH"
    );
    assert_eq!(attached.ssh_location, Some(loc("prof-1", "/srv/checkout")));
    let listed = board.projects().unwrap();
    assert_eq!(listed[0].ssh_location, attached.ssh_location);
    assert_eq!(listed[0].directory, None);
    let fetched = board.project(&project.id).unwrap();
    assert_eq!(fetched.ssh_location, attached.ssh_location);
    assert_eq!(fetched.directory, None);
}

#[test]
fn ssh_location_survives_reopen() {
    let path = Board::scratch_db("ssh-location");
    {
        let board = Board::open(&path).unwrap();
        let project = board.create_project("remote").unwrap();
        board
            .attach_ssh_location(&project.id, &loc("prof-1", "/srv/checkout"))
            .unwrap();
    }
    let board = Board::open(&path).unwrap();
    let project = &board.projects().unwrap()[0];
    assert_eq!(project.ssh_location, Some(loc("prof-1", "/srv/checkout")));
    assert_eq!(project.directory, None);
}

#[test]
fn legacy_databases_gain_the_ssh_location_column() {
    let path = Board::scratch_db("ssh-legacy");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE projects (
                id TEXT PRIMARY KEY, name TEXT NOT NULL, created_at TEXT NOT NULL,
                directory TEXT, git_url TEXT, default_branch TEXT, instructions TEXT
             );
             INSERT INTO projects (id, name, created_at)
             VALUES ('prj-legacy', 'legacy', '2026-01-01T00:00:00Z');",
        )
        .unwrap();
    }
    let board = Board::open(&path).unwrap();
    assert_eq!(board.project("prj-legacy").unwrap().ssh_location, None);
    board
        .attach_ssh_location("prj-legacy", &loc("prof-1", "/srv/x"))
        .unwrap();
    assert_eq!(
        board.project("prj-legacy").unwrap().ssh_location,
        Some(loc("prof-1", "/srv/x"))
    );
}

#[test]
fn ssh_transitions_are_guarded_while_a_run_is_active() {
    let board = Board::open_in_memory().unwrap();
    let project = board.create_project("guarded").unwrap();
    let current = loc("prof-1", "/srv/a");
    board.attach_ssh_location(&project.id, &current).unwrap();
    let card = board.create_card(&project.id, "task", "", 0, &[]).unwrap();
    board.ready(&card.id).unwrap();
    board.mark_running(&card.id).unwrap();
    for err in [
        board
            .detach_ssh_location(&project.id)
            .expect_err("a running card blocks detach"),
        board
            .relocate_ssh_location(&project.id, &current, &loc("prof-1", "/srv/b"))
            .expect_err("a running card blocks relocation"),
        board
            .attach_ssh_location(&project.id, &loc("prof-1", "/srv/c"))
            .expect_err("a running card blocks attach"),
    ] {
        assert!(is_busy(&err), "{err}");
    }
    board.cancel(&card.id).unwrap();
    let moved = board
        .relocate_ssh_location(&project.id, &current, &loc("prof-1", "/srv/b"))
        .unwrap();
    assert_eq!(moved.ssh_location, Some(loc("prof-1", "/srv/b")));
    // An unfinished attempt also marks the project busy.
    let other = board.create_project("attempt-guard").unwrap();
    board
        .attach_ssh_location(&other.id, &loc("prof-1", "/srv/a"))
        .unwrap();
    let idle_card = board.create_card(&other.id, "task", "", 0, &[]).unwrap();
    board
        .insert_attempt(&Attempt {
            id: "att-1".into(),
            card_id: idle_card.id.clone(),
            reserved_at: chrono::Utc::now(),
            finished_at: None,
        })
        .unwrap();
    let err = board
        .relocate_ssh_location(
            &other.id,
            &loc("prof-1", "/srv/a"),
            &loc("prof-1", "/srv/b"),
        )
        .expect_err("an unfinished attempt blocks relocation");
    assert!(is_busy(&err), "{err}");
}

#[test]
fn relocation_requires_the_old_location_and_preserves_history() {
    let board = Board::open_in_memory().unwrap();
    let project = board.create_project("relocate").unwrap();
    let current = loc("prof-1", "/srv/a");
    board.attach_ssh_location(&project.id, &current).unwrap();
    let card = board.create_card(&project.id, "task", "", 0, &[]).unwrap();
    let err = board
        .relocate_ssh_location(
            &project.id,
            &loc("prof-1", "/wrong"),
            &loc("prof-1", "/srv/b"),
        )
        .expect_err("a stale expected location is refused");
    assert!(is_conflict(&err), "{err}");
    let plain = board.create_project("plain").unwrap();
    let err = board
        .relocate_ssh_location(&plain.id, &current, &loc("prof-1", "/srv/b"))
        .expect_err("relocation needs an SSH project");
    assert!(is_conflict(&err), "{err}");
    let err = board
        .attach_ssh_location(&project.id, &loc("prof-1", "/srv/c"))
        .expect_err("attach on an SSH project is a conflict; relocate instead");
    assert!(is_conflict(&err), "{err}");
    let moved = board
        .relocate_ssh_location(&project.id, &current, &loc("prof-2", "/srv/b"))
        .unwrap();
    assert_eq!(moved.ssh_location, Some(loc("prof-2", "/srv/b")));
    assert_eq!(moved.directory, None);
    // The board and the history survive; nothing was copied or dropped.
    assert!(board
        .cards(&project.id)
        .unwrap()
        .iter()
        .any(|c| c.id == card.id));
    assert!(board
        .events(&card.id)
        .unwrap()
        .iter()
        .any(|e| e.kind == "card.created"));
    assert!(board
        .all_events()
        .unwrap()
        .iter()
        .any(|e| e.card_id == project.id && e.kind == "project.ssh_relocated"));
}

#[test]
fn detach_clears_ssh_and_blocks_local_overwrite_while_attached() {
    let board = Board::open_in_memory().unwrap();
    let project = board.create_project("detach").unwrap();
    board
        .attach_ssh_location(&project.id, &loc("prof-1", "/srv/a"))
        .unwrap();
    let err = board
        .set_project_location(&project.id, "/local", None, None)
        .expect_err("a local enrollment must not bypass the SSH state");
    assert!(is_conflict(&err), "{err}");
    let detached = board.detach_ssh_location(&project.id).unwrap();
    assert_eq!(detached.ssh_location, None);
    assert_eq!(detached.directory, None);
    let enrolled = board
        .set_project_location(&project.id, "/local", None, None)
        .unwrap();
    assert_eq!(enrolled.directory.as_deref(), Some("/local"));
    let err = board
        .detach_ssh_location(&project.id)
        .expect_err("detach needs an SSH project");
    assert!(is_conflict(&err), "{err}");
}

#[test]
fn project_listing_exposes_ssh_location_and_fs_fails_closed() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("ssh-loc"), 1).unwrap());
    let api = Api::new(controller.clone());
    let (status, body) = api.handle("POST", "/api/projects", r#"{"name":"remote"}"#);
    assert_eq!(status, 201, "{body}");
    let project_id = serde_json::from_str::<Value>(&body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    controller
        .board
        .attach_ssh_location(&project_id, &loc("prof-1", "/srv/checkout"))
        .unwrap();
    let (status, body) = api.handle("GET", "/api/projects", "");
    assert_eq!(status, 200, "{body}");
    let rows = serde_json::from_str::<Value>(&body).unwrap();
    let row = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == project_id)
        .expect("the project is listed");
    assert_eq!(row["ssh_location"]["profile_id"], "prof-1");
    assert_eq!(row["ssh_location"]["directory"], "/srv/checkout");
    assert!(row["directory"].is_null(), "directory stays null on SSH");
    // The file surface fails closed: no local fallback for a remote
    // project. The missing profile is the guarded workspace session's
    // refusal (404), never a local listing.
    let (status, body) = api.handle(
        "GET",
        &format!("/api/fs/project?project={project_id}&path="),
        "",
    );
    assert_eq!(status, 404, "{body}");
    assert!(body.contains("SSH"), "{body}");
}
