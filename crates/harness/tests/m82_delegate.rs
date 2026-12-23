use harness::agent::{InferenceRouter, ModelResponse, ScriptedModel, ToolCall};
use harness::agents::{AgentDefinition, AgentScope};
use harness::budget::Budget;
use harness::card_run::{run_card, CardRunPolicy};
use harness::controller::Controller;
use harness::fixture::DisposableRepo;
use harness::server::Api;
use harness::tool_permissions::{PermissionSet, ToolPermission, ToolRule};
use serde_json::{json, Value};
use std::sync::Arc;

struct Fixture {
    api: Api,
    repo: DisposableRepo,
    project: String,
    parent: String,
}

impl Fixture {
    fn new() -> Self {
        let repo = DisposableRepo::new("m82");
        let controller = Controller::open_fixture(&Controller::scratch("m82"), 1).unwrap();
        let project = controller.board.create_project("m82").unwrap().id;
        controller
            .board
            .set_project_location(&project, repo.root.to_str().unwrap(), None, None)
            .unwrap();
        let mut settings = controller.board.project_settings(&project).unwrap();
        settings.verification_command =
            Some("grep -q combined app.rs && grep -q parsed parser.rs".into());
        controller
            .board
            .set_project_settings(&project, &settings)
            .unwrap();
        controller
            .agents
            .upsert(&AgentDefinition {
                name: "builder".into(),
                soul_md: String::new(),
                system_prompt: "Build the assigned deliverable.".into(),
                model: String::new(),
                planner_model: None,
                editor_model: None,
                tool_allow: vec!["attributed_edit".into(), "read".into()],
                scope: AgentScope::Project(project.clone()),
            })
            .unwrap();
        controller
            .permissions
            .set("builder", &PermissionSet::new(ToolPermission::Allow))
            .unwrap();
        let parent = controller
            .board
            .create_card(&project, "Parent", "Combine both changes", 0, &[])
            .unwrap()
            .id;
        Self {
            api: Api::new(Arc::new(controller)),
            repo,
            project,
            parent,
        }
    }

    fn request(&self, method: &str, body: Value, token: Option<&str>) -> (u16, Value) {
        let (status, text) = self.api.handle_with_auth(
            method,
            &format!("/api/cards/{}/children", self.parent),
            &body.to_string(),
            token,
        );
        (status, serde_json::from_str(&text).unwrap())
    }

    fn children(&self) -> Vec<Value> {
        let (status, rows) = self.request("GET", Value::Null, None);
        assert_eq!(status, 200, "{rows}");
        rows.as_array().unwrap().clone()
    }

    fn run(&self, card: &str, responses: Vec<ModelResponse>) -> harness::card_run::CardRunOutcome {
        let policy = CardRunPolicy {
            router_builder: Some(Box::new(move || {
                InferenceRouter::new(vec![Box::new(ScriptedModel::new(responses.clone()))])
            })),
            ..Default::default()
        };
        run_card(&self.api.controller, card, &policy).unwrap()
    }
}

fn call(name: &str, arguments: Value) -> ModelResponse {
    ModelResponse::ToolCalls(vec![ToolCall {
        name: name.into(),
        id: "stable-call".into(),
        arguments,
    }])
}

fn child(path: &str, title: &str) -> Value {
    json!({"title":title,"goal":"Edit one file","deliverable":"Report the edit","owner":"builder","files":[path]})
}

#[test]
fn retry_cannot_delegate_away_retained_parent_edits() {
    let f = Fixture::new();
    let first = f.run(
        &f.parent,
        vec![
            call(
                "attributed_edit",
                json!({"path":"app.rs","after":"combined\n"}),
            ),
            ModelResponse::Text("Edited the app.".into()),
        ],
    );
    assert_eq!(first.checks["regression"], "failed", "{first:?}");
    f.api.controller.board.unblock_card(&f.parent).unwrap();
    let retry = f.run(
        &f.parent,
        vec![
            call(
                "delegate",
                json!({"children":[child("parser.rs","Edit parser")]}),
            ),
            ModelResponse::Text("Waiting for the edit.".into()),
        ],
    );
    assert!(f.children().is_empty(), "{retry:?}");
    // A rejected tool call is returned to the model. Its final reply still
    // goes through verification with the parent's original edit.
    let candidate = retry.checks["candidate_revision"].as_str().unwrap();
    let app = f.repo.git(&["show", &format!("{candidate}:app.rs")]);
    assert_eq!(app.stdout, b"combined\n", "{retry:?}");
}

#[test]
fn card_tool_waits_without_holding_capacity_then_assembles_both_children() {
    let f = Fixture::new();
    let budget = Budget::bounded(120, 10, 1);
    f.api
        .controller
        .budgets
        .set_budget(&f.parent, &budget)
        .unwrap();
    let result = f.run(
        &f.parent,
        vec![
            call(
                "delegate",
                json!({"children":[child("app.rs","Edit app"), child("parser.rs","Edit parser")]}),
            ),
            ModelResponse::Text("Waiting for the edits.".into()),
        ],
    );
    assert_eq!(result.status, "waiting_on_children", "{result:?}");
    let rows = f.children();
    assert_eq!(rows.len(), 2);
    let parent_session = f
        .api
        .controller
        .sessions
        .card_sessions(&f.parent)
        .unwrap()
        .remove(0);
    assert_eq!(
        f.api
            .controller
            .sessions
            .transcript(&parent_session)
            .unwrap()
            .iter()
            .filter(|row| row.role == "child_card")
            .count(),
        2
    );
    assert_eq!(f.run(&f.parent, vec![]).status, "waiting_on_children");
    for row in rows {
        let id = row["card_id"].as_str().unwrap();
        assert_eq!(row["owner"], "builder");
        assert_eq!(f.api.controller.budgets.budget(id).unwrap(), budget);
        let (path, content) = if row["title"] == "Edit app" {
            ("app.rs", "combined\n")
        } else {
            ("parser.rs", "parsed\n")
        };
        let result = f.run(
            id,
            vec![
                call("attributed_edit", json!({"path": path, "after":content})),
                ModelResponse::Text(format!("Updated {path}.")),
            ],
        );
        assert_eq!(result.status, "review", "{result:?}");
        assert_eq!(f.api.controller.budgets.budget(id).unwrap(), budget);
    }
    let (status, review) = f.api.handle(
        "GET",
        &format!("/api/cards/{}/review/comments", f.parent),
        "",
    );
    assert_eq!(status, 200);
    let review: Value = serde_json::from_str(&review).unwrap();
    assert!(review["patch"].as_str().unwrap().contains("+combined"));
    assert!(review["patch"].as_str().unwrap().contains("+parsed"));
    assert!(
        !f.repo.read("app.rs").contains("combined"),
        "child edits stay isolated"
    );
    let worktrees = String::from_utf8(f.repo.git(&["worktree", "list"]).stdout).unwrap();
    assert_eq!(
        worktrees.lines().count(),
        1,
        "completed child worktrees close"
    );
}

#[test]
fn pausing_parent_interrupts_assembly_verification() {
    let f = Fixture::new();
    let result = f.run(
        &f.parent,
        vec![
            call(
                "delegate",
                json!({"children":[child("app.rs","Edit app"), child("parser.rs","Edit parser")]}),
            ),
            ModelResponse::Text("Waiting for the edits.".into()),
        ],
    );
    assert_eq!(result.status, "waiting_on_children");
    let c = &f.api.controller;
    let marker = f.repo.root.join("assembly-started");
    let mut settings = c.board.project_settings(&f.project).unwrap();
    settings.sandbox.mode = harness::sandbox::Mode::Off;
    settings.verification_command = Some(format!(
        "if grep -q combined app.rs && grep -q parsed parser.rs; then touch '{}' && sleep 12; fi",
        marker.display()
    ));
    c.board.set_project_settings(&f.project, &settings).unwrap();
    std::thread::scope(|scope| {
        let (send, done) = std::sync::mpsc::channel();
        let f = &f;
        scope.spawn(move || {
            for row in f.children() {
                let (path, after) = if row["title"] == "Edit app" {
                    ("app.rs", "combined\n")
                } else {
                    ("parser.rs", "parsed\n")
                };
                f.run(
                    row["card_id"].as_str().unwrap(),
                    vec![
                        call("attributed_edit", json!({"path":path, "after":after})),
                        ModelResponse::Text("Done.".into()),
                    ],
                );
            }
            send.send(()).unwrap();
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(45);
        while !marker.is_file() {
            assert!(
                std::time::Instant::now() < deadline,
                "assembly check never started"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let (status, body) = f
            .api
            .handle("POST", &format!("/api/cards/{}/pause", f.parent), "{}");
        assert_eq!(status, 200, "{body}");
        assert!(
            done.recv_timeout(std::time::Duration::from_secs(5)).is_ok(),
            "assembly did not stop"
        );
        assert_eq!(
            c.board.card(&f.parent).unwrap().status,
            harness::board::CardStatus::Paused
        );
        assert!(c
            .board
            .attempts(&f.parent)
            .unwrap()
            .iter()
            .all(|attempt| attempt.finished_at.is_some()));
    });
}

#[test]
fn an_assembly_check_report_does_not_block_the_next_card() {
    let f = Fixture::new();
    let result = f.run(
        &f.parent,
        vec![
            call("delegate", json!({"children":[child("app.rs","Edit app")]})),
            ModelResponse::Text("Waiting for the edit.".into()),
        ],
    );
    assert_eq!(result.status, "waiting_on_children");
    let c = &f.api.controller;
    let mut settings = c.board.project_settings(&f.project).unwrap();
    settings.verification_command = Some("touch assembly-report".into());
    c.board.set_project_settings(&f.project, &settings).unwrap();
    let row = &f.children()[0];
    let result = f.run(
        row["card_id"].as_str().unwrap(),
        vec![
            call(
                "attributed_edit",
                json!({"path":"app.rs", "after":"combined\n"}),
            ),
            ModelResponse::Text("Done.".into()),
        ],
    );
    assert_eq!(result.status, "review");
    assert!(f.repo.root.join("assembly-report").is_file());
    assert_eq!(
        c.board.card(&f.parent).unwrap().status,
        harness::board::CardStatus::Review
    );
    let next = c
        .board
        .create_card(&f.project, "Next", "Run", 0, &[])
        .unwrap();
    c.board.ready(&next.id).unwrap();
    assert_eq!(c.tick(&f.project).unwrap().reserved, [next.id]);
}

#[test]
fn pasted_or_replayed_chat_call_returns_the_same_child() {
    use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
    let f = Fixture::new();
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    f.api
        .controller
        .providers
        .create_with_protocol(
            "mock",
            ProviderKind::Local,
            "mock",
            Some(&base),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    let args = json!({"parent_id":f.parent,"children":[child("app.rs","Edit app")]});
    let worker = std::thread::spawn(move || {
        let mut seen = Vec::new();
        let reply = |body: Value| {
            tiny_http::Response::from_string(body.to_string()).with_header(
                tiny_http::Header::from_bytes("Content-Type", "application/json").unwrap(),
            )
        };
        for _ in 0..2 {
            let mut req = server
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap()
                .unwrap();
            let _: Value = serde_json::from_reader(req.as_reader()).unwrap();
            req.respond(reply(json!({"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[{"id":"same","type":"function","function":{"name":"delegate","arguments":args.to_string()}}]}}]}))).unwrap();
            let mut req = server
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap()
                .unwrap();
            let request: Value = serde_json::from_reader(req.as_reader()).unwrap();
            let output = request["messages"].as_array().unwrap().last().unwrap()["content"]
                .as_str()
                .unwrap();
            seen.push(output.to_string());
            req.respond(reply(
                json!({"choices":[{"message":{"role":"assistant","content":"Delegated."}}]}),
            ))
            .unwrap();
        }
        seen
    });
    for _ in 0..2 {
        let session = f
            .api
            .controller
            .sessions
            .create("orchestrator", &f.project, "chat")
            .unwrap();
        let payload =
            json!({"project_id": f.project, "session_id": session.id, "input": "Split this card"});
        let mut frames = String::new();
        let _ = f
            .api
            .stream_chat(&payload.to_string(), &mut |frame| frames.push_str(frame));
        assert!(frames.contains("Delegated."), "{frames}");
        assert_eq!(
            f.api
                .controller
                .sessions
                .transcript(&session.id)
                .unwrap()
                .iter()
                .filter(|row| row.role == "child_card")
                .count(),
            1
        );
    }
    let seen = worker.join().unwrap();
    assert_eq!(seen[0], seen[1]);
    assert!(seen[0].contains("card-"), "{seen:?}");
    assert_eq!(f.children().len(), 1);
}

#[test]
fn refuses_wider_requests_and_obeys_call_policy() {
    let f = Fixture::new();
    let mut parent = PermissionSet::new(ToolPermission::Allow);
    parent
        .rules
        .push(ToolRule::legacy("read", ToolPermission::Deny));
    f.api.controller.permissions.set("worker", &parent).unwrap();
    f.api
        .controller
        .budgets
        .set_budget(&f.parent, &Budget::bounded(60, 4, 1))
        .unwrap();
    for (field, value, message) in [
        ("tool_allow", json!(["read"]), "authority"),
        (
            "budget",
            json!({"bounded": true,"max_duration_secs":60,"max_calls":5,"max_retries":1}),
            "budget",
        ),
    ] {
        let mut spec = child("app.rs", "Denied");
        spec[field] = value;
        let (status, result) = f.request("POST", json!({"children":[spec]}), None);
        assert_eq!(status, 400, "{result}");
        assert!(result.to_string().contains(message), "{result}");
    }
    parent
        .rules
        .push(ToolRule::legacy("delegate", ToolPermission::Deny));
    f.api.controller.permissions.set("worker", &parent).unwrap();
    let run = f.run(
        &f.parent,
        vec![call(
            "delegate",
            json!({"children":[child("app.rs","Denied")]}),
        )],
    );
    assert!(run.error.unwrap().contains("tool delegate is denied"));
    assert!(f.children().is_empty());
}

#[test]
fn only_operators_can_split_a_card() {
    use harness::auth::Role;
    let f = Fixture::new();
    let auth = &f.api.controller.auth;
    auth.setup_owner("owner", "fixture-password").unwrap();
    auth.set_password("viewer", Role::Viewer, "fixture-password")
        .unwrap();
    auth.set_password("operator", Role::Operator, "fixture-password")
        .unwrap();
    auth.set_required(true).unwrap();
    let token = |name| {
        auth.authenticate(name, "fixture-password")
            .unwrap()
            .unwrap()
            .token
    };
    let payload = json!({"children":[{"title":"Summarize","goal":"Read the card","deliverable":"A summary","owner":"builder"}]});
    assert_eq!(
        f.request("POST", payload.clone(), Some(&token("viewer"))).0,
        403
    );
    assert_eq!(f.request("POST", payload, Some(&token("operator"))).0, 201);
    assert_eq!(
        f.request("GET", Value::Null, Some(&token("viewer"))).1[0]["title"],
        "Summarize"
    );
}

#[test]
fn child_run_enforces_inherited_resource_rules_and_file_claims() {
    let f = Fixture::new();
    let policy: PermissionSet = serde_json::from_value(json!({
        "default":"allow","rules":[{"tool":"read","path":"config.rs","permission":"deny"}],
    }))
    .unwrap();
    f.api.controller.permissions.set("worker", &policy).unwrap();
    let (status, outcome) = f.request(
        "POST",
        json!({"children":[child("app.rs", "Write app"), child("parser.rs", "Write parser")]}),
        None,
    );
    assert_eq!(status, 201, "{outcome}");

    let (status, conflict) = f.request(
        "POST",
        json!({"children":[child("config.rs", "Also write config"), child("app.rs", "Double claim")]}),
        None,
    );
    assert_eq!(status, 400, "{conflict}");
    assert!(conflict.to_string().contains("File already claimed"));
    assert_eq!(f.children().len(), 2, "no partial batch");

    // A broader profile (or a later broadening of the parent's policy) does
    // not lift the ceiling that was persisted at the time of delegation.
    f.api
        .controller
        .permissions
        .set("worker", &PermissionSet::new(ToolPermission::Allow))
        .unwrap();
    let run = f.run(
        outcome[0]["card_id"].as_str().unwrap(),
        vec![call("read", json!({"path":"config.rs"}))],
    );
    assert!(run.error.unwrap().contains("tool read is denied"));
    let run = f.run(
        outcome[1]["card_id"].as_str().unwrap(),
        vec![call(
            "attributed_edit",
            json!({"path":"app.rs","after":"outside assignment"}),
        )],
    );
    assert!(run
        .error
        .unwrap()
        .contains("exceeds the child card's file claims"));
    assert!(!f.repo.read("app.rs").contains("outside assignment"));
}

#[test]
fn child_stops_before_a_model_call_that_would_exceed_its_budget() {
    let f = Fixture::new();
    f.api
        .controller
        .budgets
        .set_budget(&f.parent, &Budget::bounded(60, 2, 1))
        .unwrap();
    let (status, rows) = f.request(
        "POST",
        json!({"children":[{
            "title":"Summarize", "goal":"Read the app", "deliverable":"A summary", "owner":"builder",
            "budget":{"bounded":true,"max_duration_secs":60,"max_calls":1,"max_retries":0}
        }]}),
        None,
    );
    assert_eq!(status, 201, "{rows}");
    let id = rows[0]["card_id"].as_str().unwrap();
    let run = f.run(
        id,
        vec![
            call("read", json!({"path":"app.rs"})),
            ModelResponse::Text("Must not run.".into()),
        ],
    );
    assert!(run.error.unwrap().contains("max_calls 1 reached"));
    assert_eq!(f.api.controller.budgets.usage(id).unwrap().calls, 1);
    let retry = f.run(id, vec![ModelResponse::Text("Must not run.".into())]);
    assert!(retry.error.unwrap().contains("no retry budget"));
}
