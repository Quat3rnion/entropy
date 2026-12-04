use harness::auth::Role;
use harness::controller::Controller;
use harness::plugin_api::{PluginManifest, PluginScope};
use harness::sandbox::ProjectSettings;
use harness::server::Api;
use serde_json::{json, Value};
use std::sync::Arc;

#[test]
fn explicit_hook_http_follows_project_policy() {
    let state = Controller::scratch("plugin-emit-policy");
    let controller = Arc::new(Controller::open_fixture(&state, 1).unwrap());
    let api = Api::new(controller.clone());
    let auth = &controller.auth;
    auth.setup_owner("owner", "owner-fixture").unwrap();
    auth.set_required(true).unwrap();
    // The route catalogue requires Admin for explicit hook emission.
    auth.set_password("operator", Role::Admin, "operator-fixture")
        .unwrap();
    let session = auth
        .authenticate("operator", "operator-fixture")
        .unwrap()
        .unwrap();

    let plugin = "emit-http-probe";
    let capabilities = vec!["hooks:control".into(), "http:fetch".into()];
    controller
        .plugins
        .upsert(
            &PluginManifest {
                id: plugin.into(),
                name: "Emit HTTP probe".into(),
                version: "1.0.0".into(),
                description: "Check the HTTP capability of an emitted hook".into(),
                capabilities: capabilities.clone(),
                scope: PluginScope::Global,
                settings: vec![],
            },
            // An invalid URL tests capability availability without network access.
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
        .enable(plugin, true, &capabilities)
        .unwrap();

    let cases = [
        ("no project", None, "hook HTTP allowed"),
        ("online", Some((false, false)), "hook HTTP allowed"),
        ("offline", Some((true, false)), "hook HTTP refused"),
        ("local-only", Some((false, true)), "hook HTTP refused"),
    ];
    for (mode, settings, expected) in cases {
        let mut data = json!({"tool": "probe"});
        if let Some((offline, local_only)) = settings {
            let project = controller.board.create_project(mode).unwrap().id;
            controller
                .board
                .set_project_settings(
                    &project,
                    &ProjectSettings {
                        offline,
                        local_only,
                        ..Default::default()
                    },
                )
                .unwrap();
            data["project_id"] = json!(project);
        }
        let (status, body) = api.handle_with_auth(
            "POST",
            "/api/plugins/emit",
            &json!({"event": "tool_call", "data": data}).to_string(),
            Some(&session.token),
        );
        assert_eq!(status, 200, "{mode}: {body}");
        let outcome: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(outcome["handled"], 1, "{mode}: {body}");
        assert_eq!(outcome["errors"], json!([]), "{mode}: {body}");
        assert_eq!(outcome["blocked"], expected, "{mode}: {body}");
    }

    let (status, body) = api.handle_with_auth(
        "GET",
        &format!("/api/plugins/{plugin}/receipts"),
        "",
        Some(&session.token),
    );
    assert_eq!(status, 200, "{body}");
    let receipts: Vec<Value> = serde_json::from_str(&body).unwrap();
    let hooks: Vec<_> = receipts
        .iter()
        .filter(|receipt| receipt["event"] == "tool_call")
        .collect();
    assert_eq!(hooks.len(), cases.len(), "{body}");
    for receipt in hooks {
        assert_eq!(receipt["ok"], true, "{receipt}");
        assert!(receipt["detail"]
            .as_str()
            .unwrap()
            .contains("handled 1, errors 0"));
    }

    drop(api);
    drop(controller);
    std::fs::remove_dir_all(state).unwrap();
}
