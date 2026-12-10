use harness::auth::Role;
use harness::controller::Controller;
use harness::fixture::DisposableRepo;
use harness::server::Api;
use serde_json::{json, Value};
use std::sync::Arc;

fn expect((status, body): (u16, String), expected: u16) -> Value {
    assert_eq!(status, expected, "{body}");
    serde_json::from_str(&body).unwrap()
}

fn new_session(api: &Api, project: &str) -> String {
    expect(
        api.handle(
            "POST",
            "/api/sessions",
            &json!({"project": project, "goal": "Operator chat"}).to_string(),
        ),
        201,
    )["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn restores_only_the_current_sessions_draft_and_can_discard_it_after_restart() {
    draft_lifecycle(None);
}

#[cfg(all(feature = "surrealdb", not(target_os = "android")))]
#[test]
fn embedded_surreal_drafts_survive_restart_and_clear_on_send_or_discard() {
    draft_lifecycle(Some("surreal-embedded"));
    send_lifecycle(Some("surreal-embedded"));
}

fn draft_lifecycle(backend: Option<&str>) {
    let repo = DisposableRepo::new("chat-draft-restart");
    let state = repo.path("state");
    if let Some(backend) = backend {
        std::fs::create_dir_all(&state).unwrap();
        harness::storage::configure(&state, backend, &[]).unwrap();
    }
    let (draft, other) = {
        let controller = Arc::new(Controller::open_fixture(&state, 1).unwrap());
        let project = controller.board.create_project("Alpha").unwrap().id;
        let api = Api::new(controller);
        let session = new_session(&api, &project);
        let second = new_session(&api, &project);
        let draft = format!("/api/sessions/{session}/draft?project={project}");
        let other = format!("/api/sessions/{second}/draft?project={project}");
        let linked = new_session(&api, &project);
        api.controller
            .sessions
            .link_card("card-fixture", &linked)
            .unwrap();
        let linked = format!("/api/sessions/{linked}/draft?project={project}");
        expect(api.handle("GET", &linked, ""), 404);
        expect(
            api.handle("PUT", &linked, r#"{"text":"an idle chat only"}"#),
            404,
        );
        assert_eq!(
            expect(api.handle("GET", &draft, ""), 200),
            json!({"text":null})
        );
        expect(api.handle("PUT", &draft, r#"{"text":"first edit"}"#), 200);
        let replacement = json!({"text":"  second edit\n"});
        assert_eq!(
            expect(api.handle("PUT", &draft, &replacement.to_string()), 200),
            replacement
        );
        assert_eq!(
            expect(
                api.handle("GET", &format!("/api/sessions/{session}/transcript"), ""),
                200
            ),
            json!([])
        );
        (draft, other)
    };
    let api = Api::new(Arc::new(Controller::open_fixture(&state, 1).unwrap()));
    assert_eq!(
        expect(api.handle("GET", &draft, ""), 200),
        json!({"text":"  second edit\n"})
    );
    assert_eq!(
        expect(api.handle("GET", &other, ""), 200),
        json!({"text":null})
    );
    expect(
        api.handle("DELETE", &draft, r#"{"text":"different text"}"#),
        409,
    );
    for _ in 0..2 {
        assert_eq!(
            expect(api.handle("DELETE", &draft, ""), 200),
            json!({"text":null})
        );
    }
    assert_eq!(
        expect(api.handle("GET", &draft, ""), 200),
        json!({"text":null})
    );
}

#[test]
fn only_authorized_session_bound_requests_can_change_a_draft() {
    let repo = DisposableRepo::new("chat-draft-auth");
    let controller = Arc::new(Controller::open_fixture(&repo.path("state"), 1).unwrap());
    let project = controller.board.create_project("Alpha").unwrap().id;
    let other = controller.board.create_project("Beta").unwrap().id;
    let api = Api::new(controller.clone());
    let session = new_session(&api, &project);
    let draft = format!("/api/sessions/{session}/draft?project={project}");
    let wrong_project = format!("/api/sessions/{session}/draft?project={other}");
    let missing_session = format!("/api/sessions/ses-absent/draft?project={project}");
    let session_without_project = format!("/api/sessions/{session}/draft");
    let text = r#"{"text":"new composer text "}"#;
    for (name, role) in [
        ("owner", Role::Owner),
        ("operator", Role::Operator),
        ("viewer", Role::Viewer),
    ] {
        controller
            .auth
            .set_password(name, role, "fixture password")
            .unwrap();
    }
    controller.auth.set_required(true).unwrap();
    let token = |name| {
        controller
            .auth
            .authenticate(name, "fixture password")
            .unwrap()
            .unwrap()
            .token
    };
    let operator = token("operator");
    let viewer = token("viewer");
    let request = |method, path, body, token| api.handle_with_auth(method, path, body, Some(token));
    for (method, body) in [("GET", ""), ("PUT", text), ("DELETE", "")] {
        expect(api.handle(method, &draft, body), 401);
        expect(request(method, &wrong_project, body, &operator), 404);
        expect(request(method, &missing_session, body, &operator), 404);
        expect(
            request(method, &session_without_project, body, &operator),
            400,
        );
    }
    expect(request("PUT", &draft, text, &viewer), 403);
    expect(request("PUT", &draft, r#"{"text":null}"#, &operator), 400);
    expect(request("PUT", &draft, text, &operator), 200);
    expect(request("DELETE", &draft, "", &viewer), 403);
    assert_eq!(
        expect(
            request(
                "DELETE",
                &draft,
                r#"{"text":"new composer text"}"#,
                &operator
            ),
            409
        ),
        json!({"text":null})
    );
    assert_eq!(
        expect(request("GET", &draft, "", &viewer), 200),
        json!({"text":"new composer text "})
    );
    expect(
        request(
            "DELETE",
            &draft,
            r#"{"text":"new composer text \n"}"#,
            &operator,
        ),
        409,
    );
    expect(request("DELETE", &draft, text, &operator), 200);
    expect(request("DELETE", &draft, text, &operator), 200);
}

#[test]
fn a_draft_write_only_lands_under_its_expected_version() {
    guarded_writes(None);
}

#[cfg(all(feature = "surrealdb", not(target_os = "android")))]
#[test]
fn embedded_surreal_guarded_draft_writes_refuse_stale_versions() {
    guarded_writes(Some("surreal-embedded"));
}

fn guarded_writes(backend: Option<&str>) {
    let repo = DisposableRepo::new("chat-draft-guard");
    let state = repo.path("state");
    if let Some(backend) = backend {
        std::fs::create_dir_all(&state).unwrap();
        harness::storage::configure(&state, backend, &[]).unwrap();
    }
    let controller = Arc::new(Controller::open_fixture(&state, 1).unwrap());
    let project = controller.board.create_project("Alpha").unwrap().id;
    let api = Api::new(controller);
    let session = new_session(&api, &project);
    let draft = format!("/api/sessions/{session}/draft?project={project}");
    // The first conditional write of a session without a draft lands.
    let first = json!({"text":"first","expected":null});
    assert_eq!(
        expect(api.handle("PUT", &draft, &first.to_string()), 200),
        json!({"text":"first"})
    );
    // A write that matches the stored draft lands and advances the version.
    let second = json!({"text":"second","expected":"first"});
    assert_eq!(
        expect(api.handle("PUT", &draft, &second.to_string()), 200),
        json!({"text":"second"})
    );
    // A stale version is refused and changes nothing.
    let stale = json!({"text":"stale","expected":"first"});
    expect(api.handle("PUT", &draft, &stale.to_string()), 409);
    assert_eq!(
        expect(api.handle("GET", &draft, ""), 200),
        json!({"text":"second"})
    );
    // An expect-absent write is refused while a draft is stored.
    let clobber = json!({"text":"clobber","expected":null});
    expect(api.handle("PUT", &draft, &clobber.to_string()), 409);
    assert_eq!(
        expect(api.handle("GET", &draft, ""), 200),
        json!({"text":"second"})
    );
    // A malformed guard is refused.
    expect(
        api.handle("PUT", &draft, r#"{"text":"x","expected":3}"#),
        400,
    );
    // An omitted guard stays unconditional for legacy clients.
    let legacy = json!({"text":"legacy"});
    assert_eq!(
        expect(api.handle("PUT", &draft, &legacy.to_string()), 200),
        json!({"text":"legacy"})
    );
    // A discard compares against the text it names.
    expect(api.handle("DELETE", &draft, r#"{"text":"stale"}"#), 409);
    expect(api.handle("DELETE", &draft, r#"{"text":"legacy"}"#), 200);
    assert_eq!(
        expect(api.handle("GET", &draft, ""), 200),
        json!({"text":null})
    );
}

#[test]
fn rejected_or_different_sends_preserve_a_draft_and_a_matching_accepted_send_clears_it() {
    send_lifecycle(None);
}

fn send_lifecycle(backend: Option<&str>) {
    let repo = DisposableRepo::new("chat-draft-send");
    let state = repo.path("state");
    if let Some(backend) = backend {
        std::fs::create_dir_all(&state).unwrap();
        harness::storage::configure(&state, backend, &[]).unwrap();
    }
    let controller = Arc::new(Controller::open_fixture(&state, 1).unwrap());
    let project = controller.board.create_project("Alpha").unwrap().id;
    let other = controller.board.create_project("Beta").unwrap().id;
    let api = Api::new(controller);
    let session = new_session(&api, &project);
    let draft = format!("/api/sessions/{session}/draft?project={project}");
    let saved = json!({"text":"/help"});
    expect(api.handle("PUT", &draft, &saved.to_string()), 200);
    let send = |project: &str, input: &str| {
        api.handle(
            "POST",
            "/api/chat",
            &json!({"project_id":project,"session_id":session,"input":input}).to_string(),
        )
    };
    expect(send(&other, "/help"), 400);
    expect(send(&project, "/status"), 200);
    assert_eq!(expect(api.handle("GET", &draft, ""), 200), saved);
    expect(send(&project, "/help"), 200);
    assert_eq!(
        expect(api.handle("GET", &draft, ""), 200),
        json!({"text":null})
    );

    let saved = json!({"text":"/status"});
    expect(api.handle("PUT", &draft, &saved.to_string()), 200);
    let mut done = false;
    api.stream_chat(
        &json!({"project_id":project,"session_id":session,"input":"/status"}).to_string(),
        &mut |event| done |= event.starts_with("event: done\n"),
    )
    .unwrap();
    assert!(done);
    assert_eq!(
        expect(api.handle("GET", &draft, ""), 200),
        json!({"text":null})
    );
}
