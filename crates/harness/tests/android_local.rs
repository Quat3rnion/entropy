use harness::{controller::Controller, platform::Platform, server::Api};
use serde_json::{json, Value};
use std::sync::Arc;

const REFUSAL: &str = "Not available on this phone. Connect to a controller for this tool.";

#[test]
fn phone_projects_are_private_and_process_tools_are_absent() {
    let dir = Controller::scratch("android-local");
    let controller =
        Controller::open_fixture_for_platform(&dir, 1, Platform::AndroidLocal).unwrap();
    let api = Api::new(Arc::new(controller));

    let (status, tools) = api.handle("GET", "/api/tools", "");
    assert_eq!(status, 200);
    let tools: Vec<Value> = serde_json::from_str(&tools).unwrap();
    for name in [
        "read",
        "attributed_edit",
        "web_fetch",
        "web_search",
        "plugin_settings",
        "board_inspect",
        "git_diff",
        "git_status",
    ] {
        assert!(tools.iter().any(|tool| tool["name"] == name), "{name}");
    }
    for name in [
        "managed_shell",
        "resource_run",
        "terminal",
        "tests",
        "diagnostics",
        "browser",
        "runbook",
        "mcp",
    ] {
        assert!(!tools.iter().any(|tool| tool["name"] == name), "{name}");
    }
    let (status, catalogue) = api.handle("GET", "/api/tools/catalogue", "");
    assert_eq!(status, 200);
    let catalogue: Vec<Value> = serde_json::from_str(&catalogue).unwrap();
    assert!(catalogue.iter().any(|row| row["name"] == "attributed_edit"));
    assert!(catalogue
        .iter()
        .any(|row| row["name"] == "plugin_settings" && row["source"]["kind"] == "builtin"));
    assert!(!catalogue.iter().any(|row| row["name"] == "managed_shell"));

    let (status, project) = api.handle("POST", "/api/projects", r#"{"name":"Phone workspace"}"#);
    assert_eq!(status, 201, "{project}");
    let project: Value = serde_json::from_str(&project).unwrap();
    let id = project["id"].as_str().unwrap();
    let root = dir.join("workspace").join(id);
    assert!(root.is_dir());
    assert_eq!(project["directory"], json!(root));
    for (method, path) in [
        ("GET", "/api/hosts"),
        ("GET", "/api/workstations"),
        ("GET", "/api/lsp"),
    ] {
        let (status, body) = api.handle(method, path, "{}");
        assert_eq!(status, 400);
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap()["error"],
            REFUSAL
        );
    }
    let (status, _) = api.handle(
        "POST",
        "/api/projects/clone",
        r#"{"name":"SSH","git_url":"git@host:repo"}"#,
    );
    assert_eq!(status, 400);
    let outside = dir.join("outside.txt");
    std::fs::write(&outside, "private").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, root.join("link.txt")).unwrap();
    for path in ["../outside.txt", "link.txt"] {
        let (status, _) = api.handle("GET", &format!("/api/fs/read?project={id}&path={path}"), "");
        assert_ne!(status, 200);
    }
    let (status, _) = api.handle(
        "POST",
        &format!("/api/projects/{id}/location"),
        &json!({"directory": dir}).to_string(),
    );
    assert_ne!(status, 200);

    drop(api);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn phone_run_refuses_shell_and_seals_an_edit_without_tests() {
    use harness::{
        agent::{InferenceRouter, ModelResponse, ScriptedModel, ToolCall},
        card_run::{run_card, CardRunPolicy},
    };
    let dir = Controller::scratch("android-run");
    let controller =
        Arc::new(Controller::open_fixture_for_platform(&dir, 1, Platform::AndroidLocal).unwrap());
    let api = Api::new(controller.clone());
    let (status, body) = api.handle("POST", "/api/projects", r#"{"name":"Phone run"}"#);
    assert_eq!(status, 201, "{body}");
    let project: Value = serde_json::from_str(&body).unwrap();
    let root = std::path::Path::new(project["directory"].as_str().unwrap());
    let id = project["id"].as_str().unwrap();
    let card = controller
        .board
        .create_card(id, "Write a file", "", 3, &[])
        .unwrap();
    let call = |id: &str, name: &str, arguments| {
        ModelResponse::ToolCalls(vec![ToolCall {
            id: id.into(),
            name: name.into(),
            arguments,
        }])
    };
    let result = run_card(
        &controller,
        &card.id,
        &CardRunPolicy {
            router_builder: Some(Box::new(move || {
                InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
                    call(
                        "shell",
                        "managed_shell",
                        json!({"command":"touch must-not-exist"}),
                    ),
                    call(
                        "settings",
                        "plugin_settings",
                        json!({"plugin_id":"web-search"}),
                    ),
                    call(
                        "edit",
                        "attributed_edit",
                        json!({"path":"note.txt","after":"Phone edit\n"}),
                    ),
                    ModelResponse::Text("Wrote the note.".into()),
                ]))])
            })),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(result.status, "review", "{result:?}");
    assert_eq!(result.checks["regression"], "not_run");
    assert_eq!(result.checks["base"], "not_run");
    assert_eq!(
        result.checks["candidate_revision"].as_str().unwrap().len(),
        40
    );
    assert_eq!(
        std::fs::read_to_string(root.join("note.txt")).unwrap(),
        "Phone edit\n"
    );
    assert!(!root.join("must-not-exist").exists());
    let session = controller
        .sessions
        .card_sessions(&card.id)
        .unwrap()
        .remove(0);
    let transcript = controller.sessions.transcript(&session).unwrap();
    assert!(transcript.iter().any(|line| line.text.contains(REFUSAL)));
    let settings = transcript
        .iter()
        .filter_map(|line| serde_json::from_str::<Value>(&line.text).ok())
        .find(|entry| entry["name"] == "plugin_settings")
        .expect("plugin_settings transcript entry");
    let output = settings["output"].as_str().unwrap();
    let result: Value = serde_json::from_str(output).unwrap_or_else(|_| panic!("{output}"));
    assert_eq!(result["plugins"][0]["plugin_id"], "web-search");
    assert_eq!(result["plugins"][0]["settings"][0]["key"], "provider");
    drop(api);
    drop(controller);
    std::fs::remove_dir_all(dir).unwrap();
}
