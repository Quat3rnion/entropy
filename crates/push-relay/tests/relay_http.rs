//! Integration tests for the push-relay HTTP boundary.
//!
//! Scenarios approved on card t_9bccc3f1: two controllers, invalid binding,
//! expiry and revoke, plus the contract limits (bounds, rate, expiry,
//! replay, prune UNREGISTERED) and token encryption at rest. Every test runs
//! a real local HTTP server against a fake offline delivery transport.

mod common;

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{b64_of, enroll_complete, post_from, take_challenge, TestClient, TestRelay, TEST_KEY};
use entropy_push_relay::relay::{RelayConfig, Store};
use entropy_push_relay::DeliveryError;

fn sorted_keys(map: &std::collections::BTreeMap<String, String>) -> Vec<String> {
    map.keys().cloned().collect()
}

#[test]
fn omitted_transport_never_sends_an_endpoint_to_fcm() {
    let relay = TestRelay::spawn_default(RelayConfig::default());
    let client = TestClient::new("ctl", "reg", "https://push.example/secret", 1);
    assert_eq!(client.enroll(&relay).0, 400);
    assert!(relay.delivery.attempts().is_empty());
}

#[test]
fn unifiedpush_retries_and_wakes_only_its_exact_endpoint() {
    let relay = TestRelay::spawn_default(RelayConfig::default());
    let endpoint = "https://push.example/a?secret=b";
    let client = TestClient::new("ctl", "reg", endpoint, 1);
    let mut enroll = client.enroll_body();
    enroll["transport"] = "unifiedpush".into();
    let (code, pending) = relay.post("/v1/enroll", enroll.clone());
    assert_eq!(code, 200);
    let mut other = enroll.clone();
    other["token"] = "https://push.example/a?secret=c".into();
    assert_eq!(relay.post("/v1/enroll", other).0, 409);
    assert_eq!(relay.post("/v1/enroll", enroll), (200, pending.clone()));
    let messages = relay.unifiedpush.sends();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[1].0, endpoint);
    assert_eq!(
        sorted_keys(&messages[1].1),
        ["challenge", "kind", "nonce", "pending_id"]
    );
    let (code, caps) = relay.post(
        "/v1/enroll/complete",
        serde_json::json!({
            "pending_id":pending["pending_id"], "challenge":messages[1].1["challenge"],
            "initiation_secret":client.initiation_secret
        }),
    );
    assert_eq!(code, 200);
    let (code, _) = relay.post(
        "/v1/wake",
        serde_json::json!({
            "controller_id":"ctl","registration_id":"reg","capability":caps["send_capability"]
        }),
    );
    assert_eq!(code, 200);
    let messages = relay.unifiedpush.sends();
    assert_eq!(messages[2].0, endpoint);
    assert_eq!(sorted_keys(&messages[2].1), ["binding_id", "kind"]);
    assert!(relay.delivery.attempts().is_empty());
}

#[test]
fn browser_preflight_is_credential_free_and_excludes_controller_wakes() {
    let relay = TestRelay::spawn_default(RelayConfig::default());
    for path in [
        "/v1/enroll",
        "/v1/enroll/complete",
        "/v1/revoke",
        "/v1/wake",
    ] {
        let url = format!("{}{path}", relay.base_url);
        let preflight = relay
            .client
            .request(reqwest::Method::OPTIONS, &url)
            .header("Origin", "https://panel.example")
            .header("Access-Control-Request-Method", "POST")
            .header("Access-Control-Request-Headers", "content-type")
            .send()
            .unwrap();
        let post = relay
            .client
            .post(&url)
            .header("Origin", "https://panel.example")
            .header("Content-Type", "application/json")
            .body("{}")
            .send()
            .unwrap();
        if path == "/v1/wake" {
            assert_eq!(preflight.status(), 405);
            assert!(!post.headers().contains_key("access-control-allow-origin"));
            continue;
        }
        assert_eq!(preflight.status(), 204);
        assert_eq!(preflight.headers()["access-control-allow-methods"], "POST");
        assert_eq!(
            preflight.headers()["access-control-allow-headers"],
            "Content-Type"
        );
        for response in [preflight, post] {
            assert_eq!(response.headers()["access-control-allow-origin"], "*");
            assert!(!response
                .headers()
                .contains_key("access-control-allow-credentials"));
        }
    }
    assert_eq!(relay.delivery.send_count(), 0);
}

#[test]
fn enroll_complete_wake_is_opaque_and_leaks_nothing() {
    let relay = TestRelay::spawn_default(RelayConfig::default());
    let client = TestClient::new("ctl-1", "reg-1", "fcm-token-alpha", 1);

    // Enrollment: the response carries only a pending id.
    let (status, body) = client.enroll(&relay);
    assert_eq!(status, 200, "enroll failed: {body}");
    let pending_id = body["pending_id"].as_str().expect("pending_id");
    assert!(
        body.as_object().expect("object").len() == 1,
        "enroll response must carry only pending_id: {body}"
    );
    assert!(!body.to_string().contains(&client.token), "token leaked");
    assert!(
        !body.to_string().contains(&client.initiation_secret),
        "initiation secret leaked"
    );

    // Completion issues the two scoped capabilities.
    let challenge = take_challenge(&relay);
    let (status, body) = relay.post(
        "/v1/enroll/complete",
        serde_json::json!({
            "pending_id": pending_id,
            "challenge": challenge,
            "initiation_secret": client.initiation_secret,
        }),
    );
    assert_eq!(status, 200, "complete failed: {body}");
    let send_capability = body["send_capability"].as_str().expect("send");
    let revoke_capability = body["revoke_capability"].as_str().expect("revoke");
    assert_ne!(
        send_capability, revoke_capability,
        "capabilities must differ"
    );
    assert!(
        body["expires_at"].as_u64().unwrap_or(0) > 0,
        "expiry must exist"
    );
    assert!(!body.to_string().contains(&client.token), "token leaked");

    // Wake: the controller gets a delivered receipt only.
    let (status, body) = relay.post(
        "/v1/wake",
        serde_json::json!({
            "controller_id": client.controller_id,
            "registration_id": client.registration_id,
            "capability": send_capability,
        }),
    );
    assert_eq!(status, 200, "wake failed: {body}");
    assert!(!body.to_string().contains(&client.token), "token leaked");
    assert!(
        !body.to_string().contains(send_capability),
        "capability leaked in a later response"
    );

    // The wake push is opaque: exactly kind and binding_id, relay-constructed.
    let wakes = relay.delivery.sends();
    let (token, data) = wakes.last().expect("wake delivery");
    assert_eq!(
        token.as_str(),
        client.token.as_str(),
        "wake went to the bound token"
    );
    let keys: BTreeSet<String> = sorted_keys(&data).into_iter().collect();
    assert_eq!(
        keys,
        BTreeSet::from(["kind".to_string(), "binding_id".to_string()]),
        "wake payload must stay opaque: {data:?}"
    );
    assert_eq!(data["kind"], "wake");
    assert_eq!(data["binding_id"], pending_id);
}

#[test]
fn challenge_travels_only_through_delivery_with_fixed_keys() {
    let relay = TestRelay::spawn_default(RelayConfig::default());
    let client = TestClient::new("ctl-1", "reg-1", "fcm-token-alpha", 2);

    let (status, _) = client.enroll(&relay);
    assert_eq!(status, 200);

    let attempts = relay.delivery.attempts();
    assert_eq!(attempts.len(), 1, "enrollment delivers exactly once");
    let (token, data, _) = &attempts[0];
    assert_eq!(
        token, &client.token,
        "challenge goes only to the bound token"
    );
    let keys: BTreeSet<String> = sorted_keys(data).into_iter().collect();
    assert_eq!(
        keys,
        BTreeSet::from([
            "kind".to_string(),
            "pending_id".to_string(),
            "nonce".to_string(),
            "challenge".to_string(),
        ]),
        "challenge payload keys are fixed: {data:?}"
    );
    assert_eq!(data["kind"], "challenge");
    assert_eq!(
        data["nonce"], client.client_nonce,
        "nonce echoes the client"
    );
    assert!(!data.values().any(|v| v == &client.initiation_secret));
    assert!(!data.values().any(|v| v == &client.token));
}

#[test]
fn two_controllers_isolate_bindings() {
    let relay = TestRelay::spawn_default(RelayConfig::default());
    let alice = TestClient::new("ctl-a", "reg-1", "tok-a", 10);
    let bob = TestClient::new("ctl-b", "reg-2", "tok-b", 20);

    let (alice_pending, alice_send, _alice_revoke, _) = enroll_complete(&relay, &alice);
    let (_bob_pending, _bob_send, bob_revoke, _) = enroll_complete(&relay, &bob);

    // Each controller wakes its own binding.
    for (client, capability) in [(&alice, alice_send.clone()), (&bob, _bob_send.clone())] {
        let (status, _) = relay.post(
            "/v1/wake",
            serde_json::json!({
                "controller_id": client.controller_id,
                "registration_id": client.registration_id,
                "capability": capability,
            }),
        );
        assert_eq!(
            status, 200,
            "owner wake failed for {}",
            client.controller_id
        );
    }

    // Alice cannot wake Bob's binding, even with a valid capability of hers.
    let (status, _) = relay.post(
        "/v1/wake",
        serde_json::json!({
            "controller_id": "ctl-a",
            "registration_id": "reg-2",
            "capability": alice_send.clone(),
        }),
    );
    assert_eq!(status, 404, "cross-controller pair must not resolve");

    // Bob cannot use Alice's capability on Alice's binding, and vice versa.
    let (status, _) = relay.post(
        "/v1/wake",
        serde_json::json!({
            "controller_id": "ctl-a",
            "registration_id": "reg-1",
            "capability": _bob_send.clone(),
        }),
    );
    assert_eq!(status, 403, "foreign capability must be refused");

    // Bob cannot revoke Alice's binding with Bob's own revoke capability.
    let (status, _) = relay.post(
        "/v1/revoke",
        serde_json::json!({
            "binding_id": alice_pending,
            "capability": bob_revoke.clone(),
        }),
    );
    assert_eq!(status, 403, "foreign revoke capability must be refused");
}

#[test]
fn invalid_binding_and_replay_cases() {
    let relay = TestRelay::spawn_default(RelayConfig::default());
    let client = TestClient::new("ctl-1", "reg-1", "tok-a", 30);

    // Unknown pair and unknown pending.
    let (status, _) = relay.post(
        "/v1/wake",
        serde_json::json!({
            "controller_id": "ctl-x", "registration_id": "reg-x", "capability": "nope",
        }),
    );
    assert_eq!(status, 404);
    let (status, body) = relay.post(
        "/v1/revoke",
        serde_json::json!({ "binding_id": "missing", "capability": "nope" }),
    );
    assert_eq!(status, 404, "{body}");
    let (status, _) = relay.post(
        "/v1/enroll/complete",
        serde_json::json!({
            "pending_id": "missing",
            "challenge": b64_of(9, 32),
            "initiation_secret": b64_of(8, 32),
        }),
    );
    assert_eq!(status, 404);

    // Enrollment, then wrong and replayed completions.
    let (status, body) = client.enroll(&relay);
    assert_eq!(status, 200);
    let pending_id = body["pending_id"].as_str().unwrap().to_string();
    let real_challenge = take_challenge(&relay);

    let (status, body) = relay.post(
        "/v1/enroll/complete",
        serde_json::json!({
            "pending_id": pending_id,
            "challenge": b64_of(77, 32),
            "initiation_secret": client.initiation_secret,
        }),
    );
    assert_eq!(status, 400, "wrong challenge: {body}");
    assert_eq!(body["error"], "invalid_challenge");

    let (status, body) = relay.post(
        "/v1/enroll/complete",
        serde_json::json!({
            "pending_id": pending_id,
            "challenge": real_challenge.clone(),
            "initiation_secret": b64_of(78, 32),
        }),
    );
    assert_eq!(status, 400, "wrong initiation secret: {body}");
    assert_eq!(body["error"], "invalid_initiation_secret");

    // A valid completion consumes the challenge; replay is refused.
    let (status, _) = relay.post(
        "/v1/enroll/complete",
        serde_json::json!({
            "pending_id": pending_id,
            "challenge": real_challenge.clone(),
            "initiation_secret": client.initiation_secret,
        }),
    );
    assert_eq!(status, 200);
    let (status, body) = relay.post(
        "/v1/enroll/complete",
        serde_json::json!({
            "pending_id": pending_id,
            "challenge": real_challenge,
            "initiation_secret": client.initiation_secret,
        }),
    );
    assert_eq!(status, 409, "replayed completion: {body}");
    assert_eq!(body["error"], "already_completed");
}

#[test]
fn another_install_cannot_replace_an_active_binding_with_a_token_alone() {
    let relay = TestRelay::spawn_default(RelayConfig::default());
    let owner = TestClient::new("ctl-1", "reg-1", "tok-owner", 40);
    let (_pending, send_capability, _, _) = enroll_complete(&relay, &owner);

    let attacker = TestClient::new("ctl-1", "reg-1", "tok-attacker", 41);
    let attempts_before = relay.delivery.send_count();
    let (status, body) = attacker.enroll(&relay);
    assert_eq!(status, 409, "replacement attempt: {body}");
    assert_eq!(body["error"], "registration_conflict");
    assert_eq!(
        relay.delivery.send_count(),
        attempts_before,
        "a refused enrollment must not deliver anything"
    );

    // The owner binding still works.
    let (status, _) = relay.post(
        "/v1/wake",
        serde_json::json!({
            "controller_id": "ctl-1",
            "registration_id": "reg-1",
            "capability": send_capability,
        }),
    );
    assert_eq!(status, 200, "owner binding must survive the attempt");
}

#[test]
fn pending_registration_expires() {
    let config = RelayConfig {
        pending_ttl_secs: 1,
        ..RelayConfig::default()
    };
    let relay = TestRelay::spawn_default(config);
    let client = TestClient::new("ctl-1", "reg-1", "tok-a", 50);

    let (status, body) = client.enroll(&relay);
    assert_eq!(status, 200);
    let pending_id = body["pending_id"].as_str().unwrap().to_string();
    let challenge = take_challenge(&relay);

    std::thread::sleep(Duration::from_secs(2));
    let (status, body) = relay.post(
        "/v1/enroll/complete",
        serde_json::json!({
            "pending_id": pending_id,
            "challenge": challenge,
            "initiation_secret": client.initiation_secret,
        }),
    );
    assert_eq!(status, 410, "expired completion: {body}");
    assert_eq!(body["error"], "pending_expired");

    // After expiry the registration slot is free again.
    let (status, _) = client.enroll(&relay);
    assert_eq!(status, 200, "expired pending must not block re-enrollment");
}

#[test]
fn binding_capability_expires() {
    let config = RelayConfig {
        binding_ttl_secs: 1,
        ..RelayConfig::default()
    };
    let relay = TestRelay::spawn_default(config);
    let client = TestClient::new("ctl-1", "reg-1", "tok-a", 51);

    let (_, send_capability, _, _) = enroll_complete(&relay, &client);
    std::thread::sleep(Duration::from_secs(2));

    let (status, body) = relay.post(
        "/v1/wake",
        serde_json::json!({
            "controller_id": client.controller_id,
            "registration_id": client.registration_id,
            "capability": send_capability,
        }),
    );
    assert_eq!(status, 410, "expired wake: {body}");
    assert_eq!(body["error"], "binding_expired");
}

#[test]
fn revoke_is_client_only_and_frees_the_registration() {
    let relay = TestRelay::spawn_default(RelayConfig::default());
    let client = TestClient::new("ctl-1", "reg-1", "tok-a", 60);
    let (pending, send_capability, revoke_capability, _) = enroll_complete(&relay, &client);

    // The controller (send capability holder) cannot revoke.
    let (status, body) = relay.post(
        "/v1/revoke",
        serde_json::json!({ "binding_id": pending, "capability": send_capability }),
    );
    assert_eq!(status, 403, "send capability must not revoke: {body}");
    assert_eq!(body["error"], "invalid_capability");

    // The client revokes with its revoke capability.
    let (status, body) = relay.post(
        "/v1/revoke",
        serde_json::json!({ "binding_id": pending, "capability": revoke_capability }),
    );
    assert_eq!(status, 200, "revoke failed: {body}");
    assert_eq!(body["revoked"], true);

    // Replaying the revoke is refused; waking is gone.
    let (status, body) = relay.post(
        "/v1/revoke",
        serde_json::json!({ "binding_id": pending, "capability": revoke_capability }),
    );
    assert_eq!(status, 409, "double revoke: {body}");
    assert_eq!(body["error"], "already_revoked");

    let (status, body) = relay.post(
        "/v1/wake",
        serde_json::json!({
            "controller_id": client.controller_id,
            "registration_id": client.registration_id,
            "capability": send_capability,
        }),
    );
    assert_eq!(status, 410, "wake after revoke: {body}");
    assert_eq!(body["error"], "binding_revoked");

    // A revoked binding frees the slot for a fresh install.
    let reinstall = TestClient::new("ctl-1", "reg-1", "tok-new", 61);
    let (status, _) = reinstall.enroll(&relay);
    assert_eq!(status, 200, "revoked binding must not block re-enrollment");
}

#[test]
fn unregistered_tokens_are_pruned() {
    // Challenge delivery reports the token dead: enrollment fails and nothing
    // is stored.
    let relay = TestRelay::spawn_default(RelayConfig::default());
    let client = TestClient::new("ctl-1", "reg-1", "tok-dead", 70);
    relay.delivery.queue(Err(DeliveryError::Unregistered));
    let (status, body) = client.enroll(&relay);
    assert_eq!(status, 410, "unregistered challenge: {body}");
    assert_eq!(body["error"], "unregistered");
    assert!(
        relay
            .delivery
            .attempts()
            .iter()
            .any(|(t, d, _)| t == "tok-dead"
                && d.get("kind").map(String::as_str) == Some("challenge")),
        "the challenge must have been attempted"
    );
    let (status, _) = client.enroll(&relay);
    assert_eq!(status, 200, "pruned enrollment must not block a retry");

    // Wake delivery reports the token dead: the binding is pruned at once.
    let relay = TestRelay::spawn_default(RelayConfig::default());
    let client = TestClient::new("ctl-1", "reg-2", "tok-gone", 71);
    let (_, send_capability, _, _) = enroll_complete(&relay, &client);
    relay.delivery.queue(Err(DeliveryError::Unregistered));
    let (status, body) = relay.post(
        "/v1/wake",
        serde_json::json!({
            "controller_id": client.controller_id,
            "registration_id": client.registration_id,
            "capability": send_capability,
        }),
    );
    assert_eq!(status, 410, "unregistered wake: {body}");
    assert_eq!(body["error"], "unregistered");
    let (status, _) = relay.post(
        "/v1/wake",
        serde_json::json!({
            "controller_id": client.controller_id,
            "registration_id": client.registration_id,
            "capability": send_capability,
        }),
    );
    assert_eq!(status, 404, "pruned binding must be gone");
}

#[test]
fn retryable_delivery_keeps_the_pending_for_a_bounded_retry() {
    let relay = TestRelay::spawn_default(RelayConfig::default());
    let client = TestClient::new("ctl-1", "reg-1", "tok-a", 80);

    relay.delivery.queue(Err(DeliveryError::Retryable));
    let (status, body) = client.enroll(&relay);
    assert_eq!(status, 503, "retryable challenge: {body}");
    assert_eq!(body["error"], "delivery_retryable");
    let pending_id = body.get("pending_id").and_then(|v| v.as_str());
    assert!(
        pending_id.is_none(),
        "a failed delivery must not confuse clients: {body}"
    );

    // A different install cannot hijack the pending slot.
    let hijacker = TestClient::new("ctl-1", "reg-1", "tok-a", 81);
    let (status, _) = hijacker.enroll(&relay);
    assert_eq!(status, 409, "different nonce must not reuse a pending");

    // The same client retries with identical material and gets the same pending.
    let (status, body) = client.enroll(&relay);
    assert_eq!(status, 200, "retry failed: {body}");
    let retried_pending = body["pending_id"].as_str().expect("pending_id").to_string();

    // The stale first challenge is dead; the fresh one completes.
    let stale = relay
        .delivery
        .attempts()
        .iter()
        .find(|(_, d, r)| r.is_err() && d.get("kind").map(String::as_str) == Some("challenge"))
        .and_then(|(_, d, _)| d.get("challenge").cloned())
        .expect("stale challenge attempt");
    let (status, _) = relay.post(
        "/v1/enroll/complete",
        serde_json::json!({
            "pending_id": retried_pending.clone(),
            "challenge": stale,
            "initiation_secret": client.initiation_secret,
        }),
    );
    assert_eq!(status, 400, "stale challenge must be refused");

    let fresh = take_challenge(&relay);
    let (status, _) = relay.post(
        "/v1/enroll/complete",
        serde_json::json!({
            "pending_id": retried_pending,
            "challenge": fresh,
            "initiation_secret": client.initiation_secret,
        }),
    );
    assert_eq!(status, 200, "fresh challenge must complete");
}

#[test]
fn input_is_bounded() {
    let relay = TestRelay::spawn_default(RelayConfig::default());
    let client = TestClient::new("ctl-1", "reg-1", "tok-a", 90);

    // Body over the relay bound.
    let huge = vec![b'x'; 16 * 1024];
    assert_eq!(relay.post_raw("/v1/enroll", &huge), 413);

    // Oversized single field under the body bound.
    let mut oversized = client.enroll_body();
    oversized["token"] = serde_json::Value::String("t".repeat(5_000));
    let (status, body) = relay.post("/v1/enroll", oversized);
    assert_eq!(status, 400, "oversized field: {body}");
    assert_eq!(body["error"], "bad_request");

    // Malformed JSON and unknown fields.
    assert_eq!(relay.post_raw("/v1/enroll", b"not json"), 400);
    let mut extra = client.enroll_body();
    extra["extra"] = serde_json::json!(1);
    let (status, _) = relay.post("/v1/enroll", extra);
    assert_eq!(status, 400, "unknown fields must be refused");

    // Weak client nonce.
    let mut weak = client.enroll_body();
    weak["client_nonce"] = serde_json::Value::String(b64_of(3, 8));
    let (status, _) = relay.post("/v1/enroll", weak);
    assert_eq!(status, 400, "short nonce must be refused");

    // Wake must not accept payload, target or topic fields.
    let (pending, send_capability, _, _) =
        enroll_complete(&relay, &TestClient::new("ctl-2", "reg-2", "tok-b", 91));
    let _ = pending;
    let (status, _) = relay.post(
        "/v1/wake",
        serde_json::json!({
            "controller_id": "ctl-2",
            "registration_id": "reg-2",
            "capability": send_capability,
            "payload": "arbitrary content",
            "topic": "news",
        }),
    );
    assert_eq!(status, 400, "wake must refuse payload/topic fields");

    // Methods and paths.
    let status = relay
        .client
        .get(format!("{}/v1/enroll", relay.base_url))
        .send()
        .expect("get")
        .status()
        .as_u16();
    assert_eq!(status, 405);
    let (status, _) = relay.post("/v1/nowhere", serde_json::json!({}));
    assert_eq!(status, 404);
}

#[test]
fn rate_limit_applies_per_source() {
    let config = RelayConfig {
        rate_limit_max: 3,
        rate_limit_window_secs: 60,
        ..RelayConfig::default()
    };
    let relay = TestRelay::spawn_default(config);
    let client = TestClient::new("ctl-1", "reg-1", "tok-a", 100);

    // Identical material retries are allowed while the pending stands.
    for _ in 0..3 {
        let (status, _) = client.enroll(&relay);
        assert_eq!(status, 200, "within the limit");
    }
    let (status, body) = client.enroll(&relay);
    assert_eq!(status, 429, "over the limit: {body}");
    assert_eq!(body["error"], "rate_limited");
}

#[test]
fn stored_fcm_tokens_are_encrypted_at_rest() {
    let dir = std::env::temp_dir().join(format!("push-relay-atrest-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let db_path = dir.join("relay.db");
    let _ = std::fs::remove_file(&db_path);

    let relay = TestRelay::spawn(
        RelayConfig::default(),
        Store::open(&db_path, &TEST_KEY).expect("file store"),
    );
    let client = TestClient::new("ctl-1", "reg-1", "fcm-secret-token-value", 110);
    let (status, _) = client.enroll(&relay);
    assert_eq!(status, 200);

    let conn = rusqlite::Connection::open(&db_path).expect("open store for reading");
    conn.busy_timeout(Duration::from_secs(5)).ok();
    let stored: Vec<u8> = conn
        .query_row("SELECT token_enc FROM bindings LIMIT 1", [], |row| {
            row.get(0)
        })
        .expect("binding row");
    // Layout: 12-byte AES-GCM nonce || ciphertext || 16-byte tag. The plaintext
    // token must not appear anywhere in the stored bytes.
    assert_eq!(
        stored.len(),
        12 + client.token.len() + 16,
        "stored token must be exactly nonce + ciphertext + tag"
    );
    assert!(
        !stored
            .windows(client.token.len())
            .any(|w| w == client.token.as_bytes()),
        "plaintext FCM token found at rest"
    );
}

#[test]
fn retry_must_match_each_original_enrollment_field() {
    let relay = TestRelay::spawn_default(RelayConfig::default());
    let client = TestClient::new("ctl-1", "reg-1", "tok-a", 140);
    let (status, body) = client.enroll(&relay);
    assert_eq!(status, 200, "enroll failed: {body}");
    let pending_id = body["pending_id"].as_str().expect("pending_id").to_string();
    let original_challenge = take_challenge(&relay);

    for (field, replacement) in [
        ("token", "tok-b".to_owned()),
        ("client_nonce", b64_of(0x7f, 32)),
        ("initiation_secret", b64_of(0x7f, 32)),
    ] {
        let mut retry = client.enroll_body();
        retry[field] = replacement.into();
        let (status, body) = relay.post("/v1/enroll", retry);
        assert_eq!(status, 409, "a changed {field} must not reset the pending");
        assert_eq!(body["error"], "registration_conflict");
    }
    let challenges = relay
        .delivery
        .attempts()
        .iter()
        .filter(|(_, data, _)| data.get("kind").map(String::as_str) == Some("challenge"))
        .count();
    assert_eq!(challenges, 1, "a refused retry must not deliver anything");

    // The original holder still completes with the original challenge.
    let (status, body) = relay.post(
        "/v1/enroll/complete",
        serde_json::json!({
            "pending_id": pending_id,
            "challenge": original_challenge,
            "initiation_secret": client.initiation_secret,
        }),
    );
    assert_eq!(
        status, 200,
        "the original holder must still complete: {body}"
    );
}

#[test]
fn late_rejected_challenge_does_not_delete_a_superseded_challenge() {
    let relay = TestRelay::spawn_default(RelayConfig::default());
    let client = TestClient::new("ctl-1", "reg-1", "tok-a", 150);
    let base_url = relay.base_url.clone();

    // The first challenge delivery fails late: while it is in flight, a retry
    // with identical material supersedes it with a fresh challenge that is
    // delivered successfully.
    relay.delivery.queue(Err(DeliveryError::Unregistered));
    let hook_body = serde_json::json!({
        "controller_id": client.controller_id,
        "registration_id": client.registration_id,
        "token": client.token,
        "client_nonce": client.client_nonce,
        "initiation_secret": client.initiation_secret,
    });
    let superseded_pending = Arc::new(Mutex::new(String::new()));
    let capture = Arc::clone(&superseded_pending);
    relay.delivery.set_hook(move |data| {
        if data.get("kind").map(String::as_str) != Some("challenge") {
            return;
        }
        let response = reqwest::blocking::Client::builder()
            .no_proxy()
            .build()
            .expect("hook client")
            .post(format!("{base_url}/v1/enroll"))
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(hook_body.to_string())
            .send()
            .expect("retry request");
        assert_eq!(response.status().as_u16(), 200, "the retry must succeed");
        let body: serde_json::Value = response.json().expect("retry body");
        *capture.lock().unwrap() = body["pending_id"]
            .as_str()
            .expect("retry pending_id")
            .to_string();
    });

    let (status, _) = client.enroll(&relay);
    assert_eq!(status, 410, "the late rejection is still reported");

    // The superseding challenge belongs to a pending row that must survive.
    let pending_id = superseded_pending.lock().unwrap().clone();
    assert!(
        !pending_id.is_empty(),
        "the retry must have issued a pending id"
    );
    let challenge = take_challenge(&relay);
    let (status, body) = relay.post(
        "/v1/enroll/complete",
        serde_json::json!({
            "pending_id": pending_id,
            "challenge": challenge,
            "initiation_secret": client.initiation_secret,
        }),
    );
    assert_eq!(
        status, 200,
        "a superseded pending must survive the late rejection: {body}"
    );
}

#[test]
fn late_rejected_challenge_does_not_delete_an_active_binding() {
    let relay = TestRelay::spawn_default(RelayConfig::default());
    let client = TestClient::new("ctl-1", "reg-1", "tok-a", 160);
    let base_url = relay.base_url.clone();
    let delivery = relay.delivery.clone();
    let hook_retry_body = serde_json::json!({
        "controller_id": client.controller_id,
        "registration_id": client.registration_id,
        "token": client.token,
        "client_nonce": client.client_nonce,
        "initiation_secret": client.initiation_secret,
    });
    let hook_secret = client.initiation_secret.clone();

    relay.delivery.queue(Err(DeliveryError::Unregistered));
    let active_send_capability = Arc::new(Mutex::new(String::new()));
    let capture = Arc::clone(&active_send_capability);
    relay.delivery.set_hook(move |data| {
        if data.get("kind").map(String::as_str) != Some("challenge") {
            return;
        }
        let http = reqwest::blocking::Client::builder()
            .no_proxy()
            .build()
            .expect("hook client");
        // A retry with identical material supersedes the in-flight challenge.
        let response = http
            .post(format!("{base_url}/v1/enroll"))
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(hook_retry_body.to_string())
            .send()
            .expect("retry request");
        assert_eq!(response.status().as_u16(), 200, "the retry must succeed");
        let body: serde_json::Value = response.json().expect("retry body");
        let pending_id = body["pending_id"].as_str().expect("pending_id").to_string();

        // Completing with the fresh challenge activates the binding.
        let challenge = delivery
            .sends()
            .into_iter()
            .rev()
            .find(|(_, data)| data.get("kind").map(String::as_str) == Some("challenge"))
            .expect("fresh challenge")
            .1
            .get("challenge")
            .cloned()
            .expect("challenge field");
        let complete_body = serde_json::json!({
            "pending_id": pending_id,
            "challenge": challenge,
            "initiation_secret": hook_secret,
        });
        let response = http
            .post(format!("{base_url}/v1/enroll/complete"))
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(complete_body.to_string())
            .send()
            .expect("complete request");
        assert_eq!(response.status().as_u16(), 200, "the retry must complete");
        let body: serde_json::Value = response.json().expect("complete body");
        *capture.lock().unwrap() = body["send_capability"]
            .as_str()
            .expect("send_capability")
            .to_string();
    });

    let (status, _) = client.enroll(&relay);
    assert_eq!(status, 410, "the late rejection is still reported");

    // The activated binding must survive the late rejection.
    let capability = active_send_capability.lock().unwrap().clone();
    assert!(
        !capability.is_empty(),
        "the hook must have activated the binding"
    );
    let (status, body) = relay.post(
        "/v1/wake",
        serde_json::json!({
            "controller_id": client.controller_id,
            "registration_id": client.registration_id,
            "capability": capability,
        }),
    );
    assert_eq!(
        status, 200,
        "the active binding must survive the late rejection: {body}"
    );
}

#[test]
fn rate_state_cap_refuses_excess_new_sources() {
    let config = RelayConfig {
        rate_limit_max: 10,
        rate_limit_window_secs: 60,
        rate_limit_state_cap: 4,
        ..RelayConfig::default()
    };
    let relay = TestRelay::spawn_default(config);

    // Four distinct sources fill the cap; each stays within its own
    // per-source limit and is admitted.
    for octet in 2..=5u8 {
        let status = post_from(&relay, octet, "/v1/enroll", serde_json::json!({}));
        assert_eq!(status, 400, "source 127.0.0.{octet} must be admitted");
    }
    // The cap is full of live windows: a fifth distinct source is refused.
    let status = post_from(&relay, 6, "/v1/enroll", serde_json::json!({}));
    assert_eq!(status, 429, "excess new source keys must be refused");
    // An admitted source keeps its own window.
    let status = post_from(&relay, 2, "/v1/enroll", serde_json::json!({}));
    assert_eq!(status, 400, "an admitted source must keep working");
}

#[test]
fn rate_state_cap_reuses_expired_slots() {
    let relay = TestRelay::spawn_default(RelayConfig {
        rate_limit_window_secs: 0, // expire immediately, without a clock-dependent wait
        rate_limit_state_cap: 1,
        ..RelayConfig::default()
    });
    for source in [2, 3] {
        assert_eq!(
            post_from(&relay, source, "/v1/enroll", serde_json::json!({})),
            400,
            "an expired window must not exclude a new source"
        );
    }
}
