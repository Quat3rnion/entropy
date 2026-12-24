use harness::auth::Role;
use harness::controller::Controller;
use harness::fixture::DisposableRepo;
use harness::model_routing::{ModelRoute, ModelTarget};
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
use harness::server::Api;
use serde_json::{json, Value};
use std::sync::{mpsc, Arc};
use std::time::Duration;
use tiny_http::{Request, Response, Server};

type Reply = (u16, Value);

struct Fixture {
    controller: Arc<Controller>,
    repo: DisposableRepo,
    project: String,
    card: String,
    requests: mpsc::Receiver<(Value, Request)>,
}

impl Fixture {
    fn new(plan_mode: bool) -> Self {
        let server = Server::http("127.0.0.1:0").unwrap();
        let repo = DisposableRepo::new("m83-repo");
        let controller =
            Arc::new(Controller::open_fixture(&Controller::scratch("m83"), 1).unwrap());
        let project = controller.board.create_project("m83").unwrap().id;
        harness::git_projects::locate(&controller.board, &project, repo.root.to_str().unwrap())
            .unwrap();
        let card = controller
            .board
            .create_card(
                &project,
                "Change the sum",
                "Make the fixture change",
                3,
                &[],
            )
            .unwrap()
            .id;
        let provider = controller
            .providers
            .create_with_protocol(
                "fixture",
                ProviderKind::Local,
                "fixture",
                Some(&format!("http://{}", server.server_addr())),
                AuthSource::None,
                ProviderProtocol::OpenAI,
            )
            .unwrap()
            .id;
        controller
            .routes
            .upsert(&ModelRoute {
                key: "worker".into(),
                project_id: Some(project.clone()),
                primary: ModelTarget {
                    provider_id: provider,
                    model: "worker-model".into(),
                },
                fallbacks: vec![],
            })
            .unwrap();
        let (send, requests) = mpsc::channel();
        std::thread::spawn(move || {
            while let Ok(mut req) = server.recv() {
                let body = serde_json::from_reader(req.as_reader()).unwrap();
                if send.send((body, req)).is_err() {
                    break;
                }
            }
        });
        let f = Self {
            controller,
            repo,
            project,
            card,
            requests,
        };
        let (status, settings) = call(
            f.controller.clone(),
            "PATCH",
            &format!("/api/projects/{}/settings", f.project),
            json!({"plan_mode": plan_mode, "sandbox": {"mode": "off"}, "verification_command": "test -f app.rs"}),
            None,
        );
        assert_eq!(status, 200, "{settings}");
        assert_eq!(settings["plan_mode"], plan_mode);
        f
    }

    fn request(&self, method: &str, suffix: &str, data: Value, token: Option<&str>) -> Reply {
        call(
            self.controller.clone(),
            method,
            &format!("/api/cards/{}{suffix}", self.card),
            data,
            token,
        )
    }

    fn start(
        &self,
        suffix: &str,
        data: Value,
        token: Option<String>,
    ) -> std::thread::JoinHandle<Reply> {
        let path = format!("/api/cards/{}{suffix}", self.card);
        let controller = self.controller.clone();
        std::thread::spawn(move || call(controller, "POST", &path, data, token.as_deref()))
    }

    fn next(&self) -> (Value, Request) {
        self.requests
            .recv_timeout(Duration::from_secs(60))
            .expect("model request")
    }

    fn card(&self, token: Option<&str>) -> Value {
        let (status, body) = self.request("GET", "", Value::Null, token);
        assert_eq!(status, 200, "{body}");
        body
    }
}

fn call(
    controller: Arc<Controller>,
    method: &str,
    path: &str,
    data: Value,
    token: Option<&str>,
) -> Reply {
    let (status, body) =
        Api::new(controller).handle_with_auth(method, path, &data.to_string(), token);
    (status, serde_json::from_str(&body).unwrap())
}

fn answer(req: Request, content: &str) {
    req.respond(Response::from_string(
        json!({"choices":[{"message":{"content":content}}]}).to_string(),
    ))
    .unwrap();
}

fn tool(req: Request, name: &str, args: Value) {
    req.respond(Response::from_string(json!({"choices":[{"message":{"tool_calls":[{
        "id":format!("call-{name}"), "type":"function", "function":{"name":name, "arguments":args.to_string()}
    }]}}]}).to_string())).unwrap();
}

fn plan(step: &str) -> Value {
    json!({"steps":[step], "files":["app.rs"], "checks":["test -f app.rs"]})
}

fn last(body: &Value) -> &str {
    body["messages"].as_array().unwrap().last().unwrap()["content"]
        .as_str()
        .unwrap()
}

fn edit() -> Value {
    json!({"path":"app.rs","old_string":"a + b","new_string":"a - b"})
}

#[test]
fn planning_refuses_a_forged_delegate_call_without_creating_children() {
    use harness::agents::{AgentDefinition, AgentScope};
    use harness::tool_permissions::{PermissionSet, ToolPermission};

    let f = Fixture::new(true);
    f.controller
        .agents
        .upsert(&AgentDefinition {
            name: "builder".into(),
            soul_md: String::new(),
            system_prompt: "Work on the assigned card.".into(),
            model: String::new(),
            planner_model: None,
            editor_model: None,
            tool_allow: vec!["attributed_edit".into()],
            scope: AgentScope::Project(f.project.clone()),
        })
        .unwrap();
    f.controller
        .permissions
        .set("builder", &PermissionSet::new(ToolPermission::Allow))
        .unwrap();
    let job = f.start("/auto-run", json!({}), None);
    let (body, request) = f.next();
    assert!(body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .all(|tool| tool["function"]["name"] != "delegate"));
    tool(
        request,
        "delegate",
        json!({"children":[{
            "title":"Change the sum", "goal":"Edit app.rs", "deliverable":"An attributed edit",
            "owner":"builder", "files":["app.rs"]
        }]}),
    );
    let (body, request) = f.next();
    assert_eq!(last(&body), "error: plan mode: read only (delegate)");
    answer(request, &plan("Change the arithmetic").to_string());
    let (status, outcome) = job.join().unwrap();
    assert_eq!(status, 200, "{outcome}");
    assert_eq!(outcome["card_state"], "plan_ready");
    let (status, children) = f.request("GET", "/children", Value::Null, None);
    assert_eq!(status, 200, "{children}");
    assert_eq!(children, json!([]));
}

#[test]
fn a_plan_blocks_effects_until_the_operator_approves_the_exact_revision() {
    let f = Fixture::new(true);
    let job = f.start("/auto-run", json!({}), None);
    let (body, request) = f.next();
    assert!(body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .all(|tool| tool["function"]["name"] != "attributed_edit"));
    tool(request, "read", json!({"path":"app.rs"}));
    let (body, request) = f.next();
    assert!(last(&body).contains("a + b"));
    tool(request, "attributed_edit", edit());
    let (body, request) = f.next();
    assert_eq!(last(&body), "error: plan mode: read only (attributed_edit)");
    assert!(f.repo.read("app.rs").contains("a + b"));
    tool(request, "diagnostics", json!({}));
    let (body, request) = f.next();
    assert_eq!(last(&body), "error: plan mode: read only (diagnostics)");
    answer(request, &plan("Initial approach").to_string());
    let (status, outcome) = job.join().unwrap();
    assert_eq!(status, 200, "{outcome}");
    assert_eq!(outcome["card_state"], "plan_ready");
    assert_eq!(outcome["checks"]["regression"], "not_run");
    let card = f.card(None);
    assert_eq!(card["plan"]["draft"], plan("Initial approach"));
    let revision = &card["plan"]["revision"];
    assert_eq!(
        f.request("POST", "/auto-run", json!({}), None).1["status"],
        "plan_ready"
    );
    let update = json!({"revision": revision, "draft": plan("Use subtraction")});
    assert_eq!(f.request("PATCH", "/plan", update, None).0, 200);
    assert_eq!(
        f.request("POST", "/plan/approve", json!({"revision":revision}), None)
            .0,
        409
    );
    let card = f.card(None);
    let job = f.start(
        "/plan/approve",
        json!({"revision":card["plan"]["revision"]}),
        None,
    );
    let (body, request) = f.next();
    assert!(last(&body).contains("Approved plan"));
    assert!(last(&body).contains("Use subtraction"));
    assert!(!last(&body).contains("Initial approach"));
    tool(request, "attributed_edit", edit());
    let (body, request) = f.next();
    assert!(last(&body).contains("a - b"), "{}", last(&body));
    answer(request, "Change complete");
    let (status, outcome) = job.join().unwrap();
    assert_eq!(status, 200, "{outcome}");
    assert_eq!(outcome["status"], "review", "{outcome}");
    assert_eq!(f.card(None)["plan"]["state"], "approved");
    let (status, events) = f.request("GET", "/events", Value::Null, None);
    assert_eq!(status, 200);
    for kind in ["plan.ready", "plan.edited", "plan.approved"] {
        assert!(
            events.as_array().unwrap().iter().any(|e| e["kind"] == kind),
            "{kind}: {events}"
        );
    }
    let (status, transcript) = f.request("GET", "/transcript", Value::Null, None);
    assert_eq!(status, 200);
    assert!(transcript.to_string().contains("Approved plan"));
}

#[test]
fn rejecting_a_plan_reruns_it_with_feedback_and_only_operators_can_decide() {
    let f = Fixture::new(false);
    assert_eq!(
        f.request("PUT", "/execution", json!({"plan_mode":true}), None)
            .0,
        200
    );
    let job = f.start("/auto-run", json!({}), None);
    let (_, request) = f.next();
    answer(request, &plan("Not quite right").to_string());
    assert_eq!(job.join().unwrap().1["status"], "plan_ready");
    let revision = f.card(None)["plan"]["revision"].clone();
    let auth = &f.controller.auth;
    auth.setup_owner("owner", "secret-password").unwrap();
    let token = |name, role| {
        auth.set_password(name, role, "secret-password").unwrap();
        auth.authenticate(name, "secret-password")
            .unwrap()
            .unwrap()
            .token
    };
    let viewer = token("viewer", Role::Viewer);
    let operator = token("operator", Role::Operator);
    auth.set_required(true).unwrap();
    let feedback = json!({"revision":revision, "comment":"Keep the signature unchanged"});
    for (method, suffix) in [
        ("POST", "/plan/reject"),
        ("POST", "/plan/approve"),
        ("PATCH", "/plan"),
    ] {
        assert_eq!(
            f.request(method, suffix, feedback.clone(), Some(&viewer)).0,
            403
        );
    }
    // An existing plan must still be approved even if the override is changed.
    assert_eq!(
        f.request(
            "PUT",
            "/execution",
            json!({"revision":1, "plan_mode":false}),
            Some(&operator)
        )
        .0,
        200
    );
    let job = f.start("/plan/reject", feedback, Some(operator.clone()));
    let (body, request) = f.next();
    assert!(last(&body).contains("Keep the signature unchanged"));
    tool(
        request,
        "managed_shell",
        json!({"command":"touch must-not-exist"}),
    );
    let (body, request) = f.next();
    assert_eq!(last(&body), "error: plan mode: read only (managed_shell)");
    assert!(!f.repo.path("must-not-exist").exists());
    answer(request, &plan("Keep the signature").to_string());
    assert_eq!(job.join().unwrap().1["status"], "plan_ready");
    let card = f.card(Some(&viewer));
    assert_eq!(card["plan"]["draft"], plan("Keep the signature"));
    assert!(card["plan"]["revision"].as_u64().unwrap() > revision.as_u64().unwrap());
}

#[test]
fn explicit_off_overrides_the_project_default() {
    let f = Fixture::new(true);
    assert_eq!(
        f.request("PUT", "/execution", json!({"plan_mode":false}), None)
            .0,
        200
    );
    let job = f.start("/auto-run", json!({}), None);
    let (body, request) = f.next();
    assert!(body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|tool| tool["function"]["name"] == "attributed_edit"));
    answer(request, "No planning required");
    assert_eq!(job.join().unwrap().1["status"], "review");
    assert!(f.card(None)["plan"].is_null());
}

#[test]
fn steering_and_queueing_keep_the_planning_policy_and_use_the_final_plan() {
    let f = Fixture::new(true);
    let job = f.start("/auto-run", json!({}), None);
    let (_, interrupted) = f.next();
    let session = f
        .controller
        .sessions
        .card_sessions(&f.card)
        .unwrap()
        .remove(0);
    let inject = |kind, text| {
        call(
            f.controller.clone(),
            "POST",
            &format!("/api/sessions/{session}/inject"),
            json!({"kind":kind, "text":text}),
            None,
        )
    };
    assert_eq!(inject("steer", "Change direction").0, 201);
    let (body, request) = f.next();
    drop(interrupted);
    assert_eq!(last(&body), "Change direction");
    assert_eq!(inject("queue", "Remember to preserve the API").0, 201);
    // Queue messages are allowed to arrive before the model emits a plan.
    answer(request, "I will update the approach.");
    let (body, request) = f.next();
    assert_eq!(last(&body), "Remember to preserve the API");
    tool(
        request,
        "agent_message",
        json!({"action":"send", "text":"Denied in plan mode"}),
    );
    let (body, request) = f.next();
    assert_eq!(last(&body), "error: plan mode: read only (agent_message)");
    answer(request, &plan("Preserve the API").to_string());
    assert_eq!(job.join().unwrap().1["status"], "plan_ready");
    assert_eq!(f.card(None)["plan"]["draft"], plan("Preserve the API"));
}

#[test]
fn an_invalid_plan_does_not_open_the_approval_gate_or_run_verification() {
    let f = Fixture::new(true);
    let job = f.start("/auto-run", json!({}), None);
    let (_, request) = f.next();
    answer(request, "This is not a structured plan.");
    let (status, outcome) = job.join().unwrap();
    assert_eq!(status, 200);
    assert_eq!(outcome["status"], "failed");
    assert!(outcome["error"].as_str().unwrap().contains("JSON object"));
    let card = f.card(None);
    assert_eq!(card["status"], "blocked");
    assert_eq!(card["plan"]["state"], "planning");
    assert_eq!(
        f.request("POST", "/plan/approve", json!({"revision":0}), None)
            .0,
        409
    );
}
