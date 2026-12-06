use super::*;
use crate::{controller::Controller, server::Api};

struct State(std::path::PathBuf);

impl Drop for State {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn request(api: &Api, method: &str, path: &str, payload: Value, status: u16) -> Value {
    let (actual, body) = api.handle(method, path, &payload.to_string());
    assert_eq!(actual, status, "{method} {path}: {body}");
    serde_json::from_str(&body).unwrap()
}

fn reviewer_sessions_are_read_only(backend: &str) {
    let state = State(Controller::scratch("reviewer-session"));
    crate::storage::configure(&state.0, backend, &[]).unwrap();
    let api = Api::new(Arc::new(Controller::open_fixture(&state.0, 1).unwrap()));
    let project = api.controller.board.create_project("Reviewer").unwrap().id;
    let board = &api.controller.board;
    let mut settings = board.project_settings(&project).unwrap();
    settings.offline = true;
    board.set_project_settings(&project, &settings).unwrap();
    let create_review = || {
        api.controller
            .sessions
            .create_auto_review("reviewer", &project, "Review candidate", "general")
            .unwrap()
    };
    let review = create_review();
    let waiting = create_review();
    let completed = create_review();
    assert!(api
        .controller
        .sessions
        .link_card("card", &review.id)
        .is_err());
    for (id, status) in [
        (&waiting.id, SessionStatus::Waiting),
        (&completed.id, SessionStatus::Completed),
    ] {
        api.controller.sessions.set_status(id, status).unwrap();
    }
    let path = format!("/api/sessions/{}", review.id);
    let chat = json!({"project_id":project,"session_id":review.id,"input":"/help"});
    let refusal = request(&api, "POST", "/api/chat", chat.clone(), 400);
    assert_eq!(refusal["error"], AUTO_REVIEW_READ_ONLY);
    let mut frames = String::new();
    assert!(api
        .stream_chat(
            &json!({"project_id":project,"session_id":review.id,"input":"Continue the work"})
                .to_string(),
            &mut |frame| frames.push_str(frame),
        )
        .is_err());
    assert!(frames.starts_with("event: error\n"), "{frames}");
    for kind in ["steer", "queue", "stop"] {
        request(
            &api,
            "POST",
            &format!("{path}/inject"),
            json!({"kind":kind,"text":"extra instructions"}),
            400,
        );
    }
    for action in ["stop", "undo", "redo"] {
        request(&api, "POST", &format!("{path}/{action}"), json!({}), 400);
    }
    request(
        &api,
        "PUT",
        &format!("{path}/profile"),
        json!({"profile_id":"general"}),
        400,
    );
    let recipient = api.controller.agents.global().unwrap().name;
    let refusal = request(
        &api,
        "POST",
        "/api/messages",
        json!({"project":project,"session":review.id,"recipient":recipient,"body":"Extra instructions"}),
        400,
    );
    assert!(refusal["error"].as_str().unwrap().contains("review"));
    assert_eq!(
        request(
            &api,
            "GET",
            &format!("/api/messages?project={project}&session={}", review.id),
            Value::Null,
            200,
        ),
        json!([])
    );
    request(
        &api,
        "POST",
        &format!("{path}/reconcile"),
        json!({"status":"completed"}),
        400,
    );
    assert_eq!(
        request(&api, "GET", &format!("{path}/injections"), Value::Null, 200),
        json!([])
    );
    assert!(api
        .controller
        .sessions
        .transcript(&review.id)
        .unwrap()
        .is_empty());
    api.controller
        .sessions
        .append(&review.id, "assistant", "Review evidence")
        .unwrap();

    // A client cannot choose an ID, even with the same goal or agent name.
    let normal = request(
        &api,
        "POST",
        "/api/sessions",
        json!({"id":review.id,"project":project,"goal":"Review candidate","agent":"reviewer"}),
        201,
    );
    let normal_id = normal["id"].as_str().unwrap();
    assert!(!normal_id.starts_with(AUTO_REVIEW_ID_PREFIX));
    drop(api);

    let api = Api::new(Arc::new(Controller::open_fixture(&state.0, 1).unwrap()));
    let review = api.controller.sessions.get(&review.id).unwrap().unwrap();
    assert!(review.is_auto_review());
    for (id, status) in [
        (&review.id, "unknown"),
        (&waiting.id, "unknown"),
        (&completed.id, "completed"),
    ] {
        let item = request(
            &api,
            "GET",
            &format!("/api/sessions/{id}"),
            Value::Null,
            200,
        );
        assert_eq!(item["status"], status);
        assert!(item["parent_id"].is_null());
        assert!(item["card_id"].is_null());
    }
    let transcript = request(&api, "GET", &format!("{path}/transcript"), Value::Null, 200);
    assert_eq!(transcript[0]["text"], "Review evidence");
    assert_eq!(transcript[1]["role"], "system");
    assert!(transcript[1]["text"].as_str().unwrap().contains("review"));
    assert_eq!(transcript.as_array().unwrap().len(), 2);
    assert_eq!(
        request(
            &api,
            "GET",
            &format!("/api/sessions/{normal_id}"),
            Value::Null,
            200,
        )["status"],
        "running"
    );
    request(
        &api,
        "POST",
        &format!("{path}/reconcile"),
        json!({"status":"completed"}),
        400,
    );
    request(
        &api,
        "POST",
        &format!("{path}/reconcile"),
        json!({"status":"stopped"}),
        200,
    );
    let item = request(&api, "GET", &path, Value::Null, 200);
    assert_eq!(item["status"], "stopped");
    request(
        &api,
        "POST",
        &format!("/api/sessions/{}/reconcile", waiting.id),
        json!({"status":"failed"}),
        200,
    );
    request(&api, "POST", "/api/chat", chat, 400);
    request(
        &api,
        "POST",
        "/api/chat",
        json!({"project_id":project,"session_id":normal_id,"input":"/help"}),
        200,
    );
}

#[test]
fn sqlite_reviewer_sessions_are_read_only() {
    reviewer_sessions_are_read_only("sqlite");
}

#[cfg(all(feature = "surrealdb", not(target_os = "android")))]
#[test]
fn surreal_embedded_reviewer_sessions_are_read_only() {
    reviewer_sessions_are_read_only("surreal-embedded");
}

#[test]
fn reviewer_sessions_do_not_enter_event_memory() {
    let state = State(Controller::scratch("reviewer-event-memory"));
    let c = Controller::open_event_memory_fixture(&state.0, 1).unwrap();
    let project = c.board.create_project("Reviewer memory").unwrap().id;
    let normal = c
        .sessions
        .create("agent", &project, "Ordinary work")
        .unwrap();
    c.sessions
        .append_chat_user(&normal.id, "Ordinary message", &[])
        .unwrap();
    c.sessions
        .set_status(&normal.id, SessionStatus::Completed)
        .unwrap();

    let completed = c
        .sessions
        .create_auto_review("reviewer", &project, "Review", "general")
        .unwrap();
    c.sessions
        .set_status(&completed.id, SessionStatus::Completed)
        .unwrap();
    let interrupted = c
        .sessions
        .create_auto_review("reviewer", &project, "Review", "general")
        .unwrap();
    c.sessions
        .append(&interrupted.id, "assistant", "Review-only evidence")
        .unwrap();
    drop(c);

    let c = Controller::open_event_memory_fixture(&state.0, 1).unwrap();
    assert_eq!(
        c.sessions.get(&interrupted.id).unwrap().unwrap().status,
        SessionStatus::Unknown
    );
    c.sessions
        .reconcile(&interrupted.id, SessionStatus::Stopped)
        .unwrap();
    assert_eq!(
        c.sessions.get(&interrupted.id).unwrap().unwrap().status,
        SessionStatus::Stopped
    );
    let trace = c.sessions.transcript(&interrupted.id).unwrap();
    assert_eq!(trace[0].text, "Review-only evidence");
    assert_eq!(trace[1].role, "system");

    let events = c
        .event_log
        .read(&project, "general", 1, i64::MAX, 100)
        .unwrap();
    let rows = json!(events);
    let entries: Vec<_> = rows
        .as_array()
        .unwrap()
        .iter()
        .map(|event| (event["session"].as_str(), event["kind"].as_str()))
        .collect();
    assert_eq!(
        entries,
        [
            (Some(normal.id.as_str()), Some("message")),
            (Some(normal.id.as_str()), Some("session.ended")),
        ],
        "{rows}"
    );
}
