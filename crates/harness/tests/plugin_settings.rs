use harness::agent::{
    AgentLoop, InferenceRouter, ModelResponse, ProjectPolicy, RunOptions, ScriptedModel, ToolCall,
};
use harness::auth::Role;
use harness::controller::Controller;
use harness::plugin_api::{PluginManifest, PluginStore};
use harness::server::Api;
use harness::tool_permissions::{PermissionSet, PermissionStore, ToolPermission};
use harness::tools::{ToolContext, ToolRegistry, ToolServices};
use harness::workspace::Workspace;
use serde_json::{json, Value};
use std::sync::Arc;

fn manifest(id: &str, scope: Value) -> PluginManifest {
    serde_json::from_value(json!({
        "id": id, "name": id, "version": "1", "scope": scope,
        "settings": [
            {"key": "provider", "label": "Search provider", "kind": "select",
             "choices": ["first", "second"], "required": true},
            {"key": "limit", "label": "Limit", "kind": "number"},
            {"key": "active", "label": "Active", "kind": "boolean", "required": true},
            {"key": "token", "label": "Token", "kind": "secret", "default": "fixture-default"}
        ]
    }))
    .unwrap()
}

fn agent_call(
    ctx: &ToolContext<'_>,
    permissions: &PermissionStore,
    args: Value,
) -> Result<Value, String> {
    let agent = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
            ModelResponse::ToolCalls(vec![ToolCall {
                id: "settings".into(),
                name: "plugin_settings".into(),
                arguments: args,
            }]),
            ModelResponse::Text(r#"{"steps":["Inspect settings"],"files":[],"checks":[]}"#.into()),
        ]))]),
        ToolRegistry::builtins(),
    );
    let steps = agent
        .run_with(
            "Inspect plugin settings",
            ProjectPolicy {
                offline: true,
                ..ProjectPolicy::scripted()
            },
            ctx,
            RunOptions {
                plan_read_only: true,
                permissions: Some(permissions),
                ..Default::default()
            },
        )
        .map_err(|err| err.to_string())?;
    let output = &steps[0].result.output;
    serde_json::from_str(output).map_err(|_| output.clone())
}

#[test]
fn planning_agents_can_read_value_free_settings_and_diagnostics_in_scope() {
    let plugins = Arc::new(PluginStore::open_in_memory().unwrap());
    let config = json!({
        "provider": "fixture-bad-choice",
        "limit": "fixture-not-a-number",
        "search_provider": "fixture-unknown-key-value",
        "token": "fixture-stored-secret"
    });
    for (id, scope) in [
        ("global-proposal", json!({"type": "global"})),
        ("own-proposal", json!({"type": "project", "id": "own"})),
        ("other-proposal", json!({"type": "project", "id": "other"})),
    ] {
        plugins
            .upsert(&manifest(id, scope), "not executable Lua", &config)
            .unwrap();
    }
    let root = std::env::current_dir().unwrap();
    let mut ctx = ToolContext {
        root: root.clone(),
        workspace: Arc::new(Workspace::new(root)),
        card_id: "fixture-card".into(),
        owner: "worker".into(),
        services: ToolServices {
            plugins: Some(plugins.clone()),
            project: Some("own".into()),
            ..Default::default()
        },
        board: None,
        journal: None,
    };
    let permissions = PermissionStore::open_in_memory().unwrap();
    permissions
        .set(
            "worker",
            &serde_json::from_value(json!({
                "default": "deny", "rules": [{"tool": "plugin_settings", "permission": "allow"}]
            }))
            .unwrap(),
        )
        .unwrap();
    let all = agent_call(&ctx, &permissions, json!({})).unwrap();
    let visible = all["plugins"].as_array().unwrap();
    let mut ids: Vec<_> = visible
        .iter()
        .map(|p| p["plugin_id"].as_str().unwrap())
        .collect();
    ids.sort_unstable();
    assert_eq!(ids, ["global-proposal", "own-proposal"]);

    let detail = agent_call(&ctx, &permissions, json!({"plugin_id": "own-proposal"})).unwrap();
    let plugin = &detail["plugins"][0];
    assert_eq!(plugin["plugin_id"], "own-proposal");
    assert_eq!(plugin["scope"], json!({"type": "project", "id": "own"}));
    assert_eq!(
        plugin["settings"],
        json!([
            {"key": "provider", "kind": "select", "choices": ["first", "second"], "required": true},
            {"key": "limit", "kind": "number", "choices": [], "required": false},
            {"key": "active", "kind": "boolean", "choices": [], "required": true},
            {"key": "token", "kind": "secret", "choices": [], "required": false}
        ])
    );
    let diagnostics = plugin["diagnostics"].as_array().unwrap();
    for (key, code) in [
        ("search_provider", "unknown_setting"),
        ("provider", "invalid_choice"),
        ("limit", "wrong_type"),
        ("active", "required"),
    ] {
        assert!(
            diagnostics.contains(&json!({"key": key, "code": code})),
            "{diagnostics:?}"
        );
    }
    let output = format!("{all}{detail}");
    for forbidden in [
        "fixture-default",
        "fixture-stored-secret",
        "fixture-bad-choice",
        "fixture-not-a-number",
        "fixture-unknown-key-value",
        "not executable Lua",
        "other-proposal",
    ] {
        assert!(!output.contains(forbidden), "{forbidden}");
    }
    let out_of_scope = agent_call(&ctx, &permissions, json!({"plugin_id": "other-proposal"}));
    assert_eq!(
        out_of_scope.unwrap_err(),
        agent_call(&ctx, &permissions, json!({"plugin_id": "not-installed"})).unwrap_err()
    );
    let err = agent_call(
        &ctx,
        &permissions,
        json!({"plugin_id": "own-proposal", "config": {}}),
    )
    .unwrap_err();
    assert!(err.contains("plugin_id"), "{err}");
    assert_eq!(plugins.get("own-proposal").unwrap().unwrap().config, config);
    assert!(plugins.receipts(None, 10).unwrap().is_empty());

    ctx.services.project = None;
    let global = agent_call(&ctx, &permissions, json!({})).unwrap();
    assert_eq!(global["plugins"].as_array().unwrap().len(), 1);
    assert_eq!(global["plugins"][0]["plugin_id"], "global-proposal");
    permissions
        .set("worker", &PermissionSet::new(ToolPermission::Deny))
        .unwrap();
    let err = agent_call(&ctx, &permissions, json!({})).unwrap_err();
    assert!(err.contains("denied"), "{err}");
}

#[test]
fn admin_config_saves_reject_unknown_keys_and_report_fields_without_values() {
    let state = Controller::scratch("plugin-settings");
    let controller = Arc::new(Controller::open_fixture(&state, 1).unwrap());
    let auth = &controller.auth;
    let admin = auth.setup_owner("owner", "fixture-owner").unwrap().unwrap();
    auth.set_required(true).unwrap();
    auth.set_password("operator", Role::Operator, "fixture-operator")
        .unwrap();
    let operator = auth
        .authenticate("operator", "fixture-operator")
        .unwrap()
        .unwrap();
    let mut manifest = manifest("declared", json!({"type": "global"}));
    let original = json!({"provider": "first", "active": true, "token": "fixture-existing-secret"});
    controller.plugins.upsert(&manifest, "", &original).unwrap();
    manifest.id = "legacy".into();
    manifest.settings.clear();
    controller
        .plugins
        .upsert(&manifest, "", &json!({"custom": true}))
        .unwrap();
    let api = Api::new(controller.clone());
    let put = |id: &str, token: &str, config: Value| {
        api.handle_with_auth(
            "PUT",
            &format!("/api/plugins/{id}/config"),
            &json!({"config": config}).to_string(),
            Some(token),
        )
    };

    assert_eq!(
        put("declared", &operator.token, json!({"provider": "second"})).0,
        403
    );
    let (status, body) = put(
        "declared",
        &admin.token,
        json!({"search_provider": "second"}),
    );
    assert_eq!(status, 400, "{body}");
    let errors: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        errors["diagnostics"],
        json!([{"key": "search_provider", "code": "unknown_setting"}])
    );
    assert!(errors["error"]
        .as_str()
        .unwrap()
        .contains("search_provider"));

    let (status, body) = put(
        "declared",
        &admin.token,
        json!({
            "provider": "fixture-bad-choice",
            "limit": "fixture-wrong-type",
            "active": null,
            "token": "fixture-new-secret"
        }),
    );
    assert_eq!(status, 400, "{body}");
    for value in [
        "fixture-bad-choice",
        "fixture-wrong-type",
        "fixture-new-secret",
        "fixture-existing-secret",
    ] {
        assert!(!body.contains(value), "{body}");
    }
    let errors: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        errors["diagnostics"],
        json!([
            {"key": "provider", "code": "invalid_choice"},
            {"key": "limit", "code": "wrong_type"},
            {"key": "active", "code": "required"}
        ])
    );
    assert_eq!(
        controller.plugins.get("declared").unwrap().unwrap().config,
        original
    );

    let (status, body) = put("declared", &admin.token, json!(12));
    assert_eq!(status, 400, "{body}");
    let errors: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(errors["diagnostics"], json!([{"code": "invalid_config"}]));

    let (status, body) = put(
        "declared",
        &admin.token,
        json!({
            "provider": "second", "token": "[configured]"
        }),
    );
    assert_eq!(status, 200, "{body}");
    let result: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(result["config"]["token"], "[configured]");
    assert_eq!(result["config"]["provider"], "second");
    assert_eq!(
        controller.plugins.get("declared").unwrap().unwrap().config["token"],
        "fixture-existing-secret"
    );

    let (status, body) = put("legacy", &admin.token, json!({"arbitrary": "works"}));
    assert_eq!(status, 200, "{body}");
    let result: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        result["config"],
        json!({"arbitrary": "works", "custom": true})
    );

    // A schema introduced after configuration can leave old keys in storage.
    let record = controller.plugins.get("declared").unwrap().unwrap();
    let mut config = record.config;
    config["old_option"] = json!("fixture-legacy-value");
    let nested = json!({"floats": [2.0, {"neg": -3.0}], "large": 9_007_199_254_740_993_u64});
    config["old_number"] = json!(1.0);
    config["old_large_number"] = json!(1e16);
    config["old_nested"] = nested.clone();
    controller
        .plugins
        .upsert(&record.manifest, "", &config)
        .unwrap();
    for patch in [
        json!({"provider": "first"}),
        json!({"provider": "second", "old_option": "fixture-legacy-value"}),
    ] {
        let (status, body) = put("declared", &admin.token, patch);
        assert_eq!(status, 200, "{body}");
        let stored = controller.plugins.get("declared").unwrap().unwrap();
        assert_eq!(stored.config["old_option"], "fixture-legacy-value");
    }
    // A JSON editor reserializes 1.0 as 1, including within objects and arrays.
    let (status, body) = put(
        "declared",
        &admin.token,
        json!({
            "provider": "first",
            "old_number": 1,
            "old_large_number": 10_000_000_000_000_000_u64,
            "old_nested": {"floats": [2, {"neg": -3}], "large": 9_007_199_254_740_993_u64}
        }),
    );
    assert_eq!(status, 200, "{body}");
    let stored = controller.plugins.get("declared").unwrap().unwrap();
    assert_eq!(stored.config["provider"], "first");
    assert_eq!(stored.config["old_number"], json!(1.0));
    assert!(stored.config["old_large_number"]
        .as_number()
        .unwrap()
        .is_f64());
    assert_eq!(stored.config["old_nested"], nested);

    let (status, body) = put(
        "declared",
        &admin.token,
        json!({"old_nested": {"floats": [2, {"neg": -3}], "large": 9_007_199_254_740_992.0}}),
    );
    assert_eq!(status, 400, "{body}");
    let result: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        result["diagnostics"],
        json!([{"key": "old_nested", "code": "unknown_setting"}])
    );
    assert_eq!(
        controller.plugins.get("declared").unwrap().unwrap().config["old_nested"],
        nested
    );

    let (status, body) = put(
        "declared",
        &admin.token,
        json!({"old_option": "fixture-replacement-value"}),
    );
    assert_eq!(status, 400, "{body}");
    assert!(!body.contains("fixture-legacy-value"), "{body}");
    assert!(!body.contains("fixture-replacement-value"), "{body}");
    let result: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        result["diagnostics"],
        json!([{"key": "old_option", "code": "unknown_setting"}])
    );
    let (status, body) = put("declared", &admin.token, json!({"old_option": null}));
    assert_eq!(status, 200, "{body}");
    let stored = controller.plugins.get("declared").unwrap().unwrap();
    assert!(stored.config.get("old_option").is_none());
}
