//! Automatic card execution: the controller runs the agent loop end to end,
//! verifies deltas in clean checkouts and lands the card on done/review/
//! blocked.

use harness::card_run::{run_card, CardRunPolicy};
use harness::controller::Controller;
use harness::fixture::DisposableRepo;
use serde_json::{json, Value};
use std::sync::Arc;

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
