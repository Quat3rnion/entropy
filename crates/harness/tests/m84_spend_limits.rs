use harness::agents::{AgentDefinition, AgentScope};
use harness::auth::Role;
use harness::card_run::run_card;
use harness::controller::Controller;
use harness::fixture::DisposableRepo;
use harness::model_routing::{ModelRoute, ModelTarget};
use harness::pricing::{PriceOverride, Rates};
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
use harness::server::Api;
use harness::tool_permissions::{PermissionSet, ToolPermission};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// The limit of a wait for something that must come.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

#[cfg(not(target_os = "android"))]
#[path = "support/surreal.rs"]
mod surreal;

struct Fixture {
    dir: std::path::PathBuf,
    _repo: DisposableRepo,
    api: Api,
    project: String,
    card: String,
    provider: String,
    #[cfg(not(target_os = "android"))]
    _external: Option<surreal::Fixture>,
}

impl Fixture {
    fn new() -> Self {
        let dir = Controller::scratch("m84");
        std::fs::create_dir_all(&dir).unwrap();
        #[cfg(not(target_os = "android"))]
        let external = surreal::Fixture::for_stats(&dir);
        let controller = Controller::open_fixture(&dir, 1).unwrap();
        let repo = DisposableRepo::new("m84");
        let project = controller.board.create_project("m84").unwrap().id;
        harness::git_projects::locate(&controller.board, &project, repo.root.to_str().unwrap())
            .unwrap();
        let card = controller
            .board
            .create_card(&project, "Inspect", "Inspect the project.", 1, &[])
            .unwrap()
            .id;
        Self {
            dir,
            _repo: repo,
            api: Api::new(Arc::new(controller)),
            project,
            card,
            provider: String::new(),
            #[cfg(not(target_os = "android"))]
            _external: external,
        }
    }

    fn provider(&mut self, replies: Vec<Value>) -> Arc<AtomicUsize> {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let provider = self
            .api
            .controller
            .providers
            .create_with_protocol(
                "Fixed rates",
                ProviderKind::Local,
                "test-model",
                Some(&format!("http://{}", server.server_addr())),
                AuthSource::None,
                ProviderProtocol::OpenAI,
            )
            .unwrap();
        self.provider = provider.id;
        self.api
            .controller
            .routes
            .upsert(&ModelRoute {
                key: self.card.clone(),
                project_id: Some(self.project.clone()),
                primary: ModelTarget {
                    provider_id: self.provider.clone(),
                    model: "test-model".into(),
                },
                fallbacks: vec![],
            })
            .unwrap();
        let count = Arc::new(AtomicUsize::new(0));
        let seen = count.clone();
        std::thread::spawn(move || {
            let mut replies = replies.into_iter();
            while let Ok(Some(mut request)) = server.recv_timeout(TEST_WAIT) {
                std::io::copy(request.as_reader(), &mut std::io::sink()).unwrap();
                seen.fetch_add(1, Ordering::SeqCst);
                let reply = replies.next().unwrap_or_else(|| answer("unexpected call"));
                let _ = request.respond(tiny_http::Response::from_string(reply.to_string()));
            }
        });
        count
    }

    fn prices(&self) {
        self.api
            .controller
            .pricing
            .set_override(&PriceOverride {
                provider_id: self.provider.clone(),
                model_id: "test-model".into(),
                rates: Rates {
                    input: 1_000_000.0,
                    ..Default::default()
                },
                free: false,
            })
            .unwrap();
    }

    fn capability_auth(&self) -> AuthSource {
        let path = self.dir.join("capability-key");
        std::fs::write(&path, "fixture-key").unwrap();
        AuthSource::File {
            path: path.to_str().unwrap().into(),
        }
    }

    fn request(&self, method: &str, path: &str, body: Value, expected: u16) -> Value {
        let (status, text) = self.api.handle(method, path, &body.to_string());
        assert_eq!(status, expected, "{method} {path}: {text}");
        serde_json::from_str(&text).unwrap()
    }

    fn card_route(&self) -> String {
        format!("/api/cards/{}/spending", self.card)
    }

    fn project_route(&self) -> String {
        format!("/api/projects/{}/spending", self.project)
    }

    fn run(&self) -> String {
        run_card(&self.api.controller, &self.card, &Default::default())
            .unwrap()
            .status
    }

    fn agent(&self, name: &str) {
        self.api
            .controller
            .agents
            .upsert(&AgentDefinition {
                name: name.into(),
                soul_md: String::new(),
                system_prompt: "Review the fixture.".into(),
                model: String::new(),
                planner_model: None,
                editor_model: None,
                tool_allow: vec![],
                scope: AgentScope::Project(self.project.clone()),
            })
            .unwrap();
        self.api
            .controller
            .permissions
            .set(name, &PermissionSet::new(ToolPermission::Allow))
            .unwrap();
    }
}

fn tool(prompt_tokens: u64, id: &str) -> Value {
    call(prompt_tokens, id, "glob", json!({"pattern":"*"}))
}

fn call(prompt_tokens: u64, id: &str, name: &str, arguments: Value) -> Value {
    json!({
        "choices":[{"message":{"tool_calls":[{"id":id,"type":"function",
            "function":{"name":name,"arguments":arguments.to_string()}}]}}],
        "usage":{"prompt_tokens":prompt_tokens,"completion_tokens":1}
    })
}

fn answer(text: &str) -> Value {
    json!({"choices":[{"message":{"content":text}}],
        "usage":{"prompt_tokens":1,"completion_tokens":1}})
}

#[test]
fn warns_at_eighty_percent_finishes_tools_and_persists_pause_before_next_call() {
    let mut f = Fixture::new();
    let calls = f.provider(vec![tool(8, "first"), tool(2, "second"), answer("Resumed")]);
    f.prices();
    f.request("PUT", &f.card_route(), json!({"limit_usd":10}), 200);
    let out = run_card(&f.api.controller, &f.card, &Default::default()).unwrap();
    assert_eq!(out.status, "spending_paused", "{out:?}");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let card = f.request("GET", &f.card_route(), Value::Null, 200);
    assert_eq!(card["spend"]["known_usd"], 10.0);
    assert_eq!(card["spend"]["unpriced_calls"], 0);
    let totals = f.request(
        "GET",
        &format!("/api/stats?project={}&range=all", f.project),
        Value::Null,
        200,
    );
    assert_eq!(totals["totals"]["cost"]["total"], 10.0, "{totals}");
    assert_eq!(totals["totals"]["requests"], 2);
    assert_eq!(totals["totals"]["tool_calls"], 2);
    let events = f.api.controller.board.events(&f.card).unwrap();
    let warnings: Vec<_> = events
        .iter()
        .filter(|e| e.kind == "spend.warning")
        .collect();
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].detail.contains("80%"), "{warnings:?}");
    assert!(f
        .api
        .controller
        .notifications
        .list(false)
        .unwrap()
        .iter()
        .any(|n| n.card_id.as_deref() == Some(&f.card) && n.title == "Spending limit warning"));
    let session = f
        .api
        .controller
        .sessions
        .card_sessions(&f.card)
        .unwrap()
        .remove(0);
    assert_eq!(
        f.api
            .controller
            .sessions
            .transcript(&session)
            .unwrap()
            .iter()
            .filter(|e| e.role == "tool")
            .count(),
        2
    );
    let other = f
        .api
        .controller
        .board
        .create_card(&f.project, "Next", "Next", 0, &[])
        .unwrap();
    f.api.controller.board.ready(&other.id).unwrap();
    assert!(f
        .api
        .controller
        .tick_external(&f.project)
        .unwrap()
        .reserved
        .contains(&other.id));
    f.api.controller.board.pause(&other.id).unwrap();

    f.api = Api::new(Arc::new(Controller::open_fixture(&f.dir, 1).unwrap()));
    let paused = run_card(&f.api.controller, &f.card, &Default::default()).unwrap();
    assert_eq!(paused.status, "spending_paused");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    f.request(
        "POST",
        &format!("/api/cards/{}/unblock", f.card),
        Value::Null,
        400,
    );
    f.request(
        "POST",
        &format!("{}/resume", f.card_route()),
        json!({"once":true}),
        200,
    );
    let _ = run_card(&f.api.controller, &f.card, &Default::default()).unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}

#[test]
fn unpriced_warns_by_default_and_can_pause_with_a_limit() {
    let mut f = Fixture::new();
    let calls = f.provider(vec![tool(1, "first"), answer("Unpriced")]);
    f.request("PUT", &f.card_route(), json!({"limit_usd":100}), 200);
    assert_ne!(f.run(), "spending_paused");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let spend = f.request("GET", &f.card_route(), Value::Null, 200);
    assert_eq!(
        spend["spend"],
        json!({"known_usd":0.0,"priced_calls":0,"unpriced_calls":2})
    );
    assert_eq!(spend["warning"], true);
    f.request(
        "PUT",
        &f.project_route(),
        json!({"limit_usd":100,"block_unpriced":true}),
        200,
    );
    let other = f
        .api
        .controller
        .board
        .create_card(&f.project, "Next", "Next", 0, &[])
        .unwrap();
    f.card = other.id;
    assert_eq!(f.run(), "spending_paused");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn in_flight_intent_is_unpriced_even_with_a_tariff() {
    let mut f = Fixture::new();
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    f.provider(vec![]);
    let mut provider = f
        .api
        .controller
        .providers
        .get(&f.provider)
        .unwrap()
        .unwrap();
    provider.endpoint = Some(format!("http://{}", server.server_addr()));
    f.api.controller.providers.upsert(&provider).unwrap();
    f.prices();
    f.request(
        "PUT",
        &f.project_route(),
        json!({"limit_usd":100,"block_unpriced":true}),
        200,
    );
    let other = f
        .api
        .controller
        .board
        .create_card(&f.project, "Next", "Next", 0, &[])
        .unwrap();
    // One controller run at a time may use the shared checkout (review item:
    // two cards must not start in one tree and mix unpublished edits), so the
    // second card runs in its own worktree while the first request is open.
    let worker = AgentDefinition {
        name: "worker".into(),
        soul_md: String::new(),
        system_prompt: String::new(),
        model: String::new(),
        planner_model: None,
        editor_model: None,
        tool_allow: vec![],
        scope: AgentScope::Global,
    };
    f.api
        .controller
        .overrides
        .set(
            &harness::overrides::ExecutionOverride {
                card_id: other.id.clone(),
                model: None,
                provider: None,
                skills: vec![],
                tool_allow: None,
                credential_scope: None,
                worktree: true,
                auto_run: false,
                plan_mode: None,
                planner_model: None,
                editor_model: None,
                auto_max_attempts: 3,
                max_turns: None,
                unlimited_run_budget: Some(true),
                base_branch: None,
                revision: 0,
            },
            0,
            &worker,
        )
        .unwrap();
    std::thread::scope(|scope| {
        let first = scope.spawn(|| f.run());
        let mut request = server.recv_timeout(TEST_WAIT).unwrap().unwrap();
        std::io::copy(request.as_reader(), &mut std::io::sink()).unwrap();
        let spend = f.request("GET", &f.card_route(), Value::Null, 200);
        assert_eq!(
            spend["spend"],
            json!({"known_usd":0.0,"priced_calls":0,"unpriced_calls":1})
        );
        // A distinct controller connection sees the unfinished intent.
        let second = Controller::open_fixture(&f.dir, 2).unwrap();
        let outcome = run_card(&second, &other.id, &Default::default()).unwrap();
        assert_eq!(outcome.status, "spending_paused", "{outcome:?}");
        // Simulate a lost response: a failed request without usage stays unpriced.
        request
            .respond(tiny_http::Response::from_string("lost response").with_status_code(400))
            .unwrap();
        assert_ne!(first.join().unwrap(), "spending_paused");
    });
    let totals = f.request("GET", &f.project_route(), Value::Null, 200);
    assert_eq!(
        totals["spend"],
        json!({"known_usd":0.0,"priced_calls":0,"unpriced_calls":1})
    );
}

#[test]
fn provider_capability_intent_is_visible_before_dispatch_and_unknown_cost_pauses() {
    let mut f = Fixture::new();
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let inference = f.provider(vec![call(
        1,
        "search",
        "provider_web_search",
        json!({"query":"fixture question"}),
    )]);
    f.prices();
    let mut search = f
        .api
        .controller
        .providers
        .create_with_protocol(
            "Search fixture",
            ProviderKind::Local,
            "fixture-search",
            Some(&format!("http://{}", server.server_addr())),
            f.capability_auth(),
            ProviderProtocol::Gemini,
        )
        .unwrap();
    search.models.push("capability:web_search".into());
    f.api.controller.providers.upsert(&search).unwrap();
    f.api
        .controller
        .permissions
        .set("orchestrator", &PermissionSet::new(ToolPermission::Allow))
        .unwrap();
    f.request(
        "PUT",
        &f.project_route(),
        json!({"limit_usd":100,"block_unpriced":true}),
        200,
    );
    std::thread::scope(|scope| {
        let run = scope.spawn(|| f.run());
        let mut request = server
            .recv_timeout(TEST_WAIT)
            .unwrap()
            .expect("search dispatch");
        std::io::copy(request.as_reader(), &mut std::io::sink()).unwrap();
        let before = f.request("GET", &f.card_route(), Value::Null, 200);
        request
            .respond(tiny_http::Response::from_string(
                r#"{"candidates":[{"content":{"parts":[{"text":"Fixture answer"}]}}]}"#,
            ))
            .unwrap();
        assert_eq!(
            before["spend"],
            json!({"known_usd":1.0,"priced_calls":1,"unpriced_calls":1})
        );
        assert_eq!(run.join().unwrap(), "spending_paused");
    });
    assert_eq!(inference.load(Ordering::SeqCst), 1);
    let after = f.request("GET", &f.card_route(), Value::Null, 200);
    assert_eq!(
        after["spend"],
        json!({"known_usd":1.0,"priced_calls":1,"unpriced_calls":1})
    );
}

#[test]
fn image_generation_and_edit_price_one_unit_each_and_count_toward_limits() {
    let mut f = Fixture::new();
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let inference = f.provider(vec![
        call(
            1,
            "generate",
            "provider_image_generate",
            json!({"prompt":"image"}),
        ),
        // Some compatible providers reuse the same call ID in each reply.
        call(
            1,
            "generate",
            "provider_image_generate",
            json!({"prompt":"image"}),
        ),
        call(
            1,
            "edit",
            "provider_image_edit",
            json!({"prompt":"edit", "image_path":"fixture.png"}),
        ),
    ]);
    f.prices();
    std::fs::write(f._repo.root.join("fixture.png"), b"\x89PNG").unwrap();
    let mut image = f
        .api
        .controller
        .providers
        .create_with_protocol(
            "Image fixture",
            ProviderKind::Local,
            "fixture-image",
            Some(&format!("http://{}", server.server_addr())),
            f.capability_auth(),
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    for (operation, amount) in [("image_generate", 0.25), ("image_edit", 0.5)] {
        let model = format!("capability:{operation}");
        image.models.push(model.clone());
        f.request(
            "PUT",
            "/api/pricing/overrides",
            json!({
                "provider_id":image.id, "model_id":model, "input":0, "output":0, "per_call":amount
            }),
            200,
        );
    }
    f.api.controller.providers.upsert(&image).unwrap();
    f.api
        .controller
        .permissions
        .set("orchestrator", &PermissionSet::new(ToolPermission::Allow))
        .unwrap();
    f.request("PUT", &f.card_route(), json!({"limit_usd":4}), 200);
    std::thread::scope(|scope| {
        let run = scope.spawn(|| f.run());
        for path in [
            "/images/generations",
            "/images/generations",
            "/images/edits",
        ] {
            let mut request = server
                .recv_timeout(TEST_WAIT)
                .unwrap()
                .expect("image dispatch");
            assert_eq!(request.url(), path);
            std::io::copy(request.as_reader(), &mut std::io::sink()).unwrap();
            request
                .respond(tiny_http::Response::from_string(
                    r#"{"data":[{"b64_json":"iVBORw=="}]}"#,
                ))
                .unwrap();
        }
        assert_eq!(run.join().unwrap(), "spending_paused");
    });
    assert_eq!(inference.load(Ordering::SeqCst), 3);
    let after = f.request("GET", &f.card_route(), Value::Null, 200);
    assert_eq!(
        after["spend"],
        json!({"known_usd":4.0,"priced_calls":6,"unpriced_calls":0})
    );
    let stats = f.request(
        "GET",
        &format!("/api/stats?project={}&range=all", f.project),
        Value::Null,
        200,
    );
    assert_eq!(stats["totals"]["cost"]["total"], 4.0, "{stats}");
    assert_eq!(stats["totals"]["requests"], 6);
    assert_eq!(stats["by_model"].as_array().unwrap().len(), 1);
    let images = stats["by_capability"].as_array().unwrap();
    assert_eq!(images.len(), 2);
    assert!(
        images
            .iter()
            .any(|row| row["capability"] == "image_generate"
                && row["requests"] == 2
                && row["cost"] == 0.5),
        "{images:?}"
    );
}

#[test]
fn delegated_child_spend_rolls_up_and_child_limits_cannot_exceed_remaining() {
    let mut f = Fixture::new();
    let count = f.provider(vec![answer("child finished")]);
    f.prices();
    f.agent("builder");
    f.request("PUT", &f.card_route(), json!({"limit_usd":3}), 200);
    let children = f.request("POST", &format!("/api/cards/{}/children", f.card), json!({
        "children":[{"title":"Child","goal":"Inspect files","deliverable":"Summary","owner":"builder"}]
    }), 201);
    let child = children[0]["card_id"].as_str().unwrap();
    let path = format!("/api/cards/{child}/spending");
    f.request("PUT", &path, json!({"limit_usd":4}), 400);
    f.request("PUT", &path, json!({"limit_usd":3}), 200);
    let mut route = f.api.controller.routes.get(&f.card).unwrap().unwrap();
    route.key = child.into();
    f.api.controller.routes.upsert(&route).unwrap();
    let outcome = run_card(&f.api.controller, child, &Default::default()).unwrap();
    assert_eq!(outcome.status, "review", "{outcome:?}");
    assert_eq!(count.load(Ordering::SeqCst), 1);
    let parent = f.request("GET", &f.card_route(), Value::Null, 200);
    assert_eq!(parent["spend"]["known_usd"], 1.0);
    let child_view = f.request("GET", &path, Value::Null, 200);
    assert_eq!(child_view["parent_remaining_usd"], 2.0);
    f.request("PUT", &path, json!({"limit_usd":2.5}), 400);
}

#[test]
fn a_paused_delegated_child_resumes_its_unpublished_edits_after_restart() {
    let mut f = Fixture::new();
    f.provider(vec![
        call(
            1,
            "edit",
            "attributed_edit",
            json!({
                "path": "app.rs", "after": "changed by child\n"
            }),
        ),
        answer("Finished the original edit"),
    ]);
    f.prices();
    f.agent("builder");
    let children = f.request("POST", &format!("/api/cards/{}/children", f.card), json!({
        "children":[{"title":"Child","goal":"Edit app","deliverable":"Change","owner":"builder","files":["app.rs"]}]
    }), 201);
    let child = children[0]["card_id"].as_str().unwrap();
    let child_path = format!("/api/cards/{child}/spending");
    f.request("PUT", &child_path, json!({"limit_usd":1}), 200);
    let mut route = f.api.controller.routes.get(&f.card).unwrap().unwrap();
    route.key = child.into();
    f.api.controller.routes.upsert(&route).unwrap();
    let outcome = run_card(&f.api.controller, child, &Default::default()).unwrap();
    assert_eq!(outcome.status, "spending_paused", "{outcome:?}");
    let listed =
        String::from_utf8(f._repo.git(&["worktree", "list", "--porcelain"]).stdout).unwrap();
    let checkout = listed
        .lines()
        .find_map(|line| {
            line.strip_prefix("worktree ")
                .filter(|path| path.contains("/delegated-"))
        })
        .expect("retained detached worktree");
    assert_eq!(
        std::fs::read_to_string(std::path::Path::new(checkout).join("app.rs")).unwrap(),
        "changed by child\n"
    );
    f.api = Api::new(Arc::new(Controller::open_fixture(&f.dir, 1).unwrap()));
    assert_eq!(
        f.request("GET", &child_path, Value::Null, 200)["unsaved_child_edits"],
        false
    );
    let board = f.request(
        "GET",
        &format!("{}/cards", f.project_route()),
        Value::Null,
        200,
    );
    assert_eq!(board[child]["unsaved_child_edits"], false);
    assert_eq!(
        f.request("GET", &f.card_route(), Value::Null, 200)["paused_children_with_edits"],
        0
    );
    assert_eq!(
        f.request("GET", &f.project_route(), Value::Null, 200)["paused_children_with_edits"],
        0
    );
    assert_eq!(f.api.controller.budgets.usage(child).unwrap().calls, 1);
    f.request("POST", &format!("{child_path}/resume"), json!({}), 200);
    let outcome = run_card(&f.api.controller, child, &Default::default()).unwrap();
    assert_eq!(outcome.status, "review", "{outcome:?}");
    assert!(
        !std::path::Path::new(checkout).exists(),
        "checkout must close after its handoff"
    );
    assert_ne!(
        f._repo.read("app.rs"),
        "changed by child\n",
        "child changed the parent checkout"
    );
}

#[test]
fn subagent_spend_counts_against_the_parent_before_its_next_request() {
    let mut f = Fixture::new();
    let calls = f.provider(vec![
        call(
            1,
            "task-0",
            "task",
            json!({
                "agent":"reader", "description":"Review fixture", "prompt":"Read the fixture"
            }),
        ),
        answer("Child done"),
    ]);
    f.prices();
    f.agent("reader");
    f.request("PUT", &f.card_route(), json!({"limit_usd":2}), 200);
    assert_eq!(f.run(), "spending_paused");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let rows = f.request("GET", &f.card_route(), Value::Null, 200);
    assert_eq!(rows["spend"]["known_usd"], 2.0);
    let totals = f.request(
        "GET",
        &format!("/api/stats?project={}&range=all&kind=subagent", f.project),
        Value::Null,
        200,
    );
    assert_eq!(totals["totals"]["requests"], 1, "{totals}");
}

#[test]
fn daily_limit_ignores_previous_utc_days_and_raised_limit_releases_pause() {
    let mut f = Fixture::new();
    let calls = f.provider(vec![tool(1, "at-cap"), answer("after increase")]);
    f.prices();
    f.api
        .controller
        .usage
        .record_with_details(
            &harness::usage::UsageRecord {
                id: "prior-day".into(),
                session_id: "prior-session".into(),
                attempt_id: "prior-attempt".into(),
                agent: "worker".into(),
                model: "test-model".into(),
                sample: harness::usage::UsageSample {
                    input_tokens: 20,
                    ..Default::default()
                },
                recorded_at: chrono::Utc::now() - chrono::Duration::days(1),
            },
            &harness::usage::UsageDetails {
                project_id: Some(f.project.clone()),
                provider_id: Some(f.provider.clone()),
                model_id: Some("test-model".into()),
                ..Default::default()
            },
        )
        .unwrap();
    f.request("PUT", &f.project_route(), json!({"daily_limit_usd":1}), 200);
    assert_eq!(f.run(), "spending_paused");
    let spend = f.request("GET", &f.project_route(), Value::Null, 200);
    assert_eq!(spend["daily_spend"]["known_usd"], 1.0);
    assert_eq!(spend["spend"]["known_usd"], 21.0);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    f.request("PUT", &f.project_route(), json!({"daily_limit_usd":5}), 200);
    assert_ne!(f.run(), "spending_paused");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn spending_writes_require_operator_role() {
    let f = Fixture::new();
    let auth = &f.api.controller.auth;
    auth.set_password("owner", Role::Owner, "test-password")
        .unwrap();
    let tokens = [("viewer", Role::Viewer), ("operator", Role::Operator)].map(|(name, role)| {
        auth.set_password(name, role, "test-password").unwrap();
        auth.authenticate(name, "test-password")
            .unwrap()
            .unwrap()
            .token
    });
    auth.set_required(true).unwrap();
    for (method, route, allowed) in [
        ("PUT", f.project_route(), 200),
        ("PUT", f.card_route(), 200),
        ("POST", format!("{}/resume", f.card_route()), 400),
    ] {
        let req = |i: usize| {
            f.api
                .handle_with_auth(method, &route, r#"{"limit_usd":4}"#, Some(&tokens[i]))
        };
        assert_eq!(req(0).0, 403);
        assert_eq!(req(1).0, allowed);
    }
}

#[test]
fn project_limit_refuses_chat_before_recording_or_sending_the_turn() {
    let mut f = Fixture::new();
    let calls = f.provider(vec![answer("First answer")]);
    f.prices();
    let session = f
        .api
        .controller
        .sessions
        .create("orchestrator", &f.project, "Chat")
        .unwrap()
        .id;
    let payload = json!({"project_id":f.project,"session_id":session,"provider_id":f.provider,"input":"First turn"});
    f.request("POST", "/api/chat", payload.clone(), 200);
    let row = f.request(
        "GET",
        &format!("/api/sessions/{session}/spending"),
        Value::Null,
        200,
    );
    assert_eq!(row["spend"]["known_usd"], 1.0);
    f.request("PUT", &f.project_route(), json!({"limit_usd":1}), 200);
    let before = f.api.controller.sessions.transcript(&session).unwrap();
    let mut frames = String::new();
    let mut payload = payload;
    payload["input"] = json!("Turn that must not be sent");
    let error = f
        .api
        .stream_chat(&payload.to_string(), &mut |s| frames.push_str(s))
        .unwrap_err();
    assert!(
        error.contains("Project limit ($1.00000000 USD)")
            && error.contains("recorded spend is $1.00000000")
            && error.contains("An operator"),
        "{error}"
    );
    assert!(
        frames.starts_with("event: error\n") && !frames.contains("session_started"),
        "{frames}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        f.api
            .controller
            .sessions
            .transcript(&session)
            .unwrap()
            .len(),
        before.len()
    );
}
