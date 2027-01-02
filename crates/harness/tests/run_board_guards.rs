//! Input guards on the run, board-registry and card-creation API surfaces
//! (audit findings t_0ebfac91, t_ca723ce0, t_2db34a36, t_68a21f59). A
//! malformed or unknown value is refused before any controller-wide effect:
//! no run is reclaimed or completed, no board scope changes and no card is
//! left permanently unready by a dependency that does not exist.

use harness::board::CardStatus;
use harness::controller::Controller;
use harness::server::Api;
use serde_json::{json, Value};
use std::sync::Arc;

fn parsed(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

/// A project with one card reserved by a live worker run.
fn running_card(controller: &Controller, name: &str) -> (String, String, String) {
    let project = controller.board.create_project(name).unwrap();
    let card = controller
        .board
        .create_card(&project.id, "stuck", "body", 3, &[])
        .unwrap();
    controller.board.ready(&card.id).unwrap();
    let tick = controller.tick_external(&project.id).unwrap();
    assert!(tick.reserved.contains(&card.id));
    let run = controller
        .lifecycle
        .run_for_card(&card.id)
        .unwrap()
        .expect("a reserved card has a run");
    (project.id, card.id, run.id)
}

#[test]
fn reclaim_refuses_invalid_thresholds_before_touching_any_run() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("guards-reclaim"), 1).unwrap());
    let (_project, card, run_id) = running_card(&controller, "reclaim");
    let api = Api::new(controller.clone());

    // Zero, negatives, fractions, non-numbers, out-of-range and overflowing
    // values are all refused; none of them may reclaim a live worker.
    let bad = [
        json!({"timeout_secs": 0}),
        json!({"timeout_secs": -5}),
        json!({"timeout_secs": 1.5}),
        json!({"timeout_secs": "60"}),
        json!({"timeout_secs": 9223372036854775808u64}),
        json!({"timeout_secs": 1e20f64}),
        json!({"timeout_secs": 86401}),
        json!({"failure_limit": 0}),
        json!({"failure_limit": -1}),
        json!({"failure_limit": 2.5}),
        json!({"failure_limit": 4294967296u64}),
        json!({"failure_limit": 101}),
        json!([]),
        Value::String("not json".into()),
    ];
    for body in bad {
        let (status, response) = api.handle("POST", "/api/runs/reclaim", &body.to_string());
        assert_eq!(
            status, 400,
            "{body} must be refused, got {status}: {response}"
        );
    }

    // Nothing moved: the run is still active and the card still running.
    let (status, body) = api.handle("GET", &format!("/api/runs/{run_id}"), "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body)["state"], "active");
    assert_eq!(parsed(&body)["failures"], 0);
    assert_eq!(
        controller.board.card(&card).unwrap().status,
        CardStatus::Running
    );

    // A valid call still works, and omitted fields keep their defaults.
    let (status, body) = api.handle(
        "POST",
        "/api/runs/reclaim",
        r#"{"timeout_secs":60,"failure_limit":2}"#,
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        parsed(&body),
        json!({"reclaimed":[],"blocked":[],"failed_runs":0})
    );
    let (status, body) = api.handle("POST", "/api/runs/reclaim", "{}");
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body)["failed_runs"], 0);
}

#[test]
fn reclaim_changes_only_the_runs_of_the_chosen_project() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("guards-scope"), 2).unwrap());
    let (project, card, run) = running_card(&controller, "chosen");
    let (_other_project, other_card, other_run) = running_card(&controller, "other");
    let age = |minutes: i64| {
        let at = (chrono::Utc::now() - chrono::Duration::minutes(minutes)).to_rfc3339();
        controller
            .lifecycle
            .conn_for_test()
            .execute("UPDATE worker_runs SET last_heartbeat = ?1", [at])
            .unwrap();
    };
    let api = Api::new(controller.clone());
    let reclaim = |body: Value| api.handle("POST", "/api/runs/reclaim", &body.to_string());

    // A run that was silent for five minutes can still do a long build.
    age(5);
    let (status, body) = reclaim(json!({}));
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body)["failed_runs"], 0);

    age(20);
    assert_eq!(reclaim(json!({"project_id": ""})).0, 400);
    assert_eq!(reclaim(json!({"project_id": 7})).0, 400);
    let (status, body) = reclaim(json!({"project_id": project}));
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body)["reclaimed"], json!([card]));
    let state = |id: &str| controller.run_state(id).unwrap().unwrap();
    assert_eq!(json!(state(&run)), "blocked");
    assert_eq!(json!(state(&other_run)), "active");

    let (status, body) = reclaim(json!({}));
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body)["reclaimed"], json!([other_card]));
}

#[test]
fn terminal_refuses_unknown_outcomes_without_completing_the_run() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("guards-terminal"), 1).unwrap());
    let (_project, card, run_id) = running_card(&controller, "terminal");
    let api = Api::new(controller.clone());

    // A misspelled or missing outcome is refused; the run, its resources and
    // the card must not move.
    for body in [
        json!({"kind": "complettd"}).to_string(),
        json!({"kind": "COMPLETED"}).to_string(),
        json!({"kind": ""}).to_string(),
        json!({"kind": 7}).to_string(),
        "{}".to_string(),
        "not json".to_string(),
    ] {
        let (status, response) = api.handle("POST", &format!("/api/runs/{run_id}/terminal"), &body);
        assert_eq!(
            status, 400,
            "{body} must be refused, got {status}: {response}"
        );
        let (status, body) = api.handle("GET", &format!("/api/runs/{run_id}"), "");
        assert_eq!(status, 200, "{body}");
        assert_eq!(parsed(&body)["state"], "active", "{body} survived");
        assert!(parsed(&body)["terminal"].is_null(), "{body} survived");
        assert_eq!(
            controller.board.card(&card).unwrap().status,
            CardStatus::Running
        );
    }

    // The run is still open, so a valid handoff works afterwards.
    let (status, body) = api.handle(
        "POST",
        &format!("/api/runs/{run_id}/terminal"),
        r#"{"kind":"completed"}"#,
    );
    assert_eq!(status, 200, "{body}");
    let (status, body) = api.handle("GET", &format!("/api/runs/{run_id}"), "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body)["terminal"], "completed");
}

#[test]
fn tenant_assignment_needs_an_explicit_string_or_null() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("guards-tenant"), 1).unwrap());
    let api = Api::new(controller.clone());

    let (status, body) = api.handle(
        "POST",
        "/api/boards",
        r#"{"slug":"ops","name":"Operations"}"#,
    );
    assert_eq!(status, 201, "{body}");

    // Malformed assignments are refused and leave the tenant unchanged.
    for bad in [
        json!({"tenant": 42}).to_string(),
        json!({"tenant": true}).to_string(),
        json!({"tenant": []}).to_string(),
        json!({"tenant": ""}).to_string(),
        "{}".to_string(),
        "not json".to_string(),
    ] {
        let (status, response) = api.handle("POST", "/api/boards/ops/tenant", &bad);
        assert_eq!(
            status, 400,
            "{bad} must be refused, got {status}: {response}"
        );
        let (status, body) = api.handle("GET", "/api/boards", "");
        assert_eq!(status, 200, "{body}");
        assert!(
            parsed(&body)[0]["tenant"].is_null(),
            "{bad} cleared the tenant: {body}"
        );
    }

    // A string assigns, null clears explicitly.
    let (status, body) = api.handle("POST", "/api/boards/ops/tenant", r#"{"tenant":"team-a"}"#);
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body)["tenant"], "team-a");
    let (status, body) = api.handle("POST", "/api/boards/ops/tenant", r#"{"tenant":null}"#);
    assert_eq!(status, 200, "{body}");
    assert!(parsed(&body)["tenant"].is_null());
}

#[test]
fn card_creation_refuses_dependencies_that_do_not_exist() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("guards-deps"), 1).unwrap());
    let project = controller.board.create_project("deps").unwrap();
    let other = controller.board.create_project("other").unwrap();
    let parent = controller
        .board
        .create_card(&project.id, "parent", "body", 3, &[])
        .unwrap();
    let foreign = controller
        .board
        .create_card(&other.id, "foreign", "body", 3, &[])
        .unwrap();
    let api = Api::new(controller.clone());
    let path = format!("/api/projects/{}/cards", project.id);

    let count = || controller.board.cards(&project.id).unwrap().len();
    let before = count();

    // A missing or foreign dependency is refused and leaves no card behind.
    for deps in [
        json!(["card-nowhere"]),
        json!([parent.id.clone(), "card-nowhere"]),
        json!([foreign.id.clone()]),
    ] {
        let body = json!({"title": "child", "dependencies": deps});
        let (status, response) = api.handle("POST", &path, &body.to_string());
        assert_eq!(
            status, 400,
            "{body} must be refused, got {status}: {response}"
        );
        assert_eq!(count(), before, "{body} created a card");
    }

    // A dependency inside this project is accepted.
    let body = json!({"title": "child", "dependencies": [parent.id]});
    let (status, response) = api.handle("POST", &path, &body.to_string());
    assert_eq!(status, 201, "{body}: {response}");
    assert_eq!(count(), before + 1);
}
