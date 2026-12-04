use harness::controller::Controller;
use harness::fixture::DisposableRepo;
use harness::plugin_api::{PluginManifest, PluginScope};
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
use harness::sandbox::ProjectSettings;
use harness::server::Api;
use harness::tool_permissions::{PermissionSet, ToolPermission};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tiny_http::{Response, Server};

const PLUGIN: &str = "hook-http-probe";

fn with_projects(recipe: bool, mut run: impl FnMut(&Arc<Controller>, &str, &str)) {
    let state = Controller::scratch("offline-tool-call-hooks");
    let repo = DisposableRepo::new("offline-tool-call-hooks");
    let controller = Arc::new(Controller::open_fixture(&state, 1).unwrap());
    let server = Server::http("127.0.0.1:0").unwrap();
    controller
        .providers
        .create_with_protocol(
            "fixture",
            ProviderKind::Local,
            "fixture",
            Some(&format!("http://{}", server.server_addr())),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    controller
        .permissions
        .set("orchestrator", &PermissionSet::new(ToolPermission::Allow))
        .unwrap();
    let capabilities = vec!["hooks:control".into(), "http:fetch".into()];
    // An invalid URL distinguishes a callable SDK function from a missing
    // capability without accessing the network.
    controller
        .plugins
        .upsert(
            &PluginManifest {
                id: PLUGIN.into(),
                name: "Hook HTTP probe".into(),
                version: "1.0.0".into(),
                description: "Check the HTTP capability of a tool_call hook".into(),
                capabilities: capabilities.clone(),
                scope: PluginScope::Global,
                settings: vec![],
            },
            r#"function setup(e)
                e.before({event="tool_call", handler=function()
                    local ok, err = pcall(e.http, {url="invalid"})
                    local message = tostring(err)
                    local reason = "unexpected HTTP probe result: " .. message
                    if not ok and message:find("url must start with", 1, true) then
                        reason = "hook HTTP allowed"
                    elseif not ok and not e.http then
                        reason = "hook HTTP refused"
                    end
                    return {block=true, reason=reason}
                end})
            end"#,
            &json!({}),
        )
        .unwrap();
    controller
        .plugins
        .enable(PLUGIN, true, &capabilities)
        .unwrap();

    repo.write(".entropy/commands/probe.md", "!`true`");
    repo.write(
        ".entropy/recipes/probe.toml",
        r#"name = "probe"
version = 1
description = "Run the hook fixture"
agent = "orchestrator"
prompt = "Prepare the check"
tools = ["managed_shell"]
[checks]
probe = "true"
"#,
    );

    for (index, (mode, offline, local_only, expected)) in [
        ("online", false, false, "hook HTTP allowed"),
        ("offline", true, false, "hook HTTP refused"),
        ("local-only", false, true, "hook HTTP refused"),
    ]
    .into_iter()
    .enumerate()
    {
        let project = controller.board.create_project(mode).unwrap().id;
        harness::git_projects::locate(&controller.board, &project, repo.root.to_str().unwrap())
            .unwrap();
        let settings = ProjectSettings {
            offline,
            local_only,
            ..Default::default()
        };
        if recipe {
            // Offline recipes refuse inference. Take the project offline after
            // the model request but before the runtime reaches the check.
            controller
                .board
                .set_project_settings(
                    &project,
                    &ProjectSettings {
                        offline: false,
                        ..settings.clone()
                    },
                )
                .unwrap();
            std::thread::scope(|scope| {
                let provider = scope.spawn(|| {
                    let request = server
                        .recv_timeout(Duration::from_secs(10))
                        .unwrap()
                        .expect("recipe model request");
                    if offline {
                        controller
                            .board
                            .set_project_settings(&project, &settings)
                            .unwrap();
                    }
                    request
                        .respond(Response::from_string(
                            r#"{"choices":[{"message":{"content":"Ready."}}]}"#,
                        ))
                        .unwrap();
                });
                run(&controller, &project, expected);
                provider.join().unwrap();
            });
        } else {
            controller
                .board
                .set_project_settings(&project, &settings)
                .unwrap();
            run(&controller, &project, expected);
        }
        let receipts: Vec<_> = controller
            .plugins
            .receipts(Some(PLUGIN), 10)
            .unwrap()
            .into_iter()
            .filter(|receipt| receipt.event == "tool_call")
            .collect();
        assert_eq!(receipts.len(), index + 1, "{mode}: {receipts:?}");
        assert!(receipts[0].ok, "{mode}: {receipts:?}");
        assert!(receipts[0].detail.contains("handled 1, errors 0"));
    }

    drop(controller);
    std::fs::remove_dir_all(state).unwrap();
}

#[test]
fn custom_command_hook_http_follows_project_policy() {
    with_projects(false, |controller, project, expected| {
        let response = controller
            .chat(project, None, "/probe", None, None)
            .unwrap();
        let expected = format!("managed_shell blocked by plugin: {expected}");
        assert!(
            response
                .error
                .as_deref()
                .is_some_and(|reason| reason.contains(&expected)),
            "expected {expected:?}: {response:?}"
        );
    });
}

#[test]
fn recipe_check_hook_http_follows_project_policy() {
    with_projects(true, |controller, project, expected| {
        let (status, body) = Api::new(controller.clone()).handle(
            "POST",
            &format!("/api/projects/{project}/recipes/probe/run"),
            "{}",
        );
        assert_eq!(status, 201, "{body}");
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            body["outcome"]["checks"]["check:probe"],
            json!({
                "state": "not_run",
                "reason": format!("Check blocked by plugin: {expected}")
            }),
            "{body}"
        );
    });
}
