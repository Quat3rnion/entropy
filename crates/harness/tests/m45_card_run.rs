//! Automatic card execution: the controller runs the agent loop end to end,
//! verifies deltas in clean checkouts and lands the card on done/review/
//! blocked.

use harness::card_run::{run_card, CardRunPolicy};
use harness::controller::Controller;
use harness::fixture::DisposableRepo;
use serde_json::{json, Value};
use std::sync::Arc;

/// The limit of a wait for something that must come.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

#[cfg(target_os = "linux")]
#[path = "support/syncs.rs"]
#[allow(dead_code)]
mod syncs;

fn project_with_repo(controller: &Controller, repo: &DisposableRepo) -> String {
    let project = controller.board.create_project("demo").unwrap();
    harness::git_projects::locate(&controller.board, &project.id, repo.root.to_str().unwrap())
        .unwrap();
    project.id
}

fn repo_fixture(label: &str, commits: usize) -> DisposableRepo {
    let repo = DisposableRepo::new(label);
    // A minimal cargo project with a passing test so the verifier's
    // regression command succeeds on base and candidate.
    std::fs::create_dir_all(repo.root.join("src")).unwrap();
    std::fs::write(
        repo.root.join("Cargo.toml"),
        "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::write(
        repo.root.join("src/lib.rs"),
        "pub fn calc() -> i32 { 7 }\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn passes() { assert_eq!(1, 1); }\n}\n",
    )
    .unwrap();
    repo.git_ok(&["add", "."]);
    repo.git_ok(&["commit", "-q", "-m", "fixture baseline"]);
    for index in 0..commits {
        std::fs::write(
            repo.root.join("src/lib.rs"),
            format!(
                "pub fn calc() -> i32 {{ {} }}\n\n#[cfg(test)]\nmod tests {{\n    #[test]\n    fn passes() {{ assert_eq!(1, 1); }}\n}}\n",
                index
            ),
        )
        .unwrap();
        repo.git_ok(&["add", "."]);
        repo.git_ok(&["commit", "-q", "-m", &format!("change {index}")]);
    }
    repo
}

/// A scripted router that edits a file and reports success, so run_card lands
/// on review with passing checks.
#[test]
fn run_card_reserves_runs_verifies_and_lands_on_review() {
    let repo = repo_fixture("m45-run", 0);
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m45-run"), 1).unwrap());
    let project = project_with_repo(&controller, &repo);
    let card = controller
        .board
        .create_card(&project, "fix calc", "return 7", 3, &[])
        .unwrap();

    // A scripted run that makes a real edit with the claim held.
    let responses = vec![
        harness::agent::ModelResponse::ToolCalls(vec![harness::agent::ToolCall {
            id: "fix-1".to_string(),
            name: "attributed_edit".to_string(),
            arguments: json!({
                "path": "src/lib.rs",
                "old_string": "pub fn calc() -> i32 { 7 }",
                "new_string": "pub fn calc() -> i32 { 70 }"
            }),
        }]),
        harness::agent::ModelResponse::Text("fixed calc".to_string()),
    ];
    let policy = CardRunPolicy {
        router_builder: Some(Box::new(move || {
            harness::agent::InferenceRouter::new(vec![Box::new(
                harness::agent::ScriptedModel::new(responses.clone()),
            )])
        })),
        ..CardRunPolicy::default()
    };

    let outcome = run_card(&controller, &card.id, &policy).unwrap();
    assert_eq!(outcome.status, "review", "{outcome:?}");
    assert_eq!(outcome.card_state, harness::board::CardStatus::Review);
    assert!(outcome.steps >= 1);
    let candidate = outcome.checks["candidate_revision"].as_str().unwrap();
    let verified = repo.git(&["show", &format!("{candidate}:src/lib.rs")]);
    assert!(verified.status.success(), "{outcome:?}");
    let source = String::from_utf8_lossy(&verified.stdout);
    let compact: String = source.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(compact.contains("fncalc()->i32{70}"), "{source}");
    assert_eq!(outcome.checks["regression"], "passed", "{outcome:?}");

    // The card landed on Review with the deltas recorded; the operator
    // decides Done from there.
}

#[cfg(target_os = "linux")]
#[test]
fn finishing_a_card_without_terminal_activity_does_not_sync_terminals() {
    let repo = repo_fixture("m45-no-terminal", 0);
    let controller = controller_with(&repo);
    let project = project_with_repo(&controller, &repo);
    let card = controller
        .board
        .create_card(
            &project,
            "record an observation",
            "describe the fixture",
            3,
            &[],
        )
        .unwrap();
    let policy = CardRunPolicy {
        router_builder: Some(Box::new(|| {
            harness::agent::InferenceRouter::new(vec![Box::new(
                harness::agent::ScriptedModel::new(vec![harness::agent::ModelResponse::Text(
                    "The fixture exists.".into(),
                )]),
            )])
        })),
        ..CardRunPolicy::default()
    };
    syncs::watch(&controller.dir);
    let outcome = run_card(&controller, &card.id, &policy).unwrap();
    assert_eq!(outcome.status, "review", "{outcome:?}");
    assert_eq!(syncs::counts().terminals, 0, "{outcome:?}");
}

#[test]
fn run_card_blocks_on_verification_failure_and_records_evidence() {
    let repo = repo_fixture("m45-block", 0);
    let controller = Arc::new(controller_with(&repo));
    let project = project_with_repo(&controller, &repo);
    let card = controller
        .board
        .create_card(&project, "break it", "must fail", 3, &[])
        .unwrap();

    // The scripted edit introduces a type error so cargo test fails.
    let responses = vec![
        harness::agent::ModelResponse::ToolCalls(vec![harness::agent::ToolCall {
            id: "fix-1".to_string(),
            name: "attributed_edit".to_string(),
            arguments: json!({
                "path": "src/lib.rs",
                "old_string": "pub fn calc() -> i32 { 7 }",
                "new_string": "pub fn calc() -> i32 { \"not a number\" }"
            }),
        }]),
        harness::agent::ModelResponse::Text("broke it".to_string()),
    ];
    let policy = CardRunPolicy {
        router_builder: Some(Box::new(move || {
            harness::agent::InferenceRouter::new(vec![Box::new(
                harness::agent::ScriptedModel::new(responses.clone()),
            )])
        })),
        ..CardRunPolicy::default()
    };

    let outcome = run_card(&controller, &card.id, &policy).unwrap();
    println!(
        "BLOCK TEST deltas: {:?}",
        ctx_deltas(&controller, outcome.card_id.as_str())
    );
    println!("BLOCK TEST outcome: {outcome:?}");
    assert_eq!(outcome.status, "blocked", "{outcome:?}");
    assert_eq!(outcome.card_state, harness::board::CardStatus::Blocked);
    assert_eq!(outcome.checks["regression"], "failed");
    assert!(outcome.error.is_none() || outcome.error.as_deref().unwrap().contains("verification"));
    // No provider configured: the run reports blocked with a real reason.
}

#[test]
fn ignored_only_retry_does_not_claim_verification_output() {
    let repo = repo_fixture("m45-retry-report", 0);
    repo.write(".gitignore", "notes.txt\n");
    repo.write("notes.txt", "original\n");
    repo.git_ok(&["add", ".gitignore"]);
    repo.git_ok(&["commit", "-qm", "ignore notes"]);
    let controller = controller_with(&repo);
    let project = project_with_repo(&controller, &repo);
    let card = ready_card(&controller, &project, "edit notes", 3);
    let mut settings = controller.board.project_settings(&project).unwrap();
    settings.verification_command = Some("false".into());
    controller
        .board
        .set_project_settings(&project, &settings)
        .unwrap();
    let first = run_card(
        &controller,
        &card,
        &edit_policy("notes.txt", "original", "worker"),
    )
    .unwrap();
    assert_eq!(first.checks["regression"], "failed", "{first:?}");
    controller.board.unblock_card(&card).unwrap();
    settings.verification_command = Some("touch report".into());
    controller
        .board
        .set_project_settings(&project, &settings)
        .unwrap();
    let retry = run_card(
        &controller,
        &card,
        &edit_policy("notes.txt", "worker", "fixed"),
    )
    .unwrap();
    assert_eq!(retry.status, "review", "{retry:?}");
    assert!(repo.root.join("report").exists());
    repo.write("notes.txt", "original\n");
    let next = ready_card(&controller, &project, "next", 3);
    let result = run_card(&controller, &next, &edit_policy("src/lib.rs", "7", "8")).unwrap();
    assert_eq!(result.status, "review", "{result:?}");
}

#[test]
fn retry_rejects_an_intervening_change_even_when_git_ignores_the_file() {
    let repo = repo_fixture("m45-retry-conflict", 0);
    repo.write(".gitignore", "notes.txt\n");
    repo.write("notes.txt", "original\n");
    repo.git_ok(&["add", ".gitignore"]);
    repo.git_ok(&["commit", "-qm", "ignore notes"]);
    let controller = controller_with(&repo);
    let project = project_with_repo(&controller, &repo);
    let card = ready_card(&controller, &project, "edit notes", 3);
    let mut settings = controller.board.project_settings(&project).unwrap();
    settings.verification_command = Some("false".into());
    controller
        .board
        .set_project_settings(&project, &settings)
        .unwrap();
    let first = run_card(
        &controller,
        &card,
        &edit_policy("notes.txt", "original", "worker"),
    )
    .unwrap();
    assert_eq!(first.checks["regression"], "failed", "{first:?}");
    controller.board.unblock_card(&card).unwrap();
    repo.write("notes.txt", "operator\n");
    let retry = run_card(
        &controller,
        &card,
        &edit_policy("notes.txt", "operator", "unexpected"),
    )
    .unwrap();
    assert_eq!(repo.read("notes.txt"), "operator\n");
    assert!(
        retry
            .error
            .as_deref()
            .unwrap()
            .contains("notes.txt changed"),
        "{retry:?}"
    );
}

#[test]
fn retry_verifies_only_the_cards_edits_across_controller_restarts() {
    let repo = repo_fixture("m45-retry", 0);
    repo.write("src/helper.rs", "pub fn value() -> i32 { 7 }\n");
    repo.write("src/lib.rs", "mod helper;\npub fn calc() -> i32 { 7 }\n");
    repo.git_ok(&["add", "src/helper.rs", "src/lib.rs"]);
    repo.git_ok(&["commit", "-qm", "add helper"]);
    repo.write("personal.txt", "not part of the card");
    let state = Controller::scratch("m45-retry");
    let controller = Controller::open_fixture(&state, 1).unwrap();
    let project = project_with_repo(&controller, &repo);
    let card = ready_card(&controller, &project, "use the new helper", 3);
    let first = edit_policy("src/helper.rs", "7", "crate::VALUE");
    let first = run_card(&controller, &card, &first).unwrap();
    assert_eq!(first.checks["regression"], "failed", "{first:?}");
    drop(controller);
    let controller = Controller::open_fixture(&state, 1).unwrap();
    controller.board.unblock_card(&card).unwrap();
    let second = edit_policy(
        "src/lib.rs",
        "pub fn calc() -> i32 { 7 }",
        "pub const VALUE: i32 = 8;\npub fn calc() -> i32 { helper::value() }\n#[test] fn changed() { assert_eq!(calc(), 8); }",
    );
    let result = run_card(&controller, &card, &second).unwrap();
    assert_eq!(result.status, "review", "{result:?}");
    let candidate = result.checks["candidate_revision"].as_str().unwrap();
    let files = repo.git(&["diff", "--name-only", "HEAD", candidate]);
    assert_eq!(
        String::from_utf8_lossy(&files.stdout),
        "src/helper.rs\nsrc/lib.rs\n"
    );
}

fn edit_policy(path: &str, old: &str, new: &str) -> CardRunPolicy {
    let call = harness::agent::ToolCall {
        id: "edit".into(),
        name: "attributed_edit".into(),
        arguments: json!({"path":path, "old_string":old, "new_string":new}),
    };
    CardRunPolicy {
        router_builder: Some(Box::new(move || {
            harness::agent::InferenceRouter::new(vec![Box::new(
                harness::agent::ScriptedModel::new(vec![
                    harness::agent::ModelResponse::ToolCalls(vec![call.clone()]),
                    harness::agent::ModelResponse::Text("finished".into()),
                ]),
            )])
        })),
        ..Default::default()
    }
}

#[test]
fn run_card_reports_dispatch_failures_without_running() {
    // A project with no enrolled directory: the run cannot start.
    let controller = Arc::new(controller_with(&repo_fixture("m45-nodir", 1)));
    let project = controller.board.create_project("demo").unwrap();
    let card = controller
        .board
        .create_card(&project.id, "no dir", "body", 3, &[])
        .unwrap();

    let err = run_card(&controller, &card.id, &CardRunPolicy::default()).unwrap_err();
    assert!(
        err.contains("no enrolled directory"),
        "the missing directory is the reported reason: {err}"
    );
}

fn ctx_deltas(_controller: &Controller, _card: &str) -> usize {
    0
}

fn controller_with(_repo: &DisposableRepo) -> Controller {
    Controller::open_fixture(&Controller::scratch("m45-ctl"), 1).unwrap()
}

#[test]
fn auto_run_route_reports_the_outcome() {
    let repo = repo_fixture("m45-api", 0);
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m45-api"), 1).unwrap());
    let project = controller.board.create_project("demo").unwrap();
    harness::git_projects::locate(&controller.board, &project.id, repo.root.to_str().unwrap())
        .unwrap();
    let card = controller
        .board
        .create_card(&project.id, "api run", "body", 3, &[])
        .unwrap();
    let api = harness::server::Api::new(controller);

    let (status, body) = api.handle(
        "POST",
        &format!("/api/cards/{}/auto-run", card.id),
        "{\"max_attempts\": 2}",
    );
    assert_eq!(status, 200, "{body}");
    let parsed: Value = serde_json::from_str(&body).unwrap();
    // Default policy runs scripted with no responses: the run fails honestly
    // and the card is blocked with the reason, not left running.
    assert_eq!(parsed["status"], "failed", "{parsed}");
    assert_eq!(parsed["card_state"], "blocked");
    assert!(parsed["error"].as_str().unwrap_or("").contains("scripted"));
}

#[test]
fn dispatch_tick_runs_the_card_to_a_terminal_handoff() {
    let repo = repo_fixture("m45-tick", 0);
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m45-tick"), 1).unwrap());
    let project = project_with_repo(&controller, &repo);
    let card = controller
        .board
        .create_card(&project, "dispatch me", "body", 3, &[])
        .unwrap();
    controller.board.ready(&card.id).unwrap();
    let api = harness::server::Api::new(controller.clone());
    let (status, body) = api.handle(
        "POST",
        "/api/tick",
        &json!({"project_id": project}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["reserved"],
        json!([card.id])
    );
    wait_for_scripted_handoff(&controller, &card.id);
}

fn wait_for_scripted_handoff(controller: &Controller, card: &str) {
    // With no configured provider the fixture uses the empty ScriptedModel:
    // the attempted inference fails, but the worker must still hand off.
    let deadline = std::time::Instant::now() + TEST_WAIT;
    loop {
        let run = controller.lifecycle.run_for_card(card).unwrap();
        let attempts = controller.board.attempts(card).unwrap();
        assert_eq!(attempts.len(), 1);
        if let Some(terminal) = run
            .and_then(|run| run.terminal)
            .filter(|_| attempts[0].finished_at.is_some())
        {
            assert_eq!(terminal, harness::lifecycle::TerminalKind::Blocked);
            assert!(controller.board.events(card).unwrap().iter().any(|event| {
                event.kind == "attempt.run_outcome" && event.detail.contains("scripted")
            }));
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "dispatch never handed off the attempt"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[test]
fn dispatch_fills_capacity_after_a_high_priority_card_cannot_start() {
    let repo = repo_fixture("m45-tick-skip", 0);
    let controller = Arc::new(controller_with(&repo));
    let project = project_with_repo(&controller, &repo);
    let api = harness::server::Api::new(controller.clone());
    let profile_path = format!("/api/projects/{project}/profiles");
    let (status, body) = api.handle("POST", &profile_path, r#"{"name":"Unavailable"}"#);
    assert_eq!(status, 201, "{body}");
    let profile = serde_json::from_str::<Value>(&body).unwrap();
    let profile_id = profile["id"].as_str().unwrap();
    let [high, low, later] = [("high", 9), ("low", 1), ("later", 0)].map(|(title, priority)| {
        let card = controller
            .board
            .create_card(&project, title, "body", priority, &[])
            .unwrap();
        controller.board.ready(&card.id).unwrap();
        card
    });
    let (status, body) = api.handle(
        "PUT",
        &format!("/api/cards/{}/profile", high.id),
        &json!({"profile_id":profile_id}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let (status, body) = api.handle(
        "POST",
        &format!("{profile_path}/{profile_id}/archive"),
        "{}",
    );
    assert_eq!(status, 200, "{body}");
    let (status, body) = api.handle(
        "POST",
        "/api/tick",
        &json!({"project_id":project}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let report: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(report["reserved"], json!([low.id]), "{report}");
    assert!(report["waiting"][&high.id]
        .as_str()
        .unwrap()
        .contains("archived"));
    assert!(report["waiting"][&later.id]
        .as_str()
        .unwrap()
        .contains("capacity full"));
    assert!(controller.board.attempts(&high.id).unwrap().is_empty());
    assert!(controller.board.attempts(&later.id).unwrap().is_empty());
    wait_for_scripted_handoff(&controller, &low.id);
}

#[test]
fn concurrent_auto_runs_leave_other_ready_cards_unclaimed() {
    let repo = repo_fixture("m45-concurrent", 0);
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m45-concurrent"), 2).unwrap());
    let project = project_with_repo(&controller, &repo);
    let [first, second, other] =
        [("first", 2), ("second", 1), ("other", 9)].map(|(title, priority)| {
            let card = controller
                .board
                .create_card(&project, title, "body", priority, &[])
                .unwrap();
            controller.board.ready(&card.id).unwrap();
            card
        });
    let api = harness::server::Api::new(controller.clone());
    // Separate worktrees allow both runs to progress simultaneously.
    for card in [&first, &second] {
        let (status, body) = api.handle(
            "PUT",
            &format!("/api/cards/{}/execution", card.id),
            r#"{"worktree":true}"#,
        );
        assert_eq!(status, 200, "{body}");
    }
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|threads| {
        for target in [&first, &second] {
            let api = &api;
            let barrier = &barrier;
            threads.spawn(move || {
                barrier.wait();
                let (status, body) =
                    api.handle("POST", &format!("/api/cards/{}/auto-run", target.id), "{}");
                assert_eq!(status, 200, "{body}");
                let outcome: Value = serde_json::from_str(&body).unwrap();
                assert_eq!(outcome["status"], "failed", "{outcome}");
                assert!(
                    outcome["error"]
                        .as_str()
                        .unwrap_or_default()
                        .contains("scripted"),
                    "{outcome}"
                );
            });
        }
    });
    for card in [first, second] {
        let attempts = controller.board.attempts(&card.id).unwrap();
        assert_eq!(attempts.len(), 1);
        assert!(attempts[0].finished_at.is_some());
    }
    assert!(controller.board.attempts(&other.id).unwrap().is_empty());
    assert_eq!(
        controller.board.card(&other.id).unwrap().status,
        harness::board::CardStatus::Ready
    );
}

fn tick(api: &harness::server::Api, project: &str) -> Value {
    let (status, body) = api.handle(
        "POST",
        "/api/tick",
        &json!({"project_id": project}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    serde_json::from_str(&body).unwrap()
}

fn ready_card(controller: &Controller, project: &str, title: &str, priority: i32) -> String {
    let card = controller
        .board
        .create_card(project, title, "fixture", priority, &[])
        .unwrap();
    controller.board.ready(&card.id).unwrap();
    card.id
}

fn route_model(controller: &Controller, project: &str, key: &str, base: &str) -> String {
    let provider = controller
        .providers
        .create_with_protocol(
            key,
            harness::provider_config::ProviderKind::Local,
            "model-x",
            Some(base),
            harness::provider_config::AuthSource::None,
            harness::provider_config::ProviderProtocol::OpenAI,
        )
        .unwrap();
    controller
        .routes
        .upsert(&harness::model_routing::ModelRoute {
            key: key.into(),
            project_id: Some(project.into()),
            primary: harness::model_routing::ModelTarget {
                provider_id: provider.id.clone(),
                model: "model-x".into(),
            },
            fallbacks: Vec::new(),
        })
        .unwrap();
    provider.id
}

fn wait_for_handoff(controller: &Controller, card: &str) -> harness::lifecycle::TerminalKind {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        let attempts = controller.board.attempts(card).unwrap();
        if let Some(terminal) = controller
            .lifecycle
            .run_for_card(card)
            .unwrap()
            .and_then(|run| run.terminal)
            .filter(|_| attempts.len() == 1 && attempts[0].finished_at.is_some())
        {
            return terminal;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no handoff for {card}, events: {:?}",
            controller.board.events(card).unwrap()
        );
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

#[test]
fn a_card_schedule_does_not_dispatch_an_unrelated_higher_priority_card() {
    let repo = repo_fixture("m45-scheduled-target", 0);
    let controller = controller_with(&repo);
    let project = project_with_repo(&controller, &repo);
    let unrelated = ready_card(&controller, &project, "unrelated", 9);
    let target = controller
        .board
        .create_card(&project, "scheduled", "fixture", 1, &[])
        .unwrap()
        .id;
    let schedule = controller
        .schedules
        .create(
            &target,
            &project,
            harness::scheduler::ScheduleKind::Interval { seconds: 3600 },
            chrono::Utc::now(),
        )
        .unwrap();
    let run = controller.run_schedule(&schedule.id).unwrap();
    assert!(run.ok, "{run:?}");
    wait_for_handoff(&controller, &target);
    assert!(controller.board.attempts(&unrelated).unwrap().is_empty());
}

#[test]
fn a_due_card_schedule_does_not_bypass_an_unanswered_operator_question() {
    let repo = repo_fixture("m45-scheduled-question", 0);
    let controller = controller_with(&repo);
    let project = project_with_repo(&controller, &repo);
    let card = ready_card(&controller, &project, "await an answer", 1);
    let policy = CardRunPolicy {
        approval_wait: Some(std::time::Duration::from_millis(20)),
        router_builder: Some(Box::new(|| {
            use harness::agent::{InferenceRouter, ModelResponse, ScriptedModel, ToolCall};
            InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
                ModelResponse::ToolCalls(vec![ToolCall {
                    id: "ask-1".into(),
                    name: "question".into(),
                    arguments: json!({"questions":[{"question":"Which color?","header":"Color","options":[{"label":"Blue","description":"Use blue"}]}]}),
                }]),
            ]))])
        })),
        ..Default::default()
    };
    let first = run_card(&controller, &card, &policy).unwrap();
    assert_eq!(first.status, "waiting_for_operator", "{first:?}");
    let schedule = controller
        .schedules
        .create(
            &card,
            &project,
            harness::scheduler::ScheduleKind::Interval { seconds: 60 },
            chrono::Utc::now() - chrono::Duration::minutes(2),
        )
        .unwrap();
    let runs = controller.run_due_schedules().unwrap();
    let result = runs
        .iter()
        .find(|run| run.schedule_id == schedule.id)
        .unwrap();
    assert!(
        !result.ok && result.detail.contains("waiting for the operator"),
        "{result:?}"
    );
    assert_eq!(controller.board.attempts(&card).unwrap().len(), 1);
    assert_eq!(
        controller.board.card(&card).unwrap().status,
        harness::board::CardStatus::Blocked
    );
}

#[test]
fn a_busy_provider_does_not_take_the_only_dispatch_slot() {
    let repo = repo_fixture("m45-busy-provider", 0);
    let controller = Arc::new(controller_with(&repo));
    let project = project_with_repo(&controller, &repo);
    let high = ready_card(&controller, &project, "busy", 9);
    let low = ready_card(&controller, &project, "available", 1);
    let busy = route_model(&controller, &project, &high, "http://127.0.0.1:9");
    controller.gate.set_limit(&busy, Some(1)).unwrap();
    let _held = controller.gate.try_acquire(&busy).unwrap();
    route_model(
        &controller,
        &project,
        &low,
        &serve_card_model(vec![EDIT_DONE]),
    );
    let api = harness::server::Api::new(controller.clone());
    let report = tick(&api, &project);
    assert_eq!(report["reserved"], json!([low]), "{report}");
    let reason = report["waiting"][&high].as_str().unwrap();
    assert!(
        reason.contains("provider") && reason.contains("concurrency limit"),
        "{reason}"
    );
    assert!(controller.board.attempts(&high).unwrap().is_empty());
    assert_eq!(
        controller.board.card(&high).unwrap().status,
        harness::board::CardStatus::Ready
    );
    wait_for_handoff(&controller, &low);
}

#[test]
fn queued_card_head_runs_before_the_next_item_and_readies_a_draft() {
    let repo = repo_fixture("m45-queue-head", 0);
    let controller = controller_with(&repo);
    let project = project_with_repo(&controller, &repo);
    let mut settings = controller.board.project_settings(&project).unwrap();
    settings.verification_command = Some("test -f src/lib.rs && touch verifier-generated".into());
    controller
        .board
        .set_project_settings(&project, &settings)
        .unwrap();
    let base = serve_card_model(vec![EDIT_DONE, EDIT_DONE]);
    let provider = route_model(&controller, &project, "worker", &base);
    let first = controller
        .board
        .create_card(&project, "first", "", 0, &[])
        .unwrap();
    let second = ready_card(&controller, &project, "second", 0);
    let stale = ready_card(&controller, &project, "stale", 0);
    controller.board.cancel(&stale).unwrap();
    for card in [&stale, &first.id, &second] {
        controller
            .queue
            .enqueue(&provider, "card", card, &project)
            .unwrap();
    }
    let report = controller.drain_provider_queues().unwrap();
    assert_eq!(report["ran"], 2, "{report}");
    assert!(repo.root.join("verifier-generated").is_file());
    assert_eq!(controller.queue.depth(&provider).unwrap(), 0);
    for card in [&first.id, &second] {
        wait_for_handoff(&controller, card);
    }
}

#[test]
fn an_archived_owner_does_not_hold_the_provider_queue_head() {
    let repo = repo_fixture("m45-queue-refusal", 0);
    let controller = controller_with(&repo);
    let project = project_with_repo(&controller, &repo);
    let rejected = ready_card(&controller, &project, "archived owner", 1);
    let next = ready_card(&controller, &project, "next", 0);
    let provider = route_model(
        &controller,
        &project,
        "worker",
        &serve_card_model(vec![EDIT_DONE]),
    );
    // Use the public API to assign and then archive the owner.
    let controller = Arc::new(controller);
    let api = harness::server::Api::new(controller.clone());
    let path = format!("/api/projects/{project}/profiles");
    let (status, body) = api.handle("POST", &path, r#"{"name":"old-worker"}"#);
    assert_eq!(status, 201, "{body}");
    let profile: Value = serde_json::from_str(&body).unwrap();
    let id = profile["id"].as_str().unwrap();
    assert_eq!(
        api.handle(
            "PUT",
            &format!("/api/cards/{rejected}/profile"),
            &json!({"profile_id":id}).to_string()
        )
        .0,
        200
    );
    assert_eq!(
        api.handle("POST", &format!("{path}/{id}/archive"), "{}").0,
        200
    );
    for card in [&rejected, &next] {
        controller
            .queue
            .enqueue(&provider, "card", card, &project)
            .unwrap();
    }
    let report = controller.drain_provider_queues().unwrap();
    assert_eq!(report["ran"], 1, "{report}");
    assert_eq!(report["failed"], 1, "{report}");
    assert_eq!(controller.queue.depth(&provider).unwrap(), 0);
    assert!(controller.board.blocks(&rejected).unwrap()[0]
        .reason
        .contains("archived"));
    wait_for_handoff(&controller, &next);
}

#[test]
fn a_second_card_waits_for_unpublished_edits_in_the_shared_checkout() {
    let repo = repo_fixture("m45-unpublished-checkout", 0);
    let controller = controller_with(&repo);
    let project = project_with_repo(&controller, &repo);
    let first = ready_card(&controller, &project, "change calc", 9);
    let second = ready_card(&controller, &project, "independent work", 1);
    route_model(
        &controller,
        &project,
        &first,
        &serve_card_model(vec![EDIT_CALL, EDIT_DONE]),
    );
    assert_eq!(controller.tick(&project).unwrap().reserved, [first.clone()]);
    wait_for_handoff(&controller, &first);
    assert!(repo
        .read("src/lib.rs")
        .split_whitespace()
        .collect::<String>()
        .contains("fncalc()->i32{8}"));
    let report = controller.tick(&project).unwrap();
    assert!(report.reserved.is_empty(), "{report:?}");
    assert!(report.waiting[&second].contains(&first), "{report:?}");
    assert!(controller.board.attempts(&second).unwrap().is_empty());
}

#[test]
fn a_second_card_waits_for_an_attributed_edit_to_an_ignored_file() {
    let repo = repo_fixture("m45-ignored-checkout", 0);
    repo.write(".gitignore", "notes.txt\n");
    repo.write("notes.txt", "first\nsecond\n");
    repo.git_ok(&["add", ".gitignore"]);
    repo.git_ok(&["commit", "-m", "Ignore local notes"]);
    let controller = controller_with(&repo);
    let project = project_with_repo(&controller, &repo);
    let mut settings = controller.board.project_settings(&project).unwrap();
    settings.verification_command = Some("true".into());
    controller
        .board
        .set_project_settings(&project, &settings)
        .unwrap();
    let first = ready_card(&controller, &project, "change first line", 9);
    let second = ready_card(&controller, &project, "change second line", 1);
    let edit = r#"{"choices":[{"message":{"role":"assistant","tool_calls":[{"id":"e1","type":"function","function":{"name":"attributed_edit","arguments":"{\"path\":\"notes.txt\",\"old_string\":\"first\",\"new_string\":\"unpublished\"}"}}]}}]}"#;
    route_model(
        &controller,
        &project,
        &first,
        &serve_card_model(vec![edit, EDIT_DONE]),
    );
    assert_eq!(controller.tick(&project).unwrap().reserved, [first.clone()]);
    wait_for_handoff(&controller, &first);
    assert_eq!(repo.read("notes.txt"), "unpublished\nsecond\n");
    let report = controller.tick(&project).unwrap();
    assert!(report.reserved.is_empty(), "{report:?}");
    assert!(report.waiting[&second].contains(&first), "{report:?}");
    assert!(controller.board.attempts(&second).unwrap().is_empty());
    repo.write("notes.txt", "first\nsecond\n");
    assert_eq!(controller.tick(&project).unwrap().reserved, [second]);
}

#[test]
fn an_ignored_file_edit_keeps_its_fence_when_the_operator_blocks_the_card() {
    let repo = repo_fixture("m45-ignored-block", 0);
    repo.write(".gitignore", "notes.txt\n");
    repo.write("notes.txt", "first\nsecond\n");
    repo.git_ok(&["add", ".gitignore"]);
    repo.git_ok(&["commit", "-m", "Ignore local notes"]);
    let controller = Arc::new(controller_with(&repo));
    let project = project_with_repo(&controller, &repo);
    let first = ready_card(&controller, &project, "change first line", 9);
    let second = ready_card(&controller, &project, "change second line", 1);
    let edit = r#"{"choices":[{"message":{"role":"assistant","tool_calls":[{"id":"e1","type":"function","function":{"name":"attributed_edit","arguments":"{\"path\":\"notes.txt\",\"old_string\":\"first\",\"new_string\":\"unpublished\"}"}}]}}]}"#;
    let model = tiny_http::Server::http("127.0.0.1:0").unwrap();
    route_model(
        &controller,
        &project,
        &first,
        &format!("http://{}", model.server_addr()),
    );
    let api = harness::server::Api::new(controller.clone());
    assert_eq!(tick(&api, &project)["reserved"], json!([first]));
    model
        .recv_timeout(TEST_WAIT)
        .unwrap()
        .unwrap()
        .respond(tiny_http::Response::from_string(edit))
        .unwrap();
    // The edit is applied before the next model request arrives.
    let held = model.recv_timeout(TEST_WAIT).unwrap().unwrap();
    assert_eq!(repo.read("notes.txt"), "unpublished\nsecond\n");
    let (status, body) = api.handle(
        "POST",
        &format!("/api/cards/{first}/block"),
        r#"{"kind":"needs_input","reason":"operator hold"}"#,
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        wait_for_handoff(&controller, &first),
        harness::lifecycle::TerminalKind::Blocked
    );
    let _ = held.respond(tiny_http::Response::from_string(EDIT_DONE));
    let report = controller.tick(&project).unwrap();
    assert!(report.reserved.is_empty(), "{report:?}");
    assert!(report.waiting[&second].contains(&first), "{report:?}");
    repo.write("notes.txt", "first\nsecond\n");
    assert_eq!(controller.tick(&project).unwrap().reserved, [second]);
}

#[test]
fn checkout_contention_defers_the_schedule_and_does_not_abort_the_sweep() {
    let repo = repo_fixture("m45-checkout-contended", 0);
    let independent_repo = repo_fixture("m45-checkout-independent", 0);
    let controller = Arc::new(
        Controller::open_fixture(&Controller::scratch("m45-checkout-contended"), 2).unwrap(),
    );
    let project = project_with_repo(&controller, &repo);
    let independent = project_with_repo(&controller, &independent_repo);
    let first = ready_card(&controller, &project, "active", 9);
    let second = ready_card(&controller, &project, "pending", 1);
    let other = ready_card(&controller, &independent, "independent", 1);
    let model = tiny_http::Server::http("127.0.0.1:0").unwrap();
    route_model(
        &controller,
        &project,
        &first,
        &format!("http://{}", model.server_addr()),
    );
    for (pid, card) in [(&project, &second), (&independent, &other)] {
        route_model(&controller, pid, card, &serve_card_model(vec![EDIT_DONE]));
    }
    let api = harness::server::Api::new(controller.clone());
    assert_eq!(tick(&api, &project)["reserved"], json!([first]));
    let pending = model.recv_timeout(TEST_WAIT).unwrap().unwrap();
    let schedule = controller
        .schedules
        .create(
            &second,
            &project,
            harness::scheduler::ScheduleKind::Interval { seconds: 60 },
            chrono::Utc::now() - chrono::Duration::minutes(2),
        )
        .unwrap();
    let run = controller.run_schedule(&schedule.id).unwrap();
    assert!(!run.ok && run.detail.starts_with("deferred:"), "{run:?}");
    assert!(controller
        .schedules
        .get(&schedule.id)
        .unwrap()
        .unwrap()
        .last_at
        .is_none());
    for card in [&second, &other] {
        assert_eq!(
            api.handle(
                "PUT",
                &format!("/api/cards/{card}/execution"),
                r#"{"auto_run":true}"#
            )
            .0,
            200
        );
    }
    let outcomes = controller.auto_sweep().unwrap();
    assert!(
        outcomes.iter().any(|outcome| outcome.card_id == other),
        "{outcomes:?}"
    );
    assert!(controller.board.attempts(&second).unwrap().is_empty());
    pending
        .respond(tiny_http::Response::from_string(EDIT_DONE))
        .unwrap();
    wait_for_handoff(&controller, &first);
}

#[test]
fn root_and_subfolder_enrollments_share_the_git_checkout_guard() {
    let repo = repo_fixture("m45-nested-enrollment", 0);
    let controller = Arc::new(controller_with(&repo));
    let root = project_with_repo(&controller, &repo);
    let nested = controller.board.create_project("Subfolder").unwrap().id;
    harness::git_projects::locate(
        &controller.board,
        &nested,
        repo.root.join("src").to_str().unwrap(),
    )
    .unwrap();
    let first = ready_card(&controller, &root, "root", 1);
    let second = ready_card(&controller, &nested, "nested", 1);
    let model = tiny_http::Server::http("127.0.0.1:0").unwrap();
    route_model(
        &controller,
        &root,
        &first,
        &format!("http://{}", model.server_addr()),
    );
    let api = harness::server::Api::new(controller.clone());
    assert_eq!(tick(&api, &root)["reserved"], json!([first]));
    let held = model.recv_timeout(TEST_WAIT).unwrap().unwrap();
    let report = tick(&api, &nested);
    held.respond(tiny_http::Response::from_string(EDIT_CALL))
        .unwrap();
    assert_eq!(report["reserved"], json!([]), "{report}");
    assert!(
        report["waiting"][&second]
            .as_str()
            .unwrap()
            .contains("shared checkout"),
        "{report}"
    );
    model
        .recv_timeout(TEST_WAIT)
        .unwrap()
        .unwrap()
        .respond(tiny_http::Response::from_string(EDIT_DONE))
        .unwrap();
    wait_for_handoff(&controller, &first);
    let report = tick(&api, &nested);
    assert_eq!(report["reserved"], json!([]), "{report}");
    assert!(
        report["waiting"][&second]
            .as_str()
            .unwrap()
            .contains(&first),
        "{report}"
    );
}

#[test]
fn blocking_a_live_card_closes_its_attempt_without_overwriting_the_block() {
    let repo = repo_fixture("m45-operator-block", 0);
    let controller = Arc::new(controller_with(&repo));
    let project = project_with_repo(&controller, &repo);
    let card = ready_card(&controller, &project, "active", 1);
    let model = tiny_http::Server::http("127.0.0.1:0").unwrap();
    route_model(
        &controller,
        &project,
        &card,
        &format!("http://{}", model.server_addr()),
    );
    let api = harness::server::Api::new(controller.clone());
    assert_eq!(tick(&api, &project)["reserved"], json!([card]));
    let held = model.recv_timeout(TEST_WAIT).unwrap().unwrap();
    let (status, body) = api.handle(
        "POST",
        &format!("/api/cards/{card}/block"),
        r#"{"kind":"needs_input","reason":"operator hold"}"#,
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        wait_for_handoff(&controller, &card),
        harness::lifecycle::TerminalKind::Blocked
    );
    assert_eq!(
        controller.board.card(&card).unwrap().status,
        harness::board::CardStatus::Blocked
    );
    assert_eq!(
        controller.board.blocks(&card).unwrap()[0].reason,
        "operator hold"
    );
    let _ = held.respond(tiny_http::Response::from_string(EDIT_DONE));
    let (status, body) = api.handle("POST", &format!("/api/cards/{card}/unblock"), "{}");
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        controller.board.card(&card).unwrap().status,
        harness::board::CardStatus::Ready
    );
    assert!(controller
        .board
        .attempts(&card)
        .unwrap()
        .iter()
        .all(|attempt| attempt.finished_at.is_some()));
}

#[test]
fn repeated_operator_block_closes_the_attempt_parked_in_triage() {
    let repo = repo_fixture("m45-block-recurrence", 0);
    let controller = Arc::new(controller_with(&repo));
    let project = project_with_repo(&controller, &repo);
    let card = ready_card(&controller, &project, "active", 1);
    let api = harness::server::Api::new(controller.clone());
    let path = format!("/api/cards/{card}/block");
    let block = r#"{"kind":"needs_input","reason":"operator hold"}"#;
    assert_eq!(api.handle("POST", &path, block).0, 200);
    controller.board.unblock_card(&card).unwrap();
    let model = tiny_http::Server::http("127.0.0.1:0").unwrap();
    route_model(
        &controller,
        &project,
        &card,
        &format!("http://{}", model.server_addr()),
    );
    assert_eq!(tick(&api, &project)["reserved"], json!([card]));
    let _request = model.recv_timeout(TEST_WAIT).unwrap().unwrap();
    let (status, body) = api.handle("POST", &path, block);
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        controller.board.card(&card).unwrap().status,
        harness::board::CardStatus::Triage
    );
    assert_eq!(
        wait_for_handoff(&controller, &card),
        harness::lifecycle::TerminalKind::Blocked
    );
    assert_eq!(
        controller.board.card(&card).unwrap().status,
        harness::board::CardStatus::Triage
    );
}

#[test]
fn pause_stops_verification_and_releases_the_exact_attempt() {
    let repo = repo_fixture("m45-verifier-pause", 0);
    let controller = Arc::new(controller_with(&repo));
    let project = project_with_repo(&controller, &repo);
    let card = ready_card(&controller, &project, "pause verification", 9);
    let marker = controller.dir.join("verifier-started");
    let mut settings = controller.board.project_settings(&project).unwrap();
    settings.sandbox.mode = harness::sandbox::Mode::Off;
    settings.verification_command = Some(format!("touch '{}'; sleep 120 & wait", marker.display()));
    controller
        .board
        .set_project_settings(&project, &settings)
        .unwrap();
    route_model(
        &controller,
        &project,
        &card,
        &serve_card_model(vec![EDIT_DONE]),
    );
    let api = harness::server::Api::new(controller.clone());
    assert_eq!(tick(&api, &project)["reserved"], json!([card]));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !marker.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "verifier did not start"
        );
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    let (status, body) = api.handle("POST", &format!("/api/cards/{card}/pause"), "");
    assert_eq!(status, 200, "{body}");
    wait_for_handoff(&controller, &card);
    assert_eq!(
        controller.board.card(&card).unwrap().status,
        harness::board::CardStatus::Paused
    );
    let (status, body) = api.handle("POST", &format!("/api/cards/{card}/resume"), "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        controller.board.card(&card).unwrap().status,
        harness::board::CardStatus::Ready
    );
}

#[test]
fn a_shared_checkout_admits_only_one_controller_card_at_a_time() {
    let repo = repo_fixture("m45-shared-checkout", 0);
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m45-shared-checkout"), 2).unwrap());
    let project = project_with_repo(&controller, &repo);
    let high = ready_card(&controller, &project, "first", 9);
    let low = ready_card(&controller, &project, "second", 1);
    let model = tiny_http::Server::http("127.0.0.1:0").unwrap();
    route_model(
        &controller,
        &project,
        "worker",
        &format!("http://{}", model.server_addr()),
    );
    let api = harness::server::Api::new(controller.clone());
    let report = tick(&api, &project);
    assert_eq!(report["reserved"], json!([high]), "{report}");
    assert!(report["waiting"][&low]
        .as_str()
        .unwrap()
        .contains("shared checkout"));
    assert!(controller.board.attempts(&low).unwrap().is_empty());
    for card in [&high, &low] {
        let request = model.recv_timeout(TEST_WAIT).unwrap().unwrap();
        request
            .respond(tiny_http::Response::from_string(EDIT_DONE))
            .unwrap();
        wait_for_handoff(&controller, card);
        if card == &high {
            let report = tick(&api, &project);
            assert_eq!(report["reserved"], json!([low]), "{report}");
        }
    }
}

#[test]
fn a_malformed_plan_closes_the_attempt_and_frees_the_slot() {
    let repo = repo_fixture("m45-malformed-plan", 0);
    let controller = Arc::new(controller_with(&repo));
    let project = project_with_repo(&controller, &repo);
    let high = ready_card(&controller, &project, "invalid plan", 9);
    let low = ready_card(&controller, &project, "next", 1);
    route_model(
        &controller,
        &project,
        "worker",
        &serve_card_model(vec![EDIT_DONE, EDIT_DONE]),
    );
    let api = harness::server::Api::new(controller.clone());
    assert_eq!(
        api.handle(
            "PUT",
            &format!("/api/cards/{high}/execution"),
            r#"{"plan_mode":true}"#
        )
        .0,
        200
    );
    assert_eq!(tick(&api, &project)["reserved"], json!([high]));
    assert_eq!(
        wait_for_handoff(&controller, &high),
        harness::lifecycle::TerminalKind::Blocked
    );
    assert_eq!(
        controller.board.card(&high).unwrap().status,
        harness::board::CardStatus::Blocked
    );
    assert!(controller.board.blocks(&high).unwrap()[0]
        .reason
        .contains("Plan must be a JSON object"));
    assert_eq!(tick(&api, &project)["reserved"], json!([low]));
    wait_for_handoff(&controller, &low);
}

#[test]
fn an_error_after_the_model_returns_a_plan_closes_the_attempt() {
    let repo = repo_fixture("m45-plan-handoff-error", 0);
    let controller = Arc::new(controller_with(&repo));
    let project = project_with_repo(&controller, &repo);
    let card = ready_card(&controller, &project, "produce a valid plan", 9);
    let plan = r#"{"choices":[{"message":{"content":"{\"steps\":[\"read the code\"],\"files\":[],\"checks\":[]}"}}]}"#;
    route_model(
        &controller,
        &project,
        "worker",
        &serve_card_model(vec![plan]),
    );
    let api = harness::server::Api::new(controller.clone());
    assert_eq!(
        api.handle(
            "PUT",
            &format!("/api/cards/{card}/execution"),
            r#"{"plan_mode":true}"#
        )
        .0,
        200
    );
    // Inject a failure in the plan landing transaction, after the model has
    // returned and the attempt owns capacity. Block/failure writes still work.
    controller
        .board
        .conn_for_events()
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER fixture_refuse_plan BEFORE UPDATE OF status ON cards
         WHEN NEW.status = 'plan_ready' BEGIN
           SELECT RAISE(ABORT, 'fixture refused plan handoff');
         END;",
        )
        .unwrap();
    assert_eq!(tick(&api, &project)["reserved"], json!([card]));
    assert_eq!(
        wait_for_handoff(&controller, &card),
        harness::lifecycle::TerminalKind::Blocked
    );
    assert!(controller.board.blocks(&card).unwrap()[0]
        .reason
        .contains("fixture refused plan handoff"));
}

#[test]
fn circuit_breaker_blocks_after_repeated_failures_and_notifies() {
    let repo = repo_fixture("m45-breaker", 0);
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m45-breaker"), 1).unwrap());
    let project = project_with_repo(&controller, &repo);
    let card = controller
        .board
        .create_card(&project, "breaker", "will fail", 3, &[])
        .unwrap();

    // Default policy: scripted with no responses -> every run fails.
    let outcome = controller.auto_run_card(&card.id, 3).unwrap();
    assert_eq!(outcome.status, "failed", "{outcome:?}");
    let outcome = controller.auto_run_card(&card.id, 3).unwrap();
    assert_eq!(outcome.status, "failed", "{outcome:?}");
    // The board's recurrence policy triaged the card after the second
    // identical block; specify and promote it back so the third attempt
    // can run.
    controller
        .board
        .specify_card(&card.id, "goal", "approach", "acceptance")
        .unwrap();
    controller.board.promote_ready(&project).unwrap();
    let outcome = controller.auto_run_card(&card.id, 3).unwrap();
    assert_eq!(outcome.status, "circuit_broken", "{outcome:?}");
    assert!(outcome
        .error
        .as_deref()
        .unwrap()
        .contains("circuit breaker"));
    // The card is blocked and the operator was notified.
    assert_eq!(
        controller.board.card(&card.id).unwrap().status,
        harness::board::CardStatus::Blocked
    );
    let notes = controller.notifications.list(false).unwrap();
    assert!(
        notes.iter().any(|note| note.title == "Circuit breaker"
            && note.card_id.as_deref() == Some(card.id.as_str())),
        "operator notified: {notes:?}"
    );

    // Unblocking lets the operator retry; a success resets the count.
    controller.board.unblock_card(&card.id).unwrap();
}

/// Serve tool-call replies for a real-provider card run: first an edit, then
/// a final answer.
fn serve_card_model(replies: Vec<&'static str>) -> String {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    std::thread::spawn(move || {
        for reply in replies {
            let Ok(mut request) = server.recv() else {
                return;
            };
            let mut sink = String::new();
            let _ = std::io::Read::read_to_string(request.as_reader(), &mut sink);
            let _ = request.respond(tiny_http::Response::from_string(reply));
        }
    });
    base
}

const EDIT_CALL: &str = r#"{"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[{"id":"e1","type":"function","function":{"name":"attributed_edit","arguments":"{\"path\":\"src/lib.rs\",\"old_string\":\"pub fn calc() -> i32 { 7 }\",\"new_string\":\"pub fn calc() -> i32 { 8 }\"}"}}]}}]}"#;
const EDIT_DONE: &str =
    r#"{"choices":[{"message":{"role":"assistant","content":"changed calc to 8"}}]}"#;

#[test]
fn a_default_card_run_uses_the_configured_provider() {
    let base = serve_card_model(vec![EDIT_CALL, EDIT_DONE]);
    let repo = repo_fixture("m45-provider", 0);
    let controller = Arc::new(controller_with(&repo));
    let project = project_with_repo(&controller, &repo);
    controller
        .providers
        .create_with_protocol(
            "mock",
            harness::provider_config::ProviderKind::Local,
            "model-x",
            Some(&base),
            harness::provider_config::AuthSource::None,
            harness::provider_config::ProviderProtocol::OpenAI,
        )
        .unwrap();
    let card = controller
        .board
        .create_card(&project, "bump calc", "make calc return 8", 3, &[])
        .unwrap();
    let outcome = controller.auto_run_card(&card.id, 3).unwrap();
    assert_eq!(outcome.status, "review", "{outcome:?}");
    assert!(outcome.steps >= 1, "{outcome:?}");
    // The run's latest context measurement is kept for the card.
    let context = controller
        .usage
        .context("card", &card.id)
        .unwrap()
        .expect("card context recorded");
    assert!(context.tokens > 0, "{context:?}");
    assert_eq!(context.model, "model-x");

    // The run's transcript is linked to the card, with structured tool rows.
    let api = harness::server::Api::new(controller.clone());
    let (status, body) = api.handle("GET", &format!("/api/cards/{}/transcript", card.id), "");
    assert_eq!(status, 200, "{body}");
    let transcript: serde_json::Value = serde_json::from_str(&body).unwrap();
    let tool = transcript["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["role"] == "tool")
        .expect("tool entry recorded");
    let row: serde_json::Value = serde_json::from_str(tool["text"].as_str().unwrap()).unwrap();
    assert_eq!(row["name"], "attributed_edit");
    assert_eq!(row["arguments"]["path"], "src/lib.rs");
}

#[test]
fn a_paused_provider_blocks_the_card_run_without_a_model_call() {
    let base = serve_card_model(vec![]);
    let repo = repo_fixture("m45-paused", 0);
    let controller = Arc::new(controller_with(&repo));
    let project = project_with_repo(&controller, &repo);
    let provider = controller
        .providers
        .create_with_protocol(
            "mock",
            harness::provider_config::ProviderKind::Local,
            "model-x",
            Some(&base),
            harness::provider_config::AuthSource::None,
            harness::provider_config::ProviderProtocol::OpenAI,
        )
        .unwrap();
    controller.gate.set_limit(&provider.id, Some(0)).unwrap();
    let card = controller
        .board
        .create_card(&project, "blocked by cap", "body", 3, &[])
        .unwrap();
    let outcome = controller.auto_run_card(&card.id, 3).unwrap();
    assert_ne!(outcome.status, "review", "{outcome:?}");
    let error = outcome.error.unwrap_or_default();
    assert!(error.contains("concurrency limit"), "{error}");
}

/// Card runs enforce the worker's saved permission set: a denied tool fails
/// the run instead of running (the options used to be dropped).
#[test]
fn a_card_run_enforces_the_worker_permission_set() {
    let base = serve_card_model(vec![EDIT_CALL, EDIT_DONE]);
    let repo = repo_fixture("m45-deny", 0);
    let controller = Arc::new(controller_with(&repo));
    let project = project_with_repo(&controller, &repo);
    controller
        .providers
        .create_with_protocol(
            "mock",
            harness::provider_config::ProviderKind::Local,
            "model-x",
            Some(&base),
            harness::provider_config::AuthSource::None,
            harness::provider_config::ProviderProtocol::OpenAI,
        )
        .unwrap();
    controller
        .permissions
        .set(
            "worker",
            &harness::tool_permissions::PermissionSet {
                order: None,
                default: harness::tool_permissions::ToolPermission::Allow,
                rules: vec![harness::tool_permissions::ToolRule::legacy(
                    "attributed_edit",
                    harness::tool_permissions::ToolPermission::Deny,
                )],
            },
        )
        .unwrap();
    let card = controller
        .board
        .create_card(&project, "denied edit", "make calc return 8", 3, &[])
        .unwrap();
    let outcome = controller.auto_run_card(&card.id, 3).unwrap();
    assert_ne!(outcome.status, "review", "{outcome:?}");
    assert!(
        outcome.error.unwrap_or_default().contains("denied"),
        "the saved Deny rule must apply"
    );
}

/// A model route keyed by the worker agent's name chooses the model for that
/// agent's card runs (it used to be ignored).
#[test]
fn an_agent_keyed_route_picks_the_card_run_model() {
    let base = serve_card_model(vec![EDIT_CALL, EDIT_DONE]);
    let repo = repo_fixture("m45-agent-route", 0);
    let controller = Arc::new(controller_with(&repo));
    let project = project_with_repo(&controller, &repo);
    // Listed first by name, and unreachable: the fallback would pick it.
    controller
        .providers
        .create_with_protocol(
            "aaa-unreachable",
            harness::provider_config::ProviderKind::Local,
            "model-a",
            Some("http://127.0.0.1:9"),
            harness::provider_config::AuthSource::None,
            harness::provider_config::ProviderProtocol::OpenAI,
        )
        .unwrap();
    let good = controller
        .providers
        .create_with_protocol(
            "zzz-routed",
            harness::provider_config::ProviderKind::Local,
            "model-x",
            Some(&base),
            harness::provider_config::AuthSource::None,
            harness::provider_config::ProviderProtocol::OpenAI,
        )
        .unwrap();
    controller
        .routes
        .upsert(&harness::model_routing::ModelRoute {
            key: "worker".to_string(),
            project_id: None,
            primary: harness::model_routing::ModelTarget {
                provider_id: good.id.clone(),
                model: "model-x".to_string(),
            },
            fallbacks: Vec::new(),
        })
        .unwrap();
    let card = controller
        .board
        .create_card(&project, "bump calc", "make calc return 8", 3, &[])
        .unwrap();
    let outcome = controller.auto_run_card(&card.id, 3).unwrap();
    assert_eq!(outcome.status, "review", "{outcome:?}");
}

#[test]
fn card_run_records_effect_ledger_and_invokes_plugins() {
    let repo = repo_fixture("m45-effects-plugins", 0);
    let controller = Arc::new(controller_with(&repo));
    let project = project_with_repo(&controller, &repo);
    let api = harness::server::Api::new(controller.clone());
    let pkg_dir = Controller::scratch("m45-plugin-pkg");
    std::fs::create_dir_all(&pkg_dir).unwrap();
    std::fs::write(
        pkg_dir.join("manifest.json"),
        json!({
            "id": "card-obs",
            "name": "Card Observer",
            "version": "1",
            "runtime": "lua",
            "entry": "plugin.lua",
            "capabilities": ["hooks:observe", "storage"]
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        pkg_dir.join("plugin.lua"),
        r#"
        function setup(e)
          e.on({event="tool_result", handler=function(event)
            e.storage.set({key="last_tool", value=event.tool})
          end})
          e.on({event="session_start", handler=function(event)
            e.storage.set({key="started", value="yes"})
          end})
        end
        "#,
    )
    .unwrap();
    let (status, body) = api.handle(
        "POST",
        "/api/plugins/install",
        &json!({"path": pkg_dir}).to_string(),
    );
    assert_eq!(status, 201, "{body}");
    let installed: Value = serde_json::from_str(&body).unwrap();
    let (status, body) = api.handle(
        "POST",
        "/api/plugins/card-obs/enable",
        &json!({
            "trusted": true,
            "revision": installed["revision"],
            "capabilities": ["hooks:observe", "storage"]
        })
        .to_string(),
    );
    assert_eq!(status, 200, "{body}");

    let card = controller
        .board
        .create_card(&project, "effects", "update calc", 3, &[])
        .unwrap();
    let responses = vec![
        harness::agent::ModelResponse::ToolCalls(vec![harness::agent::ToolCall {
            id: "e1".into(),
            name: "attributed_edit".into(),
            arguments: json!({
                "path": "src/lib.rs",
                "old_string": "pub fn calc() -> i32 { 7 }",
                "new_string": "pub fn calc() -> i32 { 9 }"
            }),
        }]),
        harness::agent::ModelResponse::Text("done".into()),
    ];
    let policy = CardRunPolicy {
        router_builder: Some(Box::new(move || {
            harness::agent::InferenceRouter::new(vec![Box::new(
                harness::agent::ScriptedModel::new(responses.clone()),
            )])
        })),
        ..CardRunPolicy::default()
    };
    let outcome = run_card(&controller, &card.id, &policy).unwrap();
    assert_eq!(outcome.status, "review", "{outcome:?}");

    let attempt_id = controller.board.attempts(&card.id).unwrap()[0].id.clone();
    let effects_db = rusqlite::Connection::open(controller.dir.join("effects.db")).unwrap();
    let recorded: Vec<(String, String)> = effects_db
        .prepare("SELECT intent_id, status FROM effect_records")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(
        recorded
            .iter()
            .any(|(intent, status)| intent == &attempt_id && status == "completed"),
        "expected completed effect for attempt {attempt_id}, got {recorded:?}"
    );
    let receipts = controller.plugins.receipts(Some("card-obs"), 20).unwrap();
    assert!(
        receipts.iter().any(|r| r.event == "tool_result" && r.ok)
            || receipts.iter().any(|r| r.event == "session_start" && r.ok),
        "expected plugin observer receipts during card run, got {receipts:?}"
    );
    let _ = std::fs::remove_dir_all(&pkg_dir);
}

#[test]
fn operator_stop_during_verification_aborts_non_dispatch_runs() {
    let repo = repo_fixture("m45-stop-verify", 0);
    let controller = Arc::new(controller_with(&repo));
    let project = project_with_repo(&controller, &repo);
    let gate_dir = Controller::scratch("m45-stop-verify-gate");
    std::fs::create_dir_all(&gate_dir).unwrap();
    let started = gate_dir.join("started");
    let release = gate_dir.join("release");
    let mut settings = controller.board.project_settings(&project).unwrap();
    settings.sandbox.mode = harness::sandbox::Mode::Off;
    settings.verification_command = Some(format!(
        "touch '{}' && while [ ! -f '{}' ]; do sleep 0.05; done && true",
        started.display(),
        release.display()
    ));
    controller
        .board
        .set_project_settings(&project, &settings)
        .unwrap();
    let card = controller
        .board
        .create_card(&project, "stop verify", "update calc", 3, &[])
        .unwrap();
    let responses = vec![
        harness::agent::ModelResponse::ToolCalls(vec![harness::agent::ToolCall {
            id: "e1".into(),
            name: "attributed_edit".into(),
            arguments: json!({
                "path": "src/lib.rs",
                "old_string": "pub fn calc() -> i32 { 7 }",
                "new_string": "pub fn calc() -> i32 { 11 }"
            }),
        }]),
        harness::agent::ModelResponse::Text("done".into()),
    ];
    let policy = CardRunPolicy {
        router_builder: Some(Box::new(move || {
            harness::agent::InferenceRouter::new(vec![Box::new(
                harness::agent::ScriptedModel::new(responses.clone()),
            )])
        })),
        ..CardRunPolicy::default()
    };
    let runner = controller.clone();
    let card_id = card.id.clone();
    let handle = std::thread::spawn(move || run_card(&runner, &card_id, &policy));
    let deadline = std::time::Instant::now() + TEST_WAIT;
    while !started.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "verification did not start"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    controller.cancel(&card.id).unwrap();
    std::fs::write(&release, "go").unwrap();
    let result = handle.join().unwrap();
    let error = result.expect_err("non-dispatch run must abort when stopped during verification");
    assert!(
        error.contains("stopped the card run during verification"),
        "{error}"
    );
    assert_eq!(
        controller.board.card(&card.id).unwrap().status,
        harness::board::CardStatus::Canceled
    );
    let _ = std::fs::remove_dir_all(&gate_dir);
}
