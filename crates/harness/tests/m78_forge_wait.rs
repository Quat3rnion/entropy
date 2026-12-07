use harness::agent::{
    AgentError, AgentLoop, InferenceRoute, InferenceRouter, ModelAdapter, ModelMessage,
    ModelResponse, ProjectPolicy, RunOptions, ScriptedModel, ToolCall,
};
use harness::board::{BlockKind, CardStatus};
use harness::card_run::{run_card, CardRunPolicy};
use harness::chat_model::ChatEvent;
use harness::controller::Controller;
use harness::fixture::DisposableRepo;
use harness::forge::{
    Change, ChangeState, ChangeStatus, Check, CheckState, Forge, ForgeKind, GitHub, Overall, Scope,
    ScopedToken, Target,
};
use harness::tools::{InteractionContext, ToolContext, ToolRegistry, ToolServices};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[test]
fn mock_status_reports_draft_then_merge_commit() {
    let target = Target::new("owner/repo", "main");
    let forge = GitHub::new(target.clone(), "base".into());
    let token = ScopedToken::new(ForgeKind::GitHub, target.clone(), Scope::Merge);
    let change = Change {
        target,
        base: "base".into(),
        candidate_id: "head".into(),
        files: BTreeMap::new(),
    };
    forge.draft(&token, &change).unwrap();
    assert_eq!(
        forge.status(&token, &change).unwrap().state,
        ChangeState::Draft
    );
    forge.merge(&token, &change).unwrap();
    let status = forge.status(&token, &change).unwrap();
    assert_eq!(status.state, ChangeState::Merged);
    assert_eq!(status.merge_commit.as_deref(), Some("head"));
}

#[test]
fn real_gh_failure_payload_maps_the_job_and_times() {
    let view = serde_json::from_str(include_str!("fixtures/m78-gh-failure-view.json")).unwrap();
    let checks = serde_json::from_str(include_str!("fixtures/m78-gh-failure-checks.json")).unwrap();
    let status = harness::forge_cli::github_status(&view, &checks).unwrap();
    assert_eq!(status.state, ChangeState::Open);
    assert_eq!(status.mergeable, Some(true));
    assert_eq!(status.overall, Overall::Failure);
    assert_eq!(status.head_sha, "aed23987e95fa6e83119a51a611f68d1cdf1cba2");
    assert_eq!(status.checks.len(), 1);
    let check = &status.checks[0];
    assert_eq!(check.name, "test");
    assert_eq!(check.status, CheckState::Failure);
    assert_eq!(check.started_at.as_deref(), Some("2026-12-02T19:36:42Z"));
    assert_eq!(check.finished_at.as_deref(), Some("2026-12-02T19:36:47Z"));
    assert!(check.url.as_ref().unwrap().ends_with("/job/143722593679"));
    let view = serde_json::from_str(include_str!("fixtures/m78-gh-success-view.json")).unwrap();
    let checks = serde_json::from_str(include_str!("fixtures/m78-gh-success-checks.json")).unwrap();
    let status = harness::forge_cli::github_status(&view, &checks).unwrap();
    assert_eq!(status.overall, Overall::Success);
    assert_eq!(status.checks[0].status, CheckState::Success);
}

fn status(state: ChangeState, check: CheckState) -> ChangeStatus {
    let checks = vec![Check {
        name: "unit".into(),
        status: check,
        url: None,
        started_at: None,
        finished_at: None,
    }];
    ChangeStatus {
        state,
        mergeable: Some(true),
        head_sha: "head".into(),
        overall: ChangeStatus::overall(&checks),
        checks,
        review_decision: None,
        merge_commit: (state == ChangeState::Merged).then(|| "merge-commit".into()),
    }
}

fn mock_setup() -> (DisposableRepo, Controller, String, GitHub) {
    let repo = DisposableRepo::new("m78-project");
    repo.git_ok(&[
        "remote",
        "add",
        "origin",
        "https://github.com/owner/repo.git",
    ]);
    let project_root = repo.root.clone();
    let controller = Controller::open_fixture(&Controller::scratch("m78-forge"), 1).unwrap();
    let project = enroll(&controller, &project_root);
    let branch = controller
        .board
        .project(&project)
        .unwrap()
        .default_branch
        .unwrap_or_else(|| "main".into());
    let adapter = GitHub::new(Target::new("owner/repo", branch), "base".into());
    (
        repo,
        controller.with_forge_reader(Arc::new(adapter.clone())),
        project,
        adapter,
    )
}

fn enroll(controller: &Controller, root: &Path) -> String {
    let project = controller.board.create_project("Forge waits").unwrap();
    harness::git_projects::locate(&controller.board, &project.id, root.to_str().unwrap()).unwrap();
    project.id
}

fn scripted(name: &str, args: Value) -> InferenceRouter {
    InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
        ModelResponse::ToolCalls(vec![ToolCall {
            id: "call-1".into(),
            name: name.into(),
            arguments: args,
        }]),
        ModelResponse::Text("Done".into()),
    ]))])
}

fn call(
    controller: &Controller,
    project: &str,
    root: &Path,
    name: &str,
    args: Value,
    observer: Option<&(dyn Fn(ChatEvent) + Sync)>,
) -> Result<Value, AgentError> {
    let ctx = ToolContext {
        root: root.into(),
        workspace: Arc::new(harness::workspace::Workspace::new(root.into())),
        card_id: "m78".into(),
        owner: "worker".into(),
        services: ToolServices {
            project: Some(project.into()),
            ..Default::default()
        },
        board: Some(controller.board.clone()),
        journal: None,
    };
    use harness::tool_permissions::{PermissionSet, ToolPermission};
    if !controller.permissions.saved("worker").unwrap() {
        controller
            .permissions
            .set("worker", &PermissionSet::new(ToolPermission::Allow))
            .unwrap();
    }
    let result = AgentLoop::new(scripted(name, args), ToolRegistry::builtins()).run_with(
        "Run a forge tool",
        ProjectPolicy::scripted(),
        &ctx,
        RunOptions {
            permissions: Some(&controller.permissions),
            observer,
            interactions: Some(InteractionContext {
                controller,
                card_id: None,
                session_id: None,
            }),
            ..Default::default()
        },
    )?;
    Ok(serde_json::from_str(&result[0].result.output).unwrap())
}

#[test]
fn waits_report_failures_tails_and_closed_prs() {
    let (repo, controller, project, mock) = mock_setup();
    mock.set_status("1", status(ChangeState::Open, CheckState::Failure));
    mock.set_failed_log(
        "1",
        "unit",
        &format!("{}assertion failed", "α".repeat(3000)),
    );
    let events = Mutex::new(Vec::new());
    let capture = |event| events.lock().unwrap().push(event);
    let value = call(
        &controller,
        &project,
        &repo.root,
        "forge_wait",
        json!({"pr":"https://github.com/owner/repo/pull/1","for":"checks", "fail_fast":true}),
        Some(&capture),
    )
    .unwrap();
    assert_eq!(value["outcome"], "checks_failed");
    let tail = value["failing_checks"][0]["log_tail"].as_str().unwrap();
    assert!(tail.ends_with("assertion failed") && tail.len() <= 4096);
    assert!(events.lock().unwrap().iter().any(|event| matches!(event,
        ChatEvent::ForgeWait { id, progress } if id == "call-1" && progress["checks"]["failed"] == 1 && progress["pr"] == 1)));
    mock.set_status("1", status(ChangeState::Closed, CheckState::Success));
    let value = call(
        &controller,
        &project,
        &repo.root,
        "forge_wait",
        json!({"pr":1,"for":"either"}),
        None,
    )
    .unwrap();
    assert_eq!(value["outcome"], "closed");
}

#[test]
fn polls_until_success_without_another_model_turn() {
    let (repo, controller, project, mock) = mock_setup();
    mock.set_status("1", status(ChangeState::Open, CheckState::Running));
    let updates = Mutex::new(Vec::new());
    let observe = |event| {
        if let ChatEvent::ForgeWait { progress, .. } = event {
            updates.lock().unwrap().push(progress["overall"].clone());
            mock.set_status("1", status(ChangeState::Open, CheckState::Success));
        }
    };
    let value = call(
        &controller,
        &project,
        &repo.root,
        "forge_wait",
        json!({"pr":1,"for":"checks","timeout_minutes":1}),
        Some(&observe),
    )
    .unwrap();
    assert_eq!(value["outcome"], "checks_passed");
    assert_eq!(
        *updates.lock().unwrap(),
        vec![json!("pending"), json!("success")]
    );
}

#[test]
fn returns_the_last_status_when_the_wait_times_out() {
    let (repo, controller, project, mock) = mock_setup();
    mock.set_status("1", status(ChangeState::Open, CheckState::Queued));
    let value = call(
        &controller,
        &project,
        &repo.root,
        "forge_wait",
        json!({"pr":1,"for":"checks","timeout_minutes":1}),
        None,
    )
    .unwrap();
    assert_eq!(value["outcome"], "timeout");
    assert_eq!(value["checks"][0]["status"], "queued");
}

#[test]
fn stream_chat_emits_a_forge_wait_frame_before_the_tool_result() {
    use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
    use tiny_http::{Header, Response, Server};
    let (_repo, controller, project, forge) = mock_setup();
    forge.set_status("12", status(ChangeState::Open, CheckState::Success));
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let worker = std::thread::spawn(move || {
        for reply in [
            json!({"tool_calls":[{"index":0,"id":"wire-12","type":"function","function":{
                "name":"forge_wait","arguments":"{\"pr\":12,\"for\":\"checks\"}"
            }}]}),
            json!({"content":"Checks passed."}),
        ] {
            let request = server
                .recv_timeout(Duration::from_secs(15))
                .unwrap()
                .unwrap();
            request
                .respond(
                    Response::from_string(format!(
                        "data: {}\n\ndata: [DONE]\n\n",
                        json!({"choices":[{"delta":reply,"message":reply}]})
                    ))
                    .with_header(Header::from_bytes("Content-Type", "text/event-stream").unwrap()),
                )
                .unwrap();
        }
    });
    controller
        .providers
        .create_with_protocol(
            "forge-wire",
            ProviderKind::Local,
            "model-x",
            Some(&base),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    let api = harness::server::Api::new(Arc::new(controller));
    let mut frames = Vec::new();
    api.stream_chat(
        &json!({"project_id":project,"input":"Check PR 12"}).to_string(),
        &mut |event| frames.push(event.to_owned()),
    )
    .unwrap();
    let (index, progress) = frames
        .iter()
        .enumerate()
        .find_map(|(index, frame)| {
            frame
                .strip_prefix("event: forge_wait\ndata: ")
                .map(|payload| (index, payload))
        })
        .unwrap();
    let progress: Value = serde_json::from_str(progress.trim()).unwrap();
    assert_eq!(progress["id"], "wire-12");
    assert_eq!(
        progress["checks"],
        json!({"passed":1,"failed":0,"pending":0,"total":1})
    );
    assert!(frames[index + 1..]
        .iter()
        .any(|frame| frame.starts_with("event: tool_result\n")));
    worker.join().unwrap();
}

#[test]
fn gitlab_rest_maps_pipeline_jobs_and_honors_retry_after() {
    use harness::gitlab::{GitLab, GitLabEndpoints};
    use tiny_http::{Header, Response, Server};
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let worker = std::thread::spawn(move || {
        let replies = [
            ("/api/v4/projects/group%2Frepo/merge_requests/12", 200, None,
                json!({"state":"opened","draft":true,"sha":"mr-head","detailed_merge_status":"draft_status",
                    "head_pipeline":{"id":10,"status":"failed"}}).to_string()),
            ("/api/v4/projects/group%2Frepo/pipelines/10/jobs?per_page=100&page=1", 200, None,
                json!([{"name":"unit","status":"failed","web_url":"https://gitlab.com/group/repo/-/jobs/42"}]).to_string()),
            ("/api/v4/projects/group%2Frepo/jobs/42/trace", 200, None, "test failed".to_string()),
            ("/api/v4/projects/group%2Frepo/merge_requests/12", 429, Some("83"), String::new()),
        ];
        for (path, status, retry, body) in replies {
            let request = server
                .recv_timeout(Duration::from_secs(10))
                .unwrap()
                .unwrap();
            assert_eq!(request.url(), path);
            let mut response = Response::from_string(body).with_status_code(status);
            if let Some(retry) = retry {
                response = response.with_header(Header::from_bytes("Retry-After", retry).unwrap());
            }
            request.respond(response).unwrap();
        }
    });
    let gitlab = GitLab::from_env_with(
        "mock-token",
        GitLabEndpoints {
            api: format!("{base}/api/v4"),
            web: base,
        },
    )
    .unwrap();
    let status = gitlab.status("group/repo", 12).unwrap();
    assert_eq!(
        (status.state, status.head_sha.as_str(), status.overall),
        (ChangeState::Draft, "mr-head", Overall::Failure)
    );
    assert_eq!(status.checks[0].status, CheckState::Failure);
    assert_eq!(
        gitlab
            .failed_log("group/repo", &status.checks[0])
            .unwrap()
            .as_deref(),
        Some("test failed")
    );
    assert_eq!(
        gitlab.status("group/repo", 12),
        Err(harness::forge::ForgeError::RateLimited(
            Duration::from_secs(83)
        ))
    );
    worker.join().unwrap();
}

#[test]
fn project_scope_and_offline_policy_refuse_forge_io() {
    let (repo, controller, project, mock) = mock_setup();
    mock.set_status("1", status(ChangeState::Open, CheckState::Success));
    let foreign = call(
        &controller,
        &project,
        &repo.root,
        "forge_status",
        json!({"pr":"https://github.com/owner/not-our-repo/pull/1"}),
        None,
    )
    .unwrap_err();
    assert!(
        foreign.to_string().contains("project's own remote"),
        "{foreign:?}"
    );
    use harness::tool_permissions::PermissionSet;
    let host_policy: PermissionSet = serde_json::from_value(json!({"default":"deny","rules":[
        {"tool":"forge_status","host":"github.com","permission":"allow"},
        {"tool":"forge_wait","host":"github.com","permission":"deny"}
    ]}))
    .unwrap();
    controller.permissions.set("worker", &host_policy).unwrap();
    assert_eq!(
        call(
            &controller,
            &project,
            &repo.root,
            "forge_status",
            json!({"pr":1}),
            None
        )
        .unwrap()["head_sha"],
        "head"
    );
    assert!(call(
        &controller,
        &project,
        &repo.root,
        "forge_wait",
        json!({"pr":1,"for":"checks"}),
        None
    )
    .unwrap_err()
    .to_string()
    .contains("denied"));
    controller
        .board
        .set_project_settings(
            &project,
            &harness::sandbox::ProjectSettings {
                offline: true,
                ..Default::default()
            },
        )
        .unwrap();
    let offline = call(
        &controller,
        &project,
        &repo.root,
        "forge_status",
        json!({"pr":1}),
        None,
    )
    .unwrap_err();
    assert!(offline.to_string().contains("egress denied"), "{offline:?}");
}

struct CaptureGoal(Arc<Mutex<String>>);

impl ModelAdapter for CaptureGoal {
    fn route(&self) -> InferenceRoute {
        InferenceRoute::Scripted
    }

    fn infer(&self, messages: &[ModelMessage]) -> Result<ModelResponse, AgentError> {
        *self.0.lock().unwrap() = messages
            .iter()
            .find_map(|message| match message {
                ModelMessage::User(goal) => Some(goal.clone()),
                _ => None,
            })
            .unwrap();
        Err(AgentError::ScriptExhausted)
    }
}

#[test]
fn parked_card_releases_capacity_and_sweep_resolves_after_restart() {
    for (condition, state, check, expected, headline) in [
        (
            "checks",
            ChangeState::Open,
            CheckState::Success,
            CardStatus::Ready,
            "checks passed",
        ),
        (
            "either",
            ChangeState::Open,
            CheckState::Failure,
            CardStatus::Ready,
            "checks failed",
        ),
        (
            "merge",
            ChangeState::Merged,
            CheckState::Success,
            CardStatus::Ready,
            "merged",
        ),
        (
            "merge",
            ChangeState::Closed,
            CheckState::Success,
            CardStatus::Blocked,
            "closed without merge",
        ),
        (
            "checks",
            ChangeState::Open,
            CheckState::Queued,
            CardStatus::Blocked,
            "wait timed out",
        ),
    ] {
        let (_repo, controller, project, mock) = mock_setup();
        mock.set_status("12", status(ChangeState::Open, CheckState::Queued));
        mock.set_failed_log("12", "unit", "broken assertion");
        let card = controller
            .board
            .create_card(&project, headline, "", 3, &[])
            .unwrap();
        let policy = CardRunPolicy {
            approval_wait: Some(Duration::ZERO),
            router_builder: Some(Box::new(move || {
                scripted(
                    "forge_wait",
                    json!({"pr":12,"for":condition,"timeout_minutes":3}),
                )
            })),
            ..Default::default()
        };
        let first = run_card(&controller, &card.id, &policy).unwrap();
        assert_eq!(first.status, "waiting_on_forge", "{first:?}");
        assert_eq!(first.checks["checks"]["pending"], 1);
        assert!(controller.board.attempts(&card.id).unwrap()[0]
            .finished_at
            .is_some());
        assert_eq!(
            controller.board.blocks(&card.id).unwrap()[0].kind,
            BlockKind::WaitingOnForge
        );
        assert_eq!(
            run_card(&controller, &card.id, &policy).unwrap().status,
            "waiting_on_forge"
        );
        let other = controller
            .board
            .create_card(&project, "Uses released slot", "", 0, &[])
            .unwrap();
        controller.board.ready(&other.id).unwrap();
        assert!(controller
            .tick_external(&project)
            .unwrap()
            .reserved
            .contains(&other.id));
        let dir = controller.dir.clone();
        drop(controller);
        let controller = Controller::open_fixture(&dir, 1)
            .unwrap()
            .with_forge_reader(Arc::new(mock.clone()));
        mock.set_status("12", status(state, check));
        controller.sweep_forge_waits(chrono::Utc::now()).unwrap();
        assert_eq!(
            controller.board.card(&card.id).unwrap().status,
            CardStatus::Blocked
        );
        let seconds = if check == CheckState::Queued { 181 } else { 61 };
        controller
            .sweep_forge_waits(chrono::Utc::now() + chrono::TimeDelta::seconds(seconds))
            .unwrap();
        assert_eq!(controller.board.card(&card.id).unwrap().status, expected);
        let detail = controller
            .board
            .events(&card.id)
            .unwrap()
            .into_iter()
            .rev()
            .find(|e| e.kind == "forge.wait_resolved" || e.kind == "forge.wait_blocked")
            .unwrap()
            .detail;
        assert!(
            detail.starts_with(&format!("PR #12: {headline}")),
            "{detail}"
        );
        if check == CheckState::Failure {
            assert!(detail.contains("broken assertion"));
        }
        if state == ChangeState::Merged {
            assert!(detail.contains("merge-commit"));
        }
        if expected == CardStatus::Ready {
            controller.release_card(&other.id).unwrap();
            let goal = Arc::new(Mutex::new(String::new()));
            let capture = goal.clone();
            run_card(
                &controller,
                &card.id,
                &CardRunPolicy {
                    router_builder: Some(Box::new(move || {
                        InferenceRouter::new(vec![Box::new(CaptureGoal(capture.clone()))])
                    })),
                    ..Default::default()
                },
            )
            .unwrap();
            assert!(goal.lock().unwrap().contains(&detail));
        }
    }
}

#[test]
#[ignore = "requires the operator-approved GitHub test repo and authenticated gh"]
fn live_forge_tool() {
    let root = std::env::var("M78_LIVE_REPO").unwrap();
    let root = Path::new(&root);
    let controller = Controller::open_fixture(&Controller::scratch("m78-live"), 1).unwrap();
    let project = enroll(&controller, root);
    let pr = std::env::var("M78_PR").unwrap().parse::<u64>().unwrap();
    let condition = std::env::var("M78_CONDITION").unwrap();
    let expected = std::env::var("M78_EXPECT").unwrap();
    let observe = |event| {
        if let ChatEvent::ForgeWait { progress, .. } = event {
            println!("forge_wait event: {progress}");
        }
    };
    let value = call(
        &controller,
        &project,
        root,
        "forge_wait",
        json!({"pr":pr,"for":condition,"fail_fast":true,"timeout_minutes":3}),
        Some(&observe),
    )
    .unwrap();
    println!("forge_wait result: {value}");
    assert_eq!(value["outcome"], expected);
    if expected == "checks_failed" {
        assert!(value["failing_checks"][0]["log_tail"]
            .as_str()
            .unwrap()
            .contains("add failed"));
    }
    if expected == "merged" {
        assert!(value["merge_commit"].is_string());
    }
}
