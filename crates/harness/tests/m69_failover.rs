use harness::controller::Controller;
use harness::model_routing::{ModelRoute, ModelTarget};
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
use harness::server::Api;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tiny_http::{Header, Response, Server};

const DONE: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"done\"}}]}\n\ndata: [DONE]\n\n";
const CUT: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n";
const EMPTY: &str = "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\n";
const TOOL: &str = r#"{"choices":[{"message":{"tool_calls":[{"id":"call","type":"function","function":{"name":"glob","arguments":"{\"pattern\":\"*\"}"}}]}}],"usage":{"prompt_tokens":7,"completion_tokens":2}}"#;

#[derive(Clone, Copy)]
struct Reply(u16, &'static str, Option<&'static str>, bool);

struct MockProvider {
    calls: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
}

impl MockProvider {
    fn load(&self, order: Ordering) -> usize {
        self.calls.load(order)
    }
}

impl Drop for MockProvider {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

fn provider(replies: Vec<Reply>, observe: impl Fn() + Send + 'static) -> (String, MockProvider) {
    let server = Server::http("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", server.server_addr());
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let shutdown = stop.clone();
    std::thread::spawn(move || {
        let mut replies = replies.into_iter();
        // A slow controller setup must not expire either listener before
        // the first request, nor the fallback before the primary retries.
        while !shutdown.load(Ordering::Acquire) {
            let Ok(Some(mut request)) = server.recv_timeout(Duration::from_millis(100)) else {
                continue;
            };
            let mut input = String::new();
            request.as_reader().read_to_string(&mut input).unwrap();
            seen.fetch_add(1, Ordering::SeqCst);
            observe();
            let Reply(status, body, retry_after, stream) =
                replies
                    .next()
                    .unwrap_or(Reply(500, "unexpected request", None, false));
            let mut response = Response::from_string(body).with_status_code(status);
            if let Some(value) = retry_after {
                response = response.with_header(Header::from_bytes("Retry-After", value).unwrap());
            }
            if stream {
                response = response
                    .with_header(Header::from_bytes("Content-Type", "text/event-stream").unwrap());
            }
            let _ = request.respond(response);
        }
    });
    (endpoint, MockProvider { calls: count, stop })
}

struct Fixture {
    controller: Arc<Controller>,
    api: Api,
    project: String,
    session: String,
    a: String,
    b: String,
}

impl Fixture {
    fn new(a: &str, b: &str) -> Self {
        let controller =
            Arc::new(Controller::open_fixture(&Controller::scratch("m69"), 1).unwrap());
        let project = controller.board.create_project("m69").unwrap().id;
        let session = controller
            .sessions
            .create("orchestrator", &project, "m69")
            .unwrap()
            .id;
        let create = |name, model, endpoint| {
            controller
                .providers
                .create_with_protocol(
                    name,
                    ProviderKind::Local,
                    model,
                    Some(endpoint),
                    AuthSource::None,
                    ProviderProtocol::OpenAI,
                )
                .unwrap()
                .id
        };
        let (a, b) = (create("A", "model-a", a), create("B", "model-b", b));
        for (id, window) in [(&a, 32_000), (&b, 16_000)] {
            let mut provider = controller.providers.get(id).unwrap().unwrap();
            provider
                .context_windows
                .insert(provider.model.clone(), window);
            controller.providers.upsert(&provider).unwrap();
        }
        controller.gate.set_limit(&a, Some(1)).unwrap();
        controller.gate.set_limit(&b, Some(1)).unwrap();
        controller
            .routes
            .upsert(&ModelRoute {
                key: "m69".into(),
                project_id: Some(project.clone()),
                primary: ModelTarget {
                    provider_id: a.clone(),
                    model: "model-a".into(),
                },
                fallbacks: vec![ModelTarget {
                    provider_id: b.clone(),
                    model: "model-b".into(),
                }],
            })
            .unwrap();
        Self {
            api: Api::new(controller.clone()),
            controller,
            project,
            session,
            a,
            b,
        }
    }

    fn chat(&self) -> String {
        let mut sse = String::new();
        self.api.stream_chat(
            &json!({"project_id": self.project, "session_id": self.session, "route_key": "m69", "input": "look at the project"}).to_string(),
            &mut |frame| sse.push_str(frame),
        ).unwrap();
        sse
    }
}

#[test]
fn retries_after_a_tool_then_switches_releases_gate_and_tracks_both_models() {
    let unavailable = Reply(503, "temporarily unavailable", None, false);
    let (a, a_count) = provider(
        vec![
            Reply(200, TOOL, None, false),
            unavailable,
            unavailable,
            unavailable,
        ],
        || {},
    );
    let (tx, rx) = std::sync::mpsc::channel::<(Arc<Controller>, String, String)>();
    let (checked, check) = std::sync::mpsc::channel();
    let (b, b_count) = provider(vec![Reply(200, DONE, None, true)], move || {
        let (controller, a, b) = rx.recv_timeout(Duration::from_secs(1)).unwrap();
        checked
            .send((
                controller.gate.try_acquire(&a).is_ok(),
                controller.gate.try_acquire(&b).is_err(),
            ))
            .unwrap();
    });
    let f = Fixture::new(&a, &b);
    tx.send((f.controller.clone(), f.a.clone(), f.b.clone()))
        .unwrap();
    let sse = f.chat();
    assert!(sse.contains("event: model_switched\n"), "{sse}");
    assert!(sse.contains("event: delta\ndata: \"done\""), "{sse}");
    assert_eq!(a_count.load(Ordering::SeqCst), 4);
    assert_eq!(b_count.load(Ordering::SeqCst), 1);
    let switched: Value = serde_json::from_str(
        sse.split("event: model_switched\ndata: ")
            .nth(1)
            .unwrap()
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(switched["from"], "A:model-a");
    assert_eq!(switched["to"], "B:model-b");
    assert!(switched["reason"].as_str().unwrap().contains("HTTP 503"));
    assert!(
        sse.contains("\"window\":16000") && sse.contains("\"model\":\"B:model-b\""),
        "{sse}"
    );
    assert_eq!(
        check.recv_timeout(Duration::from_secs(1)).unwrap(),
        (true, true)
    );
    let (status, body) = f.api.handle(
        "GET",
        &format!("/api/stats?project={}&kind=chat", f.project),
        "",
    );
    assert_eq!(status, 200, "{body}");
    let stats: Value = serde_json::from_str(&body).unwrap();
    let models = stats["by_model"].as_array().unwrap();
    assert_eq!(
        models
            .iter()
            .find(|row| row["model_id"] == "model-a")
            .unwrap()["requests"],
        4
    );
    assert_eq!(
        models
            .iter()
            .find(|row| row["model_id"] == "model-b")
            .unwrap()["requests"],
        1
    );
    assert!(f
        .controller
        .traces
        .list()
        .unwrap()
        .iter()
        .any(|trace| trace.events.iter().any(|ev| ev.kind == "model.switched")));
    assert!(f
        .controller
        .sessions
        .transcript(&f.session)
        .unwrap()
        .iter()
        .any(|entry| entry.role == "system"
            && entry
                .text
                .contains("model switched from A:model-a to B:model-b:")));
}

#[test]
fn retry_after_is_honoured_on_429() {
    let times = Arc::new(std::sync::Mutex::new(Vec::new()));
    let requests = times.clone();
    let (a, a_count) = provider(
        vec![
            Reply(429, "slow down", Some("1"), false),
            Reply(200, DONE, None, true),
        ],
        move || requests.lock().unwrap().push(Instant::now()),
    );
    let (b, b_count) = provider(vec![], || {});
    let f = Fixture::new(&a, &b);
    let sse = f.chat();
    assert!(sse.contains("event: delta\ndata: \"done\""), "{sse}");
    assert_eq!(a_count.load(Ordering::SeqCst), 2);
    assert_eq!(b_count.load(Ordering::SeqCst), 0);
    let times = times.lock().unwrap();
    assert!(times[1].duration_since(times[0]) >= Duration::from_secs(1));
}

#[test]
fn bad_request_fails_fast_without_retry_or_switch() {
    let (a, a_count) = provider(vec![Reply(400, "bad request", None, false)], || {});
    let (b, b_count) = provider(vec![], || {});
    let sse = Fixture::new(&a, &b).chat();
    assert!(sse.contains("HTTP 400"), "{sse}");
    assert!(!sse.contains("event: model_switched"), "{sse}");
    assert_eq!(a_count.load(Ordering::SeqCst), 1);
    assert_eq!(b_count.load(Ordering::SeqCst), 0);
}

#[test]
fn recovered_turn_counts_failed_requests_even_when_the_answer_succeeds() {
    let unavailable = Reply(503, "unavailable", None, false);
    let (a, a_count) = provider(
        vec![unavailable, unavailable, Reply(200, DONE, None, true)],
        || {},
    );
    let (b, b_count) = provider(vec![], || {});
    let f = Fixture::new(&a, &b);
    let sse = f.chat();
    assert!(sse.contains("event: delta\ndata: \"done\""), "{sse}");
    assert!(!sse.contains("event: model_switched"));
    assert_eq!(a_count.load(Ordering::SeqCst), 3);
    assert_eq!(b_count.load(Ordering::SeqCst), 0);
    let (status, body) = f.api.handle(
        "GET",
        &format!("/api/stats?project={}&kind=chat", f.project),
        "",
    );
    assert_eq!(status, 200, "{body}");
    let stats: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(stats["totals"]["requests"], 3);
    assert_eq!(stats["totals"]["errors"], 2);
    let rate = stats["totals"]["error_rate"].as_f64().unwrap();
    assert!((rate - 2.0 / 3.0).abs() < 1e-6, "{rate}");
}

#[test]
fn partial_content_is_never_retried() {
    let (a, a_count) = provider(vec![Reply(200, CUT, None, true)], || {});
    let (b, b_count) = provider(vec![], || {});
    let sse = Fixture::new(&a, &b).chat();
    assert!(sse.contains("event: delta\ndata: \"partial\""), "{sse}");
    assert!(sse.contains("provider stream ended before"), "{sse}");
    assert!(!sse.contains("event: model_switched"), "{sse}");
    assert_eq!(a_count.load(Ordering::SeqCst), 1);
    assert_eq!(b_count.load(Ordering::SeqCst), 0);
}

#[test]
fn stream_cut_before_content_is_retried() {
    let (a, a_count) = provider(
        vec![Reply(200, EMPTY, None, true), Reply(200, DONE, None, true)],
        || {},
    );
    let (b, _mock) = provider(vec![], || {});
    let sse = Fixture::new(&a, &b).chat();
    assert!(sse.contains("event: delta\ndata: \"done\""), "{sse}");
    assert_eq!(a_count.load(Ordering::SeqCst), 2);
}

#[test]
fn busy_disabled_and_uncredentialed_targets_are_skipped() {
    let (a, a_count) = provider(vec![Reply(503, "unavailable", None, false); 3], || {});
    let (b, b_count) = provider(vec![Reply(200, DONE, None, true)], || {});
    let f = Fixture::new(&a, &b);
    let (skipped, skipped_requests) = provider(vec![], || {});
    let mut route = f.controller.routes.get("m69").unwrap().unwrap();
    for (name, enabled, auth, limit) in [
        ("busy", true, AuthSource::None, Some(0)),
        ("disabled", false, AuthSource::None, None),
        (
            "no credential",
            true,
            AuthSource::Env {
                var: "ENTROPY_M69_MISSING_TOKEN".into(),
            },
            None,
        ),
    ] {
        let mut p = f
            .controller
            .providers
            .create(name, ProviderKind::Local, name, Some(&skipped), auth)
            .unwrap();
        p.enabled = enabled;
        f.controller.providers.upsert(&p).unwrap();
        f.controller.gate.set_limit(&p.id, limit).unwrap();
        route.fallbacks.insert(
            0,
            ModelTarget {
                provider_id: p.id,
                model: p.model,
            },
        );
    }
    f.controller.routes.upsert(&route).unwrap();
    let sse = f.chat();
    assert!(sse.contains("\"to\":\"B:model-b\""), "{sse}");
    assert_eq!(skipped_requests.load(Ordering::SeqCst), 0);
    assert_eq!(a_count.load(Ordering::SeqCst), 3);
    assert_eq!(b_count.load(Ordering::SeqCst), 1);
}

#[test]
fn card_run_records_the_model_switch_in_its_linked_session() {
    let (a, a_count) = provider(vec![Reply(503, "unavailable", None, false); 3], || {});
    let (b, b_count) = provider(vec![Reply(200, DONE, None, true)], || {});
    let f = Fixture::new(&a, &b);
    let repo = harness::fixture::DisposableRepo::new("m69-card");
    harness::git_projects::locate(&f.controller.board, &f.project, repo.root.to_str().unwrap())
        .unwrap();
    let card = f
        .controller
        .board
        .create_card(&f.project, "Inspect", "Inspect the project.", 3, &[])
        .unwrap();
    let mut route = f.controller.routes.get("m69").unwrap().unwrap();
    route.key = card.id.clone();
    f.controller.routes.upsert(&route).unwrap();
    harness::card_run::run_card(&f.controller, &card.id, &Default::default()).unwrap();
    assert_eq!(a_count.load(Ordering::SeqCst), 3);
    assert_eq!(b_count.load(Ordering::SeqCst), 1);
    let (status, body) = f
        .api
        .handle("GET", &format!("/api/cards/{}/transcript", card.id), "");
    assert_eq!(status, 200, "{body}");
    let linked: Value = serde_json::from_str(&body).unwrap();
    let transcript = linked["entries"].as_array().unwrap();
    assert!(transcript.iter().any(|entry| entry["role"] == "system"
        && entry["text"]
            .as_str()
            .unwrap()
            .contains("model switched from A:model-a to B:model-b:")));
    assert!(transcript
        .iter()
        .any(|entry| entry["role"] == "assistant" && entry["text"] == "done"));
}
