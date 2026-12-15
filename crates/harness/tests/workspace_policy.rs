//! Workspace policy: the `sandbox.workspace` mode setting, Folder
//! containment at both enforcement seams, and the refuse-don't-fallback
//! rule for surfaces that cannot enforce a policy.
#![cfg(target_os = "linux")]

use harness::controller::Controller;
use harness::fixture::DisposableRepo;
use harness::server::Api;
use harness::tools::{NetworkPolicy, ToolContext, ToolEgress, ToolRegistry, ToolServices};
use harness::workspace::Workspace;
use serde_json::json;
use std::sync::Arc;

fn context(repo: &DisposableRepo) -> ToolContext<'static> {
    ToolContext {
        root: repo.root.clone(),
        workspace: Arc::new(Workspace::new(repo.root.clone())),
        card_id: "workspace-policy-fixture".into(),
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

fn tool(ctx: &ToolContext, name: &str, args: serde_json::Value) -> Result<String, String> {
    ToolRegistry::builtins()
        .call(
            name,
            &args,
            ctx,
            &ToolEgress {
                policy: NetworkPolicy::Online,
            },
        )
        .map(|result| result.output)
        .map_err(|err| err.to_string())
}

fn project_context(
    repo: &DisposableRepo,
    controller: &Controller,
    name: &str,
) -> (String, ToolContext<'static>) {
    let project = controller.board.create_project(name).unwrap().id;
    let mut ctx = context(repo);
    ctx.board = Some(controller.board.clone());
    ctx.services.project = Some(project.clone());
    ctx.services.state_dir = Some(controller.dir.clone());
    (project, ctx)
}

fn patch(api: &Api, project: &str, payload: serde_json::Value) -> serde_json::Value {
    let (status, body) = api.handle(
        "PATCH",
        &format!("/api/projects/{project}/settings"),
        &payload.to_string(),
    );
    assert_eq!(status, 200, "{body}");
    serde_json::from_str(&body).unwrap()
}

fn patch_status(api: &Api, project: &str, payload: serde_json::Value) -> u16 {
    api.handle(
        "PATCH",
        &format!("/api/projects/{project}/settings"),
        &payload.to_string(),
    )
    .0
}

fn put(api: &Api, project: &str, payload: serde_json::Value) -> serde_json::Value {
    let (status, body) = api.handle(
        "PUT",
        &format!("/api/projects/{project}/settings"),
        &payload.to_string(),
    );
    assert_eq!(status, 200, "{body}");
    serde_json::from_str(&body).unwrap()
}

/// A saved project without the workspace setting keeps the legacy default:
/// the key is absent, and the setting round-trips and validates.
#[test]
fn workspace_setting_round_trips_and_validates() {
    let host = DisposableRepo::new("workspace-policy-settings-host");
    let controller = Arc::new(Controller::open_fixture(&host.root.join("state"), 1).unwrap());
    let api = Api::new(controller.clone());
    let settings_repo = DisposableRepo::new("workspace-policy-settings-repo");
    let (project, _) = project_context(&settings_repo, &controller, "settings round trip");

    let (_, body) = api.handle("GET", &format!("/api/projects/{project}/settings"), "");
    let current: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(
        current["sandbox"].get("workspace").is_none(),
        "a legacy project must not expose a workspace policy: {current}"
    );

    let updated = patch(&api, &project, json!({"sandbox": {"workspace": "folder"}}));
    assert_eq!(updated["sandbox"]["workspace"], "folder");
    let updated = patch(&api, &project, json!({"sandbox": {"workspace": "managed"}}));
    assert_eq!(updated["sandbox"]["workspace"], "managed");
    // Explicitly returning to the legacy mode removes the key again.
    let updated = patch(
        &api,
        &project,
        json!({"sandbox": {"workspace": "trusted_local"}}),
    );
    assert!(
        updated["sandbox"].get("workspace").is_none(),
        "trusted_local is the legacy default and is not stored: {updated}"
    );
    assert_eq!(
        patch_status(
            &api,
            &project,
            json!({"sandbox": {"workspace": "unconfined"}})
        ),
        400
    );
    // A full replacement that omits the setting also restores legacy behaviour.
    let replaced = put(&api, &project, json!({"sandbox": {"mode": "off"}}));
    assert!(replaced["sandbox"].get("workspace").is_none());
    // Workspace rules are validated where they are stored: an invalid glob
    // or a relative grant path is rejected instead of stored.
    assert_eq!(
        patch_status(
            &api,
            &project,
            json!({"sandbox": {"workspace_rules": {"read": ["src**x"]}}})
        ),
        400
    );
    assert_eq!(
        patch_status(
            &api,
            &project,
            json!({"sandbox": {"workspace_rules": {"agents": {"scout": {"grants": [
                {"source": "data", "target": "/mnt/data", "write": false}
            ]}}}}})
        ),
        400
    );
    let stored = patch(
        &api,
        &project,
        json!({"sandbox": {"workspace": "managed", "workspace_rules": {"read": ["src/**"], "write": ["src/kept.rs"]}}}),
    );
    assert_eq!(stored["sandbox"]["workspace_rules"]["read"][0], "src/**");
    assert_eq!(
        stored["sandbox"]["workspace_rules"]["write"][0],
        "src/kept.rs"
    );
}

/// Folder refuses a configured run on a surface that cannot enforce it,
/// while the legacy surface keeps its existing unconfined behaviour.
#[test]
fn folder_refuses_a_worker_surface_that_cannot_enforce_it() {
    let host = DisposableRepo::new("workspace-policy-refusal-host");
    let controller = Arc::new(Controller::open_fixture(&host.root.join("state"), 1).unwrap());
    let api = Api::new(controller.clone());

    // Folder plus sandbox.mode off: nothing can enforce the policy, so the
    // run is refused instead of falling back to unconfined execution.
    let off_repo = DisposableRepo::new("workspace-policy-off-repo");
    let (project, ctx) = project_context(&off_repo, &controller, "folder off refusal");
    patch(
        &api,
        &project,
        json!({"sandbox": {"mode": "off", "workspace": "folder"}}),
    );
    let err = shell(&ctx, "echo command-ran").unwrap_err();
    assert!(
        err.contains("folder workspace policy requires worker sandbox enforcement"),
        "{err}"
    );

    // Control: without a workspace policy, mode off keeps the existing
    // unconfined behaviour.
    let legacy_off_repo = DisposableRepo::new("workspace-policy-legacy-off-repo");
    let (project, ctx) = project_context(&legacy_off_repo, &controller, "legacy off control");
    patch(&api, &project, json!({"sandbox": {"mode": "off"}}));
    let output = shell(&ctx, "echo command-ran").unwrap();
    assert!(
        output.starts_with("unconfined: project sandbox.mode is off"),
        "{output}"
    );
}

/// The same missing-bwrap surface runs unconfined for a legacy project but
/// refuses a Folder project. A subprocess isolates the process-wide
/// ENTROPY_BWRAP mutation from other tests.
#[test]
fn folder_refuses_when_bwrap_is_missing_but_legacy_falls_back() {
    const CHILD: &str = "ENTROPY_TEST_WORKSPACE_POLICY_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "folder_refuses_when_bwrap_is_missing_but_legacy_falls_back",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("ENTROPY_LOCAL_APP", "0")
            .env(
                "ENTROPY_BWRAP",
                "/arboretum/entropy-workspace-policy-nonexistent-bwrap",
            )
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let host = DisposableRepo::new("workspace-policy-missing-host");
    let controller = Arc::new(Controller::open_fixture(&host.root.join("state"), 1).unwrap());
    let api = Api::new(controller.clone());

    // Legacy best-effort keeps the existing unconfined fallback.
    let legacy_repo = DisposableRepo::new("workspace-policy-legacy-repo");
    let (legacy_project, legacy_ctx) =
        project_context(&legacy_repo, &controller, "legacy best effort control");
    patch(
        &api,
        &legacy_project,
        json!({"sandbox": {"mode": "best_effort"}}),
    );
    let output = shell(&legacy_ctx, "echo command-ran").unwrap();
    assert!(
        output.starts_with("unconfined: bwrap unavailable"),
        "{output}"
    );

    // The same surface refuses a Folder project.
    let folder_repo = DisposableRepo::new("workspace-policy-folder-missing-repo");
    let (folder_project, folder_ctx) =
        project_context(&folder_repo, &controller, "folder missing bwrap refusal");
    patch(
        &api,
        &folder_project,
        json!({"sandbox": {"mode": "best_effort", "workspace": "folder"}}),
    );
    let err = shell(&folder_ctx, "echo command-ran").unwrap_err();
    assert!(
        err.contains("folder workspace policy cannot run unconfined"),
        "{err}"
    );
}

/// A Folder worker stays inside the selected root: it cannot write to or
/// read host paths outside it, while root writes still work.
#[test]
fn folder_worker_cannot_reach_host_files() {
    let repo = DisposableRepo::new("workspace-policy-folder-repo");
    repo.write("inside.txt", "fixture\n");
    let host = DisposableRepo::new("workspace-policy-folder-host");
    let controller = Arc::new(Controller::open_fixture(&host.root.join("state"), 1).unwrap());
    let state_canary = controller.dir.join("workspace-policy-canary");
    std::fs::write(&state_canary, "synthetic state canary").unwrap();
    let outside = host.root.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("visible.txt"), "outside canary").unwrap();
    let (project, ctx) = project_context(&repo, &controller, "folder containment");
    let api = Api::new(controller.clone());
    patch(&api, &project, json!({"sandbox": {"workspace": "folder"}}));

    let command = format!(
        "if (printf folder > '{}'); then echo host-write; fi; \
         if cat '{}' >/dev/null 2>&1; then echo state-read; fi; \
         if cat '{}' >/dev/null 2>&1; then echo outside-read; fi; \
         if (printf folder > ./inside-probe && rm ./inside-probe); then echo inside-write; fi; \
         echo ran",
        outside.join("folder-canary").display(),
        state_canary.display(),
        outside.join("visible.txt").display()
    );
    let output = shell(&ctx, &command).unwrap();
    assert!(output.contains("ran"), "{}", output);
    assert!(
        !output.contains("host-write")
            && !output.contains("state-read")
            && !output.contains("outside-read"),
        "{}",
        output
    );
    assert!(output.contains("inside-write"), "{}", output);
    assert!(!outside.join("folder-canary").exists());
}

/// File tools stay inside the Folder root: escaping paths and symlinks are
/// refused, and in-root reads still work.
#[test]
fn folder_file_tools_stay_inside_the_root() {
    let repo = DisposableRepo::new("workspace-policy-file-tools-repo");
    repo.write("inside.txt", "fixture\n");
    let host = DisposableRepo::new("workspace-policy-file-tools-host");
    let outside_file = host.root.join("outside-secret.txt");
    std::fs::write(&outside_file, "outside secret\n").unwrap();
    std::os::unix::fs::symlink(&outside_file, repo.path("escape-link")).unwrap();
    let controller = Arc::new(Controller::open_fixture(&host.root.join("state"), 1).unwrap());
    let api = Api::new(controller.clone());
    let (project, ctx) = project_context(&repo, &controller, "folder file tools");
    patch(&api, &project, json!({"sandbox": {"workspace": "folder"}}));

    // A path with .. escapes the root and is refused.
    let err = tool(&ctx, "read", json!({"path": "../../etc/passwd"})).unwrap_err();
    assert!(err.contains("relative to the workspace"), "{err}");
    // A symlink that resolves outside the root is refused.
    let err = tool(&ctx, "read", json!({"path": "escape-link"})).unwrap_err();
    assert!(err.contains("escapes the workspace"), "{err}");
    std::os::unix::fs::symlink(&host.root, repo.path("outside-dir")).unwrap();
    assert!(tool(
        &ctx,
        "attributed_edit",
        json!({"path":"outside-dir/new.rs","after":"new"})
    )
    .is_err());
    assert!(!host.path("new.rs").exists());
    // An edit cannot write outside the root either.
    let err = tool(
        &ctx,
        "attributed_edit",
        json!({"path": "../outside-secret.txt", "old_string": "x", "new_string": "y"}),
    )
    .unwrap_err();
    assert!(
        err.contains("escapes the workspace") || err.contains("relative to the workspace"),
        "{err}"
    );
    // In-root reads still work.
    let output = tool(&ctx, "read", json!({"path": "inside.txt"})).unwrap();
    assert!(output.contains("fixture"), "{output}");
}

/// Managed narrows the worker subprocess and the file tools to the
/// configured read and write allowlists. Deny wins: a readable path is
/// not writable unless the write allowlist also matches it.
#[test]
fn managed_allowlists_narrow_worker_and_file_tools() {
    let repo = DisposableRepo::new("workspace-policy-managed-narrow-repo");
    repo.write("src/kept.rs", "kept\n");
    repo.write("src/hidden.rs", "hidden\n");
    repo.write("outside.txt", "needle outside\n");
    repo.write("src/code.rs", "struct Widget;\n");
    repo.write("outside-code.rs", "struct OutsideWidget;\n");
    let host = DisposableRepo::new("workspace-policy-managed-narrow-host");
    let controller = Arc::new(Controller::open_fixture(&host.root.join("state"), 1).unwrap());
    let api = Api::new(controller.clone());
    let (project, mut ctx) = project_context(&repo, &controller, "managed narrowing");
    ctx.services.agent = Some("scout".into());
    patch(
        &api,
        &project,
        json!({
            "sandbox": {
                "workspace": "managed",
                "workspace_rules": {
                    "read": ["src/**"],
                    "write": ["src/kept.rs"]
                }
            }
        }),
    );

    // Worker seam: allowed reads and the allowed write work; everything
    // else is unreadable or unwritable inside the sandbox. The shell tool
    // rewinds unclaimed writes after the run, so the allowed write is
    // verified inside the sandbox itself.
    let command = "if cat src/kept.rs >/dev/null 2>&1; then echo read-kept; fi; \
        if cat src/hidden.rs >/dev/null 2>&1; then echo read-hidden; fi; \
        if cat outside.txt >/dev/null 2>&1; then echo read-outside; fi; \
        if (printf x > src/kept.rs && [ \"$(cat src/kept.rs)\" = x ]) 2>/dev/null; then echo write-kept; fi; \
        if (printf x > src/hidden.rs) 2>/dev/null; then echo write-hidden; fi; \
        if (printf x > src/new.rs) 2>/dev/null; then echo write-new; fi; \
        echo ran";
    let output = shell(&ctx, command).unwrap();
    assert!(
        output.contains("ran") && output.contains("read-kept") && output.contains("write-kept"),
        "{output}"
    );
    assert!(
        !output.contains("read-outside") && !output.contains("write-new"),
        "{output}"
    );
    // src/hidden.rs is inside the read allowlist but the write allowlist
    // denies it: deny wins, the write never lands.
    assert!(!output.contains("write-hidden"), "{output}");
    assert!(std::fs::read_to_string(repo.path("src/hidden.rs"))
        .unwrap()
        .contains("hidden"));
    assert!(!repo.path("src/new.rs").exists());
    assert!(tool(
        &ctx,
        "attributed_edit",
        json!({"path":"src/new.rs","after":"new"})
    )
    .is_err());
    assert!(!repo.path("src/new.rs").exists());

    // File-tool seam: the same allowlist governs reads, edits, glob, grep
    // and symbol results.
    let err = tool(&ctx, "read", json!({"path": "outside.txt"})).unwrap_err();
    assert!(err.contains("workspace policy"), "{err}");
    let output = tool(&ctx, "read", json!({"path": "src/kept.rs"})).unwrap();
    assert!(output.contains("kept"), "{output}");
    let err = tool(
        &ctx,
        "attributed_edit",
        json!({"path": "src/hidden.rs", "old_string": "hidden", "new_string": "shown"}),
    )
    .unwrap_err();
    assert!(err.contains("workspace policy"), "{err}");
    let glob = tool(&ctx, "glob", json!({"pattern": "**/*"})).unwrap();
    assert!(glob.contains("src/kept.rs"), "{glob}");
    assert!(!glob.contains("outside.txt"), "{glob}");
    let grep = tool(
        &ctx,
        "grep",
        json!({"pattern": "needle", "mode": "files_with_matches"}),
    )
    .unwrap();
    assert!(!grep.contains("outside.txt"), "{grep}");
    let symbol = tool(&ctx, "symbol_navigation", json!({"pattern": "struct"})).unwrap();
    assert!(symbol.contains("src/code.rs"), "{symbol}");
    assert!(!symbol.contains("outside-code.rs"), "{symbol}");
}

/// Managed host grants: a grant must fall under an owner-eligible host
/// root, defaults to read-only, and a write grant needs explicit opt-in
/// and runs outside plan mode. Mounted content never joins the Git patch.
#[test]
fn managed_grants_mount_host_roots_with_explicit_writes() {
    let repo = DisposableRepo::new("workspace-policy-grants-repo");
    repo.write("inside.txt", "fixture\n");
    let host = DisposableRepo::new("workspace-policy-grants-host");
    let roots = host.root.join("roots");
    std::fs::create_dir_all(&roots).unwrap();
    let read_source = roots.join("read-data");
    std::fs::create_dir_all(&read_source).unwrap();
    std::fs::write(read_source.join("seed.txt"), "seed data\n").unwrap();
    let write_source = roots.join("write-data");
    std::fs::create_dir_all(&write_source).unwrap();
    let unrooted = host.root.join("unrooted");
    std::fs::create_dir_all(&unrooted).unwrap();

    let controller = Arc::new(Controller::open_fixture(&host.root.join("state"), 1).unwrap());
    let api = Api::new(controller.clone());
    let (project, mut ctx) = project_context(&repo, &controller, "managed grants");
    ctx.services.agent = Some("scout".into());

    // The owner sets the eligible host roots (Admin route).
    let (status, body) = api.handle(
        "PUT",
        "/api/workspace/roots",
        &json!({"roots": [roots.display().to_string()]}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let (status, body) = api.handle("GET", "/api/workspace/roots", "");
    assert_eq!(status, 200, "{body}");
    let listed: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(listed["roots"].as_array().unwrap().len(), 1);

    let grants = json!({"agents": {"scout": {"grants": [
        {"source": read_source.display().to_string(), "target": "/mnt/grant-read", "write": false},
        {"source": write_source.display().to_string(), "target": "/mnt/grant-write", "write": true}
    ]}}});
    patch(
        &api,
        &project,
        json!({"sandbox": {"workspace": "managed", "workspace_rules": grants}}),
    );

    let output = shell(
        &ctx,
        "if cat /mnt/grant-read/seed.txt >/dev/null 2>&1; then echo read-grant; fi; \
         if (printf x > /mnt/grant-read/new.txt) 2>/dev/null; then echo write-readonly-grant; fi; \
         if (printf x > /mnt/grant-write/new.txt) 2>/dev/null; then echo write-grant; fi; \
         echo ran",
    )
    .unwrap();
    assert!(
        output.contains("read-grant") && output.contains("write-grant"),
        "{output}"
    );
    // The default read-only grant cannot be written even though the path
    // exists in the sandbox.
    assert!(!output.contains("write-readonly-grant"), "{output}");
    // The opt-in write reached the host source and stayed out of the repo.
    assert!(write_source.join("new.txt").exists());
    assert!(!repo.path("mnt").exists());

    // Plan mode makes even an opt-in write grant read-only.
    patch(&api, &project, json!({"plan_mode": true}));
    let output = shell(
        &ctx,
        "if (printf y > /mnt/grant-write/plan.txt) 2>/dev/null; then echo wrote; else echo refused; fi; \
         echo ran",
    )
    .unwrap();
    assert!(output.contains("refused"), "{output}");
    assert!(!write_source.join("plan.txt").exists());
    patch(&api, &project, json!({"plan_mode": false}));

    // A grant target inside the workspace would join the Git patch: refuse.
    let rules = json!({"agents": {"scout": {"grants": [
        {"source": read_source.display().to_string(), "target": repo.root.display().to_string(), "write": false}
    ]}}});
    patch(
        &api,
        &project,
        json!({"sandbox": {"workspace": "managed", "workspace_rules": rules}}),
    );
    let err = shell(&ctx, "echo ran").unwrap_err();
    assert!(err.contains("inside the workspace"), "{err}");

    // A grant outside every eligible host root is refused.
    let rules = json!({"agents": {"scout": {"grants": [
        {"source": unrooted.display().to_string(), "target": "/mnt/unrooted", "write": false}
    ]}}});
    patch(
        &api,
        &project,
        json!({"sandbox": {"workspace": "managed", "workspace_rules": rules}}),
    );
    let err = shell(&ctx, "echo ran").unwrap_err();
    assert!(err.contains("eligible host roots"), "{err}");
}

/// Managed refuses a configured run on a surface that cannot enforce it,
/// exactly like Folder: never an unconfined fallback.
#[test]
fn managed_refuses_a_worker_surface_that_cannot_enforce_it() {
    let host = DisposableRepo::new("workspace-policy-managed-refusal-host");
    let controller = Arc::new(Controller::open_fixture(&host.root.join("state"), 1).unwrap());
    let api = Api::new(controller.clone());
    let repo = DisposableRepo::new("workspace-policy-managed-refusal-repo");
    let (project, ctx) = project_context(&repo, &controller, "managed off refusal");
    patch(
        &api,
        &project,
        json!({"sandbox": {"mode": "off", "workspace": "managed"}}),
    );
    let err = shell(&ctx, "echo command-ran").unwrap_err();
    assert!(err.contains("managed workspace policy"), "{err}");
}
