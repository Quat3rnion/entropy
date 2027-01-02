use harness::{
    controller::Controller,
    extension_catalog::{ExtensionKind, ExtensionScope},
    provider_config::{AuthSource, ProviderKind, ProviderProtocol},
    server::Api,
};
use serde_json::{json, Value};
use std::{fs, sync::Arc};

#[test]
fn catalogue_lists_project_plugin_and_marked_capability_with_sources() {
    let dir = harness::fixture::DisposableRepo::new("m104-catalogue");
    let api = Api::new(Arc::new(
        Controller::open_fixture(&dir.root.join("state"), 1).unwrap(),
    ));
    let c = &api.controller;
    let key = dir.root.join("fixture-key");
    fs::write(&key, "fixture-key").unwrap();
    let project = c.board.create_project("Catalogue").unwrap().id;
    let other = c.board.create_project("Other project").unwrap().id;
    let package = dir.root.join("package");
    fs::create_dir(&package).unwrap();
    fs::write(package.join("manifest.json"), json!({"id":"m104-tools","name":"Catalogue test","version":"1","runtime":"lua","entry":"tools.lua","capabilities":["tools"],"scope":{"type":"project","id":project}}).to_string()).unwrap();
    fs::write(package.join("tools.lua"), r#"
        function setup(e)
          e.register({kind="tool",name="check",description="Catalogue fixture",input_schema={type="object"}})
        end
        function check(args) return {} end
    "#).unwrap();
    let request = |method: &str, path: &str, value: Value, expected| {
        let (status, body) = api.handle(method, path, &value.to_string());
        assert_eq!(status, expected, "{method} {path}: {body}");
        serde_json::from_str::<Value>(&body).unwrap()
    };
    let registration = request("POST", "/api/plugins/install", json!({"path":package}), 201);
    request(
        "POST",
        "/api/plugins/m104-tools/enable",
        json!({
            "revision":registration["revision"],"trusted":true,"capabilities":["tools"]
        }),
        200,
    );
    let mut provider = c
        .providers
        .create_with_protocol(
            "Catalogue provider",
            ProviderKind::Local,
            "fixture",
            Some("http://127.0.0.1:1"),
            AuthSource::File {
                path: key.to_str().unwrap().into(),
            },
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    provider.models.push("capability:image_generate".into());
    c.providers.upsert(&provider).unwrap();
    let mcp = c.extensions.add_catalog(
        ExtensionKind::Mcp, "Fixture docs", "fixture",
        ExtensionScope::Project(project.clone()),
        json!({
            "tools":[{"name":"lookup","description":"Look up one result","inputSchema":{"type":"object"}},{"name":"blocked"}],
            "access":{"lookup":"read_only"}
        }),
    ).unwrap();
    c.extensions
        .install(&mcp.id, true, "fixture approval")
        .unwrap();
    c.extensions.set_enabled(&mcp.id, true).unwrap();
    let catalogue = |project: &str| {
        request(
            "GET",
            &format!("/api/tools/catalogue?project={project}&profile=general"),
            Value::Null,
            200,
        )
    };
    let rows = catalogue(&project);
    let rows = rows.as_array().unwrap();
    #[cfg(target_os = "linux")]
    {
        let install = rows
            .iter()
            .find(|row| row["name"] == "request_install")
            .expect("the operator must be able to grant sandbox install requests");
        assert_eq!(install["source"]["kind"], "builtin");
        assert_eq!(install["input_schema"]["additionalProperties"], false);
        assert_eq!(
            install["input_schema"]["required"],
            json!(["source", "name", "version", "reason"])
        );
    }
    assert!(rows
        .iter()
        .any(|row| row["name"] == "read" && row["source"]["kind"] == "builtin"));
    for tool in [
        "resource_acquire",
        "resource_wait",
        "resource_release",
        "resource_status",
        "resource_run",
    ] {
        assert!(
            rows.iter()
                .any(|row| row["name"] == tool && row["source"]["kind"] == "builtin"),
            "{tool}"
        );
    }
    assert!(rows.iter().any(|row| row["name"] == "plugin_10_m104-tools_check" && row["source"] == json!({"kind":"plugin","id":"m104-tools","label":"Catalogue test","runtime":"lua"})), "{rows:?}");
    assert!(
        rows.iter()
            .any(|row| row["name"] == "provider_image_generate"
                && row["source"]
                    == json!({"kind":"capability","id":provider.id,"label":provider.name})),
        "{rows:?}"
    );
    assert!(rows.iter().any(|row| row["name"] == "lookup"
        && row["source"] == json!({"kind":"mcp","id":mcp.id,"label":mcp.name})));
    assert!(!rows.iter().any(|row| row["name"] == "blocked"));
    assert!(
        !catalogue(&other)
            .as_array()
            .unwrap()
            .iter()
            .any(|row| matches!(row["source"]["kind"].as_str(), Some("plugin" | "mcp"))),
        "project tools leaked"
    );
    let profile = request(
        "POST",
        &format!("/api/projects/{project}/profiles"),
        json!({
            "name":"Restricted", "permissions":{"default":"deny","rules":[{"pattern":"read","permission":"allow"}]}
        }),
        201,
    );
    let scoped = request(
        "GET",
        &format!(
            "/api/tools/catalogue?project={project}&profile={}",
            profile["id"].as_str().unwrap()
        ),
        Value::Null,
        200,
    );
    assert_eq!(
        scoped
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["name"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["read"]
    );
}

#[test]
fn tool_schemas_have_explicit_enums_and_valid_ast_metavar() {
    let grep = harness::tools::schema("grep").unwrap();
    assert_eq!(
        grep["input_schema"]["properties"]["mode"]["enum"],
        json!(["content", "files_with_matches", "count"])
    );
    let mcp = harness::tools::schema("mcp").unwrap();
    assert_eq!(
        mcp["input_schema"]["properties"]["action"]["enum"],
        json!(["list", "describe", "call"])
    );
    let ast = harness::tools::schema("ast").unwrap();
    assert_eq!(
        ast["input_schema"]["properties"]["action"]["enum"],
        json!(["search", "rewrite"])
    );
    let ast_pattern_desc = ast["input_schema"]["properties"]["pattern"]["description"]
        .as_str()
        .unwrap();
    assert!(
        ast_pattern_desc.contains("$METAVAR") && !ast_pattern_desc.contains("$METAvar"),
        "{ast_pattern_desc}"
    );
    let web_search = harness::tools::schema("web_search").unwrap();
    assert_eq!(
        web_search["input_schema"]["properties"]["freshness"]["enum"],
        json!(["day", "week", "month", "year"])
    );
    assert_eq!(
        web_search["input_schema"]["properties"]["depth"]["enum"],
        json!(["basic", "advanced"])
    );
    let agent_message = harness::tools::schema("agent_message").unwrap();
    let msg_props = &agent_message["input_schema"]["properties"]["tool"]["properties"];
    assert!(
        msg_props["channel"]["oneOf"].is_array(),
        "channel must declare explicit oneOf: {msg_props}"
    );
    assert!(
        msg_props["delivery"]["oneOf"].is_array(),
        "delivery must declare explicit oneOf: {msg_props}"
    );
}
