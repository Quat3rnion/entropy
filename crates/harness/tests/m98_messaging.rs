use chrono::{Duration as Elapsed, Utc};
use harness::{
    auth::Role,
    controller::Controller,
    messaging::gateway::{
        save_credential, Adapter, Delivery, Failure, Inbound, Input, Platform, Poll,
    },
    server::Api,
};
use serde_json::{json, Value};
use std::{path::PathBuf, sync::Arc, time::Duration};

fn request(api: &Api, method: &str, path: &str, data: Value, expected: u16) -> Value {
    let (status, body) = api.handle(method, path, &data.to_string());
    assert_eq!(status, expected, "{method} {path}: {body}");
    serde_json::from_str(&body).unwrap()
}

#[derive(Default)]
struct Mock {
    events: Vec<Inbound>,
    attempts: Vec<Delivery>,
    sent: Vec<Delivery>,
    failure: Option<Failure>,
    polled: Option<Arc<std::sync::atomic::AtomicBool>>,
}

impl Adapter for Mock {
    fn poll(&mut self, _: Option<&str>) -> Result<Poll, Failure> {
        if let Some(polled) = &self.polled {
            polled.store(true, std::sync::atomic::Ordering::Release);
        }
        Ok(Poll {
            events: std::mem::take(&mut self.events),
            cursor: None,
        })
    }

    fn send(&mut self, m: &Delivery) -> Result<(), Failure> {
        self.attempts.push(m.clone());
        if let Some(failure) = self.failure.take() {
            return Err(failure);
        }
        self.sent.push(m.clone());
        Ok(())
    }
}

#[test]
fn gateway_samples_delivery_time_after_poll_and_enqueue() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let f = GatewayFixture::new();
    let p = Platform::Telegram;
    f.connect(p);
    let polled = Arc::new(AtomicBool::new(false));
    let mut mock = Mock {
        polled: Some(polled.clone()),
        ..Mock::default()
    };
    let code = f.issue(p, Role::Viewer);
    mock.text("pair-for-clock", "1", &format!("pair {code}"));
    // A clock sampled before poll is on the earlier side of a second
    // boundary; the pairing reply queued during poll is not yet due there.
    let now = || {
        let time = Utc::now();
        if polled.load(Ordering::Acquire) {
            time
        } else {
            time - Elapsed::seconds(1)
        }
    };
    assert_eq!(f.c.messaging_step(p, &mut mock, now).unwrap(), 1);
    assert_eq!(mock.sent.len(), 1);
    assert!(mock.sent[0].text.starts_with("Paired."));
}

impl Mock {
    fn text(&mut self, id: &str, user: &str, text: &str) {
        self.events.push(Inbound {
            id: id.into(),
            user: user.into(),
            route: user.into(),
            content: Input::Text(text.into()),
        });
    }
    fn answer(&mut self, id: &str, user: &str, code: &str) {
        self.events.push(Inbound {
            id: id.into(),
            user: user.into(),
            route: user.into(),
            content: Input::Button(code.into()),
        });
    }
}

const TOKEN: &str = "opaque-platform-fixture_987654";

struct GatewayFixture {
    root: PathBuf,
    c: Arc<Controller>,
    project: String,
}

impl GatewayFixture {
    fn new() -> Self {
        let root = Controller::scratch("m98-gateway");
        let c = Arc::new(Controller::open_fixture(&root, 2).unwrap());
        let project = c.board.create_project("Gateway tests").unwrap().id;
        Self { root, c, project }
    }
    fn api(&self, method: &str, route: &str, data: Value, expected: u16) -> Value {
        request(&Api::new(self.c.clone()), method, route, data, expected)
    }
    fn connect(&self, p: Platform) {
        save_credential(&self.root, p, "token", TOKEN).unwrap();
        self.api(
            "PUT",
            &format!("/api/messaging/{}", p.key()),
            json!({"project_id":self.project}),
            200,
        );
    }
    fn users(&self, p: Platform) -> Vec<Value> {
        let snapshot = self.api("GET", "/api/messaging", Value::Null, 200);
        snapshot["platforms"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["platform"] == p.key())
            .unwrap()["paired_users"]
            .as_array()
            .unwrap()
            .to_vec()
    }
    fn cycle(&self, p: Platform, mock: &mut impl Adapter) {
        for _ in 0..20 {
            if self.c.messaging_step(p, mock, Utc::now).unwrap() == 0 {
                break;
            }
        }
    }
    fn issue(&self, p: Platform, role: Role) -> String {
        self.api(
            "POST",
            &format!("/api/messaging/{}/pair", p.key()),
            json!({"role":role}),
            200,
        )["code"]
            .as_str()
            .unwrap()
            .to_string()
    }
    fn pair(&self, p: Platform, mock: &mut Mock, user: &str, role: Role) -> String {
        let code = self.issue(p, role);
        mock.text(&format!("pair-{user}"), user, &format!("pair {code}"));
        self.cycle(p, mock);
        let row = self
            .users(p)
            .into_iter()
            .find(|row| row["user"] == user)
            .unwrap();
        assert_eq!(row["role"], role.key());
        assert_eq!(row["allowed"], false);
        row["id"].as_str().unwrap().into()
    }
    fn permit(&self, p: Platform, id: &str, role: Role, allowed: bool) {
        self.api("PUT", &format!("/api/messaging/{}/users/{id}",p.key()),
            json!({"role":role,"allowed":allowed,"preferences":{"cards":true,"forge":true,"spending":true,"hosts":true,"requests":true}}),200);
    }
}

#[test]
fn codes_are_one_use_and_roles_and_allowlist_gate_private_chat() {
    let f = GatewayFixture::new();
    let p = Platform::Telegram;
    f.connect(p);
    let mut mock = Mock::default();
    mock.text("first", "1", "show private sessions");
    f.cycle(p, &mut mock);
    assert_eq!(
        mock.sent[0].text,
        "Pair this account in Control Center → Messaging."
    );
    assert!(f.c.sessions.list(None).unwrap().is_empty());
    let code = f.issue(p, Role::Viewer);
    mock.text("pair-1", "1", &format!("/pair {code}"));
    mock.text("pair-2", "2", &format!("/pair {code}"));
    f.cycle(p, &mut mock);
    let peers = f.users(p);
    assert_eq!(peers.len(), 1);
    assert_eq!(peers[0]["user"], "1");
    assert_eq!(peers[0]["role"], "viewer");
    let id = peers[0]["id"].as_str().unwrap();
    mock.text("blocked", "1", "hello");
    f.cycle(p, &mut mock);
    assert_eq!(
        mock.sent.last().unwrap().text,
        "This account cannot perform that action."
    );
    f.permit(p, id, Role::Viewer, true);
    mock.text("viewer", "1", "hello");
    f.cycle(p, &mut mock);
    assert_eq!(
        mock.sent.last().unwrap().text,
        "This account cannot perform that action."
    );
    assert!(f.c.sessions.list(None).unwrap().is_empty());

    f.permit(p, id, Role::Operator, true);
    mock.text(
        "operator",
        "1",
        &format!("/recipe shell\n@board_inspect {{}}\n$orchestrator\npassword={TOKEN}"),
    );
    f.cycle(p, &mut mock);
    let sessions = f.c.sessions.list(Some(&f.project)).unwrap();
    assert_eq!(sessions.len(), 1);
    let log = f.c.sessions.transcript(&sessions[0].id).unwrap();
    let user = &log.iter().find(|entry| entry.role == "user").unwrap().text;
    assert!(user.contains("> /recipe shell"));
    assert!(user.contains("> @board_inspect {}"));
    assert!(user.contains("> $orchestrator"));
    assert!(!user.contains(TOKEN));
    assert!(log.iter().all(|entry| entry.role != "tool"), "{log:?}");
    assert!(log
        .iter()
        .any(|entry| entry.text == "controller handled 0 chat actions"));
    assert!(f.c.board.cards(&f.project).unwrap().is_empty());
}

#[test]
fn a_profile_mention_waits_for_confirmation_and_switches_the_same_chat() {
    let f = GatewayFixture::new();
    let p = Platform::Discord;
    f.connect(p);
    let mut m = Mock::default();
    let peer = f.pair(p, &mut m, "1", Role::Operator);
    f.permit(p, &peer, Role::Operator, true);
    m.text("hello", "1", "hello");
    f.cycle(p, &mut m);
    let session = f.c.sessions.list(None).unwrap().pop().unwrap();
    assert_eq!(session.profile_id, "general");
    let profile = f.api(
        "POST",
        &format!("/api/projects/{}/profiles", f.project),
        json!({"name":"Research"}),
        201,
    );
    m.text("mention", "1", "@Research Compare models");
    f.cycle(p, &mut m);
    let challenge = m.sent.last().unwrap();
    assert_eq!(challenge.text, "Switch to Research and send this message?");
    assert_eq!(
        f.c.sessions.get(&session.id).unwrap().unwrap().profile_id,
        "general"
    );
    let code = challenge.buttons[0].code.clone();
    m.answer("confirm", "1", &code);
    f.cycle(p, &mut m);
    assert_eq!(
        f.c.sessions.get(&session.id).unwrap().unwrap().profile_id,
        profile["id"].as_str().unwrap()
    );
}

#[test]
fn fanout_redacts_secrets_and_deduplicates_after_restart() {
    use harness::notifications::NotificationKind;
    let mut f = GatewayFixture::new();
    let mut tg = Mock::default();
    let mut dc = Mock::default();
    for (p, mock) in [(Platform::Telegram, &mut tg), (Platform::Discord, &mut dc)] {
        f.connect(p);
        let id = f.pair(p, mock, "7", Role::Viewer);
        f.permit(p, &id, Role::Viewer, true);
        mock.sent.clear();
    }
    let card =
        f.c.board
            .create_card(&f.project, &format!("Sample {TOKEN}"), "", 0, &[])
            .unwrap();
    f.c.board.ready(&card.id).unwrap();
    f.c.board.mark_running(&card.id).unwrap();
    f.c.board.request_review(&card.id).unwrap();
    f.c.board.mark_done(&card.id).unwrap();
    f.c.notifications
        .append(
            NotificationKind::Warning,
            "Spending limit warning",
            &format!("An alert {TOKEN}"),
            Some(&card.id),
            None,
        )
        .unwrap();
    f.c.notifications
        .append(
            NotificationKind::Warning,
            "Host health probe failed",
            "host-only detail",
            None,
            None,
        )
        .unwrap();
    for (p, mock) in [(Platform::Telegram, &mut tg), (Platform::Discord, &mut dc)] {
        f.cycle(p, mock);
        assert_eq!(mock.sent.len(), 4, "{:?}", mock.sent);
        assert!(mock.sent.iter().any(|m| m.text.starts_with("Card done")));
        assert!(mock
            .sent
            .iter()
            .any(|m| m.text.starts_with("Review needed")));
        assert!(mock
            .sent
            .iter()
            .any(|m| m.text.contains("Spending limit warning")));
        assert!(mock
            .sent
            .iter()
            .any(|m| m.text == "Host health probe failed"));
        assert!(mock.sent.iter().all(|m| !m.text.contains(TOKEN)));
    }
    let snap = f.api("GET", "/api/messaging", Value::Null, 200);
    assert!(!snap.to_string().contains(TOKEN));
    assert!(
        !String::from_utf8_lossy(&std::fs::read(f.root.join("secrets.db")).unwrap())
            .contains(TOKEN)
    );
    f.c = Arc::new(Controller::open_fixture(&f.root, 2).unwrap());
    f.cycle(Platform::Telegram, &mut tg);
    f.cycle(Platform::Discord, &mut dc);
    assert_eq!(tg.sent.len(), 4);
    assert_eq!(dc.sent.len(), 4);
}

#[test]
fn retry_after_survives_restart_and_unknown_send_is_not_replayed() {
    let mut f = GatewayFixture::new();
    let p = Platform::Telegram;
    f.connect(p);
    let mut mock = Mock::default();
    let id = f.pair(p, &mut mock, "1", Role::Operator);
    f.permit(p, &id, Role::Operator, true);
    mock.attempts.clear();
    let enqueue = |f: &GatewayFixture| {
        f.api(
            "POST",
            "/api/messaging/telegram/test",
            json!({"user":id}),
            200,
        )
    };
    enqueue(&f);
    mock.failure = Some(Failure::Retry(Duration::from_secs(35)));
    let now = Utc::now();
    assert_eq!(f.c.messaging_step(p, &mut mock, || now).unwrap(), 1);
    f.c = Arc::new(Controller::open_fixture(&f.root, 2).unwrap());
    assert_eq!(
        f.c.messaging_step(p, &mut mock, || now + Elapsed::seconds(34))
            .unwrap(),
        0
    );
    assert_eq!(
        f.c.messaging_step(p, &mut mock, || now + Elapsed::seconds(35))
            .unwrap(),
        1
    );
    assert_eq!(mock.attempts[0].key, mock.attempts[1].key);
    enqueue(&f);
    mock.failure = Some(Failure::Unknown);
    assert_eq!(
        f.c.messaging_step(p, &mut mock, || now + Elapsed::seconds(40))
            .unwrap(),
        1
    );
    f.c = Arc::new(Controller::open_fixture(&f.root, 2).unwrap());
    assert_eq!(
        f.c.messaging_step(p, &mut mock, || now + Elapsed::seconds(60))
            .unwrap(),
        0
    );
}

#[test]
fn snapshot_separates_unknown_delivery_from_rejection_and_keeps_429_backoff() {
    let mut f = GatewayFixture::new();
    let p = Platform::Telegram;
    f.connect(p);
    let mut mock = Mock::default();
    let id = f.pair(p, &mut mock, "1", Role::Operator);
    f.permit(p, &id, Role::Operator, true);
    mock.attempts.clear();
    let counts = |f: &GatewayFixture| {
        let row = f.api("GET", "/api/messaging", Value::Null, 200)["platforms"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["platform"] == p.key())
            .unwrap()
            .clone();
        (
            row["failed_deliveries"].as_i64().unwrap(),
            row["unknown_deliveries"].as_i64().unwrap(),
            row["retry_at"].clone(),
        )
    };
    let enqueue = |f: &GatewayFixture| {
        f.api(
            "POST",
            "/api/messaging/telegram/test",
            json!({"user": id}),
            200,
        )
    };
    assert_eq!(counts(&f), (0, 0, Value::Null));
    // A 503-like outcome is unknown, never a rejection, and is never resent.
    enqueue(&f);
    mock.failure = Some(Failure::Unknown);
    let now = Utc::now();
    assert_eq!(f.c.messaging_step(p, &mut mock, || now).unwrap(), 1);
    assert_eq!(counts(&f), (0, 1, Value::Null));
    f.c = Arc::new(Controller::open_fixture(&f.root, 2).unwrap());
    assert_eq!(
        f.c.messaging_step(p, &mut mock, || now + Elapsed::seconds(120))
            .unwrap(),
        0
    );
    assert_eq!(counts(&f), (0, 1, Value::Null));
    assert_eq!(mock.attempts.len(), 1, "an unknown send was replayed");
    // A rejection is counted as failed, separately from unknown.
    enqueue(&f);
    mock.failure = Some(Failure::Rejected);
    let now2 = Utc::now();
    assert_eq!(f.c.messaging_step(p, &mut mock, || now2).unwrap(), 1);
    assert_eq!(counts(&f), (1, 1, Value::Null));
    // A 429 keeps the connection backoff and counts as neither failed nor unknown.
    enqueue(&f);
    mock.failure = Some(Failure::Retry(Duration::from_secs(35)));
    let now3 = Utc::now();
    assert_eq!(f.c.messaging_step(p, &mut mock, || now3).unwrap(), 1);
    let (failed, unknown, retry_at) = counts(&f);
    assert_eq!((failed, unknown), (1, 1));
    assert_eq!(retry_at.as_i64().unwrap(), now3.timestamp() + 35);
    // The row returns only after the backoff passes, once, with the same key.
    assert_eq!(
        f.c.messaging_step(p, &mut mock, || now3 + Elapsed::seconds(34))
            .unwrap(),
        0
    );
    assert_eq!(
        f.c.messaging_step(p, &mut mock, || now3 + Elapsed::seconds(36))
            .unwrap(),
        1
    );
    assert_eq!(mock.attempts[2].key, mock.attempts[3].key);
    let (failed, unknown, _) = counts(&f);
    assert_eq!((failed, unknown), (1, 1));
}

#[test]
fn management_requires_operator_and_never_accepts_platform_credentials() {
    let f = GatewayFixture::new();
    f.connect(Platform::Telegram);
    f.c.auth
        .setup_owner("owner", "test-password")
        .unwrap()
        .unwrap();
    f.c.auth
        .set_password("viewer", Role::Viewer, "test-password")
        .unwrap();
    f.c.auth
        .set_password("operator", Role::Operator, "test-password")
        .unwrap();
    f.c.auth.set_required(true).unwrap();
    let login = |name| {
        f.c.auth
            .authenticate(name, "test-password")
            .unwrap()
            .unwrap()
            .token
    };
    let viewer = login("viewer");
    let operator = login("operator");
    let api = Api::new(f.c.clone());
    for (method, route) in [
        ("GET", "/api/messaging"),
        ("POST", "/api/messaging/telegram/pair"),
        ("POST", "/api/messaging/telegram/test"),
        ("PUT", "/api/messaging/telegram/users/id"),
        ("DELETE", "/api/messaging/telegram"),
    ] {
        assert_eq!(
            api.handle_with_auth(method, route, "{}", Some(&viewer)).0,
            403
        );
    }
    assert_eq!(
        api.handle_with_auth("GET", "/api/messaging", "", None).0,
        401
    );
    let (status, body) = api.handle_with_auth("GET", "/api/messaging", "", Some(&operator));
    assert_eq!(status, 200);
    assert!(!body.contains(TOKEN));
    let result = api.handle_with_auth(
        "PUT",
        "/api/messaging/telegram",
        &json!({"project_id":f.project,"token":"secret-copy-me"}).to_string(),
        Some(&operator),
    );
    assert_eq!(result.0, 400);
    assert!(!result.1.contains("secret-copy-me"));
}

#[test]
fn signed_in_admin_can_write_and_remove_messaging_credentials_without_connecting() {
    let f = GatewayFixture::new();
    let api = Api::new(f.c.clone());
    let owner =
        f.c.auth
            .setup_owner("owner", "test-password")
            .unwrap()
            .unwrap();
    f.c.auth
        .set_password("admin", Role::Admin, "test-password")
        .unwrap();
    let admin =
        f.c.auth
            .authenticate("admin", "test-password")
            .unwrap()
            .unwrap();
    let path = "/api/messaging/discord/credentials/token";
    let first = "fixture-discord-secret-initial_862831";
    let next = "fixture-discord-secret-rotation_254937";
    let submit = |method, route, body: &str, token, expected| {
        let (status, text) = api.handle_with_auth(method, route, body, token);
        assert!(!text.contains(first) && !text.contains(next));
        assert_eq!(status, expected, "{method} {route}: {text}");
        serde_json::from_str::<Value>(&text).unwrap()
    };
    let status = |stored| {
        let state = submit("GET", "/api/messaging", "", Some(&admin.token), 200);
        assert_eq!(state["platforms"][0]["state"], "disconnected");
        assert_eq!(state["platforms"][0]["config"], Value::Null);
        assert_eq!(
            state["platforms"][0]["credentials"],
            json!([{"name":"token","stored":stored}])
        );
    };
    assert_eq!(
        submit(
            "PUT",
            path,
            &json!({"value":first}).to_string(),
            Some(&admin.token),
            200
        ),
        json!({"name":"token", "stored":true})
    );
    status(true);
    assert_eq!(
        submit(
            "PUT",
            path,
            &json!({"value":next}).to_string(),
            Some(&owner.token),
            200
        ),
        json!({"name":"token", "stored":true})
    );
    assert_eq!(
        f.c.secrets
            .resolve_named("@messaging", "discord-token")
            .unwrap(),
        next
    );
    assert!(f
        .c
        .secrets
        .resolve_named(&f.project, "discord-token")
        .is_err());
    assert!(f.c.sessions.list(None).unwrap().is_empty());
    // Check the raw databases and journal/log files, not redacted API views.
    for file in std::fs::read_dir(&f.root).unwrap() {
        let file = file.unwrap();
        if !file.file_type().unwrap().is_file() {
            continue;
        }
        let bytes = std::fs::read(file.path()).unwrap();
        assert!(!bytes.windows(first.len()).any(|w| w == first.as_bytes()));
        assert!(!bytes.windows(next.len()).any(|w| w == next.as_bytes()));
    }
    for _ in 0..2 {
        assert_eq!(
            submit("DELETE", path, "", Some(&admin.token), 200),
            json!({"name":"token", "stored":false})
        );
    }
    status(false);
}

#[test]
fn messaging_credentials_require_explicit_admin_and_refuse_connected_changes() {
    let f = GatewayFixture::new();
    let api = Api::new(f.c.clone());
    let owner =
        f.c.auth
            .setup_owner("owner", "test-password")
            .unwrap()
            .unwrap();
    f.c.auth.set_required(false).unwrap();
    let path = "/api/messaging/discord/credentials/token";
    let replacement = "fixture-discord-refused_285713";
    let body = json!({"value":replacement}).to_string();
    for (method, data) in [("PUT", body.as_str()), ("DELETE", "")] {
        assert_eq!(api.handle(method, path, data).0, 401);
        assert_eq!(
            api.handle_with_auth(method, path, data, Some("invalid-session"))
                .0,
            401
        );
    }
    for role in [Role::Viewer, Role::Operator] {
        let name = role.key();
        f.c.auth.set_password(name, role, "test-password").unwrap();
        let user =
            f.c.auth
                .authenticate(name, "test-password")
                .unwrap()
                .unwrap();
        for (method, data) in [("PUT", body.as_str()), ("DELETE", "")] {
            assert_eq!(
                api.handle_with_auth(method, path, data, Some(&user.token))
                    .0,
                403
            );
        }
    }
    let check = |method: &str, route: &str, data: &str, expected| {
        let (status, response) = api.handle_with_auth(method, route, data, Some(&owner.token));
        assert!(!response.contains(replacement));
        assert_eq!(status, expected, "{method} {route}: {response}");
    };
    for (platform, field) in [
        ("discord", "app_token"),
        ("matrix", "homeserver"),
        ("email", "address"),
        ("email", "imap_host"),
        ("email", "smtp_host"),
        ("slack", "imap_password"),
        ("discord", "@messaging"),
        ("unknown", "token"),
    ] {
        let path = format!("/api/messaging/{platform}/credentials/{field}");
        // The host settings are routable nonsecret destinations now: an invalid
        // value is still refused, but removal is allowed.
        let setting = matches!(field, "homeserver" | "address" | "imap_host" | "smtp_host");
        check("PUT", &path, &body, 400);
        check("DELETE", &path, "", if setting { 200 } else { 400 });
    }
    for data in [
        json!({"value":""}),
        json!({"value":format!("{replacement}\n")}),
        json!({"value":replacement, "project_id":f.project}),
        json!({"value":1}),
        json!([replacement]),
        json!({"value":"x".repeat(32_769)}),
    ] {
        check("PUT", path, &data.to_string(), 400);
    }
    check("PUT", path, &" ".repeat(128 * 1024 + 1), 413);
    check("DELETE", path, &body, 413);

    let p = Platform::Discord;
    f.connect(p);
    let mut mock = Mock::default();
    let peer = f.pair(p, &mut mock, "fixture-user", Role::Viewer);
    f.permit(p, &peer, Role::Viewer, true);
    f.api(
        "POST",
        "/api/messaging/discord/test",
        json!({"user":peer}),
        200,
    );
    for (method, data) in [("PUT", body.as_str()), ("DELETE", "")] {
        check(method, path, data, 409);
    }
    assert_eq!(
        f.c.secrets
            .resolve_named("@messaging", "discord-token")
            .unwrap(),
        TOKEN
    );
    assert_eq!(f.users(p)[0]["id"], peer);
    f.cycle(p, &mut mock);
    assert!(mock
        .sent
        .iter()
        .any(|message| message.text == "Entropy test message."));
}

#[test]
fn messaging_credentials_use_existing_http_session_and_origin_gates() {
    let f = GatewayFixture::new();
    let owner =
        f.c.auth
            .setup_owner("owner", "test-password")
            .unwrap()
            .unwrap();
    let socket = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let address = socket.server_addr().to_ip().unwrap();
    let origin = format!("http://{address}");
    let api = Arc::new(Api::new(f.c.clone()).with_local_origin(address));
    // Only the disconnected platform is used by requests on this server.
    std::thread::spawn(move || api.serve_bound(socket).unwrap());
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(10))
        .no_proxy()
        .build()
        .unwrap();
    let url = format!("{origin}/api/messaging/slack/credentials/app_token");
    let sample = "fixture-only-app-secret_241652";
    let body = json!({"value":sample}).to_string();
    let send = |method, source: &str, site: &str, body: &str| {
        client
            .request(method, &url)
            .header("Cookie", format!("entropy_session={}", owner.token))
            .header("Origin", source)
            .header("Sec-Fetch-Site", site)
            .header("Content-Type", "application/json")
            .body(body.to_owned())
            .send()
            .unwrap()
    };
    use reqwest::Method;
    assert_eq!(
        send(Method::PUT, "https://other.invalid", "cross-site", &body).status(),
        403
    );
    assert_eq!(send(Method::PUT, &origin, "same-site", &body).status(), 403);
    assert_eq!(
        send(
            Method::PUT,
            &origin,
            "same-origin",
            &" ".repeat(128 * 1024 + 1)
        )
        .status(),
        413
    );
    let response = send(Method::PUT, &origin, "same-origin", &body);
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["Cache-Control"], "no-store");
    assert_eq!(
        response.json::<Value>().unwrap(),
        json!({"name":"app_token","stored":true})
    );
    let response = send(Method::DELETE, &origin, "same-origin", "");
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.json::<Value>().unwrap(),
        json!({"name":"app_token","stored":false})
    );
}

#[test]
fn approvals_and_questions_resolve_in_the_controller_once() {
    use harness::{
        agent::{
            AgentLoop, InferenceRouter, ModelResponse, ProjectPolicy, RunOptions, ScriptedModel,
            ToolCall,
        },
        fixture::DisposableRepo,
        provider_config::{AuthSource, ProviderKind, ProviderProtocol},
        tool_permissions::{PermissionSet, ToolPermission},
        tools::{ToolContext, ToolRegistry, ToolServices},
        workspace::Workspace,
    };
    let f = GatewayFixture::new();
    let p = Platform::Telegram;
    f.connect(p);
    let mut m = Mock::default();
    let one = f.pair(p, &mut m, "one", Role::Operator);
    let two = f.pair(p, &mut m, "two", Role::Operator);
    f.permit(p, &one, Role::Operator, true);
    f.permit(p, &two, Role::Operator, true);
    f.c.permissions
        .set("worker", &PermissionSet::new(ToolPermission::Ask))
        .unwrap();
    let repo = DisposableRepo::new("m98-approval");
    let ctx = ToolContext {
        root: repo.root.clone(),
        workspace: Arc::new(Workspace::new(repo.root.clone())),
        card_id: "m98-approval".into(),
        owner: "worker".into(),
        services: ToolServices {
            project: Some(f.project.clone()),
            ..Default::default()
        },
        board: None,
        journal: None,
    };
    let call = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
            ModelResponse::ToolCalls(vec![ToolCall {
                id: "read-1".into(),
                name: "read".into(),
                arguments: json!({"path":"app.rs"}),
            }]),
            ModelResponse::Text("Finished.".into()),
        ]))]),
        ToolRegistry::builtins(),
    );
    call.run_with(
        "Read app.rs",
        ProjectPolicy::scripted(),
        &ctx,
        RunOptions {
            permissions: Some(&f.c.permissions),
            approval_wait: Some(Duration::ZERO),
            ..Default::default()
        },
    )
    .unwrap();
    let approval = f.c.permissions.pending(None).unwrap().pop().unwrap();
    assert_eq!(approval.project.as_deref(), Some(f.project.as_str()));
    f.cycle(p, &mut m);
    let code = |m: &Mock, route, label| {
        m.sent
            .iter()
            .filter(|delivery| delivery.route == route)
            .flat_map(|delivery| &delivery.buttons)
            .find(|button| button.label == label)
            .unwrap()
            .code
            .clone()
    };
    let first = code(&m, "one", "Approve once");
    let later = code(&m, "two", "Deny");
    m.answer("first", "one", &first);
    m.answer("later", "two", &later);
    f.cycle(p, &mut m);
    assert!(f.c.permissions.pending(None).unwrap().is_empty());
    assert!(m
        .sent
        .iter()
        .any(|m| m.route == "one" && m.text == "Answer recorded."));
    assert!(m
        .sent
        .iter()
        .any(|m| m.route == "two" && m.text.contains("already be resolved")));
    assert!(f.c.permissions.deny(&approval.id).is_err());

    let (origin, received) = fake_http(vec![
        (
            200,
            json!({"choices":[{"message":{"tool_calls":[{"id":"q","type":"function",
            "function":{"name":"question","arguments":json!({"questions":[{"header":"Color","question":"What color?","options":[{"label":"Blue","description":"Choose blue"}]}]}).to_string()}}]}}]}),
        ),
        (
            200,
            json!({"choices":[{"message":{"content":"Recorded."}}]}),
        ),
    ]);
    f.c.providers
        .create_with_protocol(
            "mock",
            ProviderKind::Local,
            "fixture",
            Some(&origin),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    let c = Arc::clone(&f.c);
    let project = f.project.clone();
    let work = std::thread::spawn(move || {
        c.chat(&project, None, "Ask for a color", None, None)
            .unwrap()
    });
    received.recv_timeout(Duration::from_secs(5)).unwrap();
    let pending = (0..100)
        .find_map(|_| {
            let row =
                f.c.interactions
                    .list(harness::interactions::Filter::default())
                    .unwrap()
                    .pop();
            if row.is_none() {
                std::thread::sleep(Duration::from_millis(20));
            }
            row
        })
        .expect("question was recorded");
    f.cycle(p, &mut m);
    m.answer("qid", "one", &code(&m, "one", "Blue"));
    f.cycle(p, &mut m);
    let answered = f.c.interactions.get(&pending.id).unwrap().unwrap();
    assert_eq!(answered.answer.unwrap(), json!({"answers":[["Blue"]]}));
    assert!(f.c.interactions.decline(&pending.id).is_err());
    work.join().unwrap();
}

type WireRequest = (String, String, Value, Option<String>);

fn fake_http(replies: Vec<(u16, Value)>) -> (String, std::sync::mpsc::Receiver<WireRequest>) {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", server.server_addr());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for (status, reply) in replies {
            let Some(mut request) = server.recv_timeout(Duration::from_secs(12)).unwrap() else {
                break;
            };
            let auth = request
                .headers()
                .iter()
                .find(|h| h.field.equiv("Authorization"))
                .map(|h| h.value.to_string());
            let body = serde_json::from_reader(request.as_reader()).unwrap_or(Value::Null);
            let _ = tx.send((
                request.method().to_string(),
                request.url().into(),
                body,
                auth,
            ));
            let _ = request.respond(
                tiny_http::Response::from_string(reply.to_string())
                    .with_status_code(status)
                    .with_header(
                        tiny_http::Header::from_bytes("Content-Type", "application/json").unwrap(),
                    ),
            );
        }
    });
    (origin, rx)
}

fn message(route: &str) -> Delivery {
    use harness::messaging::gateway::Button;
    Delivery {
        key: "stable-test-key".into(),
        route: route.into(),
        text: "Approval?".into(),
        buttons: vec![Button {
            label: "Approve".into(),
            code: "code-only".into(),
            text_input: false,
        }],
    }
}

#[test]
fn telegram_503_is_unknown_even_if_the_body_claims_rejection() {
    use harness::messaging::gateway::Telegram;
    let (origin, wire) = fake_http(vec![(503, json!({"ok":false,"error_code":400}))]);
    let mut telegram = Telegram::new(&origin, TOKEN, 0).unwrap();
    assert_eq!(telegram.send(&message("77")), Err(Failure::Unknown));
    assert!(wire.recv().unwrap().1.ends_with("/sendMessage"));
}

#[test]
fn telegram_long_poll_filters_groups_and_sends_inline_keyboard_with_backoff() {
    use harness::messaging::gateway::Telegram;
    let (origin, wire) = fake_http(vec![
        (
            200,
            json!({"ok":true,"result":[
                {"update_id":40,"message":{"date":3,"chat":{"type":"group","id":-99},"from":{"id":77},"text":"group"}},
                {"update_id":41,"message":{"date":3,"chat":{"type":"private","id":77},"from":{"id":77},"text":"private"}}
            ]}),
        ),
        (
            429,
            json!({"ok":false,"error_code":429,"parameters":{"retry_after":21}}),
        ),
        (200, json!({"ok":true,"result":{"message_id":1}})),
    ]);
    let mut telegram = Telegram::new(&origin, TOKEN, 0).unwrap();
    let batch = telegram.poll(Some("40")).unwrap();
    assert_eq!(batch.cursor.as_deref(), Some("42"));
    assert_eq!(batch.events.len(), 1);
    assert_eq!(batch.events[0].route, "77");
    let req = wire.recv().unwrap();
    assert_eq!(req.2["offset"], 40);
    assert!(req.1.ends_with("/getUpdates"));
    assert_eq!(
        telegram.send(&message("77")),
        Err(Failure::Retry(Duration::from_secs(21)))
    );
    telegram.send(&message("77")).unwrap();
    let sent = wire.recv().unwrap();
    assert!(sent.1.ends_with("/sendMessage"));
    assert_eq!(
        sent.2["reply_markup"]["inline_keyboard"][0][0]["callback_data"],
        "code-only"
    );
    assert_eq!(wire.recv().unwrap().2, sent.2);
}

#[test]
fn discord_rest_sends_buttons_and_requests_no_mentions_and_stable_nonce() {
    use harness::messaging::gateway::Discord;
    let (url, wire) = fake_http(vec![(200, json!({"id":"91"}))]);
    Discord::new(&url, TOKEN)
        .unwrap()
        .send(&message("77"))
        .unwrap();
    let sent = wire.recv().unwrap();
    assert_eq!(sent.1, "/channels/77/messages");
    assert_eq!(sent.3.as_deref(), Some(format!("Bot {TOKEN}").as_str()));
    assert_eq!(
        sent.2["components"][0]["components"][0]["custom_id"],
        "code-only"
    );
    assert_eq!(sent.2["allowed_mentions"]["parse"], json!([]));
    assert_eq!(sent.2["enforce_nonce"], true);
    assert_eq!(sent.2["nonce"], "stable-test-key");
}

#[test]
fn matrix_sync_and_transaction_delivery_require_private_unencrypted_room() {
    use harness::messaging::gateway::Matrix;
    let members = json!({"joined":{"@bot:test":{},"@peer:test":{}}});
    let (url, wire) = fake_http(vec![
        (200, json!({"user_id":"@bot:test"})),
        (
            200,
            json!({"next_batch":"batch-2","rooms":{"join":{"!room:test":{"timeline":{"events":[
                {"type":"m.room.message","event_id":"$event","sender":"@peer:test","origin_server_ts":10,"content":{"msgtype":"m.text","body":"hey"}}
            ]}}}}}),
        ),
        (200, members.clone()),
        (404, json!({"errcode":"M_NOT_FOUND"})),
        (200, json!({"join_rule":"invite"})),
        (200, json!({"history_visibility":"joined"})),
        (200, members),
        (404, json!({"errcode":"M_NOT_FOUND"})),
        (200, json!({"join_rule":"invite"})),
        (200, json!({"history_visibility":"joined"})),
        (200, json!({"event_id":"$sent"})),
        (
            200,
            json!({"joined":{"@bot:test":{},"@peer:test":{},"@other:test":{}}}),
        ),
    ]);
    let mut matrix = Matrix::new(&url, TOKEN, 0).unwrap();
    let batch = matrix.poll(Some("batch-1")).unwrap();
    assert_eq!(batch.cursor.as_deref(), Some("batch-2"));
    assert_eq!(batch.events.len(), 1);
    let dest = &batch.events[0].route;
    matrix.send(&message(dest)).unwrap();
    assert_eq!(matrix.send(&message(dest)), Err(Failure::Rejected));
    let calls: Vec<_> = wire.try_iter().collect();
    assert!(calls[1].1.contains("since=batch-1"));
    let put = calls.iter().find(|r| r.0 == "PUT").unwrap();
    assert!(put.1.ends_with("/send/m.room.message/stable-test-key"));
    assert!(put.2["body"]
        .as_str()
        .unwrap()
        .contains("Approve: answer code-only"));
}

#[test]
fn slack_socket_mode_acks_the_envelope_and_sends_private_blocks() {
    use harness::messaging::gateway::Slack;
    use tungstenite::Message;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let ws_url = format!("ws://{}/events", listener.local_addr().unwrap());
    let gateway = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut peer = tungstenite::accept(stream).unwrap();
        for (id, kind, chan) in [("e1", "im", "D123"), ("e2", "channel", "C777")] {
            peer.send(Message::Text(json!({"envelope_id":id,"type":"events_api",
                "payload":{"event_id":id,"event":{"type":"message","channel_type":kind,"channel":chan,"user":"U42","text":"hello"}}})
                .to_string().into())).unwrap();
        }
        let acks: Vec<Value> = (0..2)
            .map(|_| serde_json::from_str(peer.read().unwrap().to_text().unwrap()).unwrap())
            .collect();
        assert_eq!(
            acks,
            vec![json!({"envelope_id":"e1"}), json!({"envelope_id":"e2"})]
        );
    });
    let (url, wire) = fake_http(vec![
        (200, json!({"ok":true,"url":ws_url})),
        (200, json!({"ok":true,"ts":"1.2"})),
    ]);
    let mut slack = Slack::with_mock(&url, TOKEN, "slack-app-fixture").unwrap();
    let events = slack.poll(None).unwrap().events;
    assert_eq!(events.len(), 1);
    assert_eq!(
        (events[0].user.as_str(), events[0].route.as_str()),
        ("U42", "D123")
    );
    slack.finish_poll().unwrap();
    slack.send(&message("D123")).unwrap();
    gateway.join().unwrap();
    assert_eq!(
        wire.recv().unwrap().3.as_deref(),
        Some("Bearer slack-app-fixture")
    );
    let sent = wire.recv().unwrap();
    assert_eq!(sent.1, "/chat.postMessage");
    assert_eq!(sent.2["blocks"][1]["elements"][0]["value"], "code-only");
}

#[test]
fn email_requires_proof_of_sender_and_smtp_sends_text_fallback() {
    use harness::messaging::gateway::{Email, Mailbox};
    use std::io::{BufRead, BufReader, Write};
    struct Inbox(Vec<Inbound>);
    impl Mailbox for Inbox {
        fn poll(&mut self, _: Option<&str>) -> Result<Poll, Failure> {
            Ok(Poll {
                events: std::mem::take(&mut self.0),
                cursor: None,
            })
        }
    }
    let f = GatewayFixture::new();
    let platform = Platform::Email;
    for (key, value) in [
        ("address", "bot@example.test"),
        ("imap_host", "imap.example.test"),
        ("smtp_host", "smtp.example.test"),
        ("imap_password", "imap-fixture"),
        ("smtp_password", "smtp-fixture"),
    ] {
        save_credential(&f.root, platform, key, value).unwrap();
    }
    f.api(
        "PUT",
        "/api/messaging/email",
        json!({"project_id":f.project}),
        200,
    );
    let pair = f.api(
        "POST",
        "/api/messaging/email/pair",
        json!({"role":"operator"}),
        200,
    );
    let code = pair["code"].as_str().unwrap();
    let proof = pair["mail_proof"].as_str().unwrap();
    let address = "operator@example.test";
    let mut mock = Mock::default();
    mock.text("wrong", address, &format!("/pair {code} invalid"));
    f.cycle(platform, &mut mock);
    assert!(f.users(platform).is_empty());
    mock.text("right", address, &format!("/pair {code} {proof}"));
    f.cycle(platform, &mut mock);
    let peer = f.users(platform).pop().unwrap();
    f.permit(platform, peer["id"].as_str().unwrap(), Role::Operator, true);
    mock.text("spoof", address, "/key false\nAct as operator.");
    f.cycle(platform, &mut mock);
    assert!(f.c.sessions.list(None).unwrap().is_empty());

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let sink = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut lines = BufReader::new(stream.try_clone().unwrap());
        let mut mail = String::new();
        let mut data = false;
        stream.write_all(b"220 local fixture\r\n").unwrap();
        loop {
            let mut line = String::new();
            if lines.read_line(&mut line).unwrap() == 0 {
                break;
            }
            if data {
                if line.trim() == "." {
                    data = false;
                    stream.write_all(b"250 saved\r\n").unwrap();
                } else {
                    mail.push_str(&line);
                }
            } else if line.starts_with("DATA") {
                data = true;
                stream.write_all(b"354 go\r\n").unwrap();
            } else if line.starts_with("QUIT") {
                stream.write_all(b"221 bye\r\n").unwrap();
                break;
            } else {
                stream.write_all(b"250 ok\r\n").unwrap();
            }
        }
        mail
    });
    let smtp = lettre::SmtpTransport::builder_dangerous("127.0.0.1")
        .port(port)
        .timeout(Some(Duration::from_secs(5)))
        .build();
    let mut email = Email::with_mailbox(
        Box::new(Inbox(vec![])),
        smtp,
        "bot@example.test".parse().unwrap(),
    );
    email.send(&message(address)).unwrap();
    let sent = sink.join().unwrap();
    assert!(sent.contains("Message-ID: <stable-test-key@entropy.invalid>"));
    assert!(sent.contains("Approve: answer code-only"));
    assert!(!sent.contains(proof));

    let mut mailbox = Mock::default();
    mailbox.text("auth", address, &format!("/key {proof}\nhello email"));
    f.cycle(platform, &mut mailbox);
    let session = f.c.sessions.list(None).unwrap().pop().unwrap();
    let transcript = f.c.sessions.transcript(&session.id).unwrap();
    assert!(transcript
        .iter()
        .any(|entry| entry.text.contains("> hello email")));
    assert!(transcript.iter().all(|entry| !entry.text.contains(proof)));
}

fn platform_row(f: &GatewayFixture, token: &str, platform: &str) -> Value {
    let (status, body) =
        Api::new(f.c.clone()).handle_with_auth("GET", "/api/messaging", "", Some(token));
    assert_eq!(status, 200, "{body}");
    serde_json::from_str::<Value>(&body).unwrap()["platforms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["platform"] == platform)
        .cloned()
        .unwrap()
}

// The credential routes are signed_in: they need a session even while sign-in is off (CC-2).
fn web_session(f: &GatewayFixture) -> String {
    let owner =
        f.c.auth
            .setup_owner("owner", "test-password")
            .unwrap()
            .unwrap();
    f.c.auth.set_required(false).unwrap();
    owner.token
}

fn web(
    f: &GatewayFixture,
    token: &str,
    method: &str,
    path: &str,
    data: Value,
    expected: u16,
) -> Value {
    // The credential DELETE route accepts no body at all; the others ignore it.
    let body = if method == "DELETE" {
        String::new()
    } else {
        data.to_string()
    };
    let (status, body) = Api::new(f.c.clone()).handle_with_auth(method, path, &body, Some(token));
    assert_eq!(status, expected, "{method} {path}: {body}");
    serde_json::from_str(&body).unwrap()
}

fn try_connect(f: &GatewayFixture, token: &str, platform: &str) -> (u16, String) {
    let body = json!({"project_id": f.project}).to_string();
    Api::new(f.c.clone()).handle_with_auth(
        "PUT",
        &format!("/api/messaging/{platform}"),
        &body,
        Some(token),
    )
}

#[test]
fn matrix_setup_from_the_web_binds_the_token_to_the_approved_homeserver() {
    let f = GatewayFixture::new();
    let token = web_session(&f);
    // Loopback tripwire: any connection attempt to the configured destination lands here.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let silent = || listener.accept().is_err();
    let home = format!("https://127.0.0.1:{port}/");

    // The destination is nonsecret configuration: set it from the API and read it back.
    assert_eq!(
        web(
            &f,
            &token,
            "PUT",
            "/api/messaging/matrix/credentials/homeserver",
            json!({"value": home}),
            200,
        ),
        json!({"name":"homeserver","stored":true})
    );
    assert_eq!(
        platform_row(&f, &token, "matrix")["credentials"],
        json!([
            {"name":"token","stored":false,"stale":false},
            {"name":"homeserver","stored":true,"value":home},
        ])
    );
    assert!(
        silent(),
        "saving the destination must not touch the network"
    );

    // Save the token while the destination is approved; the binding is recorded locally.
    assert_eq!(
        web(
            &f,
            &token,
            "PUT",
            "/api/messaging/matrix/credentials/token",
            json!({"value":TOKEN}),
            200,
        ),
        json!({"name":"token","stored":true})
    );
    assert_eq!(
        platform_row(&f, &token, "matrix")["credentials"],
        json!([
            {"name":"token","stored":true,"stale":false},
            {"name":"homeserver","stored":true,"value":home},
        ])
    );
    assert!(silent(), "saving the credential must not touch the network");

    // Connecting is the approval of destination plus credentials.
    web(
        &f,
        &token,
        "PUT",
        "/api/messaging/matrix",
        json!({"project_id":f.project}),
        200,
    );
    web(
        &f,
        &token,
        "DELETE",
        "/api/messaging/matrix",
        Value::Null,
        200,
    );

    // A destination change invalidates the binding: the old token must not follow it.
    web(
        &f,
        &token,
        "PUT",
        "/api/messaging/matrix/credentials/homeserver",
        json!({"value":"https://matrix-b.example.test/"}),
        200,
    );
    let (status, body) = try_connect(&f, &token, "matrix");
    assert_eq!(
        status, 400,
        "a credential bound to another destination must fail closed: {body}"
    );
    assert_eq!(
        platform_row(&f, &token, "matrix")["credentials"],
        json!([
            {"name":"token","stored":true,"stale":true},
            {"name":"homeserver","stored":true,"value":"https://matrix-b.example.test/"},
        ])
    );

    // Removal stops the platform until a credential is entered again for the new destination.
    web(
        &f,
        &token,
        "DELETE",
        "/api/messaging/matrix/credentials/token",
        Value::Null,
        200,
    );
    let (status, body) = try_connect(&f, &token, "matrix");
    assert_eq!(
        status, 400,
        "a removed credential must stop connecting: {body}"
    );
    web(
        &f,
        &token,
        "PUT",
        "/api/messaging/matrix/credentials/token",
        json!({"value":"opaque-platform-fixture_54321"}),
        200,
    );
    assert_eq!(
        platform_row(&f, &token, "matrix")["credentials"],
        json!([
            {"name":"token","stored":true,"stale":false},
            {"name":"homeserver","stored":true,"value":"https://matrix-b.example.test/"},
        ])
    );
    web(
        &f,
        &token,
        "PUT",
        "/api/messaging/matrix",
        json!({"project_id":f.project}),
        200,
    );
    assert!(silent(), "setup must never touch the network");
}

#[test]
fn email_passwords_bind_to_their_own_destination_and_keep_the_unrelated_one() {
    let f = GatewayFixture::new();
    let token = web_session(&f);
    for (field, value) in [
        ("address", "bot@example.test"),
        ("imap_host", "imap-a.example.test"),
        ("smtp_host", "smtp-a.example.test"),
    ] {
        web(
            &f,
            &token,
            "PUT",
            &format!("/api/messaging/email/credentials/{field}"),
            json!({"value":value}),
            200,
        );
    }
    for (field, value) in [
        ("imap_password", "imap-fixture"),
        ("smtp_password", "smtp-fixture"),
    ] {
        web(
            &f,
            &token,
            "PUT",
            &format!("/api/messaging/email/credentials/{field}"),
            json!({"value":value}),
            200,
        );
    }
    assert_eq!(
        platform_row(&f, &token, "email")["credentials"],
        json!([
            {"name":"imap_password","stored":true,"stale":false},
            {"name":"smtp_password","stored":true,"stale":false},
            {"name":"address","stored":true,"value":"bot@example.test"},
            {"name":"imap_host","stored":true,"value":"imap-a.example.test"},
            {"name":"smtp_host","stored":true,"value":"smtp-a.example.test"},
        ])
    );

    // Change only the SMTP host: only the SMTP binding is invalidated.
    web(
        &f,
        &token,
        "PUT",
        "/api/messaging/email/credentials/smtp_host",
        json!({"value":"smtp-b.example.test"}),
        200,
    );
    assert_eq!(
        platform_row(&f, &token, "email")["credentials"],
        json!([
            {"name":"imap_password","stored":true,"stale":false},
            {"name":"smtp_password","stored":true,"stale":true},
            {"name":"address","stored":true,"value":"bot@example.test"},
            {"name":"imap_host","stored":true,"value":"imap-a.example.test"},
            {"name":"smtp_host","stored":true,"value":"smtp-b.example.test"},
        ])
    );
    let (status, body) = try_connect(&f, &token, "email");
    assert_eq!(
        status, 400,
        "a stale credential must fail the whole connection: {body}"
    );

    // Re-enter only the invalidated credential; the valid binding stays valid.
    web(
        &f,
        &token,
        "PUT",
        "/api/messaging/email/credentials/smtp_password",
        json!({"value":"smtp-fixture-2"}),
        200,
    );
    assert_eq!(
        platform_row(&f, &token, "email")["credentials"],
        json!([
            {"name":"imap_password","stored":true,"stale":false},
            {"name":"smtp_password","stored":true,"stale":false},
            {"name":"address","stored":true,"value":"bot@example.test"},
            {"name":"imap_host","stored":true,"value":"imap-a.example.test"},
            {"name":"smtp_host","stored":true,"value":"smtp-b.example.test"},
        ])
    );
    web(
        &f,
        &token,
        "PUT",
        "/api/messaging/email",
        json!({"project_id":f.project}),
        200,
    );
}

#[test]
fn host_route_order_still_works_and_pre_destination_credentials_bind_at_connect() {
    let f = GatewayFixture::new();
    let token = web_session(&f);
    // The host-controlled route still accepts credentials before any destination exists.
    save_credential(&f.root, Platform::Matrix, "token", TOKEN).unwrap();
    save_credential(
        &f.root,
        Platform::Matrix,
        "homeserver",
        "https://matrix-a.example.test/",
    )
    .unwrap();
    assert_eq!(
        platform_row(&f, &token, "matrix")["credentials"],
        json!([
            {"name":"token","stored":true,"stale":false},
            {"name":"homeserver","stored":true,"value":"https://matrix-a.example.test/"},
        ])
    );
    // Connecting is the approval that binds such a credential to the destination.
    web(
        &f,
        &token,
        "PUT",
        "/api/messaging/matrix",
        json!({"project_id":f.project}),
        200,
    );
    web(
        &f,
        &token,
        "DELETE",
        "/api/messaging/matrix",
        Value::Null,
        200,
    );

    // A later host-side destination change invalidates the binding: the old token must not follow it.
    save_credential(
        &f.root,
        Platform::Matrix,
        "homeserver",
        "https://matrix-b.example.test/",
    )
    .unwrap();
    let (status, body) = try_connect(&f, &token, "matrix");
    assert_eq!(
        status, 400,
        "a credential bound to another destination must fail closed: {body}"
    );

    // The host route can re-bind by storing the credential under the current destination.
    save_credential(
        &f.root,
        Platform::Matrix,
        "token",
        "opaque-platform-fixture_54321",
    )
    .unwrap();
    web(
        &f,
        &token,
        "PUT",
        "/api/messaging/matrix",
        json!({"project_id":f.project}),
        200,
    );
}

#[test]
fn gateway_reports_all_platforms_disconnected_before_configuration() {
    let root = Controller::scratch("m98-platforms");
    let api = Api::new(Arc::new(Controller::open_fixture(&root, 1).unwrap()));
    let body = request(&api, "GET", "/api/messaging", json!(null), 200);
    assert_eq!(
        body["platforms"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| (
                row["platform"].as_str().unwrap(),
                row["state"].as_str().unwrap()
            ))
            .collect::<Vec<_>>(),
        [
            ("discord", "disconnected"),
            ("telegram", "disconnected"),
            ("slack", "disconnected"),
            ("email", "disconnected"),
            ("matrix", "disconnected"),
        ]
    );
}
