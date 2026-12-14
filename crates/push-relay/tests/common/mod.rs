//! Shared helpers for the push-relay HTTP integration tests.
//!
//! The seam under test is the relay HTTP boundary against a fake
//! [`Delivery`] transport, plus the SQLite file for the at-rest check.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use entropy_push_relay::relay::{RelayConfig, RelayHttp, Store};
use entropy_push_relay::{Delivery, DeliveryError};

pub const TEST_KEY: [u8; 32] = [0x5a; 32];

/// One recorded delivery attempt, including its result.
pub type Attempt = (String, BTreeMap<String, String>, Result<(), DeliveryError>);

/// Records every delivery attempt and replays a scripted list of results.
/// When the script is empty every send succeeds. An optional one-shot hook
/// runs inside the first delivery, which lets a test interleave another HTTP
/// request while a delivery is still in flight.
pub struct FakeDelivery {
    attempts: Mutex<Vec<Attempt>>,
    script: Mutex<std::collections::VecDeque<Result<(), DeliveryError>>>,
    hook: Mutex<Option<Box<dyn Fn(&BTreeMap<String, String>) + Send + Sync>>>,
    delay: Mutex<std::time::Duration>,
}

impl FakeDelivery {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            attempts: Mutex::new(Vec::new()),
            script: Mutex::new(std::collections::VecDeque::new()),
            hook: Mutex::new(None),
            delay: Mutex::new(std::time::Duration::ZERO),
        })
    }

    /// Make every `send` block for this long, simulating a slow transport.
    pub fn set_delay(&self, delay: std::time::Duration) {
        *self.delay.lock().unwrap() = delay;
    }

    /// Queue the result for the next `send` call.
    pub fn queue(&self, result: Result<(), DeliveryError>) {
        self.script.lock().unwrap().push_back(result);
    }

    /// Install a one-shot hook fired inside the first delivery, after its
    /// scripted result has been taken and before the attempt is recorded.
    pub fn set_hook(&self, hook: impl Fn(&BTreeMap<String, String>) + Send + Sync + 'static) {
        *self.hook.lock().unwrap() = Some(Box::new(hook));
    }

    /// Every attempt, in order, including failures.
    pub fn attempts(&self) -> Vec<Attempt> {
        self.attempts.lock().unwrap().clone()
    }

    /// Only the attempts that succeeded.
    pub fn sends(&self) -> Vec<(String, BTreeMap<String, String>)> {
        self.attempts()
            .into_iter()
            .filter(|(_, _, result)| result.is_ok())
            .map(|(token, data, _)| (token, data))
            .collect()
    }

    pub fn send_count(&self) -> usize {
        self.sends().len()
    }
}

impl Delivery for FakeDelivery {
    fn send(&self, token: &str, data: &BTreeMap<String, String>) -> Result<(), DeliveryError> {
        let result = self.script.lock().unwrap().pop_front();
        let delay = *self.delay.lock().unwrap();
        if !delay.is_zero() {
            std::thread::sleep(delay);
        }
        let hook = self.hook.lock().unwrap().take();
        if let Some(hook) = hook {
            hook(data);
        }
        let result = result.unwrap_or(Ok(()));
        self.attempts
            .lock()
            .unwrap()
            .push((token.to_string(), data.clone(), result));
        result
    }
}

/// A relay bound to an ephemeral 127.0.0.1 port, plus the address of a test
/// HTTP client and the fake transport.
pub struct TestRelay {
    pub base_url: String,
    pub delivery: Arc<FakeDelivery>,
    pub unifiedpush: Arc<FakeDelivery>,
    pub client: reqwest::blocking::Client,
}

impl TestRelay {
    /// Spawn the relay on several worker threads. tiny_http queues requests
    /// from per-connection threads, so a single consumer would deadlock a
    /// test that issues one request from inside a delivery hook.
    pub fn spawn(config: RelayConfig, store: Store) -> Self {
        let delivery = FakeDelivery::new();
        let unifiedpush = FakeDelivery::new();
        let relay = Arc::new(RelayHttp::with_transports(
            store,
            Some(delivery.clone()),
            Some(unifiedpush.clone()),
            config,
        ));
        let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").expect("bind relay"));
        let addr = server.server_addr();
        for _ in 0..4 {
            let relay = Arc::clone(&relay);
            let server = Arc::clone(&server);
            std::thread::spawn(move || {
                while let Ok(request) = server.recv() {
                    if relay.handle(request).is_err() {
                        break;
                    }
                }
            });
        }
        Self {
            base_url: format!("http://{addr}"),
            delivery,
            unifiedpush,
            client: reqwest::blocking::Client::builder()
                .no_proxy()
                .build()
                .expect("test client"),
        }
    }

    pub fn spawn_default(config: RelayConfig) -> Self {
        Self::spawn(
            config,
            Store::open_in_memory(&TEST_KEY).expect("memory store"),
        )
    }

    /// POST a JSON body and return (status, parsed body or raw text).
    pub fn post(&self, path: &str, body: serde_json::Value) -> (u16, serde_json::Value) {
        let response = self
            .client
            .post(format!("{}{path}", self.base_url))
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body.to_string())
            .send()
            .expect("relay request");
        let status = response.status().as_u16();
        let text = response.text().expect("response body");
        match serde_json::from_str(&text) {
            Ok(value) => (status, value),
            Err(_) => (status, serde_json::Value::String(text)),
        }
    }

    /// POST a raw byte body (for bound checks) and return the status only.
    pub fn post_raw(&self, path: &str, body: &[u8]) -> u16 {
        self.client
            .post(format!("{}{path}", self.base_url))
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body.to_vec())
            .send()
            .expect("relay request")
            .status()
            .as_u16()
    }
}

/// A client identity for enrollment tests.
pub struct TestClient {
    pub controller_id: String,
    pub registration_id: String,
    pub token: String,
    pub client_nonce: String,
    pub initiation_secret: String,
}

impl TestClient {
    pub fn new(controller_id: &str, registration_id: &str, token: &str, seed: u8) -> Self {
        Self {
            controller_id: controller_id.into(),
            registration_id: registration_id.into(),
            token: token.into(),
            client_nonce: b64_of(seed, 32),
            initiation_secret: b64_of(seed.wrapping_add(0x80), 32),
        }
    }

    pub fn enroll_body(&self) -> serde_json::Value {
        serde_json::json!({
            "controller_id": self.controller_id,
            "registration_id": self.registration_id,
            "token": self.token,
            "client_nonce": self.client_nonce,
            "initiation_secret": self.initiation_secret,
        })
    }

    pub fn enroll(&self, relay: &TestRelay) -> (u16, serde_json::Value) {
        relay.post("/v1/enroll", self.enroll_body())
    }
}

/// Deterministic base64 (STANDARD, padded) of `len` bytes seeded by `seed`.
pub fn b64_of(seed: u8, len: usize) -> String {
    let bytes: Vec<u8> = (0..len)
        .map(|i| seed.wrapping_mul(31).wrapping_add(i as u8))
        .collect();
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// POST from a distinct loopback source address so the relay sees a different
/// remote source. Linux treats the whole 127/8 as local, so a client bound to
/// 127.0.0.N reaches a server listening on 127.0.0.1.
pub fn post_from(relay: &TestRelay, octet: u8, path: &str, body: serde_json::Value) -> u16 {
    let source: std::net::IpAddr = format!("127.0.0.{octet}")
        .parse()
        .expect("loopback address");
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .local_address(source)
        .build()
        .expect("sourced client");
    client
        .post(format!("{}{path}", relay.base_url))
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body.to_string())
        .send()
        .expect("relay request")
        .status()
        .as_u16()
}

/// Full enrollment through completion. Returns (pending_id, send_capability,
/// revoke_capability, expires_at) and asserts every step succeeded.
pub fn enroll_complete(relay: &TestRelay, client: &TestClient) -> (String, String, String, u64) {
    let (status, body) = client.enroll(relay);
    assert_eq!(status, 200, "enroll failed: {body}");
    let pending_id = body["pending_id"].as_str().expect("pending_id").to_string();

    let challenge = take_challenge(relay);
    let (status, body) = relay.post(
        "/v1/enroll/complete",
        serde_json::json!({
            "pending_id": pending_id,
            "challenge": challenge,
            "initiation_secret": client.initiation_secret,
        }),
    );
    assert_eq!(status, 200, "complete failed: {body}");
    (
        pending_id,
        body["send_capability"]
            .as_str()
            .expect("send_capability")
            .to_string(),
        body["revoke_capability"]
            .as_str()
            .expect("revoke_capability")
            .to_string(),
        body["expires_at"].as_u64().expect("expires_at"),
    )
}

/// Reads the challenge from the newest successful challenge push.
pub fn take_challenge(relay: &TestRelay) -> String {
    let (_, data) = relay
        .delivery
        .sends()
        .into_iter()
        .rev()
        .find(|(_, data)| data.get("kind").map(String::as_str) == Some("challenge"))
        .expect("challenge delivery");
    data.get("challenge").cloned().expect("challenge field")
}
