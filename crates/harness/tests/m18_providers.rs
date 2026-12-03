//! Provider configuration stores references, never credential values.

use harness::controller::Controller;
use harness::provider_config::{AuthSource, AuthStatus, ProviderKind, ProviderStore};
use harness::server::Api;
use harness::types::scratch_root;
use serde_json::{json, Value};
use std::sync::Arc;
use uuid::Uuid;

fn parsed(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

#[test]
fn provider_store_never_persists_secret_values() {
    let root = scratch_root();
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join(format!("m18-providers-{}.db", Uuid::new_v4()));
    {
        let store = ProviderStore::open(&path).unwrap();
        let provider = store
            .create(
                "hosted",
                ProviderKind::Hosted,
                "model-1",
                Some("https://api.example.test"),
                AuthSource::Env {
                    var: "ENTROPY_TEST_TOKEN".to_string(),
                },
            )
            .unwrap();
        assert_eq!(
            provider.auth,
            AuthSource::Env {
                var: "ENTROPY_TEST_TOKEN".to_string()
            }
        );
        assert!(matches!(
            store.auth_status(&provider.id).unwrap(),
            AuthStatus::Missing { .. }
        ));
        assert!(store.resolve_secret(&provider.id).unwrap().is_none());

        std::env::set_var("ENTROPY_TEST_TOKEN", "secret-value");
        assert_eq!(
            store.auth_status(&provider.id).unwrap(),
            AuthStatus::Present
        );
        assert_eq!(
            store.resolve_secret(&provider.id).unwrap().as_deref(),
            Some("secret-value")
        );
        std::env::remove_var("ENTROPY_TEST_TOKEN");
    }
    let raw = std::fs::read(&path).unwrap();
    assert!(
        !raw.windows(13).any(|window| window == b"secret-value"),
        "credential value must not be persisted"
    );
    std::fs::remove_file(&path).ok();
}

#[test]
fn provider_api_never_returns_secret_values() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m18-provider-api"), 1).unwrap());
    let api = Api::new(controller.clone());
    let (status, body) = api.handle(
        "POST",
        "/api/providers",
        &json!({
            "name":"local", "kind":"local", "model":"local-model",
            "auth":{"type":"env","var":"ENTROPY_TEST_TOKEN"}
        })
        .to_string(),
    );
    assert_eq!(status, 201, "{body}");
    let id = parsed(&body)["id"].as_str().unwrap().to_string();

    let (_, body) = api.handle("GET", "/api/providers", "");
    assert!(!body.contains("secret-value"));
    assert_eq!(parsed(&body)[0]["auth"]["type"], "env");

    let (status, body) = api.handle("GET", &format!("/api/providers/{id}/auth"), "");
    assert_eq!(status, 200, "{body}");
    assert!(parsed(&body)["status"] == "missing");

    let (status, body) = api.handle("POST", &format!("/api/providers/{id}/test"), "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        parsed(&body)["ok"],
        false,
        "missing credentials cannot pass Test"
    );

    let (status, _) = api.handle("DELETE", &format!("/api/providers/{id}"), "");
    assert_eq!(status, 200);
}
