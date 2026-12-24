//! Project run budget: model turns, minutes and cost for card runs.

use harness::card_run::run_card;
use harness::controller::Controller;
use harness::fixture::DisposableRepo;
use harness::model_routing::{ModelRoute, ModelTarget};
use harness::pricing::{PriceOverride, Rates};
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
use harness::server::Api;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// The limit of a wait for something that must come.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

struct Fixture {
    _repo: DisposableRepo,
    api: Api,
    project: String,
    card: String,
    provider: String,
}

impl Fixture {
    fn new() -> Self {
        Self::with_task("Explore", "Read the project.")
    }

    fn with_task(title: &str, body: &str) -> Self {
        let dir = Controller::scratch("run-budget");
        std::fs::create_dir_all(&dir).unwrap();
        let controller = Controller::open_fixture(&dir, 1).unwrap();
        let repo = DisposableRepo::new("run-budget");
        let project = controller.board.create_project("run budget").unwrap().id;
        harness::git_projects::locate(&controller.board, &project, repo.root.to_str().unwrap())
            .unwrap();
        let card = controller
            .board
            .create_card(&project, title, body, 1, &[])
            .unwrap()
            .id;
        Self {
            _repo: repo,
            api: Api::new(Arc::new(controller)),
            project,
            card,
            provider: String::new(),
        }
    }

    /// A provider that answers with the given replies, then plain text.
    fn provider(&mut self, replies: Vec<Value>) -> Arc<AtomicUsize> {
        self.provider_with_status(replies.into_iter().map(|reply| (200, reply)).collect())
    }

    fn provider_with_status(&mut self, replies: Vec<(u16, Value)>) -> Arc<AtomicUsize> {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let mut provider = self
            .api
            .controller
            .providers
            .create_with_protocol(
                "Budget fixture",
                ProviderKind::Local,
                "test-model",
                Some(&format!("http://{}", server.server_addr())),
                AuthSource::None,
                ProviderProtocol::OpenAI,
            )
            .unwrap();
        // These fixtures exercise the retry path, so the budget is stated
        // explicitly; an unset policy means one attempt.
        provider.max_retries = Some(4);
        self.api.controller.providers.upsert(&provider).unwrap();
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
                let (status, reply) = replies.next().unwrap_or((200, answer("Finished")));
                let _ = request.respond(
                    tiny_http::Response::from_string(reply.to_string())
                        .with_status_code(tiny_http::StatusCode(status)),
                );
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

    fn settings(&self, method: &str, body: Value, expected: u16) -> Value {
        let (status, text) = self.api.handle(
            method,
            &format!("/api/projects/{}/settings", self.project),
            &body.to_string(),
        );
        assert_eq!(status, expected, "{method} settings: {text}");
        serde_json::from_str(&text).unwrap_or(Value::Null)
    }

    fn block_reason(&self) -> String {
        self.api
            .controller
            .board
            .blocks(&self.card)
            .unwrap()
            .last()
            .map(|block| block.reason.clone())
            .unwrap_or_default()
    }

    fn execution(&self, method: &str, body: Value, expected: u16) -> Value {
        let (status, text) = self.api.handle(
            method,
            &format!("/api/cards/{}/execution", self.card),
            &body.to_string(),
        );
        assert_eq!(status, expected, "{text}");
        serde_json::from_str(&text).unwrap()
    }
}

fn tool(prompt_tokens: u64, id: &str) -> Value {
    json!({
        "choices":[{"message":{"tool_calls":[{"id":id,"type":"function",
            "function":{"name":"glob","arguments":json!({"pattern":"*"}).to_string()}}]}}],
        "usage":{"prompt_tokens":prompt_tokens,"completion_tokens":1}
    })
}

fn answer(text: &str) -> Value {
    json!({"choices":[{"message":{"content":text}}],
        "usage":{"prompt_tokens":1,"completion_tokens":1}})
}

fn file_call(name: &str, args: Value) -> Value {
    let mut reply = tool(1, name);
    reply["choices"][0]["message"]["tool_calls"][0]["function"] =
        json!({"name":name,"arguments":args.to_string()});
    reply
}

#[test]
fn build_logs_keep_all_three_passes_and_scope_full_output_to_the_card() {
    let mut f = Fixture::new();
    let mut settings = f.api.controller.board.project_settings(&f.project).unwrap();
    settings.verification_command = Some("echo FIRST; echo 'password=private-fixture-value'; i=0; while [ $i -lt 550 ]; do echo 'build progress'; i=$((i+1)); done; echo LAST >&2; exit 1".into());
    f.api
        .controller
        .board
        .set_project_settings(&f.project, &settings)
        .unwrap();
    f.provider(vec![answer("Done")]);
    let out = run_card(&f.api.controller, &f.card, &Default::default()).unwrap();
    assert_eq!(out.checks["regression"], "failed");
    let path = format!("/api/cards/{}/build-logs", f.card);
    let (status, body) = f.api.handle("GET", &path, "");
    assert_eq!(status, 200, "{body}");
    let logs: Vec<Value> = serde_json::from_str(&body).unwrap();
    assert_eq!(logs.len(), 3);
    let other = f
        .api
        .controller
        .board
        .create_card(&f.project, "Other", "", 1, &[])
        .unwrap();
    for phase in ["base", "candidate", "shared_tree"] {
        let log = logs.iter().find(|v| v["phase"] == phase).unwrap();
        assert_eq!(log["truncated"], true);
        assert_eq!(log["status"], "failed");
        assert!(log["preview"].as_str().unwrap().contains("LAST"));
        assert!(!body.contains("FIRST"));
        let query = format!(
            "?attempt={}&phase={phase}",
            log["attempt_id"].as_str().unwrap()
        );
        let (status, body) = f.api.handle("GET", &format!("{path}{query}"), "");
        assert_eq!(status, 200);
        let full: Value = serde_json::from_str(&body).unwrap();
        let text = full["output"].as_str().unwrap();
        assert!(text.contains("FIRST") && text.contains("LAST"));
        assert_eq!(text.matches("build progress").count(), 550);
        assert!(!text.contains("private-fixture-value"));
        assert_eq!(
            f.api
                .handle(
                    "GET",
                    &format!("/api/cards/{}/build-logs{query}", other.id),
                    ""
                )
                .0,
            404
        );
    }
}

#[test]
fn implementation_can_correct_a_missing_snippet_and_create_a_verified_file() {
    let mut f = Fixture::with_task("Implement a new module", "Create long_command.rs.");
    let mut settings = f.api.controller.board.project_settings(&f.project).unwrap();
    settings.verification_command = Some("grep -q 'fn active' long_command.rs".into());
    f.api
        .controller
        .board
        .set_project_settings(&f.project, &settings)
        .unwrap();
    let calls = f.provider(vec![
        file_call(
            "attributed_edit",
            json!({"path":"long_command.rs","old_string":"missing","new_string":"fn active() {}"}),
        ),
        file_call(
            "attributed_edit",
            json!({"path":"long_command.rs","after":"fn active() {}\n"}),
        ),
        answer("Created the module."),
    ]);
    let out = run_card(&f.api.controller, &f.card, &Default::default()).unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 3, "{out:?}");
    assert_eq!(out.checks["base"], "failed", "{out:?}");
    assert_eq!(out.checks["regression"], "passed", "{out:?}");
}

#[test]
fn implementation_corrects_prose_and_applies_the_edit_in_the_same_attempt() {
    let mut f = Fixture::with_task("Fix the addition in app.rs", "Replace a + b with b + a.");
    let mut settings = f.api.controller.board.project_settings(&f.project).unwrap();
    settings.verification_command = Some("grep -q 'b + a' app.rs".into());
    f.api
        .controller
        .board
        .set_project_settings(&f.project, &settings)
        .unwrap();
    let calls = f.provider(vec![
        answer("Here is the change to apply: b + a."),
        file_call(
            "attributed_edit",
            json!({"path":"app.rs","old_string":"a + b","new_string":"b + a"}),
        ),
        answer("Applied the change."),
    ]);
    let out = run_card(&f.api.controller, &f.card, &Default::default()).unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 3, "{out:?}");
    assert_eq!(f.api.controller.board.attempts(&f.card).unwrap().len(), 1);
    assert_eq!(out.steps, 1, "{out:?}");
    assert_eq!(out.checks["regression"], "passed", "{out:?}");
}

#[test]
fn implementation_requires_a_real_read_for_no_change_review() {
    let mut f = Fixture::with_task("Implement addition in app.rs", "Add the two operands.");
    let claim = "NO_CHANGE: app.rs:1 - The add function already returns a + b.";
    let calls = f.provider(vec![
        answer(claim),
        file_call("read", json!({"path":"app.rs"})),
        answer(claim),
    ]);
    let out = run_card(&f.api.controller, &f.card, &Default::default()).unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 3, "{out:?}");
    assert_eq!(out.status, "review", "{out:?}");
    assert_eq!(out.checks["regression"], "not_run");
    assert!(f
        .api
        .controller
        .board
        .events(&f.card)
        .unwrap()
        .iter()
        .any(|e| e.kind == "card.commented" && e.detail.contains("app.rs:1")));
}

#[test]
fn implementation_inaction_is_not_a_test_failure() {
    let mut f = Fixture::with_task("Implement addition in app.rs", "Add the two operands.");
    let calls = f.provider(vec![
        answer("I suggest changing the code."),
        answer("NO_CHANGE: app.rs:1 - Already implemented here."),
    ]);
    let out = run_card(&f.api.controller, &f.card, &Default::default()).unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2, "{out:?}");
    assert!(f.block_reason().contains("no attributed edits"), "{out:?}");
    assert_eq!(out.checks["regression"], "not_run");
    f.api.controller.board.unblock_card(&f.card).unwrap();
    let repeated = run_card(&f.api.controller, &f.card, &Default::default()).unwrap();
    assert_eq!(repeated.card_state, harness::board::CardStatus::Blocked);
    assert_eq!(calls.load(Ordering::SeqCst), 4);
}

#[test]
fn research_with_a_fix_title_does_not_require_edits() {
    let mut f = Fixture::with_task("Fix the parser", "Research only. Do not edit files.");
    let calls = f.provider(vec![answer("The parser trims input.")]);
    let out = run_card(&f.api.controller, &f.card, &Default::default()).unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1, "{out:?}");
}

#[test]
fn implementation_without_an_editor_blocks_before_inference() {
    use harness::tool_permissions::{PermissionSet, ToolPermission};
    let mut f = Fixture::with_task("Implement addition in app.rs", "Add the two operands.");
    let calls = f.provider(vec![]);
    f.api
        .controller
        .permissions
        .set(
            "worker",
            &PermissionSet {
                default: ToolPermission::Deny,
                rules: vec![],
                order: None,
            },
        )
        .unwrap();
    let out = run_card(&f.api.controller, &f.card, &Default::default()).unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 0, "{out:?}");
    assert!(
        f.block_reason().contains("no permitted editing tool"),
        "{out:?}"
    );
    assert_eq!(
        f.api
            .controller
            .board
            .blocks(&f.card)
            .unwrap()
            .last()
            .unwrap()
            .kind,
        harness::board::BlockKind::Capability
    );
}

fn tools(count: usize, prompt_tokens: u64) -> Vec<Value> {
    (0..count)
        .map(|n| tool(prompt_tokens, &format!("call-{n}")))
        .collect()
}

#[test]
fn run_budget_settings_have_defaults_ranges_and_zero_means_unset() {
    let f = Fixture::new();
    let current = f.settings("GET", Value::Null, 200);
    assert_eq!(current.get("unlimited_run_budget"), Some(&json!(false)));
    assert_eq!(current["max_turns"], 200, "{current}");
    assert_eq!(current["max_minutes"], Value::Null);
    assert_eq!(current["max_cost_usd"], Value::Null);

    let saved = f.settings(
        "PATCH",
        json!({"max_turns": 40, "max_minutes": 45, "max_cost_usd": 5.5}),
        200,
    );
    assert_eq!(saved["max_turns"], 40);
    assert_eq!(saved["max_minutes"], 45);
    assert_eq!(saved["max_cost_usd"], 5.5);
    assert_eq!(f.settings("GET", Value::Null, 200)["max_minutes"], 45);

    // 0 and null both mean "not used" for the optional limits.
    let cleared = f.settings(
        "PATCH",
        json!({"max_minutes": 0, "max_cost_usd": null}),
        200,
    );
    assert_eq!(cleared["max_minutes"], Value::Null);
    assert_eq!(cleared["max_cost_usd"], Value::Null);
    assert_eq!(cleared["max_turns"], 40, "other limits are kept");

    for bad in [
        json!({"max_turns": 0}),
        json!({"max_turns": 10001}),
        json!({"max_turns": -1}),
        json!({"max_minutes": 10081}),
        json!({"max_minutes": -5}),
        json!({"max_cost_usd": -0.5}),
        json!({"max_cost_usd": 1000001}),
    ] {
        f.settings("PATCH", bad, 400);
    }
    assert_eq!(f.settings("GET", Value::Null, 200)["max_turns"], 40);

    f.settings("PATCH", json!({"unlimited_run_budget":true}), 200);
    // A full replacement that omits the budget keeps the saved budget.
    f.settings("PUT", json!({"plan_mode": false}), 200);
    assert_eq!(f.settings("GET", Value::Null, 200)["max_turns"], 40);
    let dir = f.api.controller.dir.clone();
    let project = f.project.clone();
    drop(f);
    let reopened = Controller::open_fixture(&dir, 1).unwrap();
    let settings = reopened.board.project_settings(&project).unwrap();
    assert!(settings.unlimited_run_budget);
    assert_eq!(settings.max_turns, 40);
}

#[test]
fn execution_budget_round_trips_without_replacing_other_settings() {
    let f = Fixture::new();
    let initial = f.execution("GET", Value::Null, 200);
    assert_eq!(initial.get("unlimited_run_budget"), Some(&Value::Null));
    let row = f.execution(
        "PUT",
        json!({"revision":0,"max_turns":7,"worktree":true,"auto_max_attempts":2}),
        200,
    );
    let unlimited = f.execution(
        "PUT",
        json!({"revision":1,"unlimited_run_budget":true}),
        200,
    );
    let mut expected = row;
    expected["revision"] = json!(2);
    expected["unlimited_run_budget"] = json!(true);
    assert_eq!(unlimited, expected);
    assert_eq!(f.execution("GET", Value::Null, 200), expected);
    f.execution(
        "PUT",
        json!({"revision":1,"unlimited_run_budget":false}),
        400,
    );
    f.execution(
        "PUT",
        json!({"revision":2,"unlimited_run_budget":"false"}),
        400,
    );
    let preserved = f.execution("PUT", json!({"revision":2,"max_turns":8}), 200);
    assert_eq!(preserved["unlimited_run_budget"], true);
    let inherited = f.execution(
        "PUT",
        json!({"revision":3,"unlimited_run_budget":null}),
        200,
    );
    assert_eq!(inherited.get("unlimited_run_budget"), Some(&Value::Null));
    assert_eq!(inherited["max_turns"], 8);
}

#[test]
fn card_run_chooses_unlimited_or_saved_limits() {
    for (project, card, limited) in [
        (true, None, false),
        (false, Some(true), false),
        (true, Some(false), true),
    ] {
        let mut f = Fixture::new();
        let calls = f.provider(tools(3, 2));
        f.prices();
        let settings = f.settings(
            "PATCH",
            json!({"unlimited_run_budget":project,"max_turns":2,"max_minutes":1,"max_cost_usd":1}),
            200,
        );
        assert_eq!(settings["unlimited_run_budget"], project);
        assert_eq!(f.settings("GET", Value::Null, 200), settings);
        if let Some(mode) = card {
            f.execution(
                "PUT",
                json!({"unlimited_run_budget":mode,"max_turns":1}),
                200,
            );
        }
        let out = run_card(&f.api.controller, &f.card, &Default::default()).unwrap();
        if limited {
            assert!(out.error.unwrap().contains("1 model turns (card limit)"));
            assert_eq!(calls.load(Ordering::SeqCst), 1);
        } else {
            assert_ne!(out.status, "failed", "{out:?}");
            assert_eq!(calls.load(Ordering::SeqCst), 4);
        }
    }
}

#[test]
fn a_card_run_may_use_more_than_the_old_fixed_twenty_five_turns() {
    let mut f = Fixture::new();
    // Exercise the turn budget, not the guard against identical inspections.
    let replies = (0..30)
        .map(|n| {
            let path = format!("chapter-{n}.txt");
            f._repo.write(&path, &format!("Chapter {n}"));
            file_call("read", json!({"path":path}))
        })
        .collect();
    let calls = f.provider(replies);
    let out = run_card(&f.api.controller, &f.card, &Default::default()).unwrap();
    assert_ne!(out.status, "failed", "{out:?}");
    assert_eq!(calls.load(Ordering::SeqCst), 31, "{out:?}");
}

#[test]
fn a_cutoff_continues_on_the_same_card_budget() {
    let mut f = Fixture::new();
    let mut partial = answer("Step 3 (");
    partial["choices"][0]["finish_reason"] = json!("length");
    let calls = f.provider(vec![partial, tool(1, "continued")]);
    f.settings("PATCH", json!({"max_turns": 2}), 200);
    let out = run_card(&f.api.controller, &f.card, &Default::default()).unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2, "{out:?}");
    assert!(
        f.block_reason().contains("stopped after 2 model turns"),
        "{out:?}"
    );
}

#[test]
fn the_turn_limit_ends_the_run_and_the_block_reason_names_it() {
    let mut f = Fixture::new();
    let calls = f.provider(tools(10, 1));
    f.settings("PATCH", json!({"max_turns": 3}), 200);
    let out = run_card(&f.api.controller, &f.card, &Default::default()).unwrap();
    assert_eq!(out.status, "failed", "{out:?}");
    let error = out.error.clone().unwrap();
    assert!(
        error.contains("stopped after 3 model turns (project limit)"),
        "{error}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert!(
        f.block_reason()
            .contains("stopped after 3 model turns (project limit)"),
        "{}",
        f.block_reason()
    );
}

#[test]
fn the_cost_limit_ends_the_run_with_the_limit_in_the_message() {
    let mut f = Fixture::new();
    // Each request is priced at $2.
    let calls = f.provider(tools(10, 2));
    f.prices();
    f.settings("PATCH", json!({"max_cost_usd": 5}), 200);
    let out = run_card(&f.api.controller, &f.card, &Default::default()).unwrap();
    assert_eq!(out.status, "failed", "{out:?}");
    let error = out.error.unwrap();
    assert!(
        error.contains("stopped at $5.00 (project cost limit)"),
        "{error}"
    );
    // $2 + $2 is below the limit; the third request takes the spend to $6.
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert!(f.block_reason().contains("project cost limit"));
}

#[test]
fn unknown_cost_is_not_counted_as_zero() {
    let mut f = Fixture::new();
    // No price for this model: the spend cannot be known.
    let calls = f.provider(tools(10, 2));
    f.settings("PATCH", json!({"max_cost_usd": 5}), 200);
    let out = run_card(&f.api.controller, &f.card, &Default::default()).unwrap();
    assert_eq!(out.status, "failed", "{out:?}");
    let error = out.error.unwrap();
    assert!(
        error.contains("project cost limit") && error.contains("no price"),
        "{error}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn a_retried_transient_failure_does_not_stop_a_priced_cost_limited_run() {
    let mut f = Fixture::new();
    // A 503, then two priced turns, then the answer.
    let calls = f.provider_with_status(vec![
        (503, json!({"error":{"message":"overloaded"}})),
        (200, tool(1, "call-0")),
        (200, tool(1, "call-1")),
        (200, answer("Finished")),
    ]);
    f.prices();
    f.settings("PATCH", json!({"max_cost_usd": 100}), 200);
    let out = run_card(&f.api.controller, &f.card, &Default::default()).unwrap();
    assert_ne!(out.status, "failed", "{out:?}");
    assert!(calls.load(Ordering::SeqCst) >= 4, "the 503 was not retried");
}

#[test]
fn a_scheduled_prompt_uses_the_project_run_budget() {
    use harness::scheduler::ScheduleKind;
    let mut f = Fixture::new();
    let calls = f.provider(tools(30, 1));
    f.settings(
        "PATCH",
        json!({"max_turns": 3, "unlimited_run_budget":true}),
        200,
    );
    let schedule = f
        .api
        .controller
        .schedules
        .create_prompt(
            &f.project,
            "Read the project again and again.",
            ScheduleKind::Interval { seconds: 3600 },
            chrono::Utc::now(),
        )
        .unwrap();
    let run = f.api.controller.run_schedule(&schedule.id).unwrap();
    assert!(!run.ok, "{run:?}");
    assert!(
        run.detail
            .contains("stopped after 3 model turns (project limit)"),
        "{run:?}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}

#[test]
fn a_long_scheduled_prompt_does_not_stall_the_schedule_sweep() {
    use harness::scheduler::ScheduleKind;
    let f = Fixture::new();
    // The model never answers until the gate opens.
    let gate = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    f.api
        .controller
        .providers
        .create_with_protocol(
            "Slow",
            ProviderKind::Local,
            "test-model",
            Some(&format!("http://{}", server.server_addr())),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    let waiting = gate.clone();
    std::thread::spawn(move || {
        while let Ok(Some(mut request)) = server.recv_timeout(Duration::from_secs(60)) {
            std::io::copy(request.as_reader(), &mut std::io::sink()).unwrap();
            let (open, signal) = &*waiting;
            let mut open = open.lock().unwrap();
            while !*open {
                open = signal.wait(open).unwrap();
            }
            let _ = request.respond(tiny_http::Response::from_string(answer("Done").to_string()));
        }
    });
    f.api
        .controller
        .schedules
        .create_prompt(
            &f.project,
            "Summarize the project.",
            ScheduleKind::Interval { seconds: 3600 },
            chrono::Utc::now() - chrono::Duration::hours(2),
        )
        .unwrap();
    let controller = f.api.controller.clone();
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = done.send(controller.sweep_due_schedules());
    });
    let swept = finished.recv_timeout(TEST_WAIT);
    // Let the prompt end whatever happened, so the test never hangs.
    *gate.0.lock().unwrap() = true;
    gate.1.notify_all();
    assert!(swept.is_ok(), "the sweep waited for a running prompt");
}
