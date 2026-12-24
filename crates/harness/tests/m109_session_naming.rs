//! Session naming: controller setting, project opt-out, title storage and
//! the background naming runner.

use harness::controller::Controller;
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
use harness::server::Api;
use harness::session_naming::{NamingModel, SessionNamingSettings, Store};
use harness::sessions::SessionRegistry;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use tiny_http::{Header, Request, Response, Server};

/// The limit of a wait for something that must come.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

fn next(server: &Server) -> Request {
    server
        .recv_timeout(TEST_WAIT)
        .unwrap()
        .expect("model request")
}

/// A loopback model that serves the given replies and reports each request.
fn model(replies: impl IntoIterator<Item = Value>) -> (String, mpsc::Receiver<Value>) {
    let server = Server::http("127.0.0.1:0").unwrap();
    let url = format!("http://{}", server.server_addr());
    let (send, receive) = mpsc::channel();
    let replies: Vec<_> = replies.into_iter().collect();
    std::thread::spawn(move || {
        for reply in replies {
            let mut request = next(&server);
            let body = serde_json::from_reader(request.as_reader()).unwrap();
            let _ = send.send(body);
            request
                .respond(
                    Response::from_string(reply.to_string()).with_header(
                        Header::from_bytes("Content-Type", "application/json").unwrap(),
                    ),
                )
                .unwrap();
        }
    });
    (url, receive)
}

fn answer() -> Value {
    json!({"choices":[{"message":{"content":"Done"}}]})
}

fn title_reply(title: &str) -> Value {
    json!({"choices":[{"message":{"content":serde_json::to_string(&json!({"title":title})).unwrap()}}]})
}

fn provider(
    controller: &Controller,
    name: &str,
    url: &str,
) -> harness::provider_config::ProviderConfig {
    controller
        .providers
        .create_with_protocol(
            name,
            ProviderKind::Local,
            "model",
            Some(url),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap()
}

fn wait_for_title(controller: &Controller, id: &str, timeout: Duration) -> Option<String> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if let Ok(Some(session)) = controller.sessions.get(id) {
            if let Some(title) = session.title {
                return Some(title);
            }
        }
        if std::time::Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn naming_store_defaults_to_disabled_and_persists() {
    let store = Store::open_in_memory().unwrap();
    assert_eq!(store.get(), SessionNamingSettings::default());
    let chosen = SessionNamingSettings {
        model: Some(NamingModel {
            provider_id: "prv-1".into(),
            model: "small".into(),
        }),
    };
    store.set(&chosen).unwrap();
    assert_eq!(store.get(), chosen);
    // Overwriting replaces the single saved row.
    store.set(&SessionNamingSettings::default()).unwrap();
    assert_eq!(store.get(), SessionNamingSettings::default());

    let dir = Controller::scratch("naming-store");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("session-naming.db");
    Store::open(&path).unwrap().set(&chosen).unwrap();
    assert_eq!(Store::open(&path).unwrap().get(), chosen);
}

#[test]
fn settings_routes_validate_provider_and_model() {
    let dir = Controller::scratch("naming-routes");
    let controller = Arc::new(Controller::open_fixture(&dir, 1).unwrap());
    let api = Api::new(controller.clone());
    let chosen = provider(&controller, "naming", "http://127.0.0.1:9");

    let (status, body) = api.handle(
        "PUT",
        "/api/settings/session-naming",
        &json!({"model":{"provider_id":"prv-missing","model":"model"}}).to_string(),
    );
    assert_eq!(status, 400, "{body}");

    let mut disabled = chosen.clone();
    disabled.enabled = false;
    controller.providers.upsert(&disabled).unwrap();
    let (status, body) = api.handle(
        "PUT",
        "/api/settings/session-naming",
        &json!({"model":{"provider_id":chosen.id,"model":"model"}}).to_string(),
    );
    assert_eq!(status, 400, "{body}");
    let mut enabled = chosen.clone();
    enabled.enabled = true;
    controller.providers.upsert(&enabled).unwrap();

    let (status, body) = api.handle(
        "PUT",
        "/api/settings/session-naming",
        &json!({"model":{"provider_id":chosen.id,"model":"not-offered"}}).to_string(),
    );
    assert_eq!(status, 400, "{body}");

    let (status, body) = api.handle(
        "PUT",
        "/api/settings/session-naming",
        &json!({"model":{"provider_id":chosen.id,"model":"model"}}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let (status, body) = api.handle("GET", "/api/settings/session-naming", "");
    assert_eq!(status, 200, "{body}");
    let saved: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(saved["model"]["provider_id"], chosen.id);
    assert_eq!(saved["model"]["model"], "model");
    assert!(saved.get("secret").is_none() && saved.get("api_key").is_none());

    let (status, _) = api.handle("PUT", "/api/settings/session-naming", r#"{"model":null}"#);
    assert_eq!(status, 200);
    let (status, body) = api.handle("GET", "/api/settings/session-naming", "");
    let cleared: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(status, 200);
    assert!(cleared["model"].is_null());
}

#[test]
fn project_setting_defaults_on_and_old_settings_stay_compatible() {
    let dir = Controller::scratch("naming-project");
    let controller = Arc::new(Controller::open_fixture(&dir, 1).unwrap());
    let project = controller.board.create_project("Demo").unwrap().id;
    assert!(
        controller
            .board
            .project_settings(&project)
            .unwrap()
            .session_naming_enabled
    );

    // Settings saved before the setting existed deserialize with the default.
    let old: harness::sandbox::ProjectSettings = serde_json::from_str("{}").unwrap();
    assert!(old.session_naming_enabled);

    let api = Api::new(controller.clone());
    let (status, body) = api.handle(
        "PATCH",
        &format!("/api/projects/{project}/settings"),
        r#"{"session_naming_enabled":false}"#,
    );
    assert_eq!(status, 200, "{body}");
    let updated: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(updated["session_naming_enabled"], false);
    assert!(
        !controller
            .board
            .project_settings(&project)
            .unwrap()
            .session_naming_enabled
    );
}

#[test]
fn set_title_writes_once_and_old_databases_migrate() {
    let registry = SessionRegistry::open_in_memory().unwrap();
    let session = registry.create("general", "demo", "goal").unwrap();
    assert!(session.title.is_none());
    registry.set_title(&session.id, "Fix login bug").unwrap();
    let titled = registry.get(&session.id).unwrap().unwrap();
    assert_eq!(titled.title.as_deref(), Some("Fix login bug"));
    assert_eq!(titled.goal, "goal", "naming never overwrites the goal");
    assert_eq!(registry.search("demo", "login").unwrap(), vec![titled]);
    assert!(registry.search("other", "login").unwrap().is_empty());
    assert!(registry.set_title(&session.id, "Other").is_err());
    // The serialized form omits the key while no title exists.
    let serialized =
        serde_json::to_value(&registry.create("general", "demo", "g").unwrap()).unwrap();
    assert!(serialized.get("title").is_none());

    // A database saved before the title column existed still opens.
    let dir = Controller::scratch("naming-legacy");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("sessions.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (
                 id TEXT PRIMARY KEY, agent TEXT NOT NULL, project TEXT NOT NULL,
                 goal TEXT NOT NULL, status TEXT NOT NULL,
                 created_at TEXT NOT NULL, updated_at TEXT NOT NULL
             );
             INSERT INTO sessions VALUES
                 ('ses-legacy', 'general', 'demo', 'old goal', 'stopped',
                  '2020-01-01T00:00:00Z', '2020-01-01T00:00:00Z');",
        )
        .unwrap();
    }
    let migrated = SessionRegistry::open(&path).unwrap();
    let legacy = migrated.get("ses-legacy").unwrap().unwrap();
    assert!(legacy.title.is_none());
    assert_eq!(legacy.goal, "old goal");
}

fn named_chat_fixture() -> (Arc<Controller>, String, String, mpsc::Receiver<Value>) {
    let dir = Controller::scratch("naming-e2e");
    let controller = Arc::new(Controller::open_fixture(&dir, 1).unwrap());
    let project = controller.board.create_project("Demo").unwrap().id;
    let (chat_url, _chat) = model([answer(), answer(), answer()]);
    let (naming_url, naming) = model([title_reply("Fix login bug")]);
    provider(&controller, "chat", &chat_url);
    let naming_provider = provider(&controller, "naming", &naming_url);
    controller
        .session_naming
        .set(&SessionNamingSettings {
            model: Some(NamingModel {
                provider_id: naming_provider.id,
                model: "model".into(),
            }),
        })
        .unwrap();
    (controller, project, naming_url, naming)
}

#[test]
fn first_operator_chat_gets_one_title() {
    let (controller, project, _url, naming) = named_chat_fixture();
    // The served API arms the background naming owner.
    let api = Api::new(controller.clone());
    let _ = &api;
    let session = controller
        .sessions
        .create("general", &project, "Fix the login bug")
        .unwrap();
    let session_id = session.id.clone();
    let response = controller
        .chat(&project, Some(&session_id), "Fix the login bug", None, None)
        .unwrap();
    assert!(response.error.is_none(), "{:?}", response.error);
    let title = wait_for_title(&controller, &session_id, TEST_WAIT)
        .expect("the naming model titled the session");
    assert_eq!(title, "Fix login bug");
    let session = controller.sessions.get(&session_id).unwrap().unwrap();
    assert_eq!(
        session.goal, "Fix the login bug",
        "the goal is never touched"
    );
    // The naming request carried only the redacted excerpt.
    let request = naming.recv().expect("naming request");
    let excerpt = request["messages"][1]["content"].as_str().unwrap();
    assert!(excerpt.contains("Fix the login bug"));
    // A second turn never retriggers naming and never replaces the title.
    let response = controller
        .chat(&project, Some(&session_id), "Thanks", None, None)
        .unwrap();
    assert!(response.error.is_none(), "{:?}", response.error);
    assert!(naming.try_recv().is_err(), "naming ran more than once");
    let session = controller.sessions.get(&session_id).unwrap().unwrap();
    assert_eq!(session.title.as_deref(), Some("Fix login bug"));
}

/// Keep every slot occupied until the last chat returns, even on slow hosts.
type Release = Arc<(Mutex<bool>, Condvar)>;
fn concurrent_model(release: Release) -> (String, Arc<AtomicUsize>) {
    let server = Server::http("127.0.0.1:0").unwrap();
    let url = format!("http://{}", server.server_addr());
    let max_in_flight = Arc::new(AtomicUsize::new(0));
    let active = Arc::new(AtomicUsize::new(0));
    let peak = max_in_flight.clone();
    std::thread::spawn(move || {
        for request in server.incoming_requests() {
            let (peak, active, release) = (peak.clone(), active.clone(), release.clone());
            std::thread::spawn(move || {
                let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(now, Ordering::SeqCst);
                let (lock, ready) = &*release;
                let (released, _) = ready
                    .wait_timeout_while(lock.lock().unwrap(), TEST_WAIT, |done| !*done)
                    .unwrap();
                drop(released);
                active.fetch_sub(1, Ordering::SeqCst);
                let _ = request.respond(
                    Response::from_string(title_reply("Fix login bug").to_string()).with_header(
                        Header::from_bytes("Content-Type", "application/json").unwrap(),
                    ),
                );
            });
        }
    });
    (url, max_in_flight)
}

/// The burst bound: at most this many naming tasks may be pending or running
/// at once (mirrors `harness::session_naming::MAX_NAMING_TASKS`).
const BURST_BOUND: usize = 8;

/// Fires a burst of first-turn chats against a slow concurrent naming mock.
struct Burst {
    controller: Arc<Controller>,
    session_ids: Vec<String>,
    max_in_flight: Arc<AtomicUsize>,
    chat_elapsed: Duration,
}

fn naming_burst(sessions: usize) -> Burst {
    let dir = Controller::scratch("naming-burst");
    let controller = Arc::new(Controller::open_fixture(&dir, 1).unwrap());
    let project = controller.board.create_project("Demo").unwrap().id;
    let (chat_url, _chat) = model(std::iter::repeat_with(answer).take(sessions));
    provider(&controller, "chat", &chat_url);
    let release = Release::default();
    let (naming_url, max_in_flight) = concurrent_model(release.clone());
    let naming_provider = provider(&controller, "naming", &naming_url);
    controller
        .session_naming
        .set(&SessionNamingSettings {
            model: Some(NamingModel {
                provider_id: naming_provider.id,
                model: "model".into(),
            }),
        })
        .unwrap();
    // The served API arms the background naming owner.
    let api = Api::new(controller.clone());
    let _ = &api;
    let mut session_ids = Vec::new();
    let start = Instant::now();
    for _ in 0..sessions {
        let session = controller
            .sessions
            .create("general", &project, "Fix the login bug")
            .unwrap();
        let response = controller
            .chat(&project, Some(&session.id), "Fix the login bug", None, None)
            .unwrap();
        assert!(response.error.is_none(), "{:?}", response.error);
        session_ids.push(session.id);
    }
    *release.0.lock().unwrap() = true;
    release.1.notify_all();
    Burst {
        controller,
        session_ids,
        max_in_flight,
        chat_elapsed: start.elapsed(),
    }
}

/// Waits until every reserved naming slot is released, so no task is still
/// running when the test measures.
fn drain_naming(burst: &Burst) {
    let deadline = Instant::now() + Duration::from_secs(120);
    while burst.controller.naming_budget.report().in_flight > 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn naming_burst_stays_bounded_and_chat_never_waits() {
    const SESSIONS: usize = 16;
    let burst = naming_burst(SESSIONS);
    assert!(
        burst.chat_elapsed < Duration::from_secs(30),
        "chat waited on naming: {:?}",
        burst.chat_elapsed
    );
    drain_naming(&burst);
    let peak = burst.max_in_flight.load(Ordering::SeqCst);
    assert!(
        (1..=BURST_BOUND).contains(&peak),
        "the burst started {peak} concurrent naming tasks (bound {BURST_BOUND})"
    );
    // Sessions beyond the bound stay honestly untitled; none is titled twice.
    let mut titles = 0;
    for id in &burst.session_ids {
        if burst
            .controller
            .sessions
            .get(id)
            .unwrap()
            .and_then(|s| s.title)
            .is_some()
        {
            titles += 1;
        }
    }
    assert_eq!(titles, BURST_BOUND);
}

#[test]
fn naming_burst_reports_aggregate_reasons_without_excerpts() {
    const SESSIONS: usize = 16;
    let burst = naming_burst(SESSIONS);
    drain_naming(&burst);
    let report = burst.controller.naming_budget.report();
    assert_eq!(report.limit, BURST_BOUND);
    assert_eq!(report.in_flight, 0, "a naming task never released its slot");
    assert_eq!(report.started, BURST_BOUND as u64);
    assert_eq!(report.titled, BURST_BOUND as u64);
    assert_eq!(
        report.counts.get("capacity").copied(),
        Some((SESSIONS - BURST_BOUND) as u64),
        "capacity skips are not counted honestly"
    );
    // The report and the settings route never carry the excerpt text.
    let text = serde_json::to_value(&report).unwrap().to_string();
    assert!(
        !text.contains("Fix the login bug"),
        "the report leaks an excerpt"
    );
    let api = Api::new(burst.controller.clone());
    let (status, body) = api.handle("GET", "/api/settings/session-naming", "");
    assert_eq!(status, 200, "{body}");
    let saved: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(saved["stats"]["started"], json!(BURST_BOUND));
    assert_eq!(
        saved["stats"]["counts"]["capacity"],
        json!(SESSIONS - BURST_BOUND)
    );
    assert!(!body.contains("Fix the login bug"));
}

#[test]
fn project_opt_out_and_absent_model_skip_naming() {
    let (controller, project, _url, naming) = named_chat_fixture();
    let api = Api::new(controller.clone());
    let _ = &api;
    controller
        .board
        .set_project_settings(
            &project,
            &harness::sandbox::ProjectSettings {
                session_naming_enabled: false,
                ..Default::default()
            },
        )
        .unwrap();
    let session = controller
        .sessions
        .create("general", &project, "Fix the login bug")
        .unwrap();
    let session_id = session.id.clone();
    let response = controller
        .chat(&project, Some(&session_id), "Fix the login bug", None, None)
        .unwrap();
    assert!(response.error.is_none(), "{:?}", response.error);
    std::thread::sleep(Duration::from_millis(500));
    assert!(controller
        .sessions
        .get(&session_id)
        .unwrap()
        .unwrap()
        .title
        .is_none());
    assert!(
        naming.try_recv().is_err(),
        "opted-out project still named a chat"
    );

    // Without a configured model no chat is named either.
    controller
        .session_naming
        .set(&SessionNamingSettings::default())
        .unwrap();
    controller
        .board
        .set_project_settings(
            &project,
            &harness::sandbox::ProjectSettings {
                session_naming_enabled: true,
                ..Default::default()
            },
        )
        .unwrap();
    let session = controller
        .sessions
        .create("general", &project, "Another chat")
        .unwrap();
    let session_id = session.id.clone();
    let response = controller
        .chat(&project, Some(&session_id), "Another chat", None, None)
        .unwrap();
    assert!(response.error.is_none(), "{:?}", response.error);
    std::thread::sleep(Duration::from_millis(500));
    assert!(controller
        .sessions
        .get(&session_id)
        .unwrap()
        .unwrap()
        .title
        .is_none());
    assert!(
        naming.try_recv().is_err(),
        "a chat was named without a configured model"
    );
}
