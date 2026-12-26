use harness::auth::Role;
use harness::controller::Controller;
use harness::fixture::DisposableRepo;
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
use harness::server::Api;
use serde_json::{json, Value};
use std::sync::{mpsc, Arc, Condvar, Mutex};

/// The limit of a wait for something that must come.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

struct Fixture {
    api: Api,
    repo: DisposableRepo,
    card: String,
    project: String,
    capacity: usize,
    provider: String,
    calls: Arc<Mutex<Vec<Value>>>,
    arrivals: Mutex<mpsc::Receiver<String>>,
    hold: Arc<(Mutex<bool>, Condvar)>,
    run_plan: Arc<std::sync::atomic::AtomicBool>,
    blocked: Arc<std::sync::atomic::AtomicBool>,
}

impl Fixture {
    fn new() -> Self {
        Self::capacity(1)
    }

    fn capacity(capacity: usize) -> Self {
        let repo = DisposableRepo::new("m87");
        repo.write("choice.txt", "base\n");
        repo.git_ok(&["add", "choice.txt"]);
        repo.git_ok(&["commit", "-qm", "base"]);
        let controller = Controller::open_fixture(&Controller::scratch("m87"), capacity).unwrap();
        let project = controller.board.create_project("best-of").unwrap().id;
        harness::git_projects::locate(&controller.board, &project, repo.root.to_str().unwrap())
            .unwrap();
        let mut settings = controller.board.project_settings(&project).unwrap();
        settings.verification_command = Some("grep -Eq '^(base|first|second)$' choice.txt".into());
        controller
            .board
            .set_project_settings(&project, &settings)
            .unwrap();
        let card = controller
            .board
            .create_card(&project, "Compare edits", "", 1, &[])
            .unwrap()
            .id;
        controller.board.ready(&card).unwrap();
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let provider = controller
            .providers
            .create_with_protocol(
                "Mock",
                ProviderKind::Local,
                "first",
                Some(&format!("http://{}", server.server_addr())),
                AuthSource::None,
                ProviderProtocol::OpenAI,
            )
            .unwrap()
            .id;
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        let root = repo.root.clone();
        let hold = Arc::new((Mutex::new(false), Condvar::new()));
        let run_plan = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let planning = run_plan.clone();
        let release = hold.clone();
        let blocked = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let waits = blocked.clone();
        let (send, arrivals) = mpsc::channel();
        std::thread::spawn(move || {
            while let Ok(Some(mut req)) = server.recv_timeout(TEST_WAIT) {
                let input: Value = serde_json::from_reader(req.as_reader()).unwrap();
                let model = input["model"].as_str().unwrap();
                let tool_turn = !input["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|m| m["role"] == "tool");
                let git = DisposableRepo::wrap(root.clone());
                let worktrees =
                    String::from_utf8(git.git(&["worktree", "list", "--porcelain"]).stdout)
                        .unwrap();
                seen.lock()
                    .unwrap()
                    .push(json!({"input":input, "worktrees":worktrees}));
                let reply = if planning.load(std::sync::atomic::Ordering::SeqCst) {
                    json!({"content":json!({"steps":["Apply the approved m87 change"],"files":["choice.txt"],"checks":["Verify choice"]}).to_string()})
                } else if waits.load(std::sync::atomic::Ordering::SeqCst) {
                    json!({"content":"BLOCKED: give the worker the signing key"})
                } else if tool_turn {
                    json!({"tool_calls":[{"id":"edit","type":"function","function":{
                        "name":"attributed_edit","arguments":json!({
                            "path":"choice.txt", "old_string":"base", "new_string":model
                        }).to_string()
                    }}]})
                } else {
                    json!({"content":"Changed the choice."})
                };
                let _ = send.send(model.into());
                let release = release.clone();
                std::thread::spawn(move || {
                    let (lock, changed) = &*release;
                    let _ = changed
                        .wait_timeout_while(lock.lock().unwrap(), TEST_WAIT, |hold| *hold)
                        .unwrap();
                    let _ = req.respond(tiny_http::Response::from_string(
                        json!({
                            "choices":[{"message":reply}],
                            "usage":{"prompt_tokens":1,"completion_tokens":1}
                        })
                        .to_string(),
                    ));
                });
            }
        });
        Self {
            api: Api::new(Arc::new(controller)),
            repo,
            card,
            project,
            capacity,
            provider,
            calls,
            arrivals: Mutex::new(arrivals),
            hold,
            run_plan,
            blocked,
        }
    }

    fn request(&self, method: &str, suffix: &str, body: Value, expected: u16) -> Value {
        self.auth_request(method, suffix, body, None, expected)
    }

    fn auth_request(
        &self,
        method: &str,
        suffix: &str,
        body: Value,
        token: Option<&str>,
        expected: u16,
    ) -> Value {
        let path = format!("/api/cards/{}/{suffix}", self.card);
        let (status, text) = self
            .api
            .handle_with_auth(method, &path, &body.to_string(), token);
        assert_eq!(status, expected, "{method} {path}: {text}");
        serde_json::from_str(&text).unwrap()
    }

    fn input(&self) -> Value {
        json!({"request_id":"906a1c73-b696-4014-a105-b8c7b2f44a0e",
            "attempts":[{}, {"route":"second-route"}]})
    }

    fn configure_route(&self) {
        use harness::model_routing::{ModelRoute, ModelTarget};
        self.api
            .controller
            .routes
            .upsert(&ModelRoute {
                key: "second-route".into(),
                project_id: None,
                primary: ModelTarget {
                    provider_id: self.provider.clone(),
                    model: "second".into(),
                },
                fallbacks: vec![],
            })
            .unwrap();
    }

    fn pump(&self) {
        for _ in 0..4 {
            self.api.controller.drain_provider_queues().unwrap();
        }
    }

    fn restart(&mut self) {
        self.api = Api::new(Arc::new(
            Controller::open_fixture(&self.api.controller.dir, self.capacity).unwrap(),
        ));
    }

    fn hold_requests(&self, hold: bool) {
        let (value, changed) = &*self.hold;
        *value.lock().unwrap() = hold;
        changed.notify_all();
    }

    fn arrival(&self) -> String {
        self.arrivals
            .lock()
            .unwrap()
            .recv_timeout(TEST_WAIT)
            .unwrap()
    }
}

#[test]
fn siblings_share_a_base_and_only_the_confirmed_candidate_enters_review() {
    let mut f = Fixture::new();
    f.configure_route();
    let input = f.input();
    let base = f.repo.head();
    let started = f.request("POST", "best-of", input.clone(), 202);
    let first = started["attempts"][0]["id"].clone();
    let second = started["attempts"][1]["id"].clone();
    assert_ne!(first, second);
    f.request("POST", "best-of", input.clone(), 202);
    f.repo
        .write("unrelated.txt", "Moved HEAD after the request.\n");
    f.repo.git_ok(&["add", "unrelated.txt"]);
    f.repo.git_ok(&["commit", "-qm", "move checkout HEAD"]);
    assert_ne!(f.repo.head(), base);
    f.restart();
    f.pump();
    let group = f.request("GET", "best-of", Value::Null, 200);
    assert_eq!(group["state"], "awaiting_pick");
    for (i, model) in ["first", "second"].into_iter().enumerate() {
        let attempt = &group["attempts"][i];
        assert_eq!(attempt["status"], "verified", "{attempt}");
        assert_eq!(attempt["checks"]["regression"], "passed", "{attempt}");
        assert_eq!(attempt["checks"]["base_revision"], base);
        assert_eq!(attempt["model"], model);
        assert!(attempt["patch"]
            .as_str()
            .unwrap()
            .contains(&format!("+{model}")));
        assert!(attempt["duration_ms"].is_number());
    }
    {
        let calls = f.calls.lock().unwrap();
        assert_eq!(calls.len(), 4);
        for (call, id) in [(&calls[0], &first), (&calls[2], &second)] {
            assert!(call["worktrees"]
                .as_str()
                .unwrap()
                .contains(id.as_str().unwrap()));
        }
    }
    assert_eq!(
        std::fs::read_to_string(f.repo.root.join("choice.txt")).unwrap(),
        "base\n"
    );
    assert_eq!(
        String::from_utf8(f.repo.git(&["worktree", "list"]).stdout)
            .unwrap()
            .lines()
            .count(),
        1
    );
    f.request("POST", "review/approve", json!({"attempt_id":second}), 409);
    f.request(
        "POST",
        "best-of/pick",
        json!({"attempt_id":first,"confirmation":"invalid"}),
        409,
    );
    f.repo
        .git_ok(&["remote", "add", "origin", "https://github.com/test/m87.git"]);
    assert_eq!(
        f.api
            .handle(
                "PATCH",
                &format!("/api/projects/{}/settings", f.project),
                r#"{"publish_policy":"draft_pr"}"#
            )
            .0,
        200
    );
    let auth = &f.api.controller.auth;
    let password = "m87-test-password-123";
    auth.set_password("operator", Role::Operator, password)
        .unwrap();
    auth.set_password("owner", Role::Owner, password).unwrap();
    auth.set_password("viewer", Role::Viewer, password).unwrap();
    let operator = auth
        .authenticate("operator", password)
        .unwrap()
        .unwrap()
        .token;
    let viewer = auth
        .authenticate("viewer", password)
        .unwrap()
        .unwrap()
        .token;
    auth.set_required(true).unwrap();
    let pick = json!({"attempt_id":first});
    f.auth_request("POST", "best-of/pick", pick.clone(), Some(&viewer), 403);
    let preview = f.auth_request("POST", "best-of/pick", pick, Some(&operator), 200);
    let confirm = json!({"attempt_id":first,"confirmation":preview["confirmation"]});
    f.restart();
    f.auth_request("POST", "best-of/pick", confirm.clone(), Some(&viewer), 403);
    let group = f.auth_request("POST", "best-of/pick", confirm, Some(&operator), 200);
    assert_eq!(group["attempts"][0]["status"], "selected");
    assert_eq!(group["attempts"][1]["status"], "archived");
    let review = f.auth_request("GET", "review/comments", Value::Null, Some(&viewer), 200);
    assert_eq!(review["attempt_id"], first);
    f.auth_request(
        "POST",
        "review/approve",
        json!({"attempt_id":second}),
        Some(&operator),
        409,
    );
    f.auth_request(
        "POST",
        "review/approve",
        json!({"attempt_id":first}),
        Some(&operator),
        200,
    );
    let publish = f.auth_request("GET", "publish", Value::Null, Some(&viewer), 200);
    assert_eq!(publish["attempt_id"], first);
    assert_eq!(publish["state"], "requested");
    assert_eq!(
        publish["candidate_revision"],
        group["attempts"][0]["checks"]["candidate_revision"]
    );
    f.auth_request("POST", "best-of", input, Some(&operator), 202);
    f.restart();
    f.pump();
    assert_eq!(f.calls.lock().unwrap().len(), 4);
    assert_eq!(f.api.controller.board.attempts(&f.card).unwrap().len(), 2);
}

#[test]
fn project_and_provider_capacity_limit_simultaneous_siblings() {
    for (capacity, provider_limit, running) in [(1, 2, 1), (2, 2, 2), (2, 1, 1)] {
        let f = Fixture::capacity(capacity);
        let c = &f.api.controller;
        let mut provider = c.providers.get(&f.provider).unwrap().unwrap();
        provider.models.push("second".into());
        c.providers.upsert(&provider).unwrap();
        c.agents
            .upsert(&harness::agents::AgentDefinition {
                name: "second-agent".into(),
                soul_md: String::new(),
                system_prompt: "Use the M87 second agent profile.".into(),
                model: String::new(),
                planner_model: None,
                editor_model: None,
                tool_allow: vec![],
                scope: harness::agents::AgentScope::Project(f.project.clone()),
            })
            .unwrap();
        f.api
            .controller
            .gate
            .set_limit(&f.provider, Some(provider_limit))
            .unwrap();
        f.hold_requests(true);
        let mut input = f.input();
        input["attempts"][1] =
            json!({"agent":"second-agent","model":{"provider_id":f.provider,"model":"second"}});
        f.request("POST", "best-of", input, 202);
        std::thread::scope(|threads| {
            let first_drain = threads.spawn(|| f.api.controller.drain_provider_queues().unwrap());
            let mut models = (0..running).map(|_| f.arrival()).collect::<Vec<_>>();
            models.sort();
            assert_eq!(
                models,
                if running == 2 {
                    vec!["first", "second"]
                } else {
                    vec!["first"]
                }
            );
            let group = f.request("GET", "best-of", Value::Null, 200);
            let rows = group["attempts"].as_array().unwrap();
            assert_eq!(
                rows.iter().filter(|a| a["status"] == "running").count(),
                running
            );
            assert_eq!(
                rows.iter().filter(|a| a["status"] == "queued").count(),
                2 - running
            );
            f.hold_requests(false);
            first_drain.join().unwrap();
        });
        f.pump();
        assert_eq!(
            f.request("GET", "best-of", Value::Null, 200)["state"],
            "awaiting_pick"
        );
        assert_eq!(f.calls.lock().unwrap().len(), 4);
        assert!(f
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|call| call["input"]["model"] == "second"
                && call["input"]["messages"]
                    .to_string()
                    .contains("Use the M87 second agent profile.")));
    }
}

#[test]
fn a_crashed_worker_is_unknown_and_is_not_started_again() {
    let mut f = Fixture::new();
    f.configure_route();
    f.hold_requests(true);
    let started = f.request("POST", "best-of", f.input(), 202);
    let dir = f.api.controller.dir.clone();
    // SurrealDB permits one controller process. The mock provider and the
    // repository fixture do not need the setup controller to remain open.
    let setup_api = dir.join("sessions.db").is_file().then_some(f.api);
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child_drain", "--ignored"])
        .env("ENTROPY_M87_CHILD_DIR", &dir)
        .spawn()
        .unwrap();
    assert_eq!(
        f.arrivals.lock().unwrap().recv_timeout(TEST_WAIT).unwrap(),
        "first"
    );
    child.kill().unwrap();
    child.wait().unwrap();
    let (hold, changed) = &*f.hold;
    *hold.lock().unwrap() = false;
    changed.notify_all();
    // Only a controller that is alone on the state recovers.
    drop(setup_api);
    f.api = Api::new(Arc::new(
        Controller::open_fixture(&dir, f.capacity).unwrap(),
    ));
    let state = f.request("GET", "best-of", Value::Null, 200);
    assert_eq!(state["attempts"][0]["status"], "unknown");
    assert_eq!(state["attempts"][1]["status"], "queued");
    assert_eq!(
        f.repo
            .git(&["worktree", "list"])
            .stdout
            .iter()
            .filter(|b| **b == b'\n')
            .count(),
        1
    );
    f.pump();
    let state = f.request("GET", "best-of", Value::Null, 200);
    assert_eq!(state["attempts"][0]["id"], started["attempts"][0]["id"]);
    assert_eq!(state["attempts"][0]["status"], "unknown");
    assert_eq!(state["attempts"][1]["status"], "verified");
    assert_eq!(f.calls.lock().unwrap().len(), 3);
}

#[test]
#[ignore = "subprocess helper; the crash test stops it at the model request"]
fn child_drain() {
    let dir = std::path::PathBuf::from(std::env::var_os("ENTROPY_M87_CHILD_DIR").unwrap());
    Controller::open_fixture(&dir, 1)
        .unwrap()
        .drain_provider_queues()
        .unwrap();
}

#[test]
fn attempts_roll_up_spend_pause_at_limit_and_feed_the_approved_plan() {
    use harness::pricing::{PriceOverride, Rates};
    let f = Fixture::new();
    f.configure_route();
    let c = &f.api.controller;
    let mut settings = c.board.project_settings(&f.project).unwrap();
    settings.plan_mode = true;
    c.board.set_project_settings(&f.project, &settings).unwrap();
    f.request("POST", "best-of", f.input(), 409);
    f.run_plan.store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(
        f.request("POST", "auto-run", json!({}), 200)["status"],
        "plan_ready"
    );
    f.run_plan.store(false, std::sync::atomic::Ordering::SeqCst);
    f.request(
        "POST",
        "plan/approve",
        json!({"revision":1,"run":false}),
        200,
    );
    for model in ["first", "second"] {
        c.pricing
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
    // The planning call and the editing call share the $2 cap. The edited
    // checkout is retained until a limit change releases the queued sibling.
    f.request("PUT", "spending", json!({"limit_usd":2}), 200);
    f.request("POST", "best-of", f.input(), 202);
    f.pump();
    let state = f.request("GET", "best-of", Value::Null, 200);
    assert_eq!(state["attempts"][0]["status"], "spending_paused", "{state}");
    assert_eq!(state["attempts"][0]["spend"]["known_usd"], 1.0);
    assert_eq!(state["attempts"][1]["status"], "queued");
    assert!(state["pause_reason"].is_string());
    let spend = f.request("GET", "spending", Value::Null, 200);
    assert_eq!(spend["spend"]["known_usd"], 2.0);
    assert_eq!(spend["paused_attempts_with_edits"], 1);
    assert_eq!(spend["paused_children_with_edits"], 0);
    assert_eq!(spend["unsaved_child_edits"], false);
    let worktrees = || String::from_utf8(f.repo.git(&["worktree", "list"]).stdout).unwrap();
    assert!(worktrees().contains(state["attempts"][0]["id"].as_str().unwrap()));
    assert_eq!(f.calls.lock().unwrap().len(), 2);
    f.request("PUT", "spending", json!({"limit_usd":6}), 200);
    f.pump();
    let state = f.request("GET", "best-of", Value::Null, 200);
    assert_eq!(state["state"], "awaiting_pick");
    assert_eq!(state["attempts"][1]["status"], "verified");
    assert_eq!(worktrees().lines().count(), 1);
    assert_eq!(f.calls.lock().unwrap().len(), 4);
    let calls = f.calls.lock().unwrap();
    assert!(calls[1]["input"]["messages"]
        .to_string()
        .contains("Apply the approved m87 change"));
    assert!(calls[2]["input"]["messages"]
        .to_string()
        .contains("Apply the approved m87 change"));
}

#[test]
fn an_attempt_that_waits_or_has_no_check_is_never_verified() {
    for (waits, expected) in [(true, "signing key"), (false, "Not verified")] {
        let f = Fixture::new();
        f.configure_route();
        f.blocked.store(waits, std::sync::atomic::Ordering::SeqCst);
        if !waits {
            let mut settings = f.api.controller.board.project_settings(&f.project).unwrap();
            settings.verification_command = None;
            f.api
                .controller
                .board
                .set_project_settings(&f.project, &settings)
                .unwrap();
        }
        f.request("POST", "best-of", f.input(), 202);
        f.pump();
        let group = f.request("GET", "best-of", Value::Null, 200);
        for attempt in group["attempts"].as_array().unwrap() {
            assert_eq!(attempt["status"], "failed", "{attempt}");
            assert!(
                attempt["error"].as_str().unwrap().contains(expected),
                "{attempt}"
            );
        }
    }
}
