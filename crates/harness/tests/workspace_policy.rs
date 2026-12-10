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

    // Managed is not enforced yet: every managed run is refused.
    let managed_repo = DisposableRepo::new("workspace-policy-managed-repo");
    let (project, ctx) = project_context(&managed_repo, &controller, "managed refusal");
    patch(&api, &project, json!({"sandbox": {"workspace": "managed"}}));
    let err = shell(&ctx, "echo command-ran").unwrap_err();
    assert!(
        err.contains("managed workspace policy is not enforced"),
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
