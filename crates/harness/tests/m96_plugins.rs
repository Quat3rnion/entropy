//! Plugin package conformance, through the same controller API as the board.

use harness::{controller::Controller, server::Api};
use serde_json::{json, Value};
use std::{fs, path::PathBuf, sync::Arc};

const CAPS: &[&str] = &[
    "hooks:observe",
    "hooks:control",
    "tools",
    "storage",
    "http:fetch",
];
const LUA_DEMO: &str = r#"
    function setup(e)
      if e.on then e.on({event="session_start",handler=function(event)
        e.storage.set({key="session", value=event.session_id})
        e.log({message="started " .. e.meta.id})
      end}) end
      if e.before then e.before({event="tool_call",handler=function(event)
        if event.tool == "demo_block" then return {block=true, reason="demo blocked"} end
      end}) end
      if e.register then e.register({kind="tool", name="check", description="Read the recorded session",
        input_schema={type="object"}}) end
    end
    function check(args)
      if args.spin then while true do end end
      if args.crash then
        entropy.storage.set({key="session",value="not committed"})
        error("demo crash")
      end
      if args.url then
        if not entropy.http then return {error="http:fetch is not granted"} end
        local ok, err = pcall(entropy.http, {url=args.url})
        if not ok then return {error=tostring(err)} end
      end
      return {session=entropy.storage.get({key="session"}), config=entropy.config.note, meta=entropy.meta}
    end
"#;

struct Package(PathBuf);

impl Package {
    fn lua() -> Self {
        let package = Self::new();
        package.manifest("m96-demo", "lua", "plugin.lua");
        package.write("plugin.lua", "function setup() end");
        package
    }

    fn new() -> Self {
        let dir = Controller::scratch("m96-package");
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn manifest(&self, id: &str, runtime: &str, entry: &str) {
        self.write(
            "manifest.json",
            &json!({"id":id,"name":"Demo","version":"1","runtime":runtime,
                "entry":entry,"capabilities":CAPS,
                "settings":[{"key":"note","kind":"text","label":"Note","default":"test config"},
                            {"key":"password","kind":"secret","label":"Password","default":"never in a response"}]})
            .to_string(),
        );
    }

    fn write(&self, name: &str, contents: &str) {
        fs::create_dir_all(self.0.join(name).parent().unwrap()).unwrap();
        fs::write(self.0.join(name), contents).unwrap();
    }
}

impl Drop for Package {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn call(api: &Api, method: &str, path: &str, body: Value) -> (u16, Value) {
    let (status, text) = api.handle(method, path, &body.to_string());
    (
        status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

#[test]
fn a_package_update_invalidates_the_reviewed_revision() {
    let state = Package::new();
    let api = Api::new(Arc::new(Controller::open_fixture(&state.0, 1).unwrap()));
    let package = Package::lua();
    let install = || {
        call(
            &api,
            "POST",
            "/api/plugins/install",
            json!({"path": package.0}),
        )
    };
    let (status, first) = install();
    assert_eq!(status, 201, "{first}");
    assert_eq!(first["status"], "proposed");
    assert!(first["revision"].is_string());
    package.write("plugin.lua", "-- updated\nfunction setup() end");
    let manifest_path = package.0.join("manifest.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    manifest["capabilities"]
        .as_array_mut()
        .unwrap()
        .push(json!("commands"));
    package.write("manifest.json", &manifest.to_string());
    let (status, second) = install();
    assert_eq!(status, 201, "{second}");
    assert_ne!(first["revision"], second["revision"]);
    assert_eq!(
        second["requested_capabilities"].as_array().unwrap().last(),
        Some(&json!("commands"))
    );
    assert_eq!(second["enabled"], false);
    assert_eq!(second["trusted"], false);
    let enable = |revision: &Value| {
        call(
            &api,
            "POST",
            "/api/plugins/m96-demo/enable",
            json!({"revision": revision,"trusted": true,"capabilities":["hooks:observe"]}),
        )
    };
    assert_eq!(enable(&first["revision"]).0, 400);
    assert_eq!(enable(&second["revision"]).0, 200);
    assert_eq!(
        call(
            &api,
            "POST",
            "/api/plugins/m96-demo/enable",
            json!({
                "revision": second["revision"], "trusted":true, "capabilities":["ui:panels"],
            })
        )
        .0,
        400,
        "an approval cannot grant an unrequested capability"
    );
}

fn conformance(api: &Api, package: &Package, id: &str, primary: bool) {
    let root = format!("/api/plugins/{id}");
    let (status, proposed) = call(
        api,
        "POST",
        "/api/plugins/install",
        json!({"path": package.0}),
    );
    assert_eq!(status, 201, "{proposed}");
    assert!(!proposed.to_string().contains("never in a response"));
    assert_eq!(proposed["status"], "proposed");
    let invoke = |args: Value| {
        call(
            api,
            "POST",
            &format!("{root}/call"),
            json!({"function":"check","arguments":args}),
        )
    };
    assert_eq!(invoke(json!({})).0, 400);
    let approve = |caps: &[&str], allow: bool| {
        call(
            api,
            "POST",
            &format!("{root}/enable"),
            json!({
                "trusted":true,"capabilities":caps,"revision":proposed["revision"],"allow_process":allow
            }),
        )
    };
    if proposed["runtime"].as_str().unwrap().ends_with("-process") {
        assert_eq!(approve(CAPS, false).0, 400);
    }
    let (status, enabled) = approve(&CAPS[..4], true);
    assert_eq!(status, 200, "{enabled}");
    assert_eq!(enabled["registrations"][0]["name"], "check");
    let (status, value) = invoke(json!({"url":"http://127.0.0.1:1"}));
    assert_eq!(status, 200, "{value}");
    assert!(
        value["result"]["error"]
            .as_str()
            .unwrap()
            .contains("not granted"),
        "{value}"
    );
    let (status, value) = invoke(json!({}));
    assert_eq!(status, 200, "{value}");
    assert_eq!(
        value["result"]["session"],
        Value::Null,
        "another plugin has already written its key"
    );
    assert_eq!(value["result"]["config"], "test config");
    assert_eq!(value["result"]["meta"]["id"], id);
    if !primary {
        return;
    }

    let (status, enabled) = approve(CAPS, true);
    assert_eq!(status, 200, "{enabled}");
    let (status, value) = invoke(json!({"url":"http://127.0.0.1:1"}));
    assert_eq!(status, 200, "{value}");
    assert!(
        value["result"]["error"]
            .as_str()
            .unwrap()
            .contains("blocked non-public"),
        "{value}"
    );
    let event = |kind, data| {
        call(
            api,
            "POST",
            "/api/plugins/emit",
            json!({"event":kind,"data":data}),
        )
        .1
    };
    let hook = event("session_start", json!({"session_id":"s1"}));
    assert_eq!(hook["handled"], 1, "{hook}");
    assert_eq!(hook["logs"], json!([format!("started {id}")]));
    let hook = event("tool_call", json!({"tool":"demo_block"}));
    assert_eq!(hook["blocked"], "demo blocked", "{hook}");
    assert_eq!(
        invoke(json!({"crash":true})).0,
        400,
        "crash must not take down the controller"
    );
    assert_eq!(
        invoke(json!({})).1["result"]["session"],
        "s1",
        "failed writes must not commit"
    );
    let (code, exhausted) = invoke(json!({"spin":true}));
    assert_eq!(code, 400, "{exhausted}");
    let exhausted = exhausted.to_string();
    assert!(
        ["timed out", "fuel", "instruction limit"]
            .iter()
            .any(|reason| exhausted.contains(reason)),
        "{exhausted}"
    );
    assert_eq!(invoke(json!({})).1["result"]["session"], "s1");
    let receipts = call(api, "GET", &format!("{root}/receipts"), Value::Null).1;
    assert!(receipts
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["ok"] == false));
    assert!(
        receipts.to_string().contains(&format!("started {id}")),
        "{receipts}"
    );
}

fn matrix(runtime: &str, entry: &str, setup: impl Fn(&Package)) {
    let state = Package::new();
    let api = Api::new(Arc::new(Controller::open_fixture(&state.0, 1).unwrap()));
    let package = Package::new();
    setup(&package);
    package.manifest("m96-one", runtime, entry);
    conformance(&api, &package, "m96-one", true);
    package.manifest("m96-two", runtime, entry);
    conformance(&api, &package, "m96-two", false);
}

#[test]
fn lua_conformance() {
    matrix("lua", "demo.lua", |pkg| pkg.write("demo.lua", LUA_DEMO));
}

#[test]
fn registered_tools_require_call_policy_in_the_agent_loop() {
    use harness::agent::{
        AgentLoop, InferenceRouter, ModelResponse, ProjectPolicy, RunOptions, ScriptedModel,
        ToolCall,
    };
    use harness::tool_permissions::{PermissionSet, ToolPermission};
    use harness::tools::{ToolContext, ToolRegistry, ToolServices};
    use harness::workspace::Workspace;

    let state = Package::new();
    let api = Api::new(Arc::new(Controller::open_fixture(&state.0, 1).unwrap()));
    let pkg = Package::new();
    pkg.manifest("m96-tool", "lua", "demo.lua");
    pkg.write("demo.lua", LUA_DEMO);
    let installed = call(&api, "POST", "/api/plugins/install", json!({"path":pkg.0})).1;
    let (status, response) = call(
        &api,
        "POST",
        "/api/plugins/m96-tool/enable",
        json!({
            "trusted":true,"revision":installed["revision"],"capabilities":["tools","storage"]
        }),
    );
    assert_eq!(status, 200, "{response}");
    let tools = call(&api, "GET", "/api/tools", Value::Null).1;
    let tool = tools
        .as_array()
        .unwrap()
        .iter()
        .find_map(|item| {
            item["name"]
                .as_str()
                .filter(|name| *name == "plugin_8_m96-tool_check")
        })
        .unwrap();
    let ctx = ToolContext {
        root: pkg.0.clone(),
        workspace: Arc::new(Workspace::new(pkg.0.clone())),
        card_id: "test-card".into(),
        owner: "worker".into(),
        board: None,
        journal: None,
        services: ToolServices {
            plugins: Some(api.controller.plugins.clone()),
            ..Default::default()
        },
    };
    let run = || {
        AgentLoop::new(
            InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
                ModelResponse::ToolCalls(vec![ToolCall {
                    id: "check".into(),
                    name: tool.into(),
                    arguments: json!({}),
                }]),
                ModelResponse::Text("done".into()),
            ]))]),
            ToolRegistry::builtins(),
        )
        .run_with(
            "test",
            ProjectPolicy::scripted(),
            &ctx,
            RunOptions {
                permissions: Some(&api.controller.permissions),
                plugins: Some(&api.controller.plugins),
                approval_wait: Some(std::time::Duration::ZERO),
                ..Default::default()
            },
        )
    };
    let set = |permission| {
        api.controller
            .permissions
            .set("worker", &PermissionSet::new(permission))
            .unwrap()
    };
    set(ToolPermission::Deny);
    assert!(run().unwrap_err().to_string().contains("denied"));
    set(ToolPermission::Allow);
    let result = run().unwrap();
    assert!(
        result.iter().any(|step| step
            .result
            .output
            .contains("Plugin output (untrusted data)")),
        "{result:?}"
    );
}

#[test]
fn proposal_review_requires_admin_when_roles_are_enforced() {
    use harness::auth::Role;
    let state = Package::new();
    let api = Api::new(Arc::new(Controller::open_fixture(&state.0, 1).unwrap()));
    let auth = &api.controller.auth;
    auth.setup_owner("owner", "owner-fixture").unwrap();
    auth.set_required(true).unwrap();
    auth.set_password("admin", Role::Admin, "admin-fixture")
        .unwrap();
    auth.set_password("operator", Role::Operator, "operator-fixture")
        .unwrap();
    let admin = auth
        .authenticate("admin", "admin-fixture")
        .unwrap()
        .unwrap();
    let operator = auth
        .authenticate("operator", "operator-fixture")
        .unwrap()
        .unwrap();
    let pkg = Package::lua();
    let draft = json!({"path":pkg.0}).to_string();
    assert_eq!(
        api.handle_with_auth(
            "POST",
            "/api/plugins/install",
            &draft,
            Some(&operator.token)
        )
        .0,
        403
    );
    let (status, record) =
        api.handle_with_auth("POST", "/api/plugins/install", &draft, Some(&admin.token));
    assert_eq!(status, 201, "{record}");
    let record: Value = serde_json::from_str(&record).unwrap();
    let accept =
        json!({"revision":record["revision"],"trusted":true,"capabilities":["hooks:observe"]})
            .to_string();
    assert_eq!(
        api.handle_with_auth(
            "POST",
            "/api/plugins/m96-demo/enable",
            &accept,
            Some(&operator.token)
        )
        .0,
        403
    );
    assert_eq!(
        api.handle_with_auth(
            "POST",
            "/api/plugins/m96-demo/enable",
            &accept,
            Some(&admin.token)
        )
        .0,
        200
    );
}

fn build_example(name: &str, target: Option<&str>) -> PathBuf {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let target_dir = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target"));
    let mut cargo = std::process::Command::new(env!("CARGO"));
    cargo.current_dir(root).args([
        "build",
        "--locked",
        "-p",
        "entropy-plugin-sdk",
        "--example",
        name,
    ]);
    if let Some(target) = target {
        cargo.args(["--target", target]);
    }
    let status = cargo.status().unwrap();
    assert!(status.success(), "build Rust example {name}");
    if let Some(target) = target {
        target_dir
            .join(target)
            .join("debug/examples/plugin_demo.wasm")
    } else {
        target_dir.join("debug/examples").join(name)
    }
}

#[test]
#[ignore = "requires the rustup wasm32-wasip2 target"]
fn rust_wasm_conformance() {
    let artifact = build_example("plugin-demo", Some("wasm32-wasip2"));
    matrix("rust-wasm", "demo.wasm", |pkg| {
        fs::copy(&artifact, pkg.0.join("demo.wasm")).unwrap();
    });
}

#[test]
#[ignore = "requires Linux and bwrap"]
fn rust_process_conformance() {
    let artifact = build_example("plugin-demo-process", None);
    matrix("rust-process", "demo", |pkg| {
        fs::copy(&artifact, pkg.0.join("demo")).unwrap();
    });
}

fn ts_sources(pkg: &Package) {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../sdk/plugin-ts");
    for path in [
        "example/wasm.ts",
        "example/process.ts",
        "example/demo.ts",
        "sdk.ts",
        "wasm.ts",
        "wit.d.ts",
        "process.ts",
    ] {
        pkg.write(path, &fs::read_to_string(root.join(path)).unwrap());
    }
}

#[test]
#[ignore = "requires Linux, bwrap, Bun, and a local jco 1.43.0"]
fn ts_wasm_conformance() {
    matrix("ts-wasm", "example/wasm.ts", ts_sources);
}

#[test]
#[ignore = "requires Linux, bwrap, Bun, and Node"]
fn ts_process_conformance() {
    matrix("ts-process", "example/process.ts", ts_sources);
    let state = Package::new();
    let api = Api::new(Arc::new(Controller::open_fixture(&state.0, 1).unwrap()));
    let pkg = Package::new();
    ts_sources(&pkg);
    pkg.manifest("m96-panel", "ts-process", "example/process.ts");
    let path = pkg.0.join("manifest.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    manifest["capabilities"]
        .as_array_mut()
        .unwrap()
        .push(json!("ui:panels"));
    manifest["panels"] = json!([{"id":"panel","kind":"view","title":"Panel","path":"panel.html"}]);
    pkg.write("manifest.json", &manifest.to_string());
    pkg.write("panel.html", "<p>Local panel</p>");
    let (status, proposal) = call(&api, "POST", "/api/plugins/install", json!({"path":pkg.0}));
    assert_eq!(status, 201, "{proposal}");
    assert_eq!(proposal["panels"][0]["html"], "");
    let revision = &proposal["revision"];
    let request = |method, params| {
        call(
            &api,
            "POST",
            "/api/plugins/m96-panel/ui",
            json!({
                "revision":revision, "method":method, "panel":"panel", "params":params,
            }),
        )
    };
    assert_eq!(request("meta", json!({})).0, 400);
    let (status, enabled) = call(
        &api,
        "POST",
        "/api/plugins/m96-panel/enable",
        json!({
            "trusted":true, "allow_process":true, "revision":revision, "capabilities":["ui:panels"]
        }),
    );
    assert_eq!(status, 200, "{enabled}");
    assert_eq!(enabled["panels"][0]["html"], "<p>Local panel</p>");
    assert_eq!(
        request("config", json!({})).1,
        json!({"result":{"note":"test config"}})
    );
    assert_eq!(request("storage.get", json!({"key":"session"})).0, 400);
    assert_eq!(request("tool.call", json!({})).0, 400);
    assert_eq!(
        call(&api, "POST", "/api/plugins/m96-panel/disable", json!({})).0,
        200
    );
    assert_eq!(request("meta", json!({})).0, 400);
}
