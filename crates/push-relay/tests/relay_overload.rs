//! Overload behaviour of the relay under a slow transport (plan item 7.04).
//!
//! Simulates a slow transport plus a burst of 60 wakes on the real four-worker
//! fixture and records per-request latency. Successful delivery latency and
//! shed (rejected) latency are reported separately: shedding is honest
//! overload behaviour, not delivery performance. A fresh enrollment must
//! succeed through reserved capacity during wake saturation, never as a 503,
//! and identity, delivery accounting and egress limits must survive the storm
//! with no automatic replay.

mod common;

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use common::{enroll_complete, TestClient, TestRelay};
use entropy_push_relay::relay::RelayConfig;

fn storm_config() -> RelayConfig {
    RelayConfig {
        rate_limit_max: 1000,
        ..RelayConfig::default()
    }
}

/// POST from a distinct loopback source and record the elapsed wall time.
fn post_timed(base_url: &str, octet: u8, path: &str, body: serde_json::Value) -> (u16, u128) {
    let source: std::net::IpAddr = format!("127.0.0.{octet}").parse().expect("loopback");
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .local_address(source)
        .build()
        .expect("sourced client");
    let start = Instant::now();
    let status = client
        .post(format!("{base_url}{path}"))
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body.to_string())
        .send()
        .expect("relay request")
        .status()
        .as_u16();
    (status, start.elapsed().as_millis())
}

fn wake_body(client: &TestClient, capability: &str) -> serde_json::Value {
    serde_json::json!({
        "controller_id": client.controller_id,
        "registration_id": client.registration_id,
        "capability": capability,
    })
}

fn p95(samples: &[u128]) -> u128 {
    if samples.is_empty() {
        return 0;
    }
    let mut sorted: Vec<u128> = samples.to_vec();
    sorted.sort_unstable();
    let rank = ((sorted.len() as f64) * 0.95).ceil() as usize;
    sorted[rank.saturating_sub(1)]
}

fn max_ms(samples: &[u128]) -> u128 {
    samples.iter().copied().max().unwrap_or(0)
}

fn spawn_wake_flood(
    relay: &TestRelay,
    body: &serde_json::Value,
) -> Vec<std::thread::JoinHandle<(u16, u128)>> {
    (0..60u8)
        .map(|i| {
            let base_url = relay.base_url.clone();
            let body = body.clone();
            std::thread::spawn(move || post_timed(&base_url, 2 + i, "/v1/wake", body))
        })
        .collect()
}

#[test]
fn slow_transport_bounds_wake_latency_under_sixty_wakes() {
    let relay = TestRelay::spawn_default(storm_config());
    let transport_delay = Duration::from_millis(300);
    relay.delivery.set_delay(transport_delay);
    let client = TestClient::new("ctl-storm", "reg-1", "tok-storm", 10);
    let (pending, send_capability, _, _) = enroll_complete(&relay, &client);
    let body = wake_body(&client, &send_capability);

    let handles = spawn_wake_flood(&relay, &body);
    let results: Vec<(u16, u128)> = handles.into_iter().map(|h| h.join().unwrap()).collect();

    let successful: Vec<u128> = results
        .iter()
        .filter(|(code, _)| *code == 200)
        .map(|(_, ms)| *ms)
        .collect();
    let shed: Vec<u128> = results
        .iter()
        .filter(|(code, _)| *code == 503)
        .map(|(_, ms)| *ms)
        .collect();
    let unexpected: Vec<(u16, u128)> = results
        .iter()
        .filter(|(code, _)| !matches!(code, 200 | 503))
        .cloned()
        .collect();
    assert!(
        unexpected.is_empty(),
        "every wake must be delivered or shed as retryable: {unexpected:?}"
    );
    assert!(
        !successful.is_empty(),
        "the storm must deliver at least one wake"
    );
    let p95_success = p95(&successful);
    let p95_shed = p95(&shed);
    let max_success = max_ms(&successful);
    let max_shed = max_ms(&shed);
    println!(
        "60 slow wakes ({} ms transport): delivered={} shed={} \
         p95_delivered={p95_success} ms max_delivered={max_success} ms \
         p95_shed={p95_shed} ms max_shed={max_shed} ms",
        transport_delay.as_millis(),
        successful.len(),
        shed.len(),
    );
    // Delivery performance: a successful wake costs the transport delay plus
    // slot handling, never an unbounded queue drain.
    assert!(
        p95_success <= 1_500,
        "successful wake p95 {p95_success} ms exceeds the delivery budget"
    );
    assert!(
        *successful.iter().max().unwrap() <= 3_000,
        "slowest successful wake exceeds the delivery budget"
    );
    // Overload behaviour: a shed is an immediate, honest rejection, not a wait.
    assert!(
        p95_shed <= 500,
        "shed p95 {p95_shed} ms must stay immediate"
    );

    // No automatic replay: the transport saw exactly the delivered wakes.
    let wake_attempts = relay
        .delivery
        .attempts()
        .iter()
        .filter(|(_, data, _)| data.get("kind").map(String::as_str) == Some("wake"))
        .count();
    assert_eq!(
        wake_attempts,
        successful.len(),
        "a shed wake must never reach the transport or be retried automatically"
    );

    // Identity and delivery accounting: every delivered wake is opaque and
    // bound to this registration's token, and the binding survives the storm.
    let wakes: Vec<(String, std::collections::BTreeMap<String, String>)> = relay
        .delivery
        .sends()
        .into_iter()
        .filter(|(_, data)| data.get("kind").map(String::as_str) == Some("wake"))
        .collect();
    assert_eq!(
        wakes.len(),
        successful.len(),
        "one delivery per accepted wake"
    );
    for (token, data) in &wakes {
        assert_eq!(token, &client.token, "wake must go to the bound token");
        let keys: BTreeSet<String> = data.keys().cloned().collect();
        assert_eq!(
            keys,
            BTreeSet::from(["kind".to_string(), "binding_id".to_string()])
        );
        assert_eq!(data["binding_id"], pending);
    }
    let (status, body) = relay.post("/v1/wake", wake_body(&client, &send_capability));
    assert_eq!(status, 200, "the binding must survive the storm: {body}");
}

#[test]
fn fresh_enrollment_succeeds_during_wake_saturation() {
    let relay = TestRelay::spawn_default(storm_config());
    let transport_delay = Duration::from_secs(2);
    relay.delivery.set_delay(transport_delay);
    let flooder = TestClient::new("ctl-flood", "reg-f", "tok-flood", 20);
    let (_, send_capability, _, _) = enroll_complete(&relay, &flooder);
    let body = wake_body(&flooder, &send_capability);

    // Saturate the wake send slots: the accepted wakes block their workers for
    // the full transport delay while the rest are shed.
    let handles = spawn_wake_flood(&relay, &body);
    std::thread::sleep(Duration::from_millis(500));

    // A fresh install must get real capacity, not a 503: the wake gate leaves
    // install endpoints a worker, and enrollment is never shed by it.
    let victim = TestClient::new("ctl-victim", "reg-v", "tok-victim", 30);
    let start = Instant::now();
    let (status, body) = victim.enroll(&relay);
    let elapsed = start.elapsed();
    println!(
        "enrollment during saturation: status={status} elapsed={} ms",
        elapsed.as_millis()
    );
    assert_eq!(
        status, 200,
        "enrollment must succeed during wake saturation, not be shed: {body}"
    );
    assert!(
        elapsed <= transport_delay * 2 + Duration::from_secs(1),
        "enrollment waited {} ms behind the wake flood",
        elapsed.as_millis()
    );

    // Identity: the enrolled victim completes with its own challenge and the
    // flood's sheds were never replayed into it.
    let pending_id = body["pending_id"].as_str().expect("pending_id").to_string();
    let challenge = common::take_challenge(&relay);
    let (status, body) = relay.post(
        "/v1/enroll/complete",
        serde_json::json!({
            "pending_id": pending_id,
            "challenge": challenge,
            "initiation_secret": victim.initiation_secret,
        }),
    );
    assert_eq!(status, 200, "completion after the flood: {body}");

    let results: Vec<(u16, u128)> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    let delivered = results.iter().filter(|(code, _)| *code == 200).count();
    let wake_attempts = relay
        .delivery
        .attempts()
        .iter()
        .filter(|(_, data, _)| data.get("kind").map(String::as_str) == Some("wake"))
        .count();
    assert_eq!(
        wake_attempts, delivered,
        "no automatic replay: exactly one transport attempt per delivered wake"
    );
}
