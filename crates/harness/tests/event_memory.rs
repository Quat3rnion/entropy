use harness::{controller::Controller, server::Api};
use serde_json::Value;
use std::sync::Arc;

#[test]
fn event_memory_health_reports_recording_off_by_default() {
    let dir = Controller::scratch("event-memory-off");
    let controller = Controller::open_fixture(&dir, 1).unwrap();
    let api = Api::new(Arc::new(controller));
    let (status, body) = api.handle("GET", "/api/health", "");
    assert_eq!(status, 200);
    let health: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(health["event_log"]["state"], "off");
    assert!(!dir.join("event-memory.db").exists());
}

#[test]
fn event_memory_failed_sink_is_visible_without_breaking_transcripts() {
    let dir = Controller::scratch("event-memory-degraded");
    std::fs::create_dir_all(dir.join("event-memory.db")).unwrap();
    let ctl = Arc::new(Controller::open_event_memory_fixture(&dir, 1).unwrap());
    let session = ctl.sessions.create("a", "project", "goal").unwrap();
    ctl.sessions
        .append(&session.id, "user", "retained in the original transcript")
        .unwrap();
    assert_eq!(
        ctl.sessions.transcript(&session.id).unwrap()[0].text,
        "retained in the original transcript"
    );
    let (code, body) = Api::new(ctl).handle("GET", "/api/health", "");
    assert_eq!(code, 200);
    let health: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        health["event_log"],
        serde_json::json!({
            "state":"degraded","error":"Cannot open the event log for recording."
        })
    );
}

#[test]
fn event_memory_api_handles_scope_and_admin_purge() {
    use harness::auth::Role;
    let dir = Controller::scratch("event-memory-api");
    let controller = Controller::open_event_memory_fixture(&dir, 1).unwrap();
    let p = controller.board.create_project("one").unwrap();
    let q = controller.board.create_project("two").unwrap();
    let session = controller.sessions.create("a", &p.id, "one").unwrap();
    controller
        .sessions
        .append(&session.id, "user", "privatelabel")
        .unwrap();
    let api = Api::new(Arc::new(controller));
    let path = |p: &str| format!("/api/projects/{p}/profiles/general/event-memory");
    assert_eq!(
        api.handle(
            "GET",
            &format!("/api/projects/{}/profiles//event-memory/events", p.id),
            ""
        )
        .0,
        404
    );
    let pp = path(&p.id);
    let qq = path(&q.id);
    assert_eq!(
        api.handle(
            "PUT",
            &format!("{pp}/mode"),
            r#"{"memory_mode":"event_log"}"#
        )
        .0,
        200
    );
    let (status, data) = api.handle("GET", &format!("{pp}/events?q=privatelabel"), "");
    assert_eq!(status, 200);
    let events: Value = serde_json::from_str(&data).unwrap();
    assert_eq!(events["hits"][0]["seq"], 1);
    let (status, data) = api.handle("GET", &format!("{qq}/events?q=privatelabel"), "");
    assert_eq!(status, 200);
    let events: Value = serde_json::from_str(&data).unwrap();
    assert_eq!(events["hits"], serde_json::json!([]));
    api.controller
        .sessions
        .append(&session.id, "user", "purge without sign-in")
        .unwrap();
    assert_eq!(api.handle("DELETE", &format!("{pp}/events/2"), "").0, 200);
    let auth = &api.controller.auth;
    let owner = auth
        .setup_owner("owner", "fixture-password")
        .unwrap()
        .unwrap();
    auth.set_required(true).unwrap();
    auth.set_password("operator", Role::Operator, "fixture-password")
        .unwrap();
    let operator = auth
        .authenticate("operator", "fixture-password")
        .unwrap()
        .unwrap();
    assert_eq!(
        api.handle_with_auth(
            "DELETE",
            &format!("{pp}/events/1"),
            "",
            Some(&operator.token)
        )
        .0,
        403
    );
    assert_ne!(
        api.handle_with_auth("DELETE", &format!("{qq}/events/1"), "", Some(&owner.token))
            .0,
        200
    );
    assert_eq!(
        api.handle_with_auth("DELETE", &format!("{pp}/events/1"), "", Some(&owner.token))
            .0,
        200
    );
}
