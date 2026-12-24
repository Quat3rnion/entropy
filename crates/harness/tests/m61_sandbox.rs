#![cfg(target_os = "linux")]

use harness::agent::{
    AgentLoop, InferenceRouter, ModelResponse, ProjectPolicy, RunOptions, ScriptedModel, ToolCall,
};
use harness::controller::Controller;
use harness::fixture::DisposableRepo;
use harness::server::Api;
use harness::tools::{
    InteractionContext, NetworkPolicy, ToolContext, ToolEgress, ToolRegistry, ToolServices,
};
use harness::workspace::Workspace;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use tiny_http::{Header, Response, Server};

fn context(repo: &DisposableRepo) -> ToolContext<'static> {
    ToolContext {
        root: repo.root.clone(),
        workspace: Arc::new(Workspace::new(repo.root.clone())),
        card_id: "sandbox-fixture".into(),
        owner: "fixture".into(),
        services: ToolServices::default(),
        board: None,
        journal: None,
    }
}

fn shell(ctx: &ToolContext, command: &str) -> Result<String, String> {
    ToolRegistry::builtins()
        .call(
            "managed_shell",
            &json!({"command": command}),
            ctx,
            &ToolEgress {
                policy: NetworkPolicy::Online,
            },
        )
        .map(|result| result.output)
        .map_err(|err| err.to_string())
}

fn settings(api: &Api, project: &str, json: serde_json::Value) -> serde_json::Value {
    let (status, body) = api.handle(
        "PUT",
        &format!("/api/projects/{project}/settings"),
        &json.to_string(),
    );
    assert_eq!(status, 200, "{body}");
    serde_json::from_str(&body).unwrap()
}

fn project_context(
    repo: &DisposableRepo,
    controller: &Controller,
) -> (String, ToolContext<'static>) {
    let project = controller.board.create_project("m61").unwrap().id;
    let mut ctx = context(repo);
    ctx.board = Some(controller.board.clone());
    ctx.services.project = Some(project.clone());
    ctx.services.state_dir = Some(controller.dir.clone());
    (project, ctx)
}

#[test]
fn settings_patch_preserves_omitted_fields_and_put_preserves_instructions() {
    let host = DisposableRepo::new("m61-combined-settings");
    let controller = Arc::new(Controller::open_fixture(&host.path("state"), 1).unwrap());
    let project = controller
        .board
        .create_project("combined settings")
        .unwrap();
    let api = Api::new(controller.clone());
    let route = format!("/api/projects/{}/settings", project.id);
    let call = |method, payload: serde_json::Value| {
        let (status, body) = api.handle(method, &route, &payload.to_string());
        (
            status,
            serde_json::from_str::<serde_json::Value>(&body).unwrap(),
        )
    };

    let (status, original) = call(
        "PUT",
        json!({
            "instructions": ["docs/*.md"],
            "offline": true,
            "local_only": true,
            "sandbox": {"mode": "best_effort", "network": "host", "browser_allowlist": ["localhost:8888"]},
        }),
    );
    assert_eq!(status, 200, "{original}");
    let (status, patched) = call(
        "PATCH",
        json!({"offline": false, "sandbox":{"mode":"required"}}),
    );
    assert_eq!(status, 200, "{patched}");
    assert_eq!(patched["instructions"], original["instructions"]);
    assert_eq!(patched["local_only"], true);
    assert_eq!(patched["offline"], false);
    assert_eq!(patched["sandbox"]["mode"], "required");
    assert_eq!(patched["sandbox"]["network"], "host");
    assert_eq!(
        patched["sandbox"]["browser_allowlist"],
        original["sandbox"]["browser_allowlist"]
    );
    assert_eq!(
        call(
            "PATCH",
            json!({"instructions":["README.md"], "sandbox":{"network":"invalid"}})
        )
        .0,
        400
    );
    assert_eq!(call("GET", json!(null)).1, patched, "no partial write");
    let (status, replaced) = call("PUT", json!({"sandbox":{"mode":"off"}}));
    assert_eq!(status, 200, "{replaced}");
    assert_eq!(replaced["instructions"], original["instructions"]);
    assert_eq!(replaced["local_only"], false);
    assert_eq!(replaced["sandbox"]["network"], "none");
    assert_eq!(replaced["sandbox"]["browser_allowlist"], json!([]));
    assert_eq!(call("GET", json!(null)).1, replaced);
    assert_eq!(
        controller.board.project(&project.id).unwrap().instructions,
        ["docs/*.md"]
    );
}

#[test]
fn managed_shell_cannot_reach_host_files_or_network() {
    let repo = DisposableRepo::new("m61-workspace");
    let host = DisposableRepo::new("m61-host");
    let controller = Controller::open_fixture(&host.root.join("controller"), 1).unwrap();
    let state_canary = controller.dir.join("m61-canary");
    std::fs::write(&state_canary, "synthetic state canary").unwrap();
    let outside = host.root.join("outside");
    let (_, ctx) = project_context(&repo, &controller);

    let listener = Server::http("127.0.0.1:0").unwrap();
    let address = listener.server_addr();
    let server = std::thread::spawn(move || {
        let request = listener.recv_timeout(Duration::from_secs(2)).unwrap();
        if let Some(request) = request {
            request.respond(Response::empty(200)).unwrap();
            true
        } else {
            false
        }
    });
    let command = format!(
        "if (printf fixture > '{}'); then echo host-write; fi; \
         if cat '{}' >/dev/null 2>&1; then echo state-read; fi; \
         if curl --noproxy '*' -fs --max-time 1 http://{address}/; then echo host-network; fi; \
         echo ran",
        outside.display(),
        state_canary.display()
    );
    let result = ToolRegistry::builtins()
        .call(
            "managed_shell",
            &json!({"command": command}),
            &ctx,
            &ToolEgress {
                policy: NetworkPolicy::Online,
            },
        )
        .unwrap();
    let reached_listener = server.join().unwrap();
    assert!(
        result.output.lines().any(|line| line == "ran"),
        "{}",
        result.output
    );
    assert_eq!(
        (
            outside.exists(),
            result.output.contains("state-read"),
            reached_listener
        ),
        (false, false, false),
        "{}",
        result.output
    );
}

#[test]
fn tests_can_use_shared_toolchain_without_host_environment() {
    let repo = DisposableRepo::new("m61-cargo");
    repo.write(
        "Cargo.toml",
        "[package]\nname='m61-fixture'\nversion='0.1.0'\nedition='2021'\n",
    );
    repo.write(
        "src/lib.rs",
        "#[test] fn builds() { assert_eq!(2+2, 4); }\n",
    );
    let output = ToolRegistry::builtins().call("tests", &json!({
        "command": "test \"$HOME\" = /tmp/home && test ! -e /etc/shadow && test -w \"$TMPDIR\" && cargo test --offline --quiet"
    }), &context(&repo), &ToolEgress { policy: NetworkPolicy::Online }).unwrap().output;
    assert!(output.starts_with("exit 0\n"), "{output}");
    assert!(output.contains("1 passed"), "{output}");
    assert!(repo.path("target/debug").is_dir());
}

#[test]
fn worker_preserves_the_selected_rustup_toolchain() {
    const SELECTION: &str = "m61-test-toolchain";
    if std::env::var("RUSTUP_TOOLCHAIN").as_deref() != Ok(SELECTION) {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "worker_preserves_the_selected_rustup_toolchain"])
            .env("RUSTUP_TOOLCHAIN", SELECTION)
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let repo = DisposableRepo::new("m61-toolchain");
    let output = ToolRegistry::builtins()
        .call(
            "tests",
            &json!({"command": "printf '%s\\n' \"$RUSTUP_TOOLCHAIN\" \"$RUSTUP_HOME\" \"$CARGO_HOME\""}),
            &context(&repo),
            &ToolEgress { policy: NetworkPolicy::Online },
        )
        .unwrap()
        .output;
    assert!(
        output.contains("m61-test-toolchain\n/tmp/rustup\n/tmp/cargo"),
        "{output}"
    );
}

#[test]
fn isolated_worktree_git_reads_but_provisioning_runs_no_callbacks() {
    let repo = DisposableRepo::new("m61-linked");
    let host = DisposableRepo::new("m61-git-host");
    let marker = host.path("callback-ran");
    repo.write(".gitattributes", "app.rs filter=fixture\n");
    repo.git_ok(&["add", ".gitattributes"]);
    repo.git_ok(&["commit", "-qm", "add fixture attributes"]);
    repo.git_ok(&[
        "config",
        "filter.fixture.smudge",
        &format!("touch {}; cat", marker.display()),
    ]);
    let worktree =
        harness::execution::WorktreeGuard::create(&repo.root, "m61", "fixture", None).unwrap();
    let checkout = DisposableRepo::wrap(worktree.root.clone());
    let result = ToolRegistry::builtins()
        .call(
            "git_status",
            &json!({}),
            &context(&checkout),
            &ToolEgress {
                policy: NetworkPolicy::Online,
            },
        )
        .unwrap();
    assert!(result.output.is_empty(), "{}", result.output);
    assert!(!marker.exists());
}

#[test]
fn project_settings_control_host_network_and_offline_overrides_it() {
    let repo = DisposableRepo::new("m61-host-network");
    let host = DisposableRepo::new("m61-settings");
    let controller = Arc::new(Controller::open_fixture(&host.root.join("state"), 1).unwrap());
    let (project, ctx) = project_context(&repo, &controller);
    let api = Api::new(controller.clone());
    let (status, body) = api.handle("GET", "/api/sandbox", "");
    let runtime: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(status, 200);
    assert_eq!(runtime["available"], true, "{runtime}");
    assert!(matches!(
        runtime["mechanism"].as_str(),
        Some("bwrap" | "bwrap+landlock")
    ));

    let site = Server::http("127.0.0.1:0").unwrap();
    let command = format!(
        "curl --noproxy '*' -fs --max-time 1 http://{}/; echo status:$?",
        site.server_addr()
    );
    let (listener_guard, done) = std::sync::mpsc::channel::<()>();
    let listener = std::thread::spawn(move || {
        let mut requests = 0;
        while done.try_recv() == Err(std::sync::mpsc::TryRecvError::Empty) {
            if let Some(request) = site.recv_timeout(Duration::from_millis(50)).unwrap() {
                requests += 1;
                request
                    .respond(Response::from_string("local fixture\n"))
                    .unwrap();
            }
        }
        requests
    });
    let output = shell(&ctx, &command).unwrap();
    assert!(
        output.contains("[sandbox network: none; host loopback is not reachable]"),
        "{output}"
    );
    assert!(!output.contains("local fixture"), "{output}");
    let current = settings(&api, &project, json!({"sandbox":{"network":"host"}}));
    assert_eq!(current["sandbox"]["mode"], "required");
    let output = shell(&ctx, &command).unwrap();
    assert!(output.contains("[sandbox network: host]"), "{output}");
    assert!(output.contains("local fixture"), "{output}");
    settings(
        &api,
        &project,
        json!({"offline":true,"sandbox":{"network":"host"}}),
    );
    let output = shell(&ctx, &command).unwrap();
    assert!(
        output.contains("[sandbox network: none (offline);"),
        "{output}"
    );
    assert!(!output.contains("local fixture"), "{output}");
    settings(
        &api,
        &project,
        json!({"local_only":true,"sandbox":{"network":"host"}}),
    );
    let output = shell(&ctx, &command).unwrap();
    assert!(
        output.contains("[sandbox network: none (local-only);"),
        "{output}"
    );
    assert!(!output.contains("local fixture"), "{output}");
    drop(listener_guard);
    assert_eq!(listener.join().unwrap(), 1);
}

#[test]
fn missing_bwrap_modes() {
    const CHILD: &str = "ENTROPY_TEST_M61_MISSING_CHILD";
    if std::env::var_os(CHILD).is_none() {
        // Use a subprocess so other integration tests and worker threads
        // never observe a process-wide environment mutation.
        for local in ["0", "1"] {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "missing_bwrap_modes", "--nocapture"])
                .env(CHILD, "1")
                .env("ENTROPY_LOCAL_APP", local)
                .env("ENTROPY_BWRAP", "/arboretum/entropy-m61-nonexistent-bwrap")
                .status()
                .unwrap();
            assert!(status.success());
        }
        return;
    }
    let host = DisposableRepo::new("m61-missing-host");
    let repo = DisposableRepo::new("m61-missing-repo");
    let controller = Arc::new(Controller::open_fixture(&host.root.join("state"), 1).unwrap());
    let (project, ctx) = project_context(&repo, &controller);
    let api = Api::new(controller);
    let err = shell(&ctx, "echo command-ran").unwrap_err();
    assert!(
        err.contains("worker sandbox required: bwrap unavailable"),
        "{err}"
    );
    settings(&api, &project, json!({"sandbox":{"mode":"best_effort"}}));
    if std::env::var("ENTROPY_LOCAL_APP").as_deref() == Ok("1") {
        let err = shell(&ctx, "echo command-ran").unwrap_err();
        assert!(
            err.contains("worker sandbox required: bwrap unavailable"),
            "{err}"
        );
        return;
    }
    let output = shell(&ctx, "echo command-ran").unwrap();
    assert!(
        output.starts_with("unconfined: bwrap unavailable"),
        "{output}"
    );
    assert!(
        output.contains("[sandbox network: unconfined; network isolation is not enforced]"),
        "{output}"
    );
    assert!(output.contains("command-ran"), "{output}");
    let steps = scripted_shell(&api, &project, &ctx, json!({"command":"echo from-loop"}));
    assert!(steps[0]
        .result
        .output
        .starts_with("unconfined: bwrap unavailable"));
    let mut traces = api.controller.traces.list().unwrap();
    assert!(traces
        .pop()
        .unwrap()
        .events
        .iter()
        .any(|event| event.detail.starts_with("unconfined: bwrap unavailable")));
    settings(&api, &project, json!({"sandbox":{"mode":"off"}}));
    assert!(shell(&ctx, "echo command-ran")
        .unwrap()
        .starts_with("unconfined: project sandbox.mode is off"));
    settings(
        &api,
        &project,
        json!({"offline":true,"sandbox":{"mode":"off"}}),
    );
    assert!(shell(&ctx, "echo command-ran")
        .unwrap_err()
        .contains("worker sandbox required"));
}

fn scripted_shell(
    api: &Api,
    project: &str,
    ctx: &ToolContext<'_>,
    args: serde_json::Value,
) -> Vec<harness::agent::Step> {
    let model = ScriptedModel::new(vec![
        ModelResponse::ToolCalls(vec![ToolCall {
            id: "m61-shell".into(),
            name: "managed_shell".into(),
            arguments: args,
        }]),
        ModelResponse::Text("Done".into()),
    ]);
    AgentLoop::new(
        InferenceRouter::new(vec![Box::new(model)]),
        ToolRegistry::builtins(),
    )
    .run_with(
        project,
        ProjectPolicy::scripted(),
        ctx,
        RunOptions {
            traces: Some(&api.controller.traces),
            interactions: Some(InteractionContext {
                controller: &api.controller,
                card_id: None,
                session_id: None,
            }),
            ..Default::default()
        },
    )
    .unwrap()
}

#[test]
fn secret_env_reaches_only_the_named_worker_command() {
    let host = DisposableRepo::new("m61-secret-host");
    let repo = DisposableRepo::new("m61-secret-workspace");
    let controller = Arc::new(Controller::open_fixture(&host.root.join("state"), 1).unwrap());
    let (project, ctx) = project_context(&repo, &controller);
    let api = Api::new(controller);
    let model = ScriptedModel::new(vec![
        ModelResponse::ToolCalls(vec![ToolCall {
            id: "m61-secret".into(),
            name: "secret_request".into(),
            arguments: json!({"label":"Synthetic credential","reason":"Verify command isolation","env":"TEST_SECRET","save_as":"m61-token"}),
        }]),
        ModelResponse::Text("Done".into()),
    ]);
    AgentLoop::new(
        InferenceRouter::new(vec![Box::new(model)]),
        ToolRegistry::builtins(),
    )
    .run_with(
        &project,
        ProjectPolicy::scripted(),
        &ctx,
        RunOptions {
            interactions: Some(InteractionContext {
                controller: &api.controller,
                card_id: None,
                session_id: None,
            }),
            interaction_wait: Some(Duration::ZERO),
            ..Default::default()
        },
    )
    .unwrap();
    let [interaction]: [harness::interactions::Interaction; 1] = api
        .controller
        .interactions
        .list(harness::interactions::Filter {
            project: Some(&project),
            ..Default::default()
        })
        .unwrap()
        .try_into()
        .unwrap();
    let value = "m61-synthetic-credential";
    let (status, body) = api.handle(
        "POST",
        &format!("/api/interactions/{}/secret", interaction.id),
        &json!({"value":value}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let steps = scripted_shell(
        &api,
        &project,
        &ctx,
        json!({
            "command": "test -n \"$TEST_SECRET\" && printf '%s\\n' \"$TEST_SECRET\"",
            "secret_env":{"TEST_SECRET":"m61-token"}
        }),
    );
    assert!(
        steps[0].result.output.starts_with("exit 0 "),
        "{:?}",
        steps[0].result
    );
    assert!(steps[0].result.output.contains("[REDACTED]"));
    assert!(!steps[0].result.output.contains(value));
    assert!(shell(&ctx, "test -z \"${TEST_SECRET+x}\"")
        .unwrap()
        .starts_with("exit 0 "));
}

#[test]
fn browser_denies_nonpublic_and_controller_destinations() {
    let repo = DisposableRepo::new("m61-browser-denials");
    let browser =
        harness::browser::Browser::with_executable(&repo.root, repo.path("missing-chromium"));
    for host in [
        "127.0.0.1",
        "localhost",
        "10.0.0.1",
        "169.254.1.2",
        "[fd00::1]",
        "[::ffff:127.0.0.1]",
    ] {
        let err = browser
            .call(
                "p",
                None,
                None,
                None,
                &json!({"action":"open","url":format!("http://{host}:5555")}),
                &[],
            )
            .unwrap_err();
        assert!(
            err.contains("blocked non-public destination"),
            "{host}: {err}"
        );
    }
    let err = browser
        .call(
            "p",
            None,
            None,
            None,
            &json!({"action":"open","url":"http://127.0.0.1:8080"}),
            &["127.0.0.1:8080".into()],
        )
        .unwrap_err();
    assert!(err.contains("blocked controller destination"), "{err}");
}

#[test]
fn browser_allowlist_does_not_authorize_a_redirect() {
    assert!(
        harness::browser::find_chromium().is_some(),
        "install Chromium to verify live browser confinement"
    );
    let repo = DisposableRepo::new("m61-browser-redirect");
    let browser = harness::browser::Browser::new(&repo.root);
    let site = Server::http("127.0.0.1:0").unwrap();
    let target = Server::http("127.0.0.1:0").unwrap();
    let address = site.server_addr().to_string();
    let target_url = format!("http://{}/private", target.server_addr());
    let serve = std::thread::spawn(move || {
        for _ in 0..12 {
            let Some(request) = site.recv_timeout(Duration::from_secs(60)).unwrap() else {
                break;
            };
            let redirect = request.url() == "/redirect";
            let response = if redirect {
                Response::from_string("")
                    .with_status_code(302)
                    .with_header(Header::from_bytes("Location", target_url.as_str()).unwrap())
            } else {
                Response::from_string("<title>Allowlisted fixture</title>")
                    .with_header(Header::from_bytes("Content-Type", "text/html").unwrap())
            };
            let _ = request.respond(response);
            if redirect {
                break;
            }
        }
    });
    let open = |path| {
        browser.call(
            "p",
            None,
            None,
            None,
            &json!({
                "action":"open", "url":format!("http://{address}/{path}")
            }),
            std::slice::from_ref(&address),
        )
    };
    let output = open("ok").unwrap();
    assert!(output.contains("Allowlisted fixture"), "{output}");
    let error = open("redirect").unwrap_err();
    assert!(error.contains("blocked non-public destination"), "{error}");
    assert!(target
        .recv_timeout(Duration::from_millis(250))
        .unwrap()
        .is_none());
    serve.join().unwrap();
}
