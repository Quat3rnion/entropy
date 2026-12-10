//! Ultra-plan mode slice 1 (card t_91ba88ec): the plan artifact store, its
//! review state machine, and the single-agent draft. Loopback model only;
//! no swarm, no Web, no card generation.

use harness::{controller::Controller, server::Api};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;
use tiny_http::{Response, Server};

struct Model {
    provider: String,
    prompts: mpsc::Receiver<String>,
    calls: Arc<AtomicUsize>,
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

    /// A loopback OpenAI-compatible model. Each answer is one full chat
    /// completion response; the request count and the last user prompt are
    /// observable for assertions.
    fn serve(&self, model: &str, answers: Vec<Value>) -> Model {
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
        let (send, prompts) = mpsc::channel();
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        std::thread::spawn(move || {
            let mut answers = answers.into_iter();
            while let Ok(mut request) = server.recv() {
                let body: Value = serde_json::from_reader(request.as_reader()).unwrap();
                let prompt = body["messages"]
                    .as_array()
                    .and_then(|messages| messages.iter().rev().find(|m| m["role"] == "user"))
                    .and_then(|m| m["content"].as_str())
                    .unwrap_or_default()
                    .to_owned();
                count.fetch_add(1, Ordering::SeqCst);
                let reply = answers.next().unwrap_or_else(|| answer("draft complete"));
                let _ = request.respond(Response::from_string(reply.to_string()));
                // Best effort: a dropped receiver must not take the server down.
                let _ = send.send(prompt);
            }
        });
        Model {
            provider: provider.id,
            prompts,
            calls,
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

#[test]
fn a_plan_is_created_listed_and_fetched() {
    let f = Fixture::new("crud");
    let (status, plan) = f.create("Ship the widget", "Build a widget pipeline.", json!(0.5));
    assert_eq!(status, 201, "{plan}");
    assert_eq!(plan["state"], "drafting");
    assert_eq!(plan["revision"].as_str().unwrap().len(), 64);
    assert_eq!(plan["cost_ceiling_usd"], json!(0.5));
    assert_eq!(plan["steps"], json!([]));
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
fn a_single_agent_draft_fills_the_markdown_and_records_provenance() {
    let f = Fixture::new("draft");
    let (id, _) = draft_plan(&f);
    let model = f.serve(
        "plan-model",
        vec![answer("# Bridge plan\n\nRebuild the deck.")],
    );
    f.price(&model);

    let (status, drafted) = f.call("POST", &format!("/api/plans/{id}/draft"), Value::Null);
    assert_eq!(status, 200, "{drafted}");
    assert_eq!(drafted["state"], "ready_for_review");
    assert_eq!(drafted["markdown"], "# Bridge plan\n\nRebuild the deck.");
    assert_eq!(drafted["revision"].as_str().unwrap().len(), 64);

    let provenance = drafted["provenance"].as_array().unwrap();
    assert_eq!(provenance.len(), 1, "{provenance:?}");
    let run = &provenance[0];
    assert_eq!(run["outcome"], "completed");
    assert!(!run["session"].as_str().unwrap().is_empty());
    assert!(!run["card"].as_str().unwrap().is_empty());

    // The planner saw the artifact's source prompt.
    let prompt = model.prompts.recv_timeout(Duration::from_secs(30)).unwrap();
    assert!(
        prompt.contains("Write a plan to rebuild the bridge deck."),
        "{prompt}"
    );
    assert_eq!(model.calls.load(Ordering::SeqCst), 1);

    let spend = &drafted["spend"];
    assert_eq!(spend["priced_calls"], json!(1));
    assert_eq!(spend["unpriced_calls"], json!(0));
    assert!(spend["known_usd"].as_f64().unwrap() > 0.0);

    // The draft is durable: a fresh fetch still shows it.
    let (status, fetched) = f.call("GET", &format!("/api/plans/{id}"), Value::Null);
    assert_eq!(status, 200);
    assert_eq!(fetched["markdown"], "# Bridge plan\n\nRebuild the deck.");
    assert_eq!(fetched["state"], "ready_for_review");
}

#[test]
fn an_edit_bumps_the_revision_and_a_stale_edit_is_refused() {
    let f = Fixture::new("edit");
    let (id, _) = draft_plan(&f);
    f.serve("plan-model", vec![answer("first draft")]);
    let (status, drafted) = f.call("POST", &format!("/api/plans/{id}/draft"), Value::Null);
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

    f.serve("plan-model", vec![answer("draft one"), answer("draft two")]);
    let (status, drafted) = f.call("POST", &format!("/api/plans/{id}/draft"), Value::Null);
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
            "comment": "Cover the winter closure."
        }),
    );
    assert_eq!(status, 200, "{revised}");
    assert_eq!(revised["state"], "revision_requested");
    assert_eq!(revised["review"]["rationale"], "Cover the winter closure.");
    assert!(!revised["review"]["reviewer"].as_str().unwrap().is_empty());

    // approve is not available from revision_requested.
    let (status, body) = f.call(
        "POST",
        &format!("/api/plans/{id}/review"),
        json!({"action": "approve", "revision": revised["revision"]}),
    );
    assert_eq!(status, 409, "{body}");

    // A revision loop re-runs the draft: fresh content, reviewable again.
    let (status, redrafted) = f.call("POST", &format!("/api/plans/{id}/draft"), Value::Null);
    assert_eq!(status, 200, "{redrafted}");
    assert_eq!(redrafted["state"], "ready_for_review");
    assert_eq!(redrafted["markdown"], "draft two");
    let redrafted_revision = redrafted["revision"].as_str().unwrap().to_owned();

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
fn a_draft_that_would_exceed_the_cost_ceiling_is_stopped_and_reported() {
    let f = Fixture::new("ceiling");
    let (status, plan) = f.create("Expensive plan", "Plan something costly.", json!(0.0));
    assert_eq!(status, 201, "{plan}");
    let id = plan["id"].as_str().unwrap().to_owned();
    let model = f.serve("plan-model", vec![answer("should never be asked")]);
    f.price(&model);

    let (status, body) = f.call("POST", &format!("/api/plans/{id}/draft"), Value::Null);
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
    assert_eq!(provenance[0]["outcome"], "stopped_at_cost_ceiling");
    assert!(provenance[0]["error"].as_str().unwrap().contains("limit"));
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
    let model = f.serve("plan-model", vec![answer("guarded draft")]);
    f.price(&model);
    let (status, drafted) = post(&format!("/api/plans/{id}/draft"), json!({}), &owner.token);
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
