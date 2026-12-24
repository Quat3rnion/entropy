use harness::controller::Controller;
use harness::fixture::DisposableRepo;
use harness::model_routing::{ModelRoute, ModelTarget};
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
use harness::server::Api;
use serde_json::{json, Value};
use std::sync::{mpsc, Arc};
use std::time::Duration;
use tiny_http::{Request, Response, Server};

/// The limit of a wait for something that must come.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

struct Fixture {
    controller: Arc<Controller>,
    repo: DisposableRepo,
    card: String,
    project: String,
    provider: String,
    requests: mpsc::Receiver<(Value, Request)>,
}

impl Fixture {
    fn new() -> Self {
        let server = Server::http("127.0.0.1:0").unwrap();
        let repo = DisposableRepo::new("m89-repo");
        let controller =
            Arc::new(Controller::open_fixture(&Controller::scratch("m89"), 1).unwrap());
        let project = controller.board.create_project("m89").unwrap().id;
        harness::git_projects::locate(&controller.board, &project, repo.root.to_str().unwrap())
            .unwrap();
        let card = controller
            .board
            .create_card(&project, "Change the sum", "Change the fixture", 3, &[])
            .unwrap()
            .id;
        let provider = controller
            .providers
            .create_with_protocol(
                "fixture",
                ProviderKind::Local,
                "worker-model",
                Some(&format!("http://{}", server.server_addr())),
                AuthSource::None,
                ProviderProtocol::OpenAI,
            )
            .unwrap()
            .id;
        let mut catalog_entry = controller.providers.get(&provider).unwrap().unwrap();
        catalog_entry.models = vec!["editor-model".into(), "profile-planner".into()];
        // The resume tests exercise the retry path, so the fixture states
        // the retry budget explicitly; an unset policy means one attempt.
        catalog_entry.max_retries = Some(4);
        controller.providers.upsert(&catalog_entry).unwrap();
        controller
            .routes
            .upsert(&ModelRoute {
                key: "architect".into(),
                project_id: Some(project.clone()),
                primary: ModelTarget {
                    provider_id: provider.clone(),
                    model: "planner-model".into(),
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
            card,
            project,
            provider,
            requests,
        };
        assert_eq!(
            f.api(
                "PATCH",
                &format!("/api/projects/{}/settings", f.project),
                json!({"sandbox":{"mode":"off"}, "verification_command":"test -f app.rs"}),
                None
            )
            .0,
            200
        );
        f
    }

    fn api(&self, method: &str, path: &str, data: Value, token: Option<&str>) -> (u16, Value) {
        call(&self.controller, method, path, data, token)
    }

    fn card_path(&self, suffix: &str) -> String {
        format!("/api/cards/{}{suffix}", self.card)
    }

    fn configure(&self, plan_mode: bool, editor: bool) -> Value {
        let payload = json!({
            "plan_mode": plan_mode,
            "planner_model": {"route":"architect"},
            "editor_model": editor.then(|| json!({"provider_id":self.provider,"model":"editor-model"})),
        });
        let (status, result) = self.api("PUT", &self.card_path("/execution"), payload, None);
        assert_eq!(status, 200, "{result}");
        result
    }

    fn start(&self, suffix: &str, data: Value) -> std::thread::JoinHandle<(u16, Value)> {
        let path = self.card_path(suffix);
        let controller = self.controller.clone();
        std::thread::spawn(move || call(&controller, "POST", &path, data, None))
    }

    fn next(&self) -> (Value, Request) {
        self.requests
            .recv_timeout(TEST_WAIT)
            .expect("model request")
    }

    fn inject(&self, session: &str, kind: &str, text: &str) {
        let (status, output) = self.api(
            "POST",
            &format!("/api/sessions/{session}/inject"),
            json!({ "kind":kind, "text":text }),
            None,
        );
        assert_eq!(status, 201, "{kind} {text}: {output}");
    }
}

fn call(
    controller: &Arc<Controller>,
    method: &str,
    path: &str,
    data: Value,
    token: Option<&str>,
) -> (u16, Value) {
    let (status, body) =
        Api::new(controller.clone()).handle_with_auth(method, path, &data.to_string(), token);
    (status, serde_json::from_str(&body).unwrap())
}

fn answer(req: Request, message: Value) {
    req.respond(Response::from_string(
        json!({
            "choices":[{"message":message}],
            "usage":{"prompt_tokens":13,"completion_tokens":7}
        })
        .to_string(),
    ))
    .unwrap();
}

fn tools(body: &Value, name: &str) -> bool {
    body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["function"]["name"] == name)
}

fn last(body: &Value) -> &str {
    body["messages"].as_array().unwrap().last().unwrap()["content"]
        .as_str()
        .unwrap()
}

fn plan(req: Request) {
    answer(
        req,
        json!({"content":r#"{"steps":["Use subtraction"],"files":["app.rs"],"checks":["test -f app.rs"]}"#}),
    );
}

fn say(req: Request, text: &str) {
    answer(req, json!({"content":text}));
}

fn tool(req: Request, name: &str, arguments: Value) {
    answer(
        req,
        json!({"tool_calls":[{"id":"step","type":"function","function":{
            "name":name, "arguments":arguments.to_string()
        }}]}),
    );
}

#[test]
fn stop_interrupts_an_unlimited_card_while_waiting_for_the_model() {
    for unlimited in [false, true] {
        let f = Fixture::new();
        let (status, saved) = f.api(
            "PUT",
            &f.card_path("/execution"),
            json!({"unlimited_run_budget":unlimited}),
            None,
        );
        assert_eq!(status, 200, "{saved}");
        assert_eq!(saved["unlimited_run_budget"], unlimited);
        let job = f.start("/auto-run", json!({}));
        let (_, _held_request) = f.next();
        let (status, stopped) = f.api("POST", &f.card_path("/cancel"), json!({}), None);
        assert_eq!(status, 200, "{stopped}");
        assert_eq!(stopped["status"], "canceled", "{stopped}");
        // The running request can lose its reservation when Cancel releases it.
        // The durable card, not that request's response, is the terminal state.
        job.join().unwrap();
        let (_, card) = f.api("GET", &f.card_path(""), Value::Null, None);
        assert_eq!(card["status"], "canceled", "{card}");
        assert!(f.requests.try_recv().is_err());
    }
}

#[test]
fn a_read_only_planner_hands_its_plan_to_the_editor() {
    let f = Fixture::new();
    assert_eq!(
        f.api(
            "PATCH",
            &format!("/api/projects/{}/settings", f.project),
            json!({"max_turns":1,"max_cost_usd":0.01,"unlimited_run_budget":true}),
            None
        )
        .0,
        200
    );
    f.configure(false, true);
    let job = f.start("/auto-run", json!({}));
    let (body, request) = f.next();
    assert_eq!(body["model"], "planner-model");
    assert!(tools(&body, "repo_map"));
    assert!(!tools(&body, "attributed_edit"));
    let edit = json!({"path":"app.rs","old_string":"a + b","new_string":"a - b"});
    let edit_call = json!({"tool_calls":[{"id":"edit","type":"function","function":{
        "name":"attributed_edit","arguments":edit.to_string()
    }}]});
    answer(request, edit_call.clone());
    let (body, request) = f.next();
    assert_eq!(last(&body), "error: plan mode: read only (attributed_edit)");
    assert!(f.repo.read("app.rs").contains("a + b"));
    plan(request);
    let (body, request) = f.next();
    assert_eq!(body["model"], "editor-model");
    assert!(last(&body).contains("Use subtraction"));
    assert!(tools(&body, "attributed_edit"));
    answer(request, edit_call);
    let (body, request) = f.next();
    assert!(last(&body).contains("a - b"));
    answer(request, json!({"content":"Changed the sum."}));
    let (status, outcome) = job.join().unwrap();
    assert_eq!(status, 200, "{outcome}");
    assert_eq!(outcome["status"], "review", "{outcome}");
    let (_, stats) = f.api(
        "GET",
        &format!("/api/stats?project={}&phase=planner", f.project),
        Value::Null,
        None,
    );
    assert_eq!(stats["by_model"][0]["model_id"], "planner-model", "{stats}");
    assert_eq!(stats["by_model"][0]["requests"], 2, "{stats}");
    let (_, stats) = f.api(
        "GET",
        &format!("/api/stats?project={}&phase=editor", f.project),
        Value::Null,
        None,
    );
    assert_eq!(stats["by_model"][0]["model_id"], "editor-model", "{stats}");
    assert_eq!(stats["by_model"][0]["requests"], 2, "{stats}");
    let (_, all_stats) = f.api(
        "GET",
        &format!("/api/stats?project={}", f.project),
        Value::Null,
        None,
    );
    assert_eq!(all_stats["by_phase"].as_array().unwrap().len(), 2);
    for row in all_stats["by_phase"].as_array().unwrap() {
        assert_eq!(row["requests"], 2);
        assert_eq!(row["tokens"], 40);
    }
    let (_, transcript) = f.api("GET", &f.card_path("/transcript"), Value::Null, None);
    let transcript = transcript.to_string();
    for label in ["planner", "planner-model", "editor", "editor-model"] {
        assert!(transcript.contains(label), "{transcript}");
    }
}

#[test]
fn one_phase_setting_keeps_the_regular_worker() {
    let f = Fixture::new();
    f.configure(false, false);
    let job = f.start("/auto-run", json!({}));
    let (body, req) = f.next();
    assert_eq!(body["model"], "worker-model");
    assert!(tools(&body, "attributed_edit"));
    say(req, "Nothing to change.");
    assert_eq!(job.join().unwrap().1["status"], "review");
    assert!(f.api("GET", &f.card_path(""), Value::Null, None).1["plan"].is_null());
}

#[test]
fn approval_stays_between_the_selected_models() {
    let f = Fixture::new();
    f.configure(true, true);
    let job = f.start("/auto-run", json!({}));
    let (body, req) = f.next();
    assert_eq!(body["model"], "planner-model");
    plan(req);
    assert_eq!(job.join().unwrap().1["status"], "plan_ready");
    assert!(f.requests.try_recv().is_err());
    let card = f.api("GET", &f.card_path(""), Value::Null, None).1;
    let job = f.start(
        "/plan/approve",
        json!({"revision":card["plan"]["revision"]}),
    );
    let (body, req) = f.next();
    assert_eq!(body["model"], "editor-model");
    assert!(last(&body).contains("Approved plan"));
    assert!(last(&body).contains("Use subtraction"));
    say(req, "Done.");
    assert_eq!(job.join().unwrap().1["status"], "review");
}

#[test]
fn only_operators_can_change_phase_settings_and_card_selection_overrides_the_profile() {
    use harness::auth::Role;
    let f = Fixture::new();
    let path = format!("/api/projects/{}/agents", f.project);
    let (status, _) = f.api(
        "POST",
        &path,
        json!({
            "name":"worker","scope":"global","model":"","tool_allow":[],
            "system_prompt":"Follow the M89 worker profile.","soul_md":""
        }),
        None,
    );
    assert_eq!(status, 201);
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
    let planner = json!({"provider_id":f.provider,"model":"profile-planner"});
    let editor = json!({"provider_id":f.provider,"model":"editor-model"});
    let profile = json!({
        "name":"worker","scope":{"project":f.project},"planner_model":planner,"editor_model":editor
    });
    let phase_path = "/api/agents/phase-models";
    let execution_path = f.card_path("/execution");
    let card_settings = json!({"planner_model":{"route":"architect"}});
    assert_eq!(
        f.api("PATCH", phase_path, profile.clone(), Some(&viewer)).0,
        403
    );
    assert_eq!(
        f.api("PUT", &execution_path, card_settings.clone(), Some(&viewer))
            .0,
        403
    );
    let (status, saved) = f.api("PATCH", phase_path, profile, Some(&operator));
    assert_eq!(status, 200, "{saved}");
    assert_eq!(saved["system_prompt"], "Follow the M89 worker profile.");
    assert_eq!(
        f.api("PUT", &execution_path, card_settings, Some(&operator))
            .0,
        200
    );
    let path = f.card_path("/auto-run");
    let controller = f.controller.clone();
    std::thread::scope(|scope| {
        let job = scope.spawn(|| call(&controller, "POST", &path, json!({}), Some(&operator)));
        let (body, req) = f.next();
        assert_eq!(body["model"], "planner-model");
        assert!(body.to_string().contains("Follow the M89 worker profile."));
        plan(req);
        let (body, req) = f.next();
        assert_eq!(body["model"], "editor-model");
        say(req, "Done.");
        assert_eq!(job.join().unwrap().1["status"], "review");
    });
}

#[test]
fn guidance_remains_live_and_the_smaller_editor_window_gets_only_the_plan() {
    let f = Fixture::new();
    let mut provider = f.controller.providers.get(&f.provider).unwrap().unwrap();
    provider
        .context_windows
        .insert("planner-model".into(), 100_000);
    // The editor runs on a smaller window: its request must stay inside
    // that window while it receives only the plan.
    let editor_window: usize = 16_000;
    provider
        .context_windows
        .insert("editor-model".into(), u64::try_from(editor_window).unwrap());
    f.controller.providers.upsert(&provider).unwrap();
    let large = "PlannerOnly".repeat(6000);
    std::fs::write(f.repo.path("planner-notes.txt"), &large).unwrap();
    f.configure(false, true);
    let job = f.start("/auto-run", json!({}));
    let (_, req) = f.next();
    let session = f
        .controller
        .sessions
        .card_sessions(&f.card)
        .unwrap()
        .remove(0);
    f.inject(&session, "steer", "Read the notes first.");
    let (body, req2) = f.next();
    drop(req);
    assert_eq!(last(&body), "Read the notes first.");
    tool(
        req2,
        "read",
        json!({"path":"planner-notes.txt","max_bytes":65000}),
    );
    let (body, req) = f.next();
    assert!(last(&body).contains("PlannerOnly"));
    f.inject(&session, "queue", "Keep the public API.");
    say(req, "I will refine the plan.");
    let (body, req) = f.next();
    assert_eq!(last(&body), "Keep the public API.");
    plan(req);
    let (body, req) = f.next();
    assert_eq!(body["model"], "editor-model");
    assert!(last(&body).contains("Use subtraction"));
    assert!(!body.to_string().contains("PlannerOnly"));
    // The editor request must fit the editor's actual context window with a
    // safety margin while the editor still gets only the plan. The card
    // schema and the worker Entropy rule grew with the chat tools and
    // coordination features; the request measured 40,495 chars on
    // 2026-12-12.
    assert!(body.to_string().chars().count() / 4 + 4096 < editor_window);
    f.inject(&session, "steer", "Use the approved API.");
    let (body, req2) = f.next();
    drop(req);
    assert_eq!(last(&body), "Use the approved API.");
    f.inject(&session, "queue", "Summarize the result.");
    say(req2, "Done.");
    let (body, req) = f.next();
    assert_eq!(last(&body), "Summarize the result.");
    say(req, "Done and checked.");
    let result = job.join().unwrap().1;
    assert_eq!(result["status"], "review", "{result}");
    let (status, context) = f.api(
        "GET",
        &format!("/api/context?card={}", f.card),
        Value::Null,
        None,
    );
    assert_eq!(status, 200, "{context}");
    assert_eq!(context["window"], editor_window);
    assert_eq!(context["model"], "editor-model");
}

#[test]
fn both_phases_wait_their_turn_and_a_route_can_fail_over() {
    let f = Fixture::new();
    let mut route = f.controller.routes.get("architect").unwrap().unwrap();
    route.primary.model = "busy-model".into();
    route.fallbacks.push(ModelTarget {
        provider_id: f.provider.clone(),
        model: "planner-model".into(),
    });
    f.controller.routes.upsert(&route).unwrap();
    f.configure(false, true);
    let gate = &f.controller.gate;
    gate.set_limit(&f.provider, Some(1)).unwrap();
    let held = gate.try_acquire(&f.provider).unwrap();
    let job = f.start("/auto-run", json!({}));
    let wait_in_queue = || {
        let now = std::time::Instant::now();
        loop {
            let items = f.controller.queue.items(&f.provider).unwrap();
            if let Some(item) = items.first() {
                assert_eq!(item.kind, "card_phase");
                assert_eq!(item.target_id, f.card);
                break;
            }
            assert!(now.elapsed() < TEST_WAIT, "phase did not queue");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(f.requests.try_recv().is_err());
    };
    wait_in_queue();
    drop(held);
    let (body, req) = f.next();
    assert_eq!(body["model"], "busy-model");
    req.respond(Response::from_string("Provider usage limit reached").with_status_code(429))
        .unwrap();
    let (body, req) = f.next();
    assert_eq!(body["model"], "planner-model");
    gate.set_limit(&f.provider, Some(0)).unwrap();
    plan(req);
    wait_in_queue();
    gate.set_limit(&f.provider, Some(1)).unwrap();
    let (body, req) = f.next();
    assert_eq!(body["model"], "editor-model");
    say(req, "Done.");
    assert_eq!(job.join().unwrap().1["status"], "review");
    assert_eq!(f.controller.queue.depth(&f.provider).unwrap(), 0);
}

#[test]
fn planner_cost_counts_against_the_editor_before_it_can_call() {
    use harness::pricing::{PriceOverride, Rates};
    let f = Fixture::new();
    assert_eq!(
        f.api(
            "PATCH",
            &format!("/api/projects/{}/settings", f.project),
            json!({"unlimited_run_budget":true}),
            None
        )
        .0,
        200
    );
    f.configure(false, true);
    for model in ["planner-model", "editor-model"] {
        f.controller
            .pricing
            .set_override(&PriceOverride {
                provider_id: f.provider.clone(),
                model_id: model.into(),
                rates: Rates {
                    input: 1_000_000.0,
                    ..Default::default()
                },
                free: false,
            })
            .unwrap();
    }
    let path = f.card_path("/spending");
    assert_eq!(f.api("PUT", &path, json!({"limit_usd":10}), None).0, 200);
    let job = f.start("/auto-run", json!({}));
    let (body, req) = f.next();
    assert_eq!(body["model"], "planner-model");
    plan(req);
    let result = job.join().unwrap().1;
    assert_eq!(result["status"], "spending_paused", "{result}");
    assert!(f.requests.try_recv().is_err());
    let (_, spending) = f.api("GET", &path, Value::Null, None);
    assert_eq!(spending["spend"]["known_usd"], 13.0, "{spending}");
    assert_eq!(spending["spend"]["priced_calls"], 1);
}

#[test]
fn a_busy_editor_parks_the_plan_in_fifo_and_resumes_without_replanning() {
    use harness::card_run::{run_card, CardRunPolicy};
    use harness::scheduler::ScheduleKind;
    let f = Fixture::new();
    let mut editor = f.controller.providers.get(&f.provider).unwrap().unwrap();
    editor.id = "editor-provider".into();
    editor.name = "Fixture editor".into();
    f.controller.providers.upsert(&editor).unwrap();
    assert_eq!(
        f.api(
            "PUT",
            &f.card_path("/execution"),
            json!({
                "planner_model":{"route":"architect"},
                "editor_model":{"provider_id":editor.id,"model":"editor-model"},
            }),
            None
        )
        .0,
        200
    );
    let controller = f.controller.clone();
    let card = f.card.clone();
    controller.gate.set_limit(&editor.id, Some(1)).unwrap();
    let occupied = controller.gate.try_acquire(&editor.id).unwrap();
    let runner = controller.clone();
    let job = std::thread::spawn(move || {
        run_card(
            &runner,
            &card,
            &CardRunPolicy {
                phase_queue_wait: Some(Duration::from_millis(150)),
                ..Default::default()
            },
        )
        .unwrap()
    });
    let (body, req) = f.next();
    assert_eq!(body["model"], "planner-model");
    plan(req);
    let parked = job.join().unwrap();
    assert_eq!(parked.status, "waiting_on_model", "{parked:?}");
    assert!(parked.error.is_none());
    let waiting = f.controller.queue.items(&editor.id).unwrap();
    assert_eq!(waiting.len(), 1);
    let session = f
        .controller
        .sessions
        .card_sessions(&f.card)
        .unwrap()
        .remove(0);
    assert_eq!(
        f.controller.sessions.get(&session).unwrap().unwrap().status,
        harness::sessions::SessionStatus::Waiting
    );
    assert_eq!(
        f.api("POST", &f.card_path("/auto-run"), json!({}), None).1["status"],
        "waiting_on_model"
    );
    assert_eq!(f.controller.board.attempts(&f.card).unwrap().len(), 1);
    assert!(f.controller.board.attempts(&f.card).unwrap()[0]
        .finished_at
        .is_some());
    assert_eq!(f.controller.drain_provider_queues().unwrap()["ran"], 0);
    assert_eq!(
        f.controller.queue.items(&editor.id).unwrap()[0].id,
        waiting[0].id
    );
    f.controller
        .routes
        .upsert(&ModelRoute {
            key: "orchestrator".into(),
            project_id: Some(f.project.clone()),
            primary: ModelTarget {
                provider_id: editor.id.clone(),
                model: "editor-model".into(),
            },
            fallbacks: vec![],
        })
        .unwrap();
    let schedule = f
        .controller
        .schedules
        .create_prompt(
            &f.project,
            "Run after the editor",
            ScheduleKind::Interval { seconds: 0 },
            chrono::Utc::now(),
        )
        .unwrap();
    assert!(f
        .controller
        .run_schedule(&schedule.id)
        .unwrap()
        .detail
        .starts_with("deferred"));
    assert_eq!(f.controller.queue.depth(&editor.id).unwrap(), 2);
    drop(occupied);
    let restarted = Arc::new(Controller::open_fixture(&f.controller.dir, 1).unwrap());
    assert_eq!(
        restarted.queue.items(&editor.id).unwrap()[0].id,
        waiting[0].id
    );
    let resumed = restarted.clone();
    let drain = std::thread::spawn(move || resumed.drain_provider_queues().unwrap());
    let (body, req) = f.next();
    assert_eq!(body["model"], "editor-model");
    assert!(last(&body).contains("Use subtraction"), "{body}");
    req.respond(Response::from_string("").with_status_code(503))
        .unwrap();
    let (retry, req) = f.next();
    assert_eq!(retry, body);
    say(req, "Done.");
    let (body, req) = f.next();
    assert_eq!(last(&body), "Run after the editor");
    say(req, "Done.");
    assert_eq!(drain.join().unwrap()["ran"], 2);
    assert_eq!(restarted.queue.depth(&editor.id).unwrap(), 0);
    assert!(restarted
        .notifications
        .list(false)
        .unwrap()
        .iter()
        .any(|note| {
            note.session_id.as_deref() == Some(&schedule.id) && note.title == "Schedule ran"
        }));
    assert_eq!(
        restarted.sessions.card_sessions(&f.card).unwrap(),
        vec![session]
    );
    assert_eq!(
        restarted.board.card(&f.card).unwrap().status,
        harness::board::CardStatus::Review
    );
}

#[test]
fn review_editor_keeps_inline_precedence_after_resuming_the_planner() {
    use harness::card_run::{run_card, CardRunPolicy};
    use harness::scheduler::ScheduleKind;
    let f = Fixture::new();
    let mut editor = f.controller.providers.get(&f.provider).unwrap().unwrap();
    editor.id = "editor-provider".into();
    editor.name = "Fixture editor".into();
    f.controller.providers.upsert(&editor).unwrap();
    assert_eq!(
        f.api(
            "PUT",
            &f.card_path("/execution"),
            json!({
                "planner_model":{"route":"architect"},
                "editor_model":{"provider_id":editor.id,"model":"editor-model"},
            }),
            None
        )
        .0,
        200
    );
    f.controller
        .routes
        .upsert(&ModelRoute {
            key: "orchestrator".into(),
            project_id: Some(f.project.clone()),
            primary: ModelTarget {
                provider_id: editor.id.clone(),
                model: "editor-model".into(),
            },
            fallbacks: vec![],
        })
        .unwrap();
    f.controller.gate.set_limit(&f.provider, Some(0)).unwrap();
    let parked = run_card(
        &f.controller,
        &f.card,
        &CardRunPolicy {
            phase_queue_wait: Some(Duration::from_millis(100)),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(parked.status, "waiting_on_model", "{parked:?}");
    f.controller.gate.set_limit(&f.provider, Some(1)).unwrap();
    f.controller.gate.set_limit(&editor.id, Some(1)).unwrap();
    let c = f.controller.clone();
    let drain = std::thread::spawn(move || {
        let phases = c.drain_provider_queues().unwrap();
        let prompts = c.drain_provider_queues().unwrap();
        (phases, prompts)
    });
    let (body, req) = f.next();
    assert_eq!(body["model"], "planner-model");
    plan(req);
    let (body, req) = f.next();
    assert_eq!(body["model"], "editor-model");
    assert!(last(&body).contains("Use subtraction"));
    let schedule = f
        .controller
        .schedules
        .create_prompt(
            &f.project,
            "Queued after editor",
            ScheduleKind::Interval { seconds: 0 },
            chrono::Utc::now(),
        )
        .unwrap();
    assert!(f
        .controller
        .run_schedule(&schedule.id)
        .unwrap()
        .detail
        .starts_with("deferred"));
    req.respond(Response::empty(503)).unwrap();
    let (retry, req) = f.next();
    assert_eq!(retry, body);
    say(req, "Done.");
    let (body, req) = f.next();
    assert_eq!(last(&body), "Queued after editor");
    say(req, "Done.");
    let (phases, prompts) = drain.join().unwrap();
    assert_eq!(phases["ran"], 1, "{phases}");
    assert_eq!(prompts["ran"], 1, "{prompts}");
    assert_eq!(
        f.controller.board.card(&f.card).unwrap().status,
        harness::board::CardStatus::Review
    );
}

#[test]
fn a_waiting_phase_does_not_take_capacity_in_another_controller() {
    let a = Fixture::new();
    let b = Fixture::new();
    a.configure(false, true);
    b.configure(false, true);
    a.controller.gate.set_limit(&a.provider, Some(1)).unwrap();
    let held = a.controller.gate.try_acquire(&a.provider).unwrap();
    let a_job = a.start("/auto-run", json!({}));
    let waiting = std::time::Instant::now();
    while a.controller.queue.depth(&a.provider).unwrap() == 0 {
        assert!(waiting.elapsed() < TEST_WAIT);
        std::thread::sleep(Duration::from_millis(15));
    }
    let b_job = b.start("/auto-run", json!({}));
    let (body, request) = b.next();
    assert_eq!(body["model"], "planner-model");
    plan(request);
    let (body, request) = b.next();
    assert_eq!(body["model"], "editor-model");
    say(request, "Done.");
    assert_eq!(b_job.join().unwrap().1["status"], "review");
    assert_eq!(a.controller.queue.depth(&a.provider).unwrap(), 1);
    assert!(a.requests.try_recv().is_err());
    drop(held);
    let (body, request) = a.next();
    assert_eq!(body["model"], "planner-model");
    plan(request);
    let (body, request) = a.next();
    assert_eq!(body["model"], "editor-model");
    say(request, "Done.");
    assert_eq!(a_job.join().unwrap().1["status"], "review");
}
