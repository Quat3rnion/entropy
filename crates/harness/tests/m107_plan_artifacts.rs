//! Ultra-plan mode (card t_91ba88ec): the plan artifact store, its review
//! state machine, the planning swarm draft, and the card-graph preview +
//! transactional generation of an approved plan. Loopback model only; no Web.

use harness::agents::{AgentDefinition, AgentScope};
use harness::tool_permissions::{PermissionSet, ToolPermission, ToolRule};
use harness::{controller::Controller, server::Api};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tiny_http::{Response, Server};

/// The limit of a wait for something that must come.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

struct Model {
    provider: String,
    prompts: Arc<Mutex<Vec<String>>>,
    calls: Arc<AtomicUsize>,
    max_in_flight: Arc<AtomicUsize>,
    bodies: Arc<Mutex<Vec<Value>>>,
}

impl Model {
    /// Every prompt the fixture model received, in arrival order.
    fn prompts(&self) -> Vec<String> {
        self.prompts.lock().unwrap().clone()
    }
}

struct Fixture {
    controller: Arc<Controller>,
    project: String,
    plans: String,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let controller = Arc::new(
            Controller::open_fixture(&Controller::scratch(&format!("m107-{name}")), 1).unwrap(),
        );
        let project = controller.board.create_project("m107 plans").unwrap().id;
        let plans = format!("/api/projects/{}/plans", project);
        Self {
            controller,
            project,
            plans,
        }
    }

    fn call(&self, method: &str, path: &str, payload: Value) -> (u16, Value) {
        let (status, body) = Api::new(self.controller.clone()).handle_with_auth(
            method,
            path,
            &payload.to_string(),
            None,
        );
        (status, serde_json::from_str(&body).unwrap_or(Value::Null))
    }

    fn create(&self, title: &str, prompt: &str, ceiling: Value) -> (u16, Value) {
        self.call(
            "POST",
            &self.plans,
            json!({"title": title, "source_prompt": prompt, "cost_ceiling_usd": ceiling}),
        )
    }

    /// A loopback OpenAI-compatible model. Answers are positional by request
    /// arrival; the request count, the last user prompt of every request, and
    /// the peak number of concurrent requests are observable for assertions.
    fn serve(&self, model: &str, answers: Vec<Value>) -> Model {
        self.serve_inner(model, answers, None)
    }

    /// A gated model: after the first request (the builder), the next `held`
    /// requests are answered only when the returned channel is released.
    fn serve_gated(
        &self,
        model: &str,
        answers: Vec<Value>,
        held: usize,
        release: Arc<Mutex<mpsc::Receiver<()>>>,
        held_count: Arc<AtomicUsize>,
    ) -> Model {
        self.serve_inner(model, answers, Some((held, release, held_count)))
    }

    fn serve_inner(
        &self,
        model: &str,
        answers: Vec<Value>,
        gate: Option<(usize, Arc<Mutex<mpsc::Receiver<()>>>, Arc<AtomicUsize>)>,
    ) -> Model {
        use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
        let server = Server::http("127.0.0.1:0").unwrap();
        let provider = self
            .controller
            .providers
            .create_with_protocol(
                "plan-fixture",
                ProviderKind::Local,
                model,
                Some(&format!("http://{}", server.server_addr())),
                AuthSource::None,
                ProviderProtocol::OpenAI,
            )
            .unwrap();
        let prompts = Arc::new(Mutex::new(Vec::new()));
        let calls = Arc::new(AtomicUsize::new(0));
        let in_flight = Arc::new(AtomicUsize::new(0));
        let max_in_flight = Arc::new(AtomicUsize::new(0));
        let answers = Arc::new(answers);
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let bodies_rx = bodies.clone();
        let (prompts_rx, calls_rx, in_flight_rx, max_in_flight_rx, answers_rx, gate_rx) = (
            prompts.clone(),
            calls.clone(),
            in_flight.clone(),
            max_in_flight.clone(),
            answers.clone(),
            gate,
        );
        std::thread::spawn(move || {
            while let Ok(mut request) = server.recv() {
                let idx = calls_rx.fetch_add(1, Ordering::SeqCst);
                let (prompts, in_flight, max_in_flight) = (
                    prompts_rx.clone(),
                    in_flight_rx.clone(),
                    max_in_flight_rx.clone(),
                );
                let answers = answers_rx.clone();
                let bodies = bodies_rx.clone();
                let gate = gate_rx.clone();
                // One thread per request: concurrent role runs must be
                // observable, never serialized by the fixture.
                std::thread::spawn(move || {
                    in_flight.fetch_add(1, Ordering::SeqCst);
                    let current = in_flight.load(Ordering::SeqCst);
                    if current > max_in_flight.load(Ordering::SeqCst) {
                        max_in_flight.store(current, Ordering::SeqCst);
                    }
                    let body: Value = serde_json::from_reader(request.as_reader()).unwrap();
                    let prompt = body["messages"]
                        .as_array()
                        .and_then(|messages| messages.iter().rev().find(|m| m["role"] == "user"))
                        .and_then(|m| m["content"].as_str())
                        .unwrap_or_default()
                        .to_owned();
                    prompts.lock().unwrap().push(prompt);
                    bodies.lock().unwrap().push(body);
                    if let Some((held, release, held_count)) = &gate {
                        if idx >= 1 && (idx as usize) <= *held {
                            held_count.fetch_add(1, Ordering::SeqCst);
                            let _ = release.lock().unwrap().recv();
                        }
                    }
                    let reply = answers
                        .get(idx)
                        .cloned()
                        .unwrap_or_else(|| answer("draft complete"));
                    let _ = request.respond(Response::from_string(reply.to_string()));
                    in_flight.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });
        Model {
            provider: provider.id,
            prompts,
            calls,
            max_in_flight,
            bodies,
        }
    }

    /// Price the fixture model so recorded spend is checkable: one input
    /// token per USD million, 1000 prompt tokens per call = $0.001.
    fn price(&self, model: &Model) {
        use harness::pricing::{PriceOverride, Rates};
        self.controller
            .pricing
            .set_override(&PriceOverride {
                provider_id: model.provider.clone(),
                model_id: "plan-model".into(),
                rates: Rates {
                    input: 1_000_000.0,
                    ..Default::default()
                },
                free: false,
            })
            .unwrap();
    }
}

fn answer(text: &str) -> Value {
    json!({"choices":[{"message":{"content":text}}],
        "usage":{"prompt_tokens":1000,"completion_tokens":10}})
}

/// One coordinating-planner merge answer: the JSON contract the swarm
/// orchestrator parses.
fn merge_answer(
    markdown: &str,
    research_refs: &[&str],
    acceptance_criteria: &[&str],
    stats: &[&str],
    steps: Value,
) -> Value {
    answer(
        &json!({
            "markdown": markdown,
            "research_refs": research_refs,
            "stats": stats,
            "acceptance_criteria": acceptance_criteria,
            "steps": steps,
        })
        .to_string(),
    )
}

fn draft_plan(f: &Fixture) -> (String, Value) {
    let (status, plan) = f.create(
        "Rebuild the bridge",
        "Write a plan to rebuild the bridge deck.",
        Value::Null,
    );
    assert_eq!(status, 201, "{plan}");
    let id = plan["id"].as_str().unwrap().to_owned();
    (id, plan)
}

/// One fixture answer that is a tool call: the model asks for the tool with
/// the given name and JSON arguments.
fn tool_answer(id: &str, name: &str, arguments: Value) -> Value {
    json!({"choices":[{"message":{"tool_calls":[{"id":id,"type":"function",
        "function":{"name":name,"arguments":arguments.to_string()}}]}}],
        "usage":{"prompt_tokens":1000,"completion_tokens":10}})
}

fn roles_of(drafted: &Value) -> Vec<String> {
    drafted["provenance"]
        .as_array()
        .unwrap()
        .iter()
        .map(|run| run["role"].as_str().unwrap_or("<none>").to_owned())
        .collect()
}

#[test]
fn a_plan_is_created_listed_and_fetched() {
    let f = Fixture::new("crud");
    let (status, plan) = f.create("Ship the widget", "Build a widget pipeline.", json!(0.5));
    assert_eq!(status, 201, "{plan}");
    assert_eq!(plan["state"], "drafting");
    assert_eq!(plan["revision"].as_str().unwrap().len(), 64);
    assert_eq!(plan["cost_ceiling_usd"], json!(0.5));
    assert_eq!(plan["steps"], json!([]));
    assert_eq!(plan["roles"], json!([]));
    assert_eq!(plan["markdown"], json!(""));
    let id = plan["id"].as_str().unwrap().to_owned();

    let (status, listed) = f.call("GET", &f.plans, Value::Null);
    assert_eq!(status, 200, "{listed}");
    assert!(listed
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["id"] == id));

    let (status, fetched) = f.call("GET", &format!("/api/plans/{id}"), Value::Null);
    assert_eq!(status, 200, "{fetched}");
    assert_eq!(fetched["title"], "Ship the widget");
    assert_eq!(fetched["source_prompt"], "Build a widget pipeline.");

    let (status, _) = f.call("GET", "/api/plans/missing-plan", Value::Null);
    assert_eq!(status, 404);
}

#[test]
fn a_swarm_draft_fills_the_markdown_sections_and_steps() {
    let f = Fixture::new("swarm");
    let (id, _) = draft_plan(&f);
    let model = f.serve(
        "plan-model",
        vec![
            answer("# Bridge plan\n\nRebuild the deck."),
            answer("The draft ignores winter closure."),
            answer("The draft ignores scaffolding costs."),
            answer("Ref: bolt tension standard 1234."),
            merge_answer(
                "# Bridge plan\n\nRebuild the deck safely.",
                &["Ref: bolt tension standard 1234."],
                &["The deck passes load test 42."],
                &["Span: 120 m"],
                json!([
                    {"id": "step-1", "title": "Close the deck",
                     "description": "Close the deck to winter traffic.", "deps": []}
                ]),
            ),
        ],
    );
    f.price(&model);

    // The default launch: the four roles, serially for a deterministic order.
    let (status, drafted) = f.call(
        "POST",
        &format!("/api/plans/{id}/draft"),
        json!({"swarm_size": 1}),
    );
    assert_eq!(status, 200, "{drafted}");
    assert_eq!(drafted["state"], "ready_for_review");
    assert_eq!(
        drafted["markdown"],
        "# Bridge plan\n\nRebuild the deck safely."
    );
    assert_eq!(drafted["revision"].as_str().unwrap().len(), 64);

    let sections = &drafted["sections"];
    assert_eq!(
        sections["research_refs"],
        json!(["Ref: bolt tension standard 1234."])
    );
    assert_eq!(
        sections["acceptance_criteria"],
        json!(["The deck passes load test 42."])
    );
    assert_eq!(sections["stats"], json!(["Span: 120 m"]));
    let steps = drafted["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 1, "{steps:?}");
    assert_eq!(steps[0]["id"], "step-1");

    // One evidence run per role, in roster order; every role ran.
    let provenance = drafted["provenance"].as_array().unwrap();
    assert_eq!(provenance.len(), 5, "{provenance:?}");
    assert_eq!(
        roles_of(&drafted),
        ["builder", "critic", "acceptance", "researcher", "planner"]
    );
    for run in provenance {
        assert_eq!(run["outcome"], "completed", "{run}");
        assert!(!run["session"].as_str().unwrap().is_empty());
        assert!(!run["card"].as_str().unwrap().is_empty());
        assert!(run["warning"].is_null());
    }
    // Every role session is linked to the one backing card of the launch.
    let cards: Vec<&str> = provenance
        .iter()
        .map(|run| run["card"].as_str().unwrap())
        .collect();
    assert!(cards.windows(2).all(|pair| pair[0] == pair[1]), "{cards:?}");

    // The builder saw the artifact's source prompt; every fan-out role saw
    // the source prompt and the builder's draft; the merge saw every role
    // output.
    let prompts = model.prompts();
    assert_eq!(prompts.len(), 5);
    assert!(
        prompts[0].contains("Write a plan to rebuild the bridge deck."),
        "{}",
        prompts[0]
    );
    for prompt in &prompts[1..4] {
        assert!(
            prompt.contains("Write a plan to rebuild the bridge deck."),
            "{prompt}"
        );
        assert!(
            prompt.contains("# Bridge plan\n\nRebuild the deck."),
            "{prompt}"
        );
    }
    let merge_prompt = &prompts[4];
    assert!(
        merge_prompt.contains("The draft ignores winter closure."),
        "{merge_prompt}"
    );
    assert!(
        merge_prompt.contains("The draft ignores scaffolding costs."),
        "{merge_prompt}"
    );
    assert!(
        merge_prompt.contains("Ref: bolt tension standard 1234."),
        "{merge_prompt}"
    );
    assert_eq!(model.calls.load(Ordering::SeqCst), 5);

    let spend = &drafted["spend"];
    assert_eq!(spend["priced_calls"], json!(5));
    assert_eq!(spend["unpriced_calls"], json!(0));
    assert!(spend["known_usd"].as_f64().unwrap() > 0.0);

    // The draft is durable: a fresh fetch still shows it.
    let (status, fetched) = f.call("GET", &format!("/api/plans/{id}"), Value::Null);
    assert_eq!(status, 200);
    assert_eq!(
        fetched["markdown"],
        "# Bridge plan\n\nRebuild the deck safely."
    );
    assert_eq!(fetched["state"], "ready_for_review");
}

#[test]
fn the_swarm_cap_bounds_concurrent_role_runs() {
    let f = Fixture::new("cap");
    let (id, _) = draft_plan(&f);
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let held_count = Arc::new(AtomicUsize::new(0));
    let model = f.serve_gated(
        "plan-model",
        vec![
            answer("# Draft"),
            answer("critique one"),
            answer("critique two"),
            answer("critique three"),
            merge_answer("# Final", &[], &[], &[], json!([])),
        ],
        2,
        Arc::new(Mutex::new(release_rx)),
        held_count.clone(),
    );
    f.price(&model);

    let controller = f.controller.clone();
    let id_for_thread = id.clone();
    let draft_thread = std::thread::spawn(move || {
        let (status, body) = Api::new(controller).handle_with_auth(
            "POST",
            &format!("/api/plans/{id_for_thread}/draft"),
            &json!({"swarm_size": 2}).to_string(),
            None,
        );
        (status, serde_json::from_str(&body).unwrap_or(Value::Null))
    });

    // Wait for the builder to finish and the first two fan-out roles to be
    // held by the fixture.
    let deadline = Instant::now() + TEST_WAIT;
    while held_count.load(Ordering::SeqCst) < 2 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(held_count.load(Ordering::SeqCst), 2);
    // The builder plus the two held roles arrived; the third fan-out role is
    // waiting for a slot, not making a request.
    assert_eq!(model.calls.load(Ordering::SeqCst), 3);
    std::thread::sleep(Duration::from_millis(250));
    assert_eq!(
        model.calls.load(Ordering::SeqCst),
        3,
        "the cap let a third role run while two were in flight"
    );

    release_tx.send(()).unwrap();
    release_tx.send(()).unwrap();
    let (status, drafted) = draft_thread.join().unwrap();
    assert_eq!(status, 200, "{drafted}");
    assert_eq!(drafted["state"], "ready_for_review");
    assert_eq!(model.calls.load(Ordering::SeqCst), 5);
    // The fan-out really ran two roles at once, and never more.
    assert_eq!(model.max_in_flight.load(Ordering::SeqCst), 2);
    let provenance = drafted["provenance"].as_array().unwrap();
    assert_eq!(provenance.len(), 5, "{provenance:?}");
    for run in provenance {
        assert_eq!(run["outcome"], "completed", "{run}");
    }
}

#[test]
fn an_operator_extra_role_runs_and_is_recorded() {
    let f = Fixture::new("extra");
    let (id, _) = draft_plan(&f);
    f.controller
        .agents
        .create_named(&AgentDefinition {
            name: "auditor".into(),
            soul_md: String::new(),
            system_prompt: "You audit plans for risks.".into(),
            model: String::new(),
            planner_model: None,
            editor_model: None,
            tool_allow: vec![],
            scope: AgentScope::Project(f.project.clone()),
        })
        .unwrap();
    let model = f.serve(
        "plan-model",
        vec![
            answer("# Draft"),
            answer("fan-out one"),
            answer("fan-out two"),
            answer("fan-out three"),
            answer("fan-out four"),
            merge_answer("# Final", &[], &[], &[], json!([])),
        ],
    );
    f.price(&model);

    let (status, drafted) = f.call(
        "POST",
        &format!("/api/plans/{id}/draft"),
        json!({
            "swarm_size": 1,
            "roles": [{"name": "security-audit",
                       "prompt": "Audit the draft for risks.",
                       "agent": "auditor"}],
        }),
    );
    assert_eq!(status, 200, "{drafted}");
    assert_eq!(drafted["state"], "ready_for_review");
    assert_eq!(
        roles_of(&drafted),
        [
            "builder",
            "critic",
            "acceptance",
            "researcher",
            "security-audit",
            "planner"
        ]
    );
    // The extra role is recorded on the plan for later revisions.
    let roles = drafted["roles"].as_array().unwrap();
    assert_eq!(roles.len(), 1);
    assert_eq!(roles[0]["name"], "security-audit");
    assert_eq!(roles[0]["agent"], "auditor");

    // The extra role ran with the operator's task prompt...
    let prompts = model.prompts();
    assert!(
        prompts
            .iter()
            .any(|prompt| prompt.contains("Audit the draft for risks.")),
        "{prompts:?}"
    );
    // ...and its output reached the merge.
    let merge_prompt = prompts.last().unwrap();
    assert!(
        merge_prompt.contains("== security-audit =="),
        "{merge_prompt}"
    );
    assert_eq!(model.calls.load(Ordering::SeqCst), 6);
}

#[test]
fn an_unknown_extra_role_agent_fails_before_any_run() {
    let f = Fixture::new("unknown-agent");
    let (id, _) = draft_plan(&f);
    let model = f.serve("plan-model", vec![answer("never asked")]);
    let (status, body) = f.call(
        "POST",
        &format!("/api/plans/{id}/draft"),
        json!({
            "swarm_size": 1,
            "roles": [{"name": "auditor", "prompt": "Audit.", "agent": "ghost"}],
        }),
    );
    assert_eq!(status, 400, "{body}");
    assert_eq!(model.calls.load(Ordering::SeqCst), 0);
    let (status, fetched) = f.call("GET", &format!("/api/plans/{id}"), Value::Null);
    assert_eq!(status, 200);
    assert_eq!(fetched["state"], "drafting");
    assert_eq!(fetched["provenance"], json!([]));
}

#[test]
fn an_unpriced_role_model_warns_but_does_not_block() {
    let f = Fixture::new("unpriced");
    let (id, _) = draft_plan(&f);
    // The fixture catalog is empty: this model has no price on record.
    f.serve(
        "free-local-model",
        vec![
            answer("# Draft"),
            answer("critique"),
            answer("criteria"),
            answer("refs"),
            merge_answer("# Final", &[], &[], &[], json!([])),
        ],
    );
    // Deliberately unpriced: a free local model must still run a swarm.

    let (status, drafted) = f.call(
        "POST",
        &format!("/api/plans/{id}/draft"),
        json!({"swarm_size": 1}),
    );
    assert_eq!(status, 200, "{drafted}");
    assert_eq!(drafted["state"], "ready_for_review");
    let provenance = drafted["provenance"].as_array().unwrap();
    assert_eq!(provenance.len(), 5, "{provenance:?}");
    for run in provenance {
        let warning = run["warning"].as_str().unwrap_or("");
        assert!(warning.contains("without a price on record"), "{run}");
        assert!(warning.contains("free-local-model"), "{warning}");
        assert!(
            warning.contains("does not count toward the run's dollar ceiling"),
            "{warning}"
        );
    }
    // Tokens are tracked; the dollar ceiling is not enforced for them.
    let spend = &drafted["spend"];
    assert_eq!(spend["priced_calls"], json!(0));
    assert_eq!(spend["unpriced_calls"], json!(5));
    assert_eq!(spend["known_usd"], json!(0.0));
}

#[test]
fn a_draft_that_would_exceed_the_cost_ceiling_is_stopped_and_reported() {
    let f = Fixture::new("ceiling");
    let (status, plan) = f.create("Expensive plan", "Plan something costly.", json!(0.0));
    assert_eq!(status, 201, "{plan}");
    let id = plan["id"].as_str().unwrap().to_owned();
    let model = f.serve("plan-model", vec![answer("should never be asked")]);
    f.price(&model);

    let (status, body) = f.call(
        "POST",
        &format!("/api/plans/{id}/draft"),
        json!({"swarm_size": 1}),
    );
    assert_eq!(status, 409, "{body}");
    let error = body["error"].as_str().unwrap();
    assert!(error.contains("limit"), "{error}");
    assert_eq!(model.calls.load(Ordering::SeqCst), 0);

    let (status, fetched) = f.call("GET", &format!("/api/plans/{id}"), Value::Null);
    assert_eq!(status, 200);
    assert_eq!(fetched["state"], "drafting");
    assert_eq!(fetched["markdown"], json!(""));
    let provenance = fetched["provenance"].as_array().unwrap();
    assert_eq!(provenance.len(), 1, "{provenance:?}");
    assert_eq!(provenance[0]["role"], "builder");
    assert_eq!(provenance[0]["outcome"], "stopped_at_cost_ceiling");
    assert!(provenance[0]["error"].as_str().unwrap().contains("limit"));
}

#[test]
fn a_launch_ceiling_override_stops_the_swarm() {
    let f = Fixture::new("override");
    let (id, _) = draft_plan(&f);
    let model = f.serve("plan-model", vec![answer("should never be asked")]);
    f.price(&model);

    // The plan has no stored ceiling; the launch may carry one.
    let (status, body) = f.call(
        "POST",
        &format!("/api/plans/{id}/draft"),
        json!({"swarm_size": 1, "cost_ceiling_usd": 0.0}),
    );
    assert_eq!(status, 409, "{body}");
    assert!(body["error"].as_str().unwrap().contains("limit"));
    assert_eq!(model.calls.load(Ordering::SeqCst), 0);
}

#[test]
fn an_edit_bumps_the_revision_and_a_stale_edit_is_refused() {
    let f = Fixture::new("edit");
    let (id, _) = draft_plan(&f);
    f.serve(
        "plan-model",
        vec![
            answer("first draft"),
            answer("critique"),
            answer("criteria"),
            answer("refs"),
            merge_answer("# Swarm draft", &[], &[], &[], json!([])),
        ],
    );
    let (status, drafted) = f.call(
        "POST",
        &format!("/api/plans/{id}/draft"),
        json!({"swarm_size": 1}),
    );
    assert_eq!(status, 200, "{drafted}");
    let revision = drafted["revision"].as_str().unwrap().to_owned();

    let (status, edited) = f.call(
        "POST",
        &format!("/api/plans/{id}/edit"),
        json!({"markdown": "# Operator fixed", "revision": revision}),
    );
    assert_eq!(status, 200, "{edited}");
    assert_eq!(edited["markdown"], "# Operator fixed");
    assert_ne!(edited["revision"].as_str().unwrap(), revision);
    assert_eq!(edited["state"], "ready_for_review");

    // The stale revision is refused and changes nothing.
    let (status, refused) = f.call(
        "POST",
        &format!("/api/plans/{id}/edit"),
        json!({"markdown": "# Stale", "revision": revision}),
    );
    assert_eq!(status, 409, "{refused}");
    let (status, fetched) = f.call("GET", &format!("/api/plans/{id}"), Value::Null);
    assert_eq!(status, 200);
    assert_eq!(fetched["markdown"], "# Operator fixed");
}

#[test]
fn review_transitions_enforce_the_state_machine() {
    let f = Fixture::new("review");
    let (id, plan) = draft_plan(&f);
    let revision = plan["revision"].as_str().unwrap().to_owned();

    // Nothing is reviewable before a draft completes.
    let (status, body) = f.call(
        "POST",
        &format!("/api/plans/{id}/review"),
        json!({"action": "approve", "revision": revision}),
    );
    assert_eq!(status, 409, "{body}");

    let model = f.serve(
        "plan-model",
        vec![
            // First draft: builder, fan-out, merge.
            answer("builder draft"),
            answer("critique"),
            answer("criteria"),
            answer("refs"),
            merge_answer("draft one", &[], &[], &[], json!([])),
            // Revision: the named role (critic) re-runs, then the merge.
            answer("Winter closure covered."),
            merge_answer("draft two", &[], &[], &[], json!([])),
        ],
    );
    let (status, drafted) = f.call(
        "POST",
        &format!("/api/plans/{id}/draft"),
        json!({"swarm_size": 1}),
    );
    assert_eq!(status, 200, "{drafted}");
    let ready = drafted["revision"].as_str().unwrap().to_owned();

    // A stale revision cannot decide the current content.
    let (status, body) = f.call(
        "POST",
        &format!("/api/plans/{id}/review"),
        json!({"action": "approve", "revision": revision}),
    );
    assert_eq!(status, 409, "{body}");

    // reject and request_revision need a reason.
    let (status, body) = f.call(
        "POST",
        &format!("/api/plans/{id}/review"),
        json!({"action": "reject", "revision": ready}),
    );
    assert_eq!(status, 400, "{body}");
    let (status, body) = f.call(
        "POST",
        &format!("/api/plans/{id}/review"),
        json!({"action": "request_revision", "revision": ready}),
    );
    assert_eq!(status, 400, "{body}");

    // request_revision moves the plan back to the drafting seam.
    let (status, revised) = f.call(
        "POST",
        &format!("/api/plans/{id}/review"),
        json!({
            "action": "request_revision",
            "revision": ready,
            "comment": "Critic: cover the winter closure."
        }),
    );
    assert_eq!(status, 200, "{revised}");
    assert_eq!(revised["state"], "revision_requested");
    assert_eq!(
        revised["review"]["rationale"],
        "Critic: cover the winter closure."
    );
    assert!(!revised["review"]["reviewer"].as_str().unwrap().is_empty());

    // approve is not available from revision_requested.
    let (status, body) = f.call(
        "POST",
        &format!("/api/plans/{id}/review"),
        json!({"action": "approve", "revision": revised["revision"]}),
    );
    assert_eq!(status, 409, "{body}");

    // The revision loop re-runs the named role (critic) and the merge only.
    let calls_before = model.calls.load(Ordering::SeqCst);
    let (status, redrafted) = f.call(
        "POST",
        &format!("/api/plans/{id}/draft"),
        json!({"swarm_size": 1}),
    );
    assert_eq!(status, 200, "{redrafted}");
    assert_eq!(redrafted["state"], "ready_for_review");
    assert_eq!(
        redrafted["markdown"], "draft two",
        "the merge of the revision produced the new content"
    );
    assert_eq!(
        model.calls.load(Ordering::SeqCst),
        calls_before + 2,
        "only two roles re-ran"
    );
    let redrafted_revision = redrafted["revision"].as_str().unwrap().to_owned();
    assert_ne!(redrafted_revision, ready);

    // reject is terminal for this slice.
    let (status, rejected) = f.call(
        "POST",
        &format!("/api/plans/{id}/review"),
        json!({"action": "reject", "revision": redrafted_revision, "comment": "Wrong deck."}),
    );
    assert_eq!(status, 200, "{rejected}");
    assert_eq!(rejected["state"], "rejected");
    let (status, body) = f.call(
        "POST",
        &format!("/api/plans/{id}/review"),
        json!({"action": "approve", "revision": rejected["revision"]}),
    );
    assert_eq!(status, 409, "{body}");
    // Edits wait for content that is ready for review.
    let (status, body) = f.call(
        "POST",
        &format!("/api/plans/{id}/edit"),
        json!({"markdown": "# Late fix", "revision": rejected["revision"]}),
    );
    assert_eq!(status, 409, "{body}");
}

#[test]
fn a_revision_feedback_must_name_a_role() {
    let f = Fixture::new("revise-naming");
    let (id, _) = draft_plan(&f);
    let model = f.serve(
        "plan-model",
        vec![
            // First draft: builder, fan-out, merge.
            answer("builder draft"),
            answer("critique"),
            answer("criteria"),
            answer("refs"),
            merge_answer("draft one", &[], &[], &[], json!([])),
            // Revision: the named role (critic) re-runs, then the merge.
            answer("Winter closure covered."),
            merge_answer("draft two", &[], &[], &[], json!([])),
        ],
    );
    let (status, drafted) = f.call(
        "POST",
        &format!("/api/plans/{id}/draft"),
        json!({"swarm_size": 1}),
    );
    assert_eq!(status, 200, "{drafted}");
    let ready = drafted["revision"].as_str().unwrap().to_owned();

    // Feedback that names no role is refused at the review call itself:
    // the decision is not recorded, and the plan stays ready for review,
    // so the operator can retry. Recording it would brick the plan: every
    // later draft refuses such a rationale, and review and edit both wait
    // for ready_for_review.
    let (status, body) = f.call(
        "POST",
        &format!("/api/plans/{id}/review"),
        json!({
            "action": "request_revision",
            "revision": ready,
            "comment": "Make it better."
        }),
    );
    assert_eq!(status, 400, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("names no swarm role"),
        "{body}"
    );
    let (status, fetched) = f.call("GET", &format!("/api/plans/{id}"), Value::Null);
    assert_eq!(status, 200);
    assert_eq!(fetched["state"], "ready_for_review");
    assert!(fetched["review"].is_null());

    // The operator retries with feedback that names a role: accepted, and
    // the revision re-runs that role into a new revision.
    let (status, revised) = f.call(
        "POST",
        &format!("/api/plans/{id}/review"),
        json!({
            "action": "request_revision",
            "revision": ready,
            "comment": "Critic: cover the winter closure."
        }),
    );
    assert_eq!(status, 200, "{revised}");
    assert_eq!(revised["state"], "revision_requested");
    let calls_before = model.calls.load(Ordering::SeqCst);
    let (status, redrafted) = f.call(
        "POST",
        &format!("/api/plans/{id}/draft"),
        json!({"swarm_size": 1}),
    );
    assert_eq!(status, 200, "{redrafted}");
    assert_eq!(redrafted["state"], "ready_for_review");
    assert_eq!(
        model.calls.load(Ordering::SeqCst),
        calls_before + 2,
        "only the named role and the merge re-ran"
    );
    assert_ne!(
        redrafted["revision"].as_str().unwrap(),
        ready,
        "the revision produced a new revision"
    );
}

#[test]
fn a_revision_reruns_only_the_roles_the_feedback_names() {
    let f = Fixture::new("revision");
    let (id, _) = draft_plan(&f);
    let model = f.serve(
        "plan-model",
        vec![
            // First draft: builder, fan-out, merge.
            answer("# Bridge plan\n\nRebuild the deck."),
            answer("The draft ignores winter closure."),
            answer("Deck loads are fine."),
            answer("Ref: winter standards."),
            merge_answer(
                "# Bridge plan\n\nRebuild the deck.",
                &["Ref: winter standards."],
                &["The deck passes load test 42."],
                &[],
                json!([
                    {"id": "step-1", "title": "Rebuild",
                     "description": "Rebuild the deck.", "deps": []}
                ]),
            ),
            // Revision: the named role (critic) re-runs, then the merge.
            answer("Winter closure needs a traffic plan."),
            merge_answer(
                "# Bridge plan\n\nRebuild the deck with a winter traffic plan.",
                &["Ref: winter standards."],
                &["The deck passes load test 42."],
                &[],
                json!([
                    {"id": "step-1", "title": "Rebuild",
                     "description": "Rebuild the deck.", "deps": []}
                ]),
            ),
        ],
    );
    f.price(&model);

    let (status, drafted) = f.call(
        "POST",
        &format!("/api/plans/{id}/draft"),
        json!({"swarm_size": 1}),
    );
    assert_eq!(status, 200, "{drafted}");
    let first_revision = drafted["revision"].as_str().unwrap().to_owned();
    let calls_before = model.calls.load(Ordering::SeqCst);

    let (status, revised) = f.call(
        "POST",
        &format!("/api/plans/{id}/review"),
        json!({
            "action": "request_revision",
            "revision": first_revision,
            "comment": "Critic: the winter closure needs a traffic plan."
        }),
    );
    assert_eq!(status, 200, "{revised}");
    assert_eq!(revised["state"], "revision_requested");

    let (status, redrafted) = f.call(
        "POST",
        &format!("/api/plans/{id}/draft"),
        json!({"swarm_size": 1}),
    );
    assert_eq!(status, 200, "{redrafted}");
    assert_eq!(redrafted["state"], "ready_for_review");
    assert_eq!(
        redrafted["markdown"],
        "# Bridge plan\n\nRebuild the deck with a winter traffic plan."
    );
    assert_ne!(redrafted["revision"].as_str().unwrap(), first_revision);

    // Only the named role and the coordinating planner re-ran: two calls,
    // not the five a full draft makes.
    assert_eq!(model.calls.load(Ordering::SeqCst), calls_before + 2);
    let prompts = model.prompts();
    assert_eq!(prompts.len(), 7);
    let critic_prompt = &prompts[5];
    assert!(
        critic_prompt.contains("Critic: the winter closure needs a traffic plan."),
        "{critic_prompt}"
    );
    assert!(
        critic_prompt.contains("# Bridge plan\n\nRebuild the deck."),
        "{critic_prompt}"
    );
    let merge_prompt = &prompts[6];
    assert!(
        merge_prompt.contains("Winter closure needs a traffic plan."),
        "{merge_prompt}"
    );
    // The recorded review rationale is reused; the provenance shows the
    // revision runs after the first draft's runs.
    assert_eq!(
        roles_of(&redrafted),
        [
            "builder",
            "critic",
            "acceptance",
            "researcher",
            "planner",
            "critic",
            "planner"
        ]
    );
}

#[test]
fn mutations_need_the_operator_role_and_a_reviewer_cannot_self_approve() {
    let f = Fixture::new("roles");
    let controller = &f.controller;
    let owner = controller
        .auth
        .setup_owner("owner", "m107-owner-pass")
        .unwrap()
        .unwrap();
    controller
        .auth
        .set_password("viewer", harness::auth::Role::Viewer, "m107-viewer-pass")
        .unwrap();
    let viewer = controller
        .auth
        .authenticate("viewer", "m107-viewer-pass")
        .unwrap()
        .unwrap();
    controller.auth.set_required(true).unwrap();

    let post = |path: &str, payload: Value, token: &str| {
        let (status, body) = Api::new(controller.clone()).handle_with_auth(
            "POST",
            path,
            &payload.to_string(),
            Some(token),
        );
        (
            status,
            serde_json::from_str::<Value>(&body).unwrap_or(Value::Null),
        )
    };
    let get = |path: &str, token: &str| {
        let (status, body) =
            Api::new(controller.clone()).handle_with_auth("GET", path, "", Some(token));
        (
            status,
            serde_json::from_str::<Value>(&body).unwrap_or(Value::Null),
        )
    };

    let (status, plan) = post(
        &f.plans,
        json!({"title": "Guarded", "source_prompt": "Guard the plan."}),
        &owner.token,
    );
    assert_eq!(status, 201, "{plan}");
    let id = plan["id"].as_str().unwrap().to_owned();

    // A Viewer may read but never mutate or draft.
    let (status, _) = get(&format!("/api/plans/{id}"), &viewer.token);
    assert_eq!(status, 200);
    let (status, _) = post(&format!("/api/plans/{id}/draft"), json!({}), &viewer.token);
    assert_eq!(status, 403);
    let (status, _) = post(
        &format!("/api/plans/{id}/review"),
        json!({"action": "approve"}),
        &viewer.token,
    );
    assert_eq!(status, 403);

    // The operator drafts, then approves. The reviewer identity comes from
    // the sign-in: a client-supplied name in the body is ignored.
    f.serve(
        "plan-model",
        vec![
            answer("builder draft"),
            answer("critique"),
            answer("criteria"),
            answer("refs"),
            merge_answer("guarded draft", &[], &[], &[], json!([])),
        ],
    );
    let (status, drafted) = post(
        &format!("/api/plans/{id}/draft"),
        json!({"swarm_size": 1}),
        &owner.token,
    );
    assert_eq!(status, 200, "{drafted}");
    let (status, approved) = post(
        &format!("/api/plans/{id}/review"),
        json!({"action": "approve", "revision": drafted["revision"], "reviewer": "someone-else"}),
        &owner.token,
    );
    assert_eq!(status, 200, "{approved}");
    assert_eq!(approved["state"], "approved");
    assert_eq!(approved["review"]["reviewer"], "owner");
}

// ---------------------------------------------------------------------------
// Slice 4: card-graph preview and transactional generation.
// ---------------------------------------------------------------------------

/// Draft a plan carrying the given steps and approve it. Returns the plan id
/// and the approved artifact (with the revision the review confirmed).
fn draft_and_approve(f: &Fixture, steps: &Value) -> (String, Value) {
    let (id, _) = draft_plan(f);
    f.serve(
        "plan-model",
        vec![
            answer("builder draft"),
            answer("critique"),
            answer("criteria"),
            answer("refs"),
            merge_answer("# Final", &[], &[], &[], steps.clone()),
        ],
    );
    let (status, drafted) = f.call(
        "POST",
        &format!("/api/plans/{id}/draft"),
        json!({"swarm_size": 1}),
    );
    assert_eq!(status, 200, "{drafted}");
    let (status, approved) = f.call(
        "POST",
        &format!("/api/plans/{id}/review"),
        json!({"action": "approve", "revision": drafted["revision"]}),
    );
    assert_eq!(status, 200, "{approved}");
    (id, approved)
}

fn preview(f: &Fixture, id: &str) -> (u16, Value) {
    f.call("GET", &format!("/api/plans/{id}/card-graph"), Value::Null)
}

fn generate(f: &Fixture, id: &str, revision: &str) -> (u16, Value) {
    f.call(
        "POST",
        &format!("/api/plans/{id}/generate"),
        json!({"revision": revision}),
    )
}

/// Every card in the fixture project, to check a refused draft leaks none.
fn all_cards(f: &Fixture) -> Vec<Value> {
    let (status, cards) = f.call(
        "GET",
        &format!("/api/projects/{}/cards", f.project),
        Value::Null,
    );
    assert_eq!(status, 200);
    cards.as_array().unwrap().clone()
}

/// The cards in the fixture project whose ids the plan generation proposes.
fn generated_cards(f: &Fixture, id: &str) -> Vec<Value> {
    let (status, cards) = f.call(
        "GET",
        &format!("/api/projects/{}/cards", f.project),
        Value::Null,
    );
    assert_eq!(status, 200);
    let prefix = format!("plan-{id}-");
    cards
        .as_array()
        .unwrap()
        .iter()
        .filter(|card| card["id"].as_str().unwrap().starts_with(&prefix))
        .cloned()
        .collect()
}

#[test]
fn card_preview_shows_the_proposed_graph_and_writes_nothing() {
    let f = Fixture::new("preview");
    let steps = json!([
        {"id": "step-1", "title": "Close the deck",
         "description": "Close the deck to winter traffic.", "deps": []},
        {"id": "step-2", "title": "Rebuild the deck",
         "description": "Rebuild the deck with scaffolding.", "deps": ["step-1"]},
        {"id": "step-3", "title": "Inspect and sign off",
         "description": "Inspect the rebuilt deck.", "deps": ["step-1", "step-2"]},
        // An awkward step id must still produce a URL-safe card id.
        {"id": "step 4/sign-off copy", "title": "Archive the record",
         "description": "Archive the sign-off copy.", "deps": []}
    ]);
    let (id, approved) = draft_and_approve(&f, &steps);
    let revision = approved["revision"].as_str().unwrap().to_owned();

    let (status, graph) = preview(&f, &id);
    assert_eq!(status, 200, "{graph}");
    assert_eq!(graph["plan_id"], json!(id));
    assert_eq!(graph["project_id"], json!(f.project));
    assert_eq!(graph["revision"], json!(revision));
    assert_eq!(graph["state"], "approved");

    // One node per step, with the step's content under a deterministic id.
    let nodes = graph["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 4, "{nodes:?}");
    for (index, node) in nodes.iter().enumerate() {
        let step = &steps[index];
        assert_eq!(node["step_id"], step["id"]);
        assert_eq!(node["title"], step["title"]);
        assert_eq!(node["body"], step["description"]);
        assert_eq!(node["priority"], json!(0));
        assert_eq!(node["status"], "draft");
        let card_id = node["id"].as_str().unwrap();
        assert!(
            card_id.starts_with(&format!("plan-{id}-")),
            "{card_id} is not derived from the plan id"
        );
    }
    // The stable id is derived from the plan id and the step id: the
    // preview names the exact card generation will write.
    assert!(
        nodes[0]["id"].as_str().unwrap().ends_with("-step-1"),
        "{}",
        nodes[0]["id"]
    );
    // Awkward step characters become URL-safe dashes; the id stays stable.
    assert!(
        nodes[3]["id"]
            .as_str()
            .unwrap()
            .ends_with("-step-4-sign-off-copy"),
        "{}",
        nodes[3]["id"]
    );

    // One edge per step dependency: the dependent card depends on its
    // prerequisite cards.
    let edges = graph["edges"].as_array().unwrap();
    assert_eq!(edges.len(), 3, "{edges:?}");
    let edge = |card: usize, dep: usize| json!({"card": nodes[card]["id"], "depends_on": nodes[dep]["id"]});
    assert!(edges.contains(&edge(1, 0)), "{edges:?}");
    assert!(edges.contains(&edge(2, 0)), "{edges:?}");
    assert!(edges.contains(&edge(2, 1)), "{edges:?}");

    // Deterministic: a second preview is identical.
    let (status, again) = preview(&f, &id);
    assert_eq!(status, 200);
    assert_eq!(again, graph, "the preview is not deterministic");

    // Nothing was written: no generated cards, no generation record.
    assert!(generated_cards(&f, &id).is_empty());
    let (status, fetched) = f.call("GET", &format!("/api/plans/{id}"), Value::Null);
    assert_eq!(status, 200);
    assert!(fetched["generation"].is_null());
}

#[test]
fn generation_writes_exactly_the_previewed_card_tree() {
    let f = Fixture::new("generate");
    let steps = json!([
        {"id": "step-1", "title": "Close the deck",
         "description": "Close the deck to winter traffic.", "deps": []},
        {"id": "step-2", "title": "Rebuild the deck",
         "description": "Rebuild the deck with scaffolding.", "deps": ["step-1"]},
        {"id": "step-3", "title": "Inspect and sign off",
         "description": "Inspect the rebuilt deck.", "deps": ["step-1", "step-2"]}
    ]);
    let (id, approved) = draft_and_approve(&f, &steps);
    let revision = approved["revision"].as_str().unwrap().to_owned();

    // The operator previews first and confirms the exact graph.
    let (status, graph) = preview(&f, &id);
    assert_eq!(status, 200, "{graph}");
    let previewed: Vec<String> = graph["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|node| node["id"].as_str().unwrap().to_owned())
        .collect();

    let (status, generated) = generate(&f, &id, &revision);
    assert_eq!(status, 200, "{generated}");

    // The created card ids are recorded on the plan as provenance.
    let record = &generated["generation"];
    assert_eq!(record["revision"], json!(revision));
    let recorded: Vec<String> = record["cards"]
        .as_array()
        .unwrap()
        .iter()
        .map(|card| card.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        recorded, previewed,
        "generation must write exactly the ids the preview showed"
    );

    // The cards landed in the plan's project with the step content. Look
    // each card up by its previewed id; the endpoint's order is not part of
    // the contract.
    let cards = generated_cards(&f, &id);
    assert_eq!(cards.len(), 3, "{cards:?}");
    let by_id: std::collections::HashMap<&str, &Value> = cards
        .iter()
        .map(|card| (card["id"].as_str().unwrap(), card))
        .collect();
    let preview_nodes = graph["nodes"].as_array().unwrap();
    for (index, node) in preview_nodes.iter().enumerate() {
        let card_id = node["id"].as_str().unwrap();
        let card = *by_id
            .get(card_id)
            .unwrap_or_else(|| panic!("previewed card {card_id} was not created"));
        assert_eq!(card["title"], steps[index]["title"]);
        assert_eq!(card["body"], steps[index]["description"]);
        assert_eq!(card["status"], "draft");
        assert_eq!(card["priority"], json!(0));
        assert_eq!(card["project_id"], json!(f.project));
    }
    // The dependency edges mirror the step deps.
    let deps_of = |position: usize| {
        let card = by_id
            .get(previewed[position].as_str())
            .unwrap_or_else(|| panic!("previewed card was not created"));
        (*card)["dependencies"].clone()
    };
    assert_eq!(deps_of(0), json!([]));
    assert_eq!(deps_of(1), json!([previewed[0]]));
    assert_eq!(deps_of(2), json!([previewed[0], previewed[1]]));

    // The record is durable: a fresh fetch still shows it.
    let (status, fetched) = f.call("GET", &format!("/api/plans/{id}"), Value::Null);
    assert_eq!(status, 200);
    assert_eq!(fetched["generation"]["cards"], json!(previewed));
}

#[test]
fn a_draft_on_an_ineligible_plan_leaves_no_backing_card() {
    let f = Fixture::new("ineligible-draft");
    let steps = json!([
        {"id": "step-1", "title": "Close the deck",
         "description": "Close the deck to winter traffic.", "deps": []}
    ]);
    // Draft and approve: the plan is now approved, which is not a draftable
    // state. A draft request must be refused before any backing card exists.
    let (id, _) = draft_and_approve(&f, &steps);
    let all_before = all_cards(&f);

    for _ in 0..3 {
        let (status, body) = f.call(
            "POST",
            &format!("/api/plans/{id}/draft"),
            json!({"swarm_size": 1}),
        );
        assert_eq!(status, 409, "the draft must be refused: {body}");
    }

    // No retry leaked a "Draft plan:" backing card into the project.
    let all_after = all_cards(&f);
    assert_eq!(
        all_after.len(),
        all_before.len(),
        "a refused draft must not create a backing card: {all_after:?}"
    );
}

#[test]
fn regenerating_an_approved_plan_is_idempotent() {
    let f = Fixture::new("idempotent");
    let steps = json!([
        {"id": "step-1", "title": "Close the deck",
         "description": "Close the deck to winter traffic.", "deps": []},
        {"id": "step-2", "title": "Rebuild the deck",
         "description": "Rebuild the deck with scaffolding.", "deps": ["step-1"]}
    ]);
    let (id, approved) = draft_and_approve(&f, &steps);
    let revision = approved["revision"].as_str().unwrap().to_owned();

    let (status, generated) = generate(&f, &id, &revision);
    assert_eq!(status, 200, "{generated}");
    let first_record = generated["generation"].clone();
    let first_cards = generated_cards(&f, &id);
    assert_eq!(first_cards.len(), 2);

    // A second generation writes nothing new: same ids, no duplicates.
    let (status, again) = generate(&f, &id, &revision);
    assert_eq!(status, 200, "{again}");
    assert_eq!(again["generation"], first_record);
    let second_cards = generated_cards(&f, &id);
    assert_eq!(second_cards.len(), 2, "generation duplicated cards");
    assert_eq!(second_cards, first_cards);
}

#[test]
fn a_step_dependency_cycle_is_refused_with_nothing_written() {
    let f = Fixture::new("cycle");
    let steps = json!([
        {"id": "step-a", "title": "First", "description": "Depends on the second.",
         "deps": ["step-b"]},
        {"id": "step-b", "title": "Second", "description": "Depends on the first.",
         "deps": ["step-a"]}
    ]);
    let (id, approved) = draft_and_approve(&f, &steps);
    let revision = approved["revision"].as_str().unwrap().to_owned();

    // The preview refuses the same cycle: one function computes both.
    let (status, body) = preview(&f, &id);
    assert_eq!(status, 400, "{body}");
    assert!(body["error"].as_str().unwrap().contains("cycle"), "{body}");

    let (status, body) = generate(&f, &id, &revision);
    assert_eq!(status, 400, "{body}");
    assert!(body["error"].as_str().unwrap().contains("cycle"), "{body}");

    // Nothing was written.
    assert!(generated_cards(&f, &id).is_empty());
    let (status, fetched) = f.call("GET", &format!("/api/plans/{id}"), Value::Null);
    assert_eq!(status, 200);
    assert!(fetched["generation"].is_null());
}

#[test]
fn generation_requires_an_approved_plan_and_the_current_revision() {
    let f = Fixture::new("guard");
    let (id, plan) = draft_plan(&f);

    // Generation without the reviewed revision is a bad request.
    let (status, body) = f.call("POST", &format!("/api/plans/{id}/generate"), json!({}));
    assert_eq!(status, 400, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("revision"),
        "{body}"
    );

    // A plan that is still drafting cannot generate.
    let (status, body) = generate(&f, &id, plan["revision"].as_str().unwrap());
    assert_eq!(status, 409, "{body}");

    f.serve(
        "plan-model",
        vec![
            answer("builder draft"),
            answer("critique"),
            answer("criteria"),
            answer("refs"),
            merge_answer(
                "# Final",
                &[],
                &[],
                &[],
                json!([{"id": "step-1", "title": "Only step",
                        "description": "Do the step.", "deps": []}]),
            ),
        ],
    );
    let (status, drafted) = f.call(
        "POST",
        &format!("/api/plans/{id}/draft"),
        json!({"swarm_size": 1}),
    );
    assert_eq!(status, 200, "{drafted}");
    let revision = drafted["revision"].as_str().unwrap().to_owned();

    // Ready for review is not approved either.
    let (status, body) = generate(&f, &id, &revision);
    assert_eq!(status, 409, "{body}");
    assert!(generated_cards(&f, &id).is_empty());

    // A wrong revision is stale, even for an approved plan: generation binds
    // to the revision the operator reviewed, like the edit path.
    let (status, approved) = f.call(
        "POST",
        &format!("/api/plans/{id}/review"),
        json!({"action": "approve", "revision": revision}),
    );
    assert_eq!(status, 200, "{approved}");
    let (status, body) = generate(&f, &id, "not-the-reviewed-revision");
    assert_eq!(status, 409, "{body}");
    assert!(generated_cards(&f, &id).is_empty());
    let (status, fetched) = f.call("GET", &format!("/api/plans/{id}"), Value::Null);
    assert_eq!(status, 200);
    assert!(fetched["generation"].is_null());

    // The reviewed revision generates.
    let (status, generated) = generate(&f, &id, &revision);
    assert_eq!(status, 200, "{generated}");
    assert_eq!(generated_cards(&f, &id).len(), 1);
}

#[test]
fn preview_is_readable_by_viewers_but_generation_needs_the_operator() {
    let f = Fixture::new("generate-roles");
    let controller = &f.controller;
    let owner = controller
        .auth
        .setup_owner("owner", "m107-gen-owner-pass")
        .unwrap()
        .unwrap();
    controller
        .auth
        .set_password(
            "viewer",
            harness::auth::Role::Viewer,
            "m107-gen-viewer-pass",
        )
        .unwrap();
    let viewer = controller
        .auth
        .authenticate("viewer", "m107-gen-viewer-pass")
        .unwrap()
        .unwrap();
    controller.auth.set_required(true).unwrap();

    let post = |path: &str, payload: Value, token: &str| {
        let (status, body) = Api::new(controller.clone()).handle_with_auth(
            "POST",
            path,
            &payload.to_string(),
            Some(token),
        );
        (
            status,
            serde_json::from_str::<Value>(&body).unwrap_or(Value::Null),
        )
    };
    let get = |path: &str, token: &str| {
        let (status, body) =
            Api::new(controller.clone()).handle_with_auth("GET", path, "", Some(token));
        (
            status,
            serde_json::from_str::<Value>(&body).unwrap_or(Value::Null),
        )
    };

    let (status, plan) = post(
        &f.plans,
        json!({"title": "Guarded generation", "source_prompt": "Plan it."}),
        &owner.token,
    );
    assert_eq!(status, 201, "{plan}");
    let id = plan["id"].as_str().unwrap().to_owned();
    f.serve(
        "plan-model",
        vec![
            answer("builder draft"),
            answer("critique"),
            answer("criteria"),
            answer("refs"),
            merge_answer(
                "# Final",
                &[],
                &[],
                &[],
                json!([{"id": "step-1", "title": "Only step",
                        "description": "Do the step.", "deps": []}]),
            ),
        ],
    );
    let (status, drafted) = post(
        &format!("/api/plans/{id}/draft"),
        json!({"swarm_size": 1}),
        &owner.token,
    );
    assert_eq!(status, 200, "{drafted}");
    let (status, approved) = post(
        &format!("/api/plans/{id}/review"),
        json!({"action": "approve", "revision": drafted["revision"]}),
        &owner.token,
    );
    assert_eq!(status, 200, "{approved}");

    // A Viewer may preview the graph but never write it.
    let (status, graph) = get(&format!("/api/plans/{id}/card-graph"), &viewer.token);
    assert_eq!(status, 200, "{graph}");
    let (status, body) = post(
        &format!("/api/plans/{id}/generate"),
        json!({"revision": approved["revision"]}),
        &viewer.token,
    );
    assert_eq!(status, 403, "{body}");
    let count_generated = |token: &str| {
        let (status, cards) = get(&format!("/api/projects/{}/cards", f.project), token);
        assert_eq!(status, 200);
        let prefix = format!("plan-{id}-");
        cards
            .as_array()
            .unwrap()
            .iter()
            .filter(|card| card["id"].as_str().unwrap().starts_with(&prefix))
            .count()
    };
    assert_eq!(count_generated(&owner.token), 0);

    // The operator generates.
    let (status, generated) = post(
        &format!("/api/plans/{id}/generate"),
        json!({"revision": approved["revision"]}),
        &owner.token,
    );
    assert_eq!(status, 200, "{generated}");
    assert_eq!(count_generated(&owner.token), 1);
}

// ---------------------------------------------------------------------------
// Review findings (card t_91ba88ec): revision integrity, feedback
// validation, extra-role permissions, revision merge input, revision
// intent across a failed run, and a multibyte role name.
// ---------------------------------------------------------------------------

#[test]
fn a_revision_must_change_the_revision_when_the_steps_change() {
    let f = Fixture::new("digest");
    let (id, _) = draft_plan(&f);
    let steps_one = json!([
        {"id": "step-a", "title": "Close the deck",
         "description": "Close the deck to winter traffic.", "deps": []},
        {"id": "step-b", "title": "Rebuild the deck",
         "description": "Rebuild the deck.", "deps": ["step-a"]}
    ]);
    // The same prose, a different step graph: step-b no longer depends on
    // step-a. Generation reads the steps, so this must be a new revision.
    let steps_two = json!([
        {"id": "step-a", "title": "Close the deck",
         "description": "Close the deck to winter traffic.", "deps": []},
        {"id": "step-b", "title": "Rebuild the deck",
         "description": "Rebuild the deck.", "deps": []}
    ]);
    let model = f.serve(
        "plan-model",
        vec![
            answer("builder draft"),
            answer("critique"),
            answer("criteria"),
            answer("refs"),
            merge_answer("# Final", &[], &[], &[], steps_one),
            // Revision: the named role re-runs, the merge keeps the prose.
            answer("critic note"),
            merge_answer("# Final", &[], &[], &[], steps_two),
        ],
    );
    f.price(&model);

    let (status, drafted) = f.call(
        "POST",
        &format!("/api/plans/{id}/draft"),
        json!({"swarm_size": 1}),
    );
    assert_eq!(status, 200, "{drafted}");
    let first = drafted["revision"].as_str().unwrap().to_owned();

    let (status, revised) = f.call(
        "POST",
        &format!("/api/plans/{id}/review"),
        json!({
            "action": "request_revision",
            "revision": first,
            "comment": "Critic: drop the dependency."
        }),
    );
    assert_eq!(status, 200, "{revised}");

    let (status, redrafted) = f.call(
        "POST",
        &format!("/api/plans/{id}/draft"),
        json!({"swarm_size": 1}),
    );
    assert_eq!(status, 200, "{redrafted}");
    let second = redrafted["revision"].as_str().unwrap().to_owned();
    assert_ne!(
        second, first,
        "a step change kept the same revision: an approved preview could \
         then generate a different graph than the one reviewed"
    );

    // Approve the new revision and generate: the written graph is the
    // previewed one (no dependency edge), bound to the new revision.
    let (status, approved) = f.call(
        "POST",
        &format!("/api/plans/{id}/review"),
        json!({"action": "approve", "revision": second}),
    );
    assert_eq!(status, 200, "{approved}");
    let (status, graph) = preview(&f, &id);
    assert_eq!(status, 200, "{graph}");
    assert_eq!(graph["revision"], json!(second));
    let edges = graph["edges"].as_array().unwrap();
    assert!(edges.is_empty(), "{edges:?}");
    let (status, generated) = generate(&f, &id, &second);
    assert_eq!(status, 200, "{generated}");
    assert_eq!(generated_cards(&f, &id).len(), 2);
}

#[test]
fn a_denied_extra_role_tool_is_denied() {
    let f = Fixture::new("denied-extra-tool");
    let (id, _) = draft_plan(&f);
    f.controller
        .agents
        .create_named(&AgentDefinition {
            name: "auditor".into(),
            soul_md: String::new(),
            system_prompt: "You audit plans for risks.".into(),
            model: String::new(),
            planner_model: None,
            editor_model: None,
            tool_allow: vec!["read".into()],
            scope: AgentScope::Project(f.project.clone()),
        })
        .unwrap();
    // The stored policy denies read even though the role's allowlist has
    // it: a denial for a listed tool must still be a denial.
    f.controller
        .permissions
        .set(
            "auditor",
            &PermissionSet {
                default: ToolPermission::Allow,
                order: None,
                rules: vec![ToolRule::legacy("read", ToolPermission::Deny)],
            },
        )
        .unwrap();
    let model = f.serve(
        "plan-model",
        vec![
            // First draft: builder, the fan-out roles (plain text for
            // every role, whatever order the gate runs them in), merge.
            answer("draft text"),
            answer("draft text"),
            answer("draft text"),
            answer("draft text"),
            answer("draft text"),
            merge_answer("# Final", &[], &[], &[], json!([])),
            // The revision re-runs the extra role alone - a serial path,
            // never the fan-out gate - and it asks for a tool its stored
            // policy denies.
            tool_answer("call-1", "read", json!({"path": "NOTES.md"})),
        ],
    );
    f.price(&model);

    let (status, drafted) = f.call(
        "POST",
        &format!("/api/plans/{id}/draft"),
        json!({
            "swarm_size": 1,
            "roles": [{"name": "security-audit",
                       "prompt": "Audit the draft for risks.",
                       "agent": "auditor"}],
        }),
    );
    assert_eq!(status, 200, "{drafted}");
    let ready = drafted["revision"].as_str().unwrap().to_owned();

    let (status, revised) = f.call(
        "POST",
        &format!("/api/plans/{id}/review"),
        json!({
            "action": "request_revision",
            "revision": ready,
            "comment": "security-audit: rerun the audit with read."
        }),
    );
    assert_eq!(status, 200, "{revised}");

    // The stored denial is enforced on the extra-role run: the run fails
    // with the denial and the launch stops before the merge.
    let (status, body) = f.call(
        "POST",
        &format!("/api/plans/{id}/draft"),
        json!({"swarm_size": 1}),
    );
    assert_eq!(status, 409, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("denied for agent auditor"),
        "{body}"
    );
    assert_eq!(
        model.calls.load(Ordering::SeqCst),
        7,
        "the launch stopped at the denied role: the merge never ran"
    );
    let (status, fetched) = f.call("GET", &format!("/api/plans/{id}"), Value::Null);
    assert_eq!(status, 200);
    let provenance = fetched["provenance"].as_array().unwrap();
    assert_eq!(provenance.len(), 7, "{provenance:?}");
    assert_eq!(provenance[6]["role"], "security-audit");
    assert_eq!(provenance[6]["outcome"], "failed");
    assert!(provenance[6]["error"]
        .as_str()
        .unwrap()
        .contains("denied for agent auditor"));
}

#[test]
fn a_revision_merge_receives_the_structured_plan() {
    let f = Fixture::new("revise-structured");
    let (id, _) = draft_plan(&f);
    let model = f.serve(
        "plan-model",
        vec![
            answer("builder draft"),
            answer("critique"),
            answer("criteria"),
            answer("Ref: winter standards."),
            merge_answer(
                "# Bridge plan",
                &["Ref: winter standards."],
                &["The deck passes load test 42."],
                &[],
                json!([
                    {"id": "step-a", "title": "Close the deck",
                     "description": "Close the deck to winter traffic.", "deps": []},
                    {"id": "step-b", "title": "Rebuild the deck",
                     "description": "Rebuild the deck.", "deps": ["step-a"]}
                ]),
            ),
            // Revision: the named role (acceptance) re-runs, then the
            // merge keeps the references and the step graph.
            answer("Acceptance criteria strengthened."),
            merge_answer(
                "# Bridge plan",
                &["Ref: winter standards."],
                &["The deck passes load test 42."],
                &[],
                json!([
                    {"id": "step-a", "title": "Close the deck",
                     "description": "Close the deck to winter traffic.", "deps": []},
                    {"id": "step-b", "title": "Rebuild the deck",
                     "description": "Rebuild the deck.", "deps": ["step-a"]}
                ]),
            ),
        ],
    );
    f.price(&model);

    let (status, drafted) = f.call(
        "POST",
        &format!("/api/plans/{id}/draft"),
        json!({"swarm_size": 1}),
    );
    assert_eq!(status, 200, "{drafted}");
    let ready = drafted["revision"].as_str().unwrap().to_owned();

    let (status, revised) = f.call(
        "POST",
        &format!("/api/plans/{id}/review"),
        json!({
            "action": "request_revision",
            "revision": ready,
            "comment": "Acceptance: strengthen the criteria."
        }),
    );
    assert_eq!(status, 200, "{revised}");

    let (status, redrafted) = f.call(
        "POST",
        &format!("/api/plans/{id}/draft"),
        json!({"swarm_size": 1}),
    );
    assert_eq!(status, 200, "{redrafted}");
    assert_eq!(redrafted["state"], "ready_for_review");

    // The revision merge prompt carries the structured plan: the step ids,
    // the dependency and the references, not only the old markdown.
    let prompts = model.prompts();
    let merge_prompt = &prompts[prompts.len() - 1];
    for expected in [
        "step-a",
        "step-b",
        "deps: step-a",
        "Ref: winter standards.",
        "The deck passes load test 42.",
    ] {
        assert!(
            merge_prompt.contains(expected),
            "the revision merge prompt is missing {expected:?}: {merge_prompt}"
        );
    }

    // And the new revision keeps them: the references and the step graph
    // survive an acceptance-only revision.
    assert_eq!(
        redrafted["sections"]["research_refs"],
        json!(["Ref: winter standards."])
    );
    let steps = redrafted["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[1]["deps"], json!(["step-a"]));
}

#[test]
fn a_stopped_revision_retry_resumes_the_revision() {
    let f = Fixture::new("revise-resume");
    let (id, _) = draft_plan(&f);
    let model = f.serve(
        "plan-model",
        vec![
            // First draft: builder, fan-out, merge.
            answer("builder draft"),
            answer("critique"),
            answer("criteria"),
            answer("refs"),
            merge_answer("draft one", &[], &[], &[], json!([])),
            // Retry of the revision: the named role (critic), then merge.
            answer("Winter closure covered."),
            merge_answer("draft two", &[], &[], &[], json!([])),
        ],
    );
    f.price(&model);

    let (status, drafted) = f.call(
        "POST",
        &format!("/api/plans/{id}/draft"),
        json!({"swarm_size": 1}),
    );
    assert_eq!(status, 200, "{drafted}");
    let ready = drafted["revision"].as_str().unwrap().to_owned();
    let (status, revised) = f.call(
        "POST",
        &format!("/api/plans/{id}/review"),
        json!({
            "action": "request_revision",
            "revision": ready,
            "comment": "Critic: the winter closure needs a traffic plan."
        }),
    );
    assert_eq!(status, 200, "{revised}");

    // The revision launch stops at a zero ceiling: the named role never
    // reaches a model, and the run is recorded as stopped.
    let (status, body) = f.call(
        "POST",
        &format!("/api/plans/{id}/draft"),
        json!({"swarm_size": 1, "cost_ceiling_usd": 0.0}),
    );
    assert_eq!(status, 409, "{body}");
    let calls_stopped = model.calls.load(Ordering::SeqCst);
    assert_eq!(calls_stopped, 5, "the ceiling stopped the launch");

    // The revision intent survives the stopped run: the plan waits for a
    // revision, not for a full draft.
    let (status, fetched) = f.call("GET", &format!("/api/plans/{id}"), Value::Null);
    assert_eq!(status, 200);
    assert_eq!(fetched["state"], "revision_requested");
    let provenance = fetched["provenance"].as_array().unwrap();
    assert_eq!(provenance.len(), 6, "{provenance:?}");
    assert_eq!(provenance[5]["role"], "critic");
    assert_eq!(provenance[5]["outcome"], "stopped_at_cost_ceiling");

    // The retry resumes the revision: only the named role and the merge
    // run, into a new revision - not a full swarm.
    let (status, redrafted) = f.call(
        "POST",
        &format!("/api/plans/{id}/draft"),
        json!({"swarm_size": 1}),
    );
    assert_eq!(status, 200, "{redrafted}");
    assert_eq!(redrafted["state"], "ready_for_review");
    assert_eq!(
        model.calls.load(Ordering::SeqCst),
        calls_stopped + 2,
        "the retry re-ran the revision, not a full swarm"
    );
    assert_ne!(
        redrafted["revision"].as_str().unwrap(),
        ready,
        "the resumed revision produced a new revision"
    );
    assert_eq!(
        roles_of(&redrafted),
        [
            "builder",
            "critic",
            "acceptance",
            "researcher",
            "planner",
            "critic",
            "critic",
            "planner"
        ]
    );
}

#[test]
fn a_multibyte_role_name_is_matched_safely() {
    let f = Fixture::new("multibyte-role");
    let (id, _) = draft_plan(&f);
    f.controller
        .agents
        .create_named(&AgentDefinition {
            name: "translator".into(),
            soul_md: String::new(),
            system_prompt: "You translate plans.".into(),
            model: String::new(),
            planner_model: None,
            editor_model: None,
            tool_allow: vec![],
            scope: AgentScope::Project(f.project.clone()),
        })
        .unwrap();
    let model = f.serve(
        "plan-model",
        vec![
            // First draft: builder, fan-out (including the extra role),
            // merge.
            answer("builder draft"),
            answer("critique"),
            answer("criteria"),
            answer("refs"),
            answer("translation note"),
            merge_answer("draft one", &[], &[], &[], json!([])),
            // Revision: the named role (critic) re-runs, then the merge.
            answer("critic revision note"),
            merge_answer("draft two", &[], &[], &[], json!([])),
        ],
    );
    f.price(&model);

    let (status, drafted) = f.call(
        "POST",
        &format!("/api/plans/{id}/draft"),
        json!({
            "swarm_size": 1,
            "roles": [{"name": "équipe",
                       "prompt": "Translate the draft.",
                       "agent": "translator"}],
        }),
    );
    assert_eq!(status, 200, "{drafted}");
    let ready = drafted["revision"].as_str().unwrap().to_owned();

    // The rationale names critic (a whole word) and touches the multibyte
    // role name only glued to another word ("xéquipe"), which must not
    // name it and must not panic the matcher.
    let (status, revised) = f.call(
        "POST",
        &format!("/api/plans/{id}/review"),
        json!({
            "action": "request_revision",
            "revision": ready,
            "comment": "critic and xéquipe: fix it"
        }),
    );
    assert_eq!(status, 200, "{revised}");
    assert_eq!(revised["state"], "revision_requested");

    let (status, redrafted) = f.call(
        "POST",
        &format!("/api/plans/{id}/draft"),
        json!({"swarm_size": 1}),
    );
    assert_eq!(status, 200, "{redrafted}");
    assert_eq!(redrafted["state"], "ready_for_review");
    assert_eq!(
        model.calls.load(Ordering::SeqCst),
        8,
        "only the named role and the merge re-ran"
    );
    assert_eq!(
        roles_of(&redrafted),
        [
            "builder",
            "critic",
            "acceptance",
            "researcher",
            "équipe",
            "planner",
            "critic",
            "planner"
        ]
    );
}

#[test]
fn a_large_reference_set_cannot_push_the_steps_out_of_the_revision_merge() {
    let f = Fixture::new("revise-big-refs");
    let (id, _) = draft_plan(&f);
    // More references than the 24 KiB merge budget: the prose sections
    // alone overflow it, and the steps must still reach the planner.
    let refs: Vec<String> = (0..300)
        .map(|n| {
            format!(
                "Ref {n:03}: the winter standards annex for deck closure, \
                 part {n} of the load-test record, with field notes from \
                 the survey team."
            )
        })
        .collect();
    let ref_refs: Vec<&str> = refs.iter().map(String::as_str).collect();
    let steps = json!([
        {"id": "step-a", "title": "Close the deck",
         "description": "Close the deck to winter traffic.", "deps": []},
        {"id": "step-b", "title": "Rebuild the deck",
         "description": "Rebuild the deck.", "deps": ["step-a"]}
    ]);
    let model = f.serve(
        "plan-model",
        vec![
            answer("builder draft"),
            answer("critique"),
            answer("criteria"),
            answer("refs gathered"),
            merge_answer(
                "# Bridge plan",
                &ref_refs,
                &["The deck passes load test 42."],
                &[],
                steps.clone(),
            ),
            // Revision: the named role (acceptance) re-runs, then the
            // merge.
            answer("Acceptance criteria strengthened."),
            merge_answer(
                "# Bridge plan",
                &ref_refs,
                &["The deck passes load test 42."],
                &[],
                steps.clone(),
            ),
        ],
    );
    f.price(&model);

    let (status, drafted) = f.call(
        "POST",
        &format!("/api/plans/{id}/draft"),
        json!({"swarm_size": 1}),
    );
    assert_eq!(status, 200, "{drafted}");
    let ready = drafted["revision"].as_str().unwrap().to_owned();

    let (status, revised) = f.call(
        "POST",
        &format!("/api/plans/{id}/review"),
        json!({
            "action": "request_revision",
            "revision": ready,
            "comment": "Acceptance: strengthen the criteria."
        }),
    );
    assert_eq!(status, 200, "{revised}");

    let (status, redrafted) = f.call(
        "POST",
        &format!("/api/plans/{id}/draft"),
        json!({"swarm_size": 1}),
    );
    assert_eq!(status, 200, "{redrafted}");
    assert_eq!(redrafted["state"], "ready_for_review");

    // The revision merge prompt carries the step graph in full even
    // though the references overflow the merge budget: the step ids,
    // titles and deps are what the planner must keep, and they are never
    // what the clip drops.
    let prompts = model.prompts();
    let merge_prompt = &prompts[prompts.len() - 1];
    for expected in ["step-a", "step-b", "deps: step-a"] {
        assert!(
            merge_prompt.contains(expected),
            "the revision merge prompt is missing {expected:?} with {} \
             references",
            refs.len()
        );
    }

    // And the new revision keeps the step graph.
    let steps = redrafted["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[1]["deps"], json!(["step-a"]));
}

#[test]
fn a_revision_that_drops_the_steps_is_refused_and_stays_re_runnable() {
    let f = Fixture::new("revise-drop-steps");
    let (id, _) = draft_plan(&f);
    let steps = json!([
        {"id": "step-a", "title": "Close the deck",
         "description": "Close the deck to winter traffic.", "deps": []},
        {"id": "step-b", "title": "Rebuild the deck",
         "description": "Rebuild the deck.", "deps": ["step-a"]}
    ]);
    let model = f.serve(
        "plan-model",
        vec![
            // First draft: builder, fan-out, merge with a real step graph.
            answer("builder draft"),
            answer("critique"),
            answer("criteria"),
            answer("refs"),
            merge_answer(
                "# Bridge plan",
                &[],
                &["The deck passes load test 42."],
                &[],
                steps.clone(),
            ),
            // The revision: the named role (acceptance) re-runs, then the
            // merge - and its response omits the steps entirely.
            answer("Acceptance criteria strengthened."),
            answer(
                &json!({
                    "markdown": "# Bridge plan",
                    "research_refs": [],
                    "stats": [],
                    "acceptance_criteria": ["The deck passes load test 42."]
                })
                .to_string(),
            ),
            // The retry the refusal must allow: acceptance, then a merge
            // that keeps the step graph.
            answer("Acceptance criteria strengthened."),
            merge_answer(
                "# Bridge plan",
                &[],
                &["The deck passes load test 42."],
                &[],
                steps.clone(),
            ),
        ],
    );
    f.price(&model);

    let (status, drafted) = f.call(
        "POST",
        &format!("/api/plans/{id}/draft"),
        json!({"swarm_size": 1}),
    );
    assert_eq!(status, 200, "{drafted}");
    let ready = drafted["revision"].as_str().unwrap().to_owned();

    let (status, revised) = f.call(
        "POST",
        &format!("/api/plans/{id}/review"),
        json!({
            "action": "request_revision",
            "revision": ready,
            "comment": "Acceptance: strengthen the criteria."
        }),
    );
    assert_eq!(status, 200, "{revised}");

    // The revision whose merge response drops the steps is refused, not
    // accepted as an empty step list: the honest 409 names the failure.
    let (status, body) = f.call(
        "POST",
        &format!("/api/plans/{id}/draft"),
        json!({"swarm_size": 1}),
    );
    assert_eq!(status, 409, "{body}");
    let error = body["error"].as_str().unwrap_or_default();
    assert!(
        error.contains("no steps"),
        "the refusal must name the failure: {error}"
    );

    // The stored step graph is untouched and the plan is still re-runnable
    // as the same revision.
    let (status, fetched) = f.call("GET", &format!("/api/plans/{id}"), Value::Null);
    assert_eq!(status, 200);
    assert_eq!(fetched["state"], "revision_requested", "{fetched}");
    let kept = fetched["steps"].as_array().unwrap();
    assert_eq!(kept.len(), 2, "{kept:?}");
    assert_eq!(
        model.calls.load(Ordering::SeqCst),
        7,
        "the refused launch ran the revision roles only"
    );

    // The retry resumes the revision and completes with the graph kept.
    let (status, redrafted) = f.call(
        "POST",
        &format!("/api/plans/{id}/draft"),
        json!({"swarm_size": 1}),
    );
    assert_eq!(status, 200, "{redrafted}");
    assert_eq!(redrafted["state"], "ready_for_review");
    let steps = redrafted["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[1]["deps"], json!(["step-a"]));
    assert_eq!(
        model.calls.load(Ordering::SeqCst),
        9,
        "the retry re-ran the revision, not a full swarm"
    );
}

#[test]
fn an_early_setup_failure_keeps_the_revision_re_runnable() {
    let f = Fixture::new("revise-setup-failure");
    let (id, _) = draft_plan(&f);
    let model = f.serve(
        "plan-model",
        vec![
            // First draft: builder, fan-out, merge.
            answer("builder draft"),
            answer("critique"),
            answer("criteria"),
            answer("refs"),
            merge_answer("draft one", &[], &[], &[], json!([])),
            // The retry of the revision: the named role (critic), then the
            // merge.
            answer("Winter closure covered."),
            merge_answer("draft two", &[], &[], &[], json!([])),
        ],
    );
    f.price(&model);

    let (status, drafted) = f.call(
        "POST",
        &format!("/api/plans/{id}/draft"),
        json!({"swarm_size": 1}),
    );
    assert_eq!(status, 200, "{drafted}");
    let ready = drafted["revision"].as_str().unwrap().to_owned();

    let (status, revised) = f.call(
        "POST",
        &format!("/api/plans/{id}/review"),
        json!({
            "action": "request_revision",
            "revision": ready,
            "comment": "Critic: the winter closure needs a traffic plan."
        }),
    );
    assert_eq!(status, 200, "{revised}");

    // A transient write failure in launch setup: the cards table is gone
    // while the backing card is created.
    f.controller
        .board
        .conn_for_events()
        .unwrap()
        .execute_batch("ALTER TABLE cards RENAME TO cards_offline;")
        .unwrap();
    let (status, body) = f.call(
        "POST",
        &format!("/api/plans/{id}/draft"),
        json!({"swarm_size": 1}),
    );
    assert_eq!(status, 409, "{body}");
    assert_eq!(
        model.calls.load(Ordering::SeqCst),
        5,
        "the failed launch reached no model"
    );

    // The setup failure did not commit Drafting: the revision intent -
    // the recorded feedback and roster - is still there, and the plan is
    // still re-runnable as the same revision.
    let (status, fetched) = f.call("GET", &format!("/api/plans/{id}"), Value::Null);
    assert_eq!(status, 200);
    assert_eq!(fetched["state"], "revision_requested", "{fetched}");
    let provenance = fetched["provenance"].as_array().unwrap();
    assert_eq!(provenance.len(), 5, "{provenance:?}");

    // Restore the table: the retry resumes the revision, not a full swarm.
    f.controller
        .board
        .conn_for_events()
        .unwrap()
        .execute_batch("ALTER TABLE cards_offline RENAME TO cards;")
        .unwrap();
    let (status, redrafted) = f.call(
        "POST",
        &format!("/api/plans/{id}/draft"),
        json!({"swarm_size": 1}),
    );
    assert_eq!(status, 200, "{redrafted}");
    assert_eq!(redrafted["state"], "ready_for_review");
    assert_eq!(
        model.calls.load(Ordering::SeqCst),
        7,
        "the retry re-ran the revision, not a full swarm"
    );
    assert_eq!(
        roles_of(&redrafted),
        [
            "builder",
            "critic",
            "acceptance",
            "researcher",
            "planner",
            "critic",
            "planner"
        ]
    );
}

/// Draft a plan, then re-run the critic alone. The critic reads a file in a
/// project checkout. `rules` is the saved policy of `worker`, if any.
/// `decide` sees the controller while the second draft runs. Returns every
/// model request of the second draft.
fn critic_reads(
    name: &str,
    rules: Option<Value>,
    decide: impl FnOnce(Arc<Controller>) + Send + 'static,
) -> Vec<Value> {
    let f = Fixture::new(name);
    let repo = harness::fixture::DisposableRepo::new("m107-read-repo");
    std::fs::create_dir_all(repo.root.join("secrets")).unwrap();
    std::fs::write(repo.root.join("secrets/prod.env"), "file-marker-value").unwrap();
    harness::git_projects::locate(&f.controller.board, &f.project, repo.root.to_str().unwrap())
        .unwrap();
    if let Some(rules) = rules {
        f.controller
            .permissions
            .set("worker", &serde_json::from_value(rules).unwrap())
            .unwrap();
    }
    let (id, _) = draft_plan(&f);
    let model = f.serve(
        "plan-model",
        vec![
            answer("draft text"),
            answer("draft text"),
            answer("draft text"),
            answer("draft text"),
            merge_answer("# Final", &[], &[], &[], json!([])),
            tool_answer("call-1", "read", json!({"path": "secrets/prod.env"})),
            answer("critique"),
            merge_answer("# Revised", &[], &[], &[], json!([])),
        ],
    );
    f.price(&model);
    let path = format!("/api/plans/{id}/draft");
    let (status, drafted) = f.call("POST", &path, json!({"swarm_size": 1}));
    assert_eq!(status, 200, "{drafted}");
    let (status, revised) = f.call(
        "POST",
        &format!("/api/plans/{id}/review"),
        json!({"action": "request_revision", "revision": drafted["revision"],
               "comment": "critic: check the file."}),
    );
    assert_eq!(status, 200, "{revised}");
    let controller = f.controller.clone();
    let operator = std::thread::spawn(move || decide(controller));
    let (status, body) = f.call("POST", &path, json!({"swarm_size": 1}));
    assert_eq!(status, 200, "{body}");
    operator.join().unwrap();
    let bodies = model.bodies.lock().unwrap().split_off(5);
    bodies
}

/// The tool result that the critic got for its read.
fn read_result(bodies: &[Value]) -> String {
    bodies[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "tool")
        .and_then(|message| message["content"].as_str())
        .unwrap()
        .to_owned()
}

fn read_rule(permission: &str) -> Value {
    json!({"default":"allow","rules":[
        {"tool":"read","path":"secrets/**","permission":permission}
    ]})
}

#[test]
fn a_built_in_role_cannot_read_what_the_worker_rules_deny() {
    let bodies = critic_reads("builtin-deny", Some(read_rule("deny")), |_| {});
    assert!(read_result(&bodies).contains("denied"), "{bodies:?}");
    assert!(!json!(bodies).to_string().contains("file-marker-value"));
}

#[test]
fn a_built_in_role_asks_the_operator_as_a_worker_does() {
    let bodies = critic_reads("builtin-ask", Some(read_rule("ask")), |controller| {
        let limit = Instant::now() + TEST_WAIT;
        loop {
            if let Some(request) = controller.permissions.pending(None).unwrap().pop() {
                assert_eq!(request.agent, "worker");
                controller.permissions.deny(&request.id).unwrap();
                return;
            }
            assert!(Instant::now() < limit, "no approval was requested");
            std::thread::sleep(Duration::from_millis(20));
        }
    });
    assert!(read_result(&bodies).contains("denied"), "{bodies:?}");
    assert!(!json!(bodies).to_string().contains("file-marker-value"));
}

#[test]
fn a_built_in_role_reads_under_the_default_worker_rules() {
    let bodies = critic_reads("builtin-default", None, |_| {});
    assert!(
        read_result(&bodies).contains("file-marker-value"),
        "{bodies:?}"
    );
}
