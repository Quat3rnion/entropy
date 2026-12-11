//! LSP diagnostics for agents: real server lifecycle, bounded waits, honest
//! states, settings API and agent tool use.

use harness::agent::{
    AgentLoop, InferenceRouter, ModelResponse, ProjectPolicy, RunOptions, ScriptedModel, ToolCall,
};
use harness::board::Board;
use harness::controller::Controller;
use harness::fixture::DisposableRepo;
use harness::journal::Journal;
use harness::lsp::LanguageOverride;
use harness::server::Api;
use harness::tools::{ToolContext, ToolEgress, ToolRegistry, ToolServices};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn parsed(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

fn context<'a>(repo: &DisposableRepo, controller: &'a Arc<Controller>) -> ToolContext<'a> {
    ToolContext {
        root: repo.root.clone(),
        workspace: Arc::new(harness::workspace::Workspace::new(repo.root.clone())),
        card_id: "card-1".to_string(),
        owner: "A".to_string(),
        services: ToolServices {
            lsp: Some(controller.lsp.clone()),
            ..ToolServices::default()
        },
        board: Some(Arc::new(Board::open_in_memory().unwrap())),
        journal: Some(Arc::new(Journal::open_in_memory().unwrap())),
    }
}

fn context_without_lsp(repo: &DisposableRepo) -> ToolContext<'_> {
    ToolContext {
        root: repo.root.clone(),
        workspace: Arc::new(harness::workspace::Workspace::new(repo.root.clone())),
        card_id: "card-1".to_string(),
        owner: "A".to_string(),
        services: ToolServices::default(),
        board: None,
        journal: None,
    }
}

fn await_diagnostics(mut read: impl FnMut() -> String, ready: impl Fn(&str) -> bool) -> String {
    // The first analysis of a cold host takes longer than one bounded wait,
    // and an early empty publication is not a result. Retry the tool until
    // it reports real diagnostics; the cached server keeps its analysis in
    // flight between attempts instead of restarting from zero.
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let output = read();
        if ready(&output) || Instant::now() >= deadline {
            return output;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn has_type_error(output: &str) -> bool {
    output.contains("status: ok") && output.contains("expected") && output.contains("error [rustc]")
}

#[test]
fn settings_api_lists_servers_with_install_status_and_overrides() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m38-lsp-api"), 1).unwrap());
    let api = Api::new(controller.clone());

    let (status, body) = api.handle("GET", "/api/lsp", "");
    assert_eq!(status, 200, "{body}");
    let servers = parsed(&body)["servers"].as_array().unwrap().clone();
    // States are explicit: installed / missing / disabled, never a bare flag.
    assert!(servers.iter().all(|row| matches!(
        row["state"].as_str(),
        Some("installed") | Some("missing") | Some("disabled")
    )));
    assert!(!servers.is_empty());
    let rust = servers
        .iter()
        .find(|row| row["language"] == "rust")
        .expect("rust is in the registry");
    assert_eq!(rust["command"], "rust-analyzer");
    // A resolved program does not need an install hint.
    assert_eq!(rust["installed"], true, "{rust}");
    assert!(rust["prerequisite"].as_str().unwrap().contains("toolchain"));
    // This host has rust-analyzer installed; the resolved path must exist.
    assert_eq!(rust["installed"], true);
    assert!(
        std::path::Path::new(rust["resolved_path"].as_str().unwrap_or("")).exists(),
        "rust-analyzer resolved path should exist: {rust}"
    );

    let ts = servers
        .iter()
        .find(|row| row["language"] == "typescript")
        .unwrap();
    if ts["installed"] == false {
        match ts["lookup_issue"].as_str() {
            Some("permission_denied" | "not_executable") => {
                assert!(ts["install_hint"].is_null(), "{ts}");
            }
            None => assert!(ts["install_hint"].as_str().unwrap().contains("npm")),
            Some(issue) => panic!("unknown lookup issue: {issue}"),
        }
    }

    // An override changes the command and disables a language.
    let (status, body) = api.handle(
        "PUT",
        "/api/lsp/rust",
        &json!({"command": "/usr/lib/rustup/bin/rust-analyzer", "enabled": true}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let (_, body) = api.handle("GET", "/api/lsp", "");
    let overrides = parsed(&body)["overrides"].as_array().unwrap().clone();
    assert!(overrides
        .iter()
        .any(|row| row["language"] == "rust" && row["enabled"] == true));

    let (status, _) = api.handle(
        "PUT",
        "/api/lsp/brainfuck",
        &json!({"enabled": true}).to_string(),
    );
    assert_eq!(status, 400, "unknown languages are refused");

    // Disabling hides the server from resolution.
    controller
        .lsp
        .set_override(&LanguageOverride {
            language: "cpp".to_string(),
            command: None,
            enabled: false,
        })
        .unwrap();
    assert!(controller.lsp.effective("cpp").is_none());
    assert!(controller.lsp.effective("c").is_some());
    let (_, body) = api.handle("GET", "/api/lsp", "");
    let servers = parsed(&body)["servers"].as_array().unwrap().clone();
    let cpp = servers.iter().find(|row| row["language"] == "cpp").unwrap();
    assert_eq!(cpp["state"], "disabled", "{cpp}");
    assert!(
        cpp["install_hint"].is_null(),
        "a disabled server is not missing; no install hint: {cpp}"
    );
    // An empty-string override clears instead of saving a broken command.
    api.handle(
        "PUT",
        "/api/lsp/c",
        &json!({"command": "   ", "enabled": true}).to_string(),
    );
    let (_, body) = api.handle("GET", "/api/lsp", "");
    let overrides = parsed(&body)["overrides"].as_array().unwrap().clone();
    assert!(
        overrides.iter().all(|row| row["command"] != json!("")),
        "empty commands are cleared, not stored: {overrides:?}"
    );
}

#[test]
#[cfg(unix)]
fn settings_api_rechecks_language_server_access_without_running_it() {
    use std::fs;
    use std::os::unix::fs::{symlink, PermissionsExt};

    let root = Controller::scratch("m38-lsp-lookup");
    let controller = Arc::new(Controller::open_fixture(&root, 1).unwrap());
    let api = Api::new(controller.clone());
    let modules = root.join("fixture-module");
    fs::create_dir(&modules).unwrap();
    let target = modules.join("cli");
    let link = root.join("typescript-language-server");
    let marker = root.join("executed");
    fs::write(
        &target,
        format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
    )
    .unwrap();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
    symlink(&target, &link).unwrap();
    let (status, body) = api.handle(
        "PUT",
        "/api/lsp/typescript",
        &json!({"command": link, "enabled": true}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let row = || {
        let (status, body) = api.handle("GET", "/api/lsp", "");
        assert_eq!(status, 200, "{body}");
        parsed(&body)["servers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["language"] == "typescript")
            .unwrap()
            .clone()
    };
    let non_executable = row();
    assert_eq!(non_executable["state"], "missing", "{non_executable}");
    assert_eq!(non_executable["lookup_issue"], "not_executable");
    assert_eq!(non_executable["install_hint"], Value::Null);
    assert!(controller.lsp.resolve_command("typescript").is_err());

    fs::set_permissions(&target, fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(&modules, fs::Permissions::from_mode(0o000)).unwrap();
    let inaccessible = row();
    let metadata = fs::metadata(&link);
    fs::set_permissions(&modules, fs::Permissions::from_mode(0o700)).unwrap();
    // A privileged runner can still traverse mode 000; this case requires
    // the same unprivileged permissions as the running controller.
    if metadata.is_err_and(|error| error.kind() == std::io::ErrorKind::PermissionDenied) {
        assert_eq!(inaccessible["state"], "missing", "{inaccessible}");
        assert_eq!(inaccessible["lookup_issue"], "permission_denied");
        assert_eq!(inaccessible["install_hint"], Value::Null);
    }

    let found = row();
    assert_eq!(found["state"], "installed", "{found}");
    assert_eq!(found["resolved_path"], json!(link));
    assert!(found.get("lookup_issue").is_none());
    assert!(!marker.exists(), "checking must not launch the server");
}

#[test]
fn lsp_diagnostics_report_real_errors_from_rust_analyzer() {
    let repo = DisposableRepo::new("m38-lsp");
    // A minimal cargo project so rust-analyzer has crate context; files
    // outside a crate are never analysed.
    std::fs::create_dir_all(repo.root.join("src")).unwrap();
    std::fs::write(
        repo.root.join("Cargo.toml"),
        "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::write(repo.root.join("src/lib.rs"), "mod broken;\nmod clean;\n").unwrap();
    std::fs::write(
        repo.root.join("src/broken.rs"),
        "pub fn broken() -> i32 { \"not a number\" }\n",
    )
    .unwrap();
    std::fs::write(
        repo.root.join("src/clean.rs"),
        "pub fn fine() -> i32 { 1 }\n",
    )
    .unwrap();
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m38-lsp-run"), 1).unwrap());
    let ctx = context(&repo, &controller);
    let registry = ToolRegistry::builtins();

    let diagnose = |path| {
        registry
            .call(
                "diagnostics",
                &json!({"path": path}),
                &ctx,
                &ToolEgress {
                    policy: harness::tools::NetworkPolicy::Offline,
                },
            )
            .expect("rust-analyzer is installed on this host")
            .output
    };
    let output = await_diagnostics(|| diagnose("src/broken.rs"), has_type_error);
    assert!(output.contains("src/broken.rs"), "{output}");
    assert!(
        output.contains("status: ok"),
        "rust-analyzer should diagnose a crate member: {output}"
    );
    assert!(
        has_type_error(&output),
        "a real type error must be reported: {output}"
    );

    // A clean file must receive a publication, not time out as pending.
    let clean =
        |output: &str| output.contains("status: ok") && output.contains("no diagnostics reported");
    let output = await_diagnostics(|| diagnose("src/clean.rs"), clean);
    assert!(output.contains("src/clean.rs"), "{output}");
    assert!(
        clean(&output),
        "a valid file should come back clean: {output}"
    );
}

#[test]
fn unavailable_states_are_honest_not_fake_clean() {
    let repo = DisposableRepo::new("m38-unavailable");
    std::fs::write(
        repo.root.join("server.ts"),
        "const x: number = \"wrong\";\n",
    )
    .unwrap();
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m38-unavail"), 1).unwrap());
    // Force the TypeScript server to a path that does not exist.
    controller
        .lsp
        .set_override(&LanguageOverride {
            language: "typescript".to_string(),
            command: Some("/definitely/not/installed/ts-server".to_string()),
            enabled: true,
        })
        .unwrap();
    let ctx = context(&repo, &controller);
    let registry = ToolRegistry::builtins();

    let err = registry
        .call(
            "diagnostics",
            &json!({"path": "server.ts"}),
            &ctx,
            &ToolEgress {
                policy: harness::tools::NetworkPolicy::Offline,
            },
        )
        .unwrap_err()
        .to_string();
    assert!(err.contains("not installed"), "{err}");
    assert!(
        err.contains("npm install -g typescript-language-server"),
        "{err}"
    );

    // Disabling the language reports unavailability, not an error.
    controller
        .lsp
        .set_override(&LanguageOverride {
            language: "typescript".to_string(),
            command: None,
            enabled: false,
        })
        .unwrap();
    let err = registry
        .call(
            "diagnostics",
            &json!({"path": "server.ts"}),
            &ctx,
            &ToolEgress {
                policy: harness::tools::NetworkPolicy::Offline,
            },
        )
        .unwrap_err()
        .to_string();
    assert!(err.contains("no language server"), "{err}");

    // Unknown extensions have no language at all.
    std::fs::write(repo.root.join("data.weird"), "?").unwrap();
    let err = registry
        .call(
            "diagnostics",
            &json!({"path": "data.weird"}),
            &ctx,
            &ToolEgress {
                policy: harness::tools::NetworkPolicy::Offline,
            },
        )
        .unwrap_err()
        .to_string();
    assert!(err.contains("no language server"), "{err}");

    // Paths cannot escape the workspace.
    let err = registry
        .call(
            "diagnostics",
            &json!({"path": "../../etc/passwd"}),
            &ctx,
            &ToolEgress {
                policy: harness::tools::NetworkPolicy::Offline,
            },
        )
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("escapes the workspace") || err.contains("no such file"),
        "{err}"
    );
}

#[test]
fn without_lsp_settings_the_tool_says_so() {
    let repo = DisposableRepo::new("m38-nolsp");
    std::fs::write(repo.root.join("app.rs"), "fn main() {}\n").unwrap();
    let ctx = context_without_lsp(&repo);
    let err = ToolRegistry::builtins()
        .call(
            "diagnostics",
            &json!({"path": "app.rs"}),
            &ctx,
            &ToolEgress {
                policy: harness::tools::NetworkPolicy::Offline,
            },
        )
        .unwrap_err()
        .to_string();
    assert!(err.contains("no LSP settings"), "{err}");
}

#[test]
fn the_agent_loop_sees_lsp_diagnostics_after_an_edit() {
    let repo = DisposableRepo::new("m38-loop");
    std::fs::create_dir_all(repo.root.join("src")).unwrap();
    std::fs::write(
        repo.root.join("Cargo.toml"),
        "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m38-loop-ctl"), 1).unwrap());
    let run = || {
        // Repeat the same edit and diagnostics sequence, not just the probe
        // on a file that a previous run already changed.
        std::fs::write(repo.root.join("src/lib.rs"), "pub fn old() -> i32 { 1 }\n").unwrap();
        let ctx = context(&repo, &controller);
        ctx.workspace.claim("src/lib.rs", "A").unwrap();
        let script = vec![
            ModelResponse::ToolCalls(vec![ToolCall {
                id: "c1".to_string(),
                name: "attributed_edit".to_string(),
                arguments: json!({
                    "path": "src/lib.rs",
                    "old_string": "pub fn old() -> i32 { 1 }",
                    "new_string": "pub fn old() -> i32 { \"not a number\" }"
                }),
            }]),
            // Diagnostics depend on the edit, so they belong to the next turn.
            ModelResponse::ToolCalls(vec![ToolCall {
                id: "c2".to_string(),
                name: "diagnostics".to_string(),
                arguments: json!({"path": "src/lib.rs"}),
            }]),
            ModelResponse::Text("done".to_string()),
        ];
        let loop_ = AgentLoop::new(
            InferenceRouter::new(vec![Box::new(ScriptedModel::new(script))]),
            ToolRegistry::builtins(),
        );
        let steps = loop_
            .run_with(
                "change the return type",
                ProjectPolicy::scripted(),
                &ctx,
                RunOptions::default(),
            )
            .unwrap();
        assert_eq!(steps.len(), 2);
        steps.into_iter().nth(1).unwrap().result.output
    };
    let diagnostics = await_diagnostics(run, has_type_error);
    assert!(diagnostics.contains("src/lib.rs"), "{}", diagnostics);
    assert!(
        has_type_error(&diagnostics),
        "the edit introduced a type error the agent can see: {diagnostics}"
    );
}
