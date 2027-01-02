use chrono::{TimeDelta, Utc};
use harness::agents::{AgentDefinition, AgentScope};
use harness::auth::Role;
use harness::controller::Controller;
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
use harness::server::Api;
use harness::tool_permissions::{PermissionSet, ToolPermission, ToolRule};
use harness::usage::{UsageDetails, UsageKind, UsageRecord, UsageSample};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The limit of a wait for something that must come.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

struct Fixture {
    api: Api,
    project: String,
}

impl Fixture {
    fn new() -> Self {
        let c = Arc::new(Controller::open_fixture(&Controller::scratch("m86"), 1).unwrap());
        let project = c.board.create_project("demo").unwrap().id;
        c.agents
            .upsert(&AgentDefinition {
                name: "keeper".into(),
                soul_md: String::new(),
                system_prompt: "Maintain the demo goal.".into(),
                model: String::new(),
                planner_model: None,
                editor_model: None,
                tool_allow: vec![],
                scope: AgentScope::Project(project.clone()),
            })
            .unwrap();
        let mut permissions = PermissionSet::new(ToolPermission::Deny);
        permissions
            .rules
            .push(ToolRule::legacy("goal_update", ToolPermission::Allow));
        c.permissions.set("keeper", &permissions).unwrap();
        Self {
            api: Api::new(c),
            project,
        }
    }

    fn provider(&self, replies: Vec<Value>) -> Arc<Mutex<Vec<Value>>> {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        self.api
            .controller
            .providers
            .create_with_protocol(
                "Mock",
                ProviderKind::Local,
                "test-model",
                Some(&format!("http://{}", server.server_addr())),
                AuthSource::None,
                ProviderProtocol::OpenAI,
            )
            .unwrap();
        let seen = Arc::new(Mutex::new(vec![]));
        let captured = seen.clone();
        std::thread::spawn(move || {
            let mut replies = replies.into_iter();
            while let Ok(Some(mut request)) = server.recv_timeout(TEST_WAIT) {
                captured
                    .lock()
                    .unwrap()
                    .push(serde_json::from_reader(request.as_reader()).unwrap());
                let reply = replies
                    .next()
                    .unwrap_or_else(|| answer("Unexpected request"));
                let _ = request.respond(tiny_http::Response::from_string(reply.to_string()));
            }
        });
        seen
    }

    fn request(&self, method: &str, path: &str, body: Value, expected: u16) -> Value {
        let (status, text) = self.api.handle(method, path, &body.to_string());
        assert_eq!(status, expected, "{method} {path}: {text}");
        serde_json::from_str(&text).unwrap()
    }

    fn create(&self, cap: f64) -> Value {
        self.request(
            "POST",
            &format!("/api/projects/{}/goals", self.project),
            json!({
                "title":"Release",
                "objective":"Ship the demo.",
                "criteria":["Build passes"],
                "owner":"keeper",
                "kind":{"type":"interval","seconds":60},
                "limit_usd":cap
            }),
            201,
        )
    }
}

fn answer(text: &str) -> Value {
    json!({"choices":[{"message":{"content":text}}],
        "usage":{"prompt_tokens":4,"completion_tokens":3,"cost":0.02}})
}

fn tools(calls: &[(&str, Value)]) -> Value {
    let calls: Vec<_> = calls
        .iter()
        .enumerate()
        .map(|(i, (name, args))| {
            json!({"id":format!("call-{i}"),"type":"function",
                "function":{"name":name,"arguments":args.to_string()}})
        })
        .collect();
    json!({"choices":[{"message":{"tool_calls":calls}}],
        "usage":{"prompt_tokens":4,"completion_tokens":3,"cost":0.02}})
}

#[test]
fn missed_heartbeat_coalesces_and_a_replayed_slot_has_no_duplicate_effects() {
    let f = Fixture::new();
    let title = "Review CI \u{202e}logs";
    let seen = f.provider(vec![
        tools(&[
            ("goal_update", json!({"action":"note","text":"Checked CI."})),
            (
                "goal_update",
                json!({"action":"criterion","criterion":1,"checked":true,"evidence":"CI passed."}),
            ),
            (
                "goal_update",
                json!({"action":"create_card","title":title,"body":"Check logs."}),
            ),
            ("goal_update", json!({"action":"complete"})),
            ("goal_update", json!({"action":"abandon"})),
        ]),
        answer("Review the new card."),
        answer(
            &json!({"steps":["Check CI logs"],"files":["app.rs"],"checks":["test -f app.rs"]})
                .to_string(),
        ),
    ]);
    let repo = harness::fixture::DisposableRepo::new("m86-plan");
    harness::git_projects::locate(
        &f.api.controller.board,
        &f.project,
        repo.root.to_str().unwrap(),
    )
    .unwrap();
    f.request(
        "PATCH",
        &format!("/api/projects/{}/settings", f.project),
        json!({"plan_mode":true,"sandbox":{"mode":"off"}}),
        200,
    );
    let g = f.create(10.0);
    let id = g["id"].as_str().unwrap();
    let schedule = g["schedule"]["id"].as_str().unwrap();
    let c = &f.api.controller;
    let past = Utc::now() - TimeDelta::hours(6);
    c.schedules.mark_run(schedule, past).unwrap();
    // Reopen the same state to exercise the startup sweep after downtime.
    let api = Api::new(Arc::new(Controller::open_fixture(&c.dir, 1).unwrap()));
    let runs = api.controller.run_due_schedules().unwrap();
    assert_eq!(runs.len(), 1);
    assert!(runs[0].ok, "{}", runs[0].detail);
    assert!(api.controller.run_due_schedules().unwrap().is_empty());
    api.controller.schedules.mark_run(schedule, past).unwrap();
    api.controller.run_due_schedules().unwrap();
    let (status, body) = api.handle("GET", &format!("/api/goals/{id}"), "");
    assert_eq!(status, 200, "{body}");
    let goal: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(goal["status"], "active");
    assert_eq!(goal["notes"].as_array().unwrap().len(), 1);
    assert_eq!(goal["notes"][0]["text"], "Checked CI.");
    assert_eq!(goal["criteria"][0]["evidence"], "CI passed.");
    assert_eq!(goal["criteria"][0]["checked"], true);
    assert_eq!(goal["cards"].as_array().unwrap().len(), 1);
    assert_eq!(goal["cards"][0]["title"], title);
    assert_eq!(goal["cards"][0]["status"], "draft");
    assert_eq!(goal["next_action"], "Review the new card.");
    assert_eq!(api.controller.board.cards(&f.project).unwrap().len(), 1);
    let captured = seen.lock().unwrap();
    assert_eq!(captured.len(), 2);
    assert!(captured[0]["messages"]
        .to_string()
        .contains("Ship the demo."));
    let model_result = captured[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|msg| msg["role"] == "tool")
        .find_map(|msg| {
            let output = msg["content"].as_str()?;
            let result = serde_json::from_str::<Value>(output).ok()?;
            (result["title"] == title).then_some(output)
        })
        .expect("card title should round trip through the model result");
    assert!(
        model_result.contains(r"Review CI \u202elogs"),
        "{model_result:?}"
    );
    let refusals = captured[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|msg| {
            msg["role"] == "tool"
                && msg["content"] == "error: Only the operator may complete or abandon a goal."
        })
        .count();
    assert_eq!(refusals, 2);
    drop(captured);
    let card = goal["cards"][0]["id"].as_str().unwrap();
    api.controller.board.ready(card).unwrap();
    let outcome = harness::card_run::run_card(&api.controller, card, &Default::default()).unwrap();
    assert_eq!(outcome.status, "plan_ready", "{outcome:?}");
}

#[test]
fn linked_card_and_heartbeat_spend_share_one_limit() {
    let f = Fixture::new();
    let c = &f.api.controller;
    let existing = c
        .board
        .create_card(&f.project, "Operator card", "", 0, &[])
        .unwrap();
    let seen = f.provider(vec![
        tools(&[(
            "goal_update",
            json!({"action":"move_card", "card_id":existing.id, "status":"ready"}),
        )]),
        answer("Keep the card in draft."),
    ]);
    let goal = f.request(
        "POST",
        &format!("/api/projects/{}/goals", f.project),
        json!({
            "title":"Release", "objective":"Ship the demo.", "criteria":["Build passes"],
            "owner":"keeper", "card_ids":[existing.id],
            "kind":{"type":"daily","time":"12:00"}, "limit_usd":0.10
        }),
        201,
    );
    let path = format!("/api/goals/{}", goal["id"].as_str().unwrap());
    let run = f.request("POST", &format!("{path}/run"), json!({}), 200);
    assert_eq!(run["ok"], true, "{run}");
    let goal = f.request("GET", &path, Value::Null, 200);
    assert_eq!(goal["cards"][0]["status"], "draft");
    assert_eq!(goal["spend"]["priced_calls"], 2);
    assert!((goal["spend"]["known_usd"].as_f64().unwrap() - 0.04).abs() < 1e-8);
    assert!(goal["budget_pause"].is_null());
    assert!(seen.lock().unwrap()[1]["messages"]
        .to_string()
        .contains("only move its own linked cards"));

    c.usage
        .record_with_details(
            &UsageRecord {
                id: "linked-card-request".into(),
                session_id: "linked-card-session".into(),
                attempt_id: "linked-card-attempt".into(),
                agent: "worker".into(),
                model: "test-model".into(),
                sample: UsageSample {
                    cost: Some(0.06),
                    ..Default::default()
                },
                recorded_at: Utc::now(),
            },
            &UsageDetails {
                project_id: Some(f.project.clone()),
                card_id: Some(existing.id.clone()),
                kind: UsageKind::Card,
                ..Default::default()
            },
        )
        .unwrap();
    let goal = f.request("GET", &path, Value::Null, 200);
    assert_eq!(goal["spend"]["priced_calls"], 3);
    assert!((goal["spend"]["known_usd"].as_f64().unwrap() - 0.10).abs() < 1e-8);
    assert!(goal["budget_pause"]
        .as_str()
        .unwrap()
        .contains("Goal limit"));
    assert_eq!(
        f.request("POST", &format!("{path}/run"), json!({}), 200)["ok"],
        false
    );
    assert_eq!(seen.lock().unwrap().len(), 2);
}

#[test]
fn review_heartbeat_does_not_resend_after_goal_is_paused() {
    use tiny_http::{Header, Response, Server};
    let f = Fixture::new();
    let server = Server::http("127.0.0.1:0").unwrap();
    f.api
        .controller
        .providers
        .create(
            "mock",
            ProviderKind::Local,
            "test",
            Some(&format!("http://{}", server.server_addr())),
            AuthSource::None,
        )
        .unwrap();
    let goal = f.create(100.0);
    let path = format!("/api/goals/{}", goal["id"].as_str().unwrap());
    std::thread::scope(|scope| {
        let run = scope.spawn(|| f.request("POST", &format!("{path}/run"), json!({}), 200));
        let mut first = server.recv_timeout(TEST_WAIT).unwrap().expect("first POST");
        std::io::copy(first.as_reader(), &mut std::io::sink()).unwrap();
        first
            .respond(
                Response::empty(503).with_header(Header::from_bytes("Retry-After", "2").unwrap()),
            )
            .unwrap();
        f.request("POST", &format!("{path}/pause"), json!({}), 200);
        let second = server.recv_timeout(Duration::from_secs(4)).unwrap();
        let sent = second.is_some();
        if let Some(second) = second {
            second
                .respond(Response::from_string(answer("unexpected").to_string()))
                .unwrap();
        }
        let result = run.join().unwrap();
        assert!(!sent, "paused goal sent a retry: {result}");
        assert!(result.to_string().contains("heartbeat stopped"), "{result}");
    });
}

#[test]
fn exhausted_budget_pauses_heartbeat_and_only_operator_can_close() {
    let f = Fixture::new();
    let seen = f.provider(vec![]);
    let g = f.create(0.0);
    let path = format!("/api/goals/{}", g["id"].as_str().unwrap());
    let run = f.request("POST", &format!("{path}/run"), json!({}), 200);
    assert_eq!(run["ok"], false);
    let g = f.request("GET", &path, Value::Null, 200);
    assert!(g["budget_pause"].as_str().unwrap().contains("Goal limit"));
    assert!(seen.lock().unwrap().is_empty());

    let auth = &f.api.controller.auth;
    auth.set_password("owner", Role::Owner, "owner-password")
        .unwrap();
    auth.set_password("viewer", Role::Viewer, "viewer-password")
        .unwrap();
    auth.set_password("operator", Role::Operator, "operator-password")
        .unwrap();
    auth.set_required(true).unwrap();
    let login = |name: &str| {
        f.request(
            "POST",
            "/api/auth/login",
            json!({"name":name,"password":format!("{name}-password")}),
            200,
        )["token"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let close = format!("{path}/complete");
    let (status, _) = f
        .api
        .handle_with_auth("POST", &close, "", Some(&login("viewer")));
    assert_eq!(status, 403);
    let (status, body) = f
        .api
        .handle_with_auth("POST", &close, "", Some(&login("operator")));
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["status"],
        "completed"
    );
}

#[test]
fn heartbeat_fails_closed_on_non_final_anthropic_stop_reasons() {
    for (reason, expected_fragment) in [
        ("model_context_window_exceeded", "context window"),
        ("server_timeout", "server timeout"),
        ("refusal", "refused"),
        ("mystery_stop", "unknown stop reason"),
    ] {
        let f = Fixture::new();
        let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
        let endpoint = format!("http://{}", server.server_addr());
        f.api
            .controller
            .providers
            .create_with_protocol(
                "Mock",
                ProviderKind::Hosted,
                "claude-test",
                Some(&endpoint),
                AuthSource::None,
                ProviderProtocol::Anthropic,
            )
            .unwrap();
        let srv = server.clone();
        let reply = json!({
            "content": [{"type": "text", "text": "partial next action"}],
            "stop_reason": reason,
            "usage": {"input_tokens": 10, "output_tokens": 5}
        });
        let worker = std::thread::spawn(move || {
            if let Ok(Some(mut request)) = srv.recv_timeout(TEST_WAIT) {
                let mut sink = String::new();
                let _ = request.as_reader().read_to_string(&mut sink);
                let _ = request.respond(tiny_http::Response::from_string(reply.to_string()));
            }
        });
        let goal = f.create(100.0);
        let path = format!("/api/goals/{}/run", goal["id"].as_str().unwrap());
        let run = f.request("POST", &path, json!({}), 200);
        server.unblock();
        worker.join().unwrap();
        assert_eq!(run["ok"], false, "{reason}: {run}");
        let err = run["detail"]
            .as_str()
            .unwrap_or_default()
            .to_ascii_lowercase();
        assert!(
            err.contains(expected_fragment),
            "{reason}: expected '{expected_fragment}' in {run}"
        );
    }
}

#[test]
fn heartbeat_preserves_reply_items_and_partial_text_and_enables_cache_marks() {
    let f = Fixture::new();
    let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
    let endpoint = format!("http://{}", server.server_addr());
    f.api
        .controller
        .providers
        .create_with_protocol(
            "Mock",
            ProviderKind::Hosted,
            "claude-test",
            Some(&endpoint),
            AuthSource::None,
            ProviderProtocol::Anthropic,
        )
        .unwrap();
    let seen = Arc::new(Mutex::new(Vec::<Value>::new()));
    let captured = seen.clone();
    let srv = server.clone();
    let worker = std::thread::spawn(move || {
        let replies = [
            json!({
                "content": [
                    {"type": "thinking", "thinking": "check goal", "signature": "sig-hb"},
                    {"type": "text", "text": "Recording note."},
                    {"type": "tool_use", "id": "tu-hb", "name": "goal_update", "input": {"action": "note", "text": "progress"}}
                ],
                "stop_reason": "tool_use",
                "usage": {"input_tokens": 10, "output_tokens": 5}
            }),
            json!({
                "content": [{"type": "text", "text": "Ship next."}],
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 12, "output_tokens": 3}
            }),
        ];
        for reply in replies {
            let Ok(Some(mut req)) = srv.recv_timeout(TEST_WAIT) else {
                break;
            };
            let body: Value = serde_json::from_reader(req.as_reader()).unwrap();
            captured.lock().unwrap().push(body);
            let _ = req.respond(tiny_http::Response::from_string(reply.to_string()));
        }
    });
    let goal = f.create(100.0);
    let path = format!("/api/goals/{}/run", goal["id"].as_str().unwrap());
    let run = f.request("POST", &path, json!({}), 200);
    server.unblock();
    worker.join().unwrap();
    assert_eq!(run["ok"], true, "{run}");
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert!(
        seen[0].to_string().contains("cache_control"),
        "multi-turn heartbeat must not set one_shot: {}",
        seen[0]
    );
    let assistant = seen[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "assistant")
        .expect("assistant message in turn 2");
    assert_eq!(assistant["content"][0]["type"], "thinking");
    assert_eq!(assistant["content"][0]["signature"], "sig-hb");
    assert_eq!(assistant["content"][1]["type"], "text");
    assert_eq!(assistant["content"][1]["text"], "Recording note.");
}
