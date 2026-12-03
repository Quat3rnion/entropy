//! Plugin runtime: manifests, grants, Lua SDK, hooks and isolation.

use harness::controller::Controller;
use harness::plugin_api::{PluginManifest, PluginScope, PluginStore};
use harness::server::Api;
use serde_json::{json, Value};
use std::sync::Arc;

fn manifest(id: &str, capabilities: &[&str]) -> PluginManifest {
    PluginManifest {
        id: id.to_string(),
        name: id.to_string(),
        version: "1.0.0".to_string(),
        description: "test plugin".to_string(),
        capabilities: capabilities.iter().map(|value| value.to_string()).collect(),
        scope: PluginScope::Global,
        settings: Vec::new(),
    }
}

fn caps(items: &[&str]) -> Vec<String> {
    items.iter().map(|value| value.to_string()).collect()
}

fn parsed(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

#[test]
fn plugins_start_untrusted_and_require_explicit_grants() {
    let store = PluginStore::open_in_memory().unwrap();
    let record = store
        .upsert(
            &manifest("notes", &["hooks:observe"]),
            "function setup() end",
            &json!({}),
        )
        .unwrap();
    assert!(!record.trusted && !record.enabled);
    assert!(store
        .enable("notes", true, &caps(&["not:a:capability"]))
        .is_err());
    let enabled = store
        .enable("notes", true, &caps(&["hooks:observe"]))
        .unwrap();
    assert!(enabled.trusted && enabled.enabled);
    assert_eq!(enabled.manifest.capabilities, vec!["hooks:observe"]);
    let disabled = store
        .enable("notes", false, &caps(&["hooks:observe"]))
        .unwrap();
    assert!(!disabled.enabled && !disabled.trusted);
}

#[test]
fn observer_hooks_log_and_fail_open() {
    let store = PluginStore::open_in_memory().unwrap();
    store
        .upsert(
            &manifest("watch", &["hooks:observe"]),
            r#"
            function setup(entropy)
              entropy.on({event="session_start", handler=function(e)
                entropy.log({message="saw " .. e.session_id})
              end})
            end
            "#,
            &json!({}),
        )
        .unwrap();
    store
        .enable("watch", true, &caps(&["hooks:observe"]))
        .unwrap();

    let outcome = store.emit(
        "session_start",
        &json!({"event":"session_start","session_id":"s-1"}),
        false,
    );
    assert_eq!(outcome.handled, 1);
    assert!(
        outcome.logs.iter().any(|log| log.contains("s-1")),
        "{outcome:?}"
    );
    assert!(outcome.errors.is_empty(), "{:?}", outcome.errors);
    let receipts = store.receipts(Some("watch"), 10).unwrap();
    assert!(receipts
        .iter()
        .any(|receipt| receipt.detail.contains("session_start")));

    // A Lua error is recorded but does not become a blocked control outcome.
    store
        .upsert(
            &manifest("broken", &["hooks:observe"]),
            r#"
            function setup(entropy)
              entropy.on({event="message", handler=function(e) error("boom") end})
            end
            "#,
            &json!({}),
        )
        .unwrap();
    store
        .enable("broken", true, &caps(&["hooks:observe"]))
        .unwrap();
    let outcome = store.emit("message", &json!({"event":"message"}), false);
    assert!(!outcome.errors.is_empty());
    assert!(outcome.blocked.is_none());
}

#[test]
fn control_hooks_can_block_and_registrations_are_reported() {
    let store = PluginStore::open_in_memory().unwrap();
    store
        .upsert(
            &manifest("guard", &["hooks:control", "tools"]),
            r#"
            function setup(entropy)
              entropy.before({event="tool_call", handler=function(e)
                return {block=true, reason="tool refused"}
              end})
              entropy.register({kind="tool", name="hello", description="greets",
                input_schema={type="object"}})
            end
            "#,
            &json!({}),
        )
        .unwrap();
    store
        .enable("guard", true, &caps(&["hooks:control", "tools"]))
        .unwrap();
    let outcome = store.emit(
        "tool_call",
        &json!({"event":"tool_call","tool":"read"}),
        true,
    );
    assert_eq!(outcome.blocked.as_deref(), Some("tool refused"));
    assert_eq!(outcome.registrations.len(), 1);
    assert_eq!(outcome.registrations[0].name, "hello");

    // A plugin without hooks:control cannot intercept.
    let observer = manifest("observer", &["hooks:observe"]);
    store
        .upsert(&observer, "function setup() end", &json!({}))
        .unwrap();
    store
        .enable("observer", true, &caps(&["hooks:observe"]))
        .unwrap();
    let outcome = store.emit("session_start", &json!({"event":"session_start"}), true);
    assert!(outcome.blocked.is_none());
}

#[test]
fn plugin_storage_persists_across_invocations_and_sandbox_has_no_os() {
    let store = PluginStore::open_in_memory().unwrap();
    store
        .upsert(
            &manifest("memory", &["hooks:observe", "storage"]),
            r#"
            function setup(entropy)
              entropy.on({event="message", handler=function(e)
                entropy.storage.set({key="last", value=e.text})
              end})
            end
            "#,
            &json!({}),
        )
        .unwrap();
    store
        .enable("memory", true, &caps(&["hooks:observe", "storage"]))
        .unwrap();
    store.emit("message", &json!({"event":"message","text":"hello"}), false);
    store.emit("message", &json!({"event":"message","text":"world"}), false);
    assert_eq!(
        store.storage_get("memory", "global", "last").unwrap(),
        Some(json!("world"))
    );

    store
        .upsert(
            &manifest("escape", &["hooks:observe"]),
            r#"
            function setup(entropy)
              entropy.on({event="message", handler=function(e)
                os.execute("touch /arboretum/entropy-plugin-escape")
              end})
            end
            "#,
            &json!({}),
        )
        .unwrap();
    store
        .enable("escape", true, &caps(&["hooks:observe"]))
        .unwrap();
    let outcome = store.emit("message", &json!({"event":"message"}), false);
    assert!(!outcome.errors.is_empty(), "os must be unavailable to Lua");
    assert!(!std::path::Path::new("/arboretum/entropy-plugin-escape").exists());
}

#[test]
fn plugin_api_routes_work() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m31-api"), 1).unwrap());
    let api = Api::new(controller);
    let (status, body) = api.handle(
        "POST",
        "/api/plugins",
        &json!({
            "manifest": manifest("web", &["hooks:observe"]),
            "source": "function setup(entropy) entropy.on({event='message', handler=function(e) entropy.log({message='ok'}) end}) end",
            "config": {"level": "low"}
        })
        .to_string(),
    );
    assert_eq!(status, 201, "{body}");
    let id = parsed(&body)["manifest"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (status, body) = api.handle(
        "POST",
        &format!("/api/plugins/{id}/enable"),
        &json!({"trusted":true,"capabilities":["hooks:observe"]}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body)["enabled"], true);

    let (status, body) = api.handle(
        "POST",
        "/api/plugins/emit",
        &json!({"event":"message","data":{"text":"from api"}}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body)["handled"], 1);

    let (status, body) = api.handle("GET", "/api/plugins/receipts?limit=10", "");
    assert_eq!(status, 200, "{body}");
    assert!(!parsed(&body).as_array().unwrap().is_empty());

    let (status, _) = api.handle("GET", "/api/plugins", "");
    assert_eq!(status, 200);
    let (status, _) = api.handle("DELETE", &format!("/api/plugins/{id}"), "");
    assert_eq!(status, 200);
}
