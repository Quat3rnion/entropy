//! 1.02 review follow-up (t_d6939ebe): an inline provider key is replaced in
//! place by an atomic auth-only write. The provider keeps its id, its
//! model-route references, its protocol, its model settings and its enabled
//! state; a stale encrypted-blob PUT cannot restore a rotated key; a replace
//! that also changes the endpoint or other settings is refused; the key
//! replacement keeps the Admin authority of the {id} route even on the
//! literal Operator route; and a refused write touches nothing.

use harness::controller::Controller;
use harness::model_routing::{ModelRoute, ModelTarget};
use harness::server::Api;
use serde_json::{json, Value};
use std::sync::Arc;

/// Loopback discard port: a discovery probe fails at once without touching
/// the network.
const ENDPOINT: &str = "http://127.0.0.1:9/v1";

fn parsed(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

fn put_body(auth: Value, extra: Value) -> String {
    let mut body = json!({
        "name": "inline", "kind": "hosted", "model": "model",
        "endpoint": ENDPOINT, "enabled": true,
        "auth": auth
    });
    if let Some(object) = extra.as_object() {
        for (key, value) in object {
            body[key] = value.clone();
        }
    }
    body.to_string()
}

fn stored_blob(list: &Value) -> Value {
    list[0]
        .get("auth")
        .and_then(|auth| auth.get("secret"))
        .cloned()
        .expect("no stored blob in the record")
}

#[test]
fn inline_key_replacement_keeps_identity_and_fails_closed() {
    let controller = Arc::new(
        Controller::open_fixture(&Controller::scratch("provider-inline-replace"), 1).unwrap(),
    );
    let api = Api::new(controller.clone());

    // One provider with an inline key, referenced by a model route.
    let (status, body) = api.handle(
        "POST",
        "/api/providers",
        &json!({
            "name": "inline", "kind": "hosted", "model": "model",
            "endpoint": ENDPOINT,
            "auth": {"type": "inline", "value": "key-one"}
        })
        .to_string(),
    );
    assert_eq!(status, 201, "{body}");
    let id = parsed(&body)["id"].as_str().unwrap().to_string();
    controller
        .routes
        .upsert(&ModelRoute {
            key: "rk-inline-replace".to_string(),
            project_id: None,
            primary: ModelTarget {
                provider_id: id.clone(),
                model: "model".to_string(),
            },
            fallbacks: vec![],
        })
        .unwrap();
    let (_, listing) = api.handle("GET", "/api/providers", "");
    let blob_one = stored_blob(&parsed(&listing));

    // A settings PUT that reads the record back keeps protocol and models.
    let (status, body) = api.handle(
        "PUT",
        &format!("/api/providers/{id}"),
        &put_body(
            json!({"type": "inline", "secret": blob_one.clone()}),
            json!({"protocol": "anthropic", "models": ["m-1"]}),
        ),
    );
    assert_eq!(status, 200, "{body}");

    // Replace the key in place: the body carries the new value and omits
    // protocol and models, which must survive untouched.
    let (status, body) = api.handle(
        "PUT",
        &format!("/api/providers/{id}"),
        &put_body(json!({"type": "inline", "value": "key-two"}), json!({})),
    );
    assert_eq!(status, 200, "{body}");
    assert!(!body.contains("key-two"), "the response echoed the new key");
    let (_, listing) = api.handle("GET", "/api/providers", "");
    let records = parsed(&listing).as_array().cloned().unwrap_or_default();
    assert_eq!(records.len(), 1, "the replace created a second record");
    assert_eq!(records[0]["id"], json!(id), "the provider id changed");
    assert_eq!(
        records[0]["protocol"],
        json!("anthropic"),
        "the replace reset the protocol"
    );
    assert_eq!(
        records[0]["models"],
        json!(["m-1"]),
        "the replace dropped the model list"
    );
    assert!(!listing.contains("key-two") && !listing.contains("key-one"));
    assert_eq!(
        controller.providers.resolve_secret(&id).unwrap().as_deref(),
        Some("key-two"),
        "the stored credential was not replaced in place"
    );
    let routes = controller.routes.list(None).unwrap();
    assert_eq!(routes.len(), 1);
    assert_eq!(
        routes[0].primary.provider_id, id,
        "the route no longer points at the provider"
    );

    // A stale blob read before the rotation must not restore key-one.
    let (status, body) = api.handle(
        "PUT",
        &format!("/api/providers/{id}"),
        &put_body(json!({"type": "inline", "secret": blob_one}), json!({})),
    );
    assert_eq!(status, 409, "a stale blob write was accepted: {body}");
    assert!(!body.contains("key-one"), "the refusal echoed the old key");
    assert_eq!(
        controller.providers.resolve_secret(&id).unwrap().as_deref(),
        Some("key-two"),
        "a stale blob write restored the pre-rotation key"
    );

    // The unchanged current blob is still accepted (toggle and settings flows).
    let (_, listing) = api.handle("GET", "/api/providers", "");
    let (status, _) = api.handle(
        "PUT",
        &format!("/api/providers/{id}"),
        &put_body(
            json!({"type": "inline", "secret": stored_blob(&parsed(&listing))}),
            json!({"protocol": "anthropic", "models": ["m-1"]}),
        ),
    );
    assert_eq!(status, 200);
    assert_eq!(
        controller.providers.resolve_secret(&id).unwrap().as_deref(),
        Some("key-two")
    );

    // A replace that also changes the endpoint is refused and touches nothing.
    let (status, body) = api.handle(
        "PUT",
        &format!("/api/providers/{id}"),
        &put_body(
            json!({"type": "inline", "value": "key-three"}),
            json!({"endpoint": "https://other.example.test/v1"}),
        ),
    );
    assert_eq!(status, 409, "a key+endpoint replace was accepted: {body}");
    assert!(!body.contains("key-three"), "the refusal echoed the key");
    let record = controller.providers.get(&id).unwrap().expect("record gone");
    assert_eq!(record.endpoint.as_deref(), Some(ENDPOINT));
    assert_eq!(
        controller.providers.resolve_secret(&id).unwrap().as_deref(),
        Some("key-two")
    );

    // A refused settings replace leaves the stored credential untouched.
    let (status, body) = api.handle(
        "PUT",
        &format!("/api/providers/{id}"),
        &put_body(
            json!({"type": "inline", "value": "key-four"}),
            json!({"max_retries": 99}),
        ),
    );
    assert!(status >= 400, "an invalid replace was accepted: {body}");
    assert!(!body.contains("key-four"), "the refusal echoed the key");
    assert_eq!(
        controller.providers.resolve_secret(&id).unwrap().as_deref(),
        Some("key-two"),
        "a refused replace changed the stored credential"
    );

    // An auth-only replace never changes the enabled state: a conflicting
    // enabled is refused and the credential stays; disabling goes through a
    // settings PUT that carries the unchanged blob.
    let (status, body) = api.handle(
        "PUT",
        &format!("/api/providers/{id}"),
        &put_body(
            json!({"type": "inline", "value": "key-five"}),
            json!({"enabled": false}),
        ),
    );
    assert_eq!(status, 409, "a conflicting enabled was not refused: {body}");
    assert_eq!(
        controller.providers.resolve_secret(&id).unwrap().as_deref(),
        Some("key-two"),
        "a refused replace changed the stored credential"
    );
    let (_, listing) = api.handle("GET", "/api/providers", "");
    let (status, _) = api.handle(
        "PUT",
        &format!("/api/providers/{id}"),
        &put_body(
            json!({"type": "inline", "secret": stored_blob(&parsed(&listing))}),
            json!({"enabled": false}),
        ),
    );
    assert_eq!(status, 200);
    let record = controller.providers.get(&id).unwrap().expect("record gone");
    assert!(
        !record.enabled,
        "the settings PUT did not disable the provider"
    );

    // A replace against a missing provider is refused and creates nothing.
    let (status, _) = api.handle(
        "PUT",
        "/api/providers/prv-missing-0000",
        &put_body(json!({"type": "inline", "value": "key-six"}), json!({})),
    );
    assert_eq!(
        status, 404,
        "a replace of a missing provider was not refused"
    );
    assert_eq!(controller.providers.list().unwrap().len(), 1);
}

#[test]
fn key_replace_keeps_the_admin_authority_of_the_id_route() {
    let controller = Arc::new(
        Controller::open_fixture(&Controller::scratch("provider-inline-authority"), 1).unwrap(),
    );
    controller
        .auth
        .setup_owner("owner", "fixture-pass")
        .unwrap();
    use harness::auth::Role;
    controller
        .auth
        .set_password("operator", Role::Operator, "fixture-pass")
        .unwrap();
    controller.auth.set_required(true).unwrap();
    let api = Api::new(controller.clone());
    let login = |who: &str| {
        let (status, body) = api.handle(
            "POST",
            "/api/auth/login",
            &json!({"name": who, "password": "fixture-pass"}).to_string(),
        );
        assert_eq!(status, 200, "{body}");
        parsed(&body)["token"].as_str().unwrap().to_owned()
    };
    let owner = login("owner");
    let operator = login("operator");

    let (status, body) = api.handle_with_auth(
        "POST",
        "/api/providers",
        &json!({
            "name": "inline", "kind": "hosted", "model": "model",
            "endpoint": ENDPOINT,
            "auth": {"type": "inline", "value": "key-one"}
        })
        .to_string(),
        Some(&owner),
    );
    assert_eq!(status, 201, "{body}");
    let id = parsed(&body)["id"].as_str().unwrap().to_string();
    let replace = json!({"type": "inline", "value": "key-two"});

    // The {id} route already needs Admin; the literal route must not widen
    // the key replacement to Operator.
    for (path, token) in [
        (format!("/api/providers/{id}"), operator.clone()),
        ("/api/providers/oauth".to_string(), operator),
    ] {
        let (status, body) = api.handle_with_auth(
            "PUT",
            &path,
            &put_body(replace.clone(), json!({})),
            Some(&token),
        );
        assert_eq!(
            status, 403,
            "an Operator replaced the key via {path}: {body}"
        );
    }
    // The literal route with Admin authority reaches the record check and is
    // refused only because no provider carries that id.
    let (status, _) = api.handle_with_auth(
        "PUT",
        "/api/providers/oauth",
        &put_body(replace.clone(), json!({})),
        Some(&owner),
    );
    assert_eq!(status, 404);
    let (status, _) = api.handle_with_auth(
        "PUT",
        &format!("/api/providers/{id}"),
        &put_body(replace, json!({})),
        Some(&owner),
    );
    assert_eq!(status, 200);
    assert_eq!(
        controller.providers.resolve_secret(&id).unwrap().as_deref(),
        Some("key-two")
    );
}
