use harness::controller::Controller;
use harness::model_routing::{ModelRoute, ModelTarget};
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
use harness::server::Api;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tiny_http::{Header, Response, Server};

/// The limit of a wait for something that must come.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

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
    provider_with_retry_header(replies, None, observe)
}

fn provider_with_retry_header(
    replies: Vec<Reply>,
    retry_header: Option<&'static str>,
    observe: impl Fn() + Send + 'static,
) -> (String, MockProvider) {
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
            if let Some(value) = retry_header {
                response =
                    response.with_header(Header::from_bytes("x-should-retry", value).unwrap());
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
        // Windows leave room for the chat schema and guide; the fallback
        // stays smaller than the primary, which is what these tests exercise.
        // The retry budget is stated explicitly because these tests exercise
        // the retry path; an unset policy means one attempt.
        for (id, window) in [(&a, 64_000), (&b, 32_000)] {
            let mut provider = controller.providers.get(id).unwrap().unwrap();
            provider.max_retries = Some(4);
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
            unavailable,
            unavailable,
        ],
        || {},
    );
    let (tx, rx) = std::sync::mpsc::channel::<(Arc<Controller>, String, String)>();
    let (checked, check) = std::sync::mpsc::channel();
    let (b, b_count) = provider(vec![Reply(200, DONE, None, true)], move || {
        let (controller, a, b) = rx.recv_timeout(TEST_WAIT).unwrap();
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
    assert_eq!(a_count.load(Ordering::SeqCst), 6);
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
        sse.contains("\"window\":32000") && sse.contains("\"model\":\"B:model-b\""),
        "{sse}"
    );
    assert_eq!(check.recv_timeout(TEST_WAIT).unwrap(), (true, true));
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
        6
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
fn review_openrouter_in_flight_budget_retries_after_delay() {
    let times = Arc::new(std::sync::Mutex::new(Vec::new()));
    let requests = times.clone();
    let (a, a_count) = provider(
        vec![
            Reply(
                402,
                r#"{"error":{"code":402,"message":"Your in-flight budget is temporarily exhausted.","metadata":{"error_type":"openrouter_in_flight_budget"}}}"#,
                Some("1"),
                false,
            ),
            Reply(200, DONE, None, true),
        ],
        move || requests.lock().unwrap().push(Instant::now()),
    );
    let (b, b_count) = provider(vec![Reply(200, DONE, None, true)], || {});
    let sse = Fixture::new(&a, &b).chat();
    assert!(sse.contains("event: delta\ndata: \"done\""), "{sse}");
    assert_eq!(a_count.load(Ordering::SeqCst), 2);
    assert_eq!(b_count.load(Ordering::SeqCst), 0);
    let times = times.lock().unwrap();
    assert!(times[1].duration_since(times[0]) >= Duration::from_secs(1));
}

#[test]
fn review_gemini_429_uses_retry_info_before_resending() {
    let times = Arc::new(Mutex::new(Vec::<Instant>::new()));
    let requests = times.clone();
    let (a, a_count) = provider(
        vec![
            Reply(
                429,
                r#"{"error":{"code":429,"status":"RESOURCE_EXHAUSTED","message":"You exceeded your current quota, please check your plan and billing details.","details":[{"@type":"type.googleapis.com/google.rpc.QuotaFailure","violations":[{"quotaId":"GenerateContentInputTokensPerModelPerMinute-FreeTier","quotaMetric":"generativelanguage.googleapis.com/generate_content_free_tier_input_token_count"}]},{"@type":"type.googleapis.com/google.rpc.RetryInfo","retryDelay":"1s"}]}}"#,
                None,
                false,
            ),
            Reply(200, DONE, None, true),
        ],
        move || requests.lock().unwrap().push(Instant::now()),
    );
    let (b, b_count) = provider(vec![Reply(200, DONE, None, true)], || {});
    let sse = Fixture::new(&a, &b).chat();
    assert!(sse.contains("event: delta\ndata: \"done\""), "{sse}");
    assert_eq!(a_count.load(Ordering::SeqCst), 2);
    assert_eq!(b_count.load(Ordering::SeqCst), 0);
    let times = times.lock().unwrap();
    assert!(times[1].duration_since(times[0]) >= Duration::from_secs(1));
}

#[test]
fn review_policy_refusal_does_not_send_the_prompt_to_a_fallback() {
    let (a, a_count) = provider(
        vec![Reply(
            403,
            r#"{"error":{"code":403,"message":"Request blocked","metadata":{"error_type":"content_policy_violation","reason":"fixture-private"}}}"#,
            None,
            false,
        )],
        || {},
    );
    let (b, b_count) = provider(vec![Reply(200, DONE, None, true)], || {});
    let sse = Fixture::new(&a, &b).chat();
    assert!(!sse.contains("event: model_switched"), "{sse}");
    assert!(sse.contains("provider policy"), "{sse}");
    assert!(!sse.contains("fixture-private"), "{sse}");
    assert_eq!(a_count.load(Ordering::SeqCst), 1);
    assert_eq!(b_count.load(Ordering::SeqCst), 0);
}

#[test]
fn review_post_read_without_response_headers_is_not_replayed() {
    use std::io::{BufRead, BufReader, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let a = format!("http://{}", listener.local_addr().unwrap());
    let (b, b_count) = provider(vec![Reply(200, DONE, None, true)], || {});
    let fixture = Fixture::new(&a, &b);
    let finished = AtomicBool::new(false);
    let (sse, requests) = std::thread::scope(|scope| {
        listener.set_nonblocking(true).unwrap();
        let server = scope.spawn(|| {
            let mut requests = 0;
            while !finished.load(Ordering::Acquire) {
                let Ok((mut stream, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                stream.set_read_timeout(Some(TEST_WAIT)).unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut size = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(len) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        size = len.trim().parse().unwrap();
                    }
                }
                assert!(size > 0);
                reader.read_exact(&mut vec![0; size]).unwrap();
                requests += 1;
                if requests > 1 {
                    write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{DONE}", DONE.len()).unwrap();
                }
                // Drop the stream after consuming the first POST, without
                // sending any response headers.
            }
            requests
        });
        let sse = fixture.chat();
        finished.store(true, Ordering::Release);
        (sse, server.join().unwrap())
    });
    assert!(sse.contains("may have run"), "{sse}");
    assert_eq!(requests, 1);
    assert_eq!(b_count.load(Ordering::SeqCst), 0);
}

#[test]
fn review_backoff_releases_the_permit_and_respects_a_pause_or_disable() {
    for pause in [true, false] {
        let (ready, observed) = std::sync::mpsc::channel();
        let (a, a_count) = provider(
            vec![
                Reply(503, "", Some("8"), false),
                Reply(200, DONE, None, true),
            ],
            move || {
                let _ = ready.send(());
            },
        );
        let (b, b_count) = provider(vec![Reply(200, DONE, None, true)], || {});
        let f = Fixture::new(&a, &b);
        std::thread::scope(|scope| {
            let chat = scope.spawn(|| f.chat());
            observed.recv_timeout(TEST_WAIT).unwrap();
            let deadline = Instant::now() + Duration::from_secs(6);
            let held = loop {
                if let Ok(permit) = f.controller.gate.try_acquire(&f.a) {
                    break permit;
                }
                assert!(Instant::now() < deadline, "permit held during backoff");
                std::thread::sleep(Duration::from_millis(10));
            };
            if pause {
                f.controller.gate.set_limit(&f.a, Some(0)).unwrap();
            } else {
                let mut provider = f.controller.providers.get(&f.a).unwrap().unwrap();
                provider.enabled = false;
                f.controller.providers.upsert(&provider).unwrap();
            }
            drop(held);
            let sse = chat.join().unwrap();
            assert!(
                sse.contains(if pause { "paused" } else { "disabled" }),
                "{sse}"
            );
            assert_eq!(a_count.load(Ordering::SeqCst), 1);
            assert_eq!(b_count.load(Ordering::SeqCst), 0);
        });
    }
}

#[test]
fn review_insufficient_credit_is_zero_cost_and_does_not_pause_failover() {
    review_budget_rejection_allows_fallback(402, "insufficient credits");
}

#[test]
fn review_guardrail_budget_rejection_is_zero_cost_and_allows_fallback() {
    review_budget_rejection_allows_fallback(
        403,
        r#"{"error":{"code":403,"message":"Request blocked by guardrail budget.","metadata":{"error_type":"openrouter_guardrail_budget"}}}"#,
    );
}

#[test]
fn review_invalid_key_is_zero_cost_and_allows_fallback() {
    review_budget_rejection_allows_fallback(
        401,
        r#"{"error":{"code":"invalid_api_key","message":"Incorrect API key provided"}}"#,
    );
}

#[test]
fn review_structured_credit_rejections_are_zero_cost_and_allow_fallback() {
    review_budget_rejection_allows_fallback(
        429,
        r#"{"error":{"code":429,"message":"Resource has been exhausted (e.g. check quota).","details":[{"@type":"type.googleapis.com/google.rpc.ErrorInfo","reason":"INSUFFICIENT_G1_CREDITS_BALANCE"}]}}"#,
    );
    // OpenRouter's typed Chat Completions error envelope for a credit-based
    // token budget, not a model context or output length limit.
    review_budget_rejection_allows_fallback(
        400,
        r#"{"error":{"code":400,"message":"Token limit exceeded","metadata":{"error_type":"token_limit_exceeded"}}}"#,
    );
}

#[test]
fn review_retry_after_beyond_the_wait_budget_switches_without_retrying() {
    let (a, first) = provider(vec![Reply(429, "", Some("121"), false)], || {});
    let (b, fallback) = provider(vec![Reply(200, DONE, None, true)], || {});
    let sse = Fixture::new(&a, &b).chat();
    assert!(sse.contains("121.000 seconds"), "{sse}");
    assert_eq!(first.load(Ordering::SeqCst), 1);
    assert_eq!(fallback.load(Ordering::SeqCst), 1);
}

fn review_budget_rejection_allows_fallback(status: u16, body: &'static str) {
    let (a, a_count) = provider(vec![Reply(status, body, None, false)], || {});
    let (b, b_count) = provider(vec![Reply(200, DONE, None, true)], || {});
    let f = Fixture::new(&a, &b);
    let path = format!("/api/projects/{}/spending", f.project);
    let (status, body) = f
        .api
        .handle("PUT", &path, r#"{"limit_usd":100,"block_unpriced":true}"#);
    assert_eq!(status, 200, "{body}");
    let sse = f.chat();
    assert!(sse.contains("event: delta\ndata: \"done\""), "{sse}");
    assert_eq!(a_count.load(Ordering::SeqCst), 1);
    assert_eq!(b_count.load(Ordering::SeqCst), 1);
    let (_, body) = f.api.handle("GET", &path, "");
    let spend: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(spend["spend"]["priced_calls"], 1, "{spend}");
    assert_eq!(spend["spend"]["unpriced_calls"], 1, "{spend}");
}

#[test]
fn quota_and_billing_switch_without_retry_or_exposing_the_body() {
    for (status, body) in [
        (
            402,
            r#"{"error":{"message":"Insufficient credits: fixture-private"}}"#,
        ),
        (
            429,
            r#"{"error":{"code":"insufficient_quota","message":"fixture-private"}}"#,
        ),
    ] {
        let (a, a_count) = provider(vec![Reply(status, body, None, false)], || {});
        let (b, b_count) = provider(vec![Reply(200, DONE, None, true)], || {});
        let sse = Fixture::new(&a, &b).chat();
        assert!(sse.contains("event: model_switched\n"), "{sse}");
        assert!(sse.contains("usage or billing limit reached"), "{sse}");
        assert!(sse.contains("event: delta\ndata: \"done\""), "{sse}");
        assert!(!sse.contains("fixture-private"), "{sse}");
        assert_eq!(a_count.load(Ordering::SeqCst), 1);
        assert_eq!(b_count.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn quota_in_an_accepted_stream_does_not_switch_providers() {
    for body in [
        "data: {\"error\":{\"code\":\"usage_limit_reached\"}}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\ndata: {\"error\":{\"code\":\"usage_limit_reached\"}}\n\n",
    ] {
        let (a, a_count) = provider(vec![Reply(200, body, None, true)], || {});
        let (b, b_count) = provider(vec![Reply(200, DONE, None, true)], || {});
        let sse = Fixture::new(&a, &b).chat();
        assert!(!sse.contains("event: model_switched"), "{sse}");
        assert!(sse.contains("usage or billing limit reached"), "{sse}");
        assert_eq!(a_count.load(Ordering::SeqCst), 1);
        assert_eq!(b_count.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn credential_failure_switches_and_quota_without_a_fallback_names_the_target() {
    let (a, a_count) = provider(
        vec![
            Reply(401, "invalid credential", None, false),
            Reply(402, "fixture-private", None, false),
        ],
        || {},
    );
    let (b, b_count) = provider(vec![Reply(200, DONE, None, true)], || {});
    let f = Fixture::new(&a, &b);
    let sse = f.chat();
    assert!(sse.contains("event: model_switched"), "{sse}");
    assert!(sse.contains("check the provider credential"), "{sse}");
    let mut route = f.controller.routes.get("m69").unwrap().unwrap();
    route.fallbacks.clear();
    f.controller.routes.upsert(&route).unwrap();
    let sse = f.chat();
    assert!(
        sse.contains("Provider A model model-a: usage or billing limit reached"),
        "{sse}"
    );
    assert!(!sse.contains("fixture-private"), "{sse}");
    assert_eq!(a_count.load(Ordering::SeqCst), 2);
    assert_eq!(b_count.load(Ordering::SeqCst), 1);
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
fn review_routed_chat_does_not_fail_over_to_hosted_after_offline() {
    let target = Arc::new(Mutex::new(None::<(Arc<Controller>, String)>));
    let change = target.clone();
    let (a, first) = provider(vec![Reply(402, "", None, false)], move || {
        let (c, project) = change.lock().unwrap().take().unwrap();
        let mut settings = c.board.project_settings(&project).unwrap();
        settings.offline = true;
        c.board.set_project_settings(&project, &settings).unwrap();
    });
    let (b, fallback) = provider(vec![Reply(200, DONE, None, true)], || {});
    let f = Fixture::new(&a, &b);
    let mut hosted = f.controller.providers.get(&f.b).unwrap().unwrap();
    hosted.kind = ProviderKind::Hosted;
    f.controller.providers.upsert(&hosted).unwrap();
    *target.lock().unwrap() = Some((f.controller.clone(), f.project.clone()));
    let result = f.chat();
    assert_eq!(first.load(Ordering::SeqCst), 1);
    assert_eq!(fallback.load(Ordering::SeqCst), 0, "{result}");
    assert!(result.contains("policy changed"), "{result}");
}

#[test]
fn review_child_started_after_offline_does_not_use_a_hosted_fallback() {
    use harness::agents::{AgentDefinition, AgentScope};
    const TASK: &str = r#"{"choices":[{"message":{"tool_calls":[{"id":"task1","type":"function","function":{"name":"task","arguments":"{\"agent\":\"child\",\"prompt\":\"child prompt\",\"description\":\"Handle the child prompt\"}"}}]}}]}"#;
    let change = Arc::new(Mutex::new(None::<(Arc<Controller>, String)>));
    let target = change.clone();
    let (a, first) = provider(
        vec![Reply(200, TASK, None, false), Reply(402, "", None, false)],
        move || {
            if let Some((c, project)) = target.lock().unwrap().take() {
                let mut settings = c.board.project_settings(&project).unwrap();
                settings.offline = true;
                c.board.set_project_settings(&project, &settings).unwrap();
            }
        },
    );
    let (b, alternate) = provider(vec![Reply(200, DONE, None, true)], || {});
    let f = Fixture::new(&a, &b);
    let mut hosted = f.controller.providers.get(&f.b).unwrap().unwrap();
    hosted.kind = ProviderKind::Hosted;
    f.controller.providers.upsert(&hosted).unwrap();
    f.controller
        .agents
        .upsert(&AgentDefinition {
            name: "child".into(),
            soul_md: String::new(),
            system_prompt: "Handle this task.".into(),
            model: String::new(),
            planner_model: None,
            editor_model: None,
            tool_allow: vec![],
            scope: AgentScope::Project(f.project.clone()),
        })
        .unwrap();
    let mut route = f.controller.routes.get("m69").unwrap().unwrap();
    route.key = "child".into();
    f.controller.routes.upsert(&route).unwrap();
    *change.lock().unwrap() = Some((f.controller.clone(), f.project.clone()));
    let result = f.chat();
    assert_eq!(first.load(Ordering::SeqCst), 2, "{result}");
    assert_eq!(alternate.load(Ordering::SeqCst), 0, "{result}");
    assert!(result.contains("usage or billing limit"), "{result}");
}

#[test]
fn review_anthropic_retry_hint_never_overrides_possible_acceptance() {
    const API_ERROR: &str = r#"{"type":"error","error":{"type":"api_error","message":"Internal server error"},"request_id":"req_fixture"}"#;
    const TIMEOUT: &str = r#"{"type":"error","error":{"type":"timeout_error","message":"Request timed out"},"request_id":"req_fixture"}"#;
    const SUCCESS: &str = r#"{"content":[{"type":"text","text":"done"}]}"#;
    for (body, hint, retried) in [
        (TIMEOUT, Some("true"), false),
        (API_ERROR, Some("false"), false),
        (API_ERROR, Some("true"), true),
        // A plain 500 is transient, as on the base revision.
        (API_ERROR, None, true),
    ] {
        let (a, first) = provider_with_retry_header(
            vec![
                Reply(500, body, None, false),
                Reply(200, SUCCESS, None, false),
            ],
            hint,
            || {},
        );
        let (b, fallback) = provider(vec![Reply(200, DONE, None, true)], || {});
        let f = Fixture::new(&a, &b);
        let mut provider = f.controller.providers.get(&f.a).unwrap().unwrap();
        provider.protocol = ProviderProtocol::Anthropic;
        f.controller.providers.upsert(&provider).unwrap();
        let result = f.chat();
        assert_eq!(
            first.load(Ordering::SeqCst),
            1 + usize::from(retried),
            "{result}"
        );
        assert_eq!(fallback.load(Ordering::SeqCst), 0);
        if body == TIMEOUT {
            assert!(result.contains("may have run"), "{result}");
            assert_eq!(f.controller.usage.summary_all().unwrap().cost, None);
        }
    }
}

#[test]
fn review_should_retry_false_does_not_hide_a_quota_or_credential_rejection() {
    for (status, body) in [
        (
            402,
            r#"{"error":{"message":"Insufficient credits: fixture-private"}}"#,
        ),
        (
            429,
            r#"{"error":{"code":"insufficient_quota","message":"fixture-private"}}"#,
        ),
        (401, "invalid credential"),
    ] {
        let (a, a_count) = provider_with_retry_header(
            vec![
                Reply(status, body, None, false),
                Reply(status, body, None, false),
            ],
            Some("false"),
            || {},
        );
        let (b, b_count) = provider(vec![Reply(200, DONE, None, true)], || {});
        let f = Fixture::new(&a, &b);
        let sse = f.chat();
        assert!(sse.contains("event: model_switched\n"), "{status}: {sse}");
        assert!(sse.contains("event: delta\ndata: \"done\""), "{sse}");
        assert!(!sse.contains("fixture-private"), "{sse}");
        assert_eq!(a_count.load(Ordering::SeqCst), 1);
        assert_eq!(b_count.load(Ordering::SeqCst), 1);
        // With no fallback the failure keeps its quota kind.
        let mut route = f.controller.routes.get("m69").unwrap().unwrap();
        route.fallbacks.clear();
        f.controller.routes.upsert(&route).unwrap();
        let sse = f.chat();
        assert_eq!(a_count.load(Ordering::SeqCst), 2, "{sse}");
        if status != 401 {
            assert!(
                sse.contains("Provider A model model-a: usage or billing limit reached"),
                "{status}: {sse}"
            );
        } else {
            assert!(sse.contains("check the provider credential"), "{sse}");
        }
    }
}

#[test]
fn review_gateway_failure_may_have_run_and_is_never_retried() {
    for status in [502, 504] {
        let (a, first) = provider(
            vec![Reply(status, "", None, false), Reply(200, DONE, None, true)],
            || {},
        );
        let (b, fallback) = provider(vec![Reply(200, DONE, None, true)], || {});
        let f = Fixture::new(&a, &b);
        let result = f.chat();
        assert!(result.contains("may have run"), "{result}");
        assert_eq!(first.load(Ordering::SeqCst), 1);
        assert_eq!(fallback.load(Ordering::SeqCst), 0);
        let usage = f.controller.usage.summary_all().unwrap();
        assert_eq!(usage.records, 1);
        assert_eq!(usage.cost, None);
    }
}

#[test]
fn review_a_disabled_provider_receives_no_follow_up_after_a_tool_call() {
    let target = Arc::new(Mutex::new(None::<(Arc<Controller>, String)>));
    let disable = target.clone();
    let (a, calls) = provider(
        vec![Reply(200, TOOL, None, false), Reply(200, DONE, None, true)],
        move || {
            if let Some((controller, id)) = disable.lock().unwrap().take() {
                let mut provider = controller.providers.get(&id).unwrap().unwrap();
                provider.enabled = false;
                controller.providers.upsert(&provider).unwrap();
            }
        },
    );
    let (b, alternate) = provider(vec![Reply(200, DONE, None, true)], || {});
    let f = Fixture::new(&a, &b);
    *target.lock().unwrap() = Some((f.controller.clone(), f.a.clone()));
    let sse = f.chat();
    assert!(sse.contains("event: tool_call"), "{sse}");
    assert_eq!(calls.load(Ordering::SeqCst), 1, "{sse}");
    assert_eq!(alternate.load(Ordering::SeqCst), 0);
    assert!(sse.contains("changed or was disabled"), "{sse}");
}

#[test]
fn recovered_turn_counts_failed_requests_even_when_the_answer_succeeds() {
    let unavailable = Reply(503, "unavailable", None, false);
    let (a, a_count) = provider(
        vec![
            unavailable,
            unavailable,
            unavailable,
            Reply(200, DONE, None, true),
        ],
        || {},
    );
    let (b, b_count) = provider(vec![], || {});
    let f = Fixture::new(&a, &b);
    let sse = f.chat();
    assert!(sse.contains("event: delta\ndata: \"done\""), "{sse}");
    assert!(!sse.contains("event: model_switched"));
    assert_eq!(a_count.load(Ordering::SeqCst), 4);
    assert_eq!(b_count.load(Ordering::SeqCst), 0);
    let (status, body) = f.api.handle(
        "GET",
        &format!("/api/stats?project={}&kind=chat", f.project),
        "",
    );
    assert_eq!(status, 200, "{body}");
    let stats: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(stats["totals"]["requests"], 4);
    assert_eq!(stats["totals"]["errors"], 3);
    let rate = stats["totals"]["error_rate"].as_f64().unwrap();
    assert!((rate - 3.0 / 4.0).abs() < 1e-6, "{rate}");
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
fn review_stream_cut_after_an_event_before_content_is_not_retried() {
    let (a, a_count) = provider(
        vec![Reply(200, EMPTY, None, true), Reply(200, DONE, None, true)],
        || {},
    );
    let (b, _mock) = provider(vec![], || {});
    let sse = Fixture::new(&a, &b).chat();
    assert!(sse.contains("may have run"), "{sse}");
    assert_eq!(a_count.load(Ordering::SeqCst), 1);
}

#[test]
fn review_empty_successful_sse_response_is_not_retried() {
    for body in ["", ": keepalive\n\n"] {
        let (a, count) = provider(
            vec![Reply(200, body, None, true), Reply(200, DONE, None, true)],
            || {},
        );
        let (b, alternate) = provider(vec![Reply(200, DONE, None, true)], || {});
        let sse = Fixture::new(&a, &b).chat();
        assert!(sse.contains("may have run"), "{sse}");
        assert_eq!(count.load(Ordering::SeqCst), 1);
        assert_eq!(alternate.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn review_accepted_sse_error_preserves_usage_in_the_same_event() {
    let body = "data: {\"choices\":[{\"finish_reason\":\"error\",\"error\":{\"code\":503}}],\"usage\":{\"prompt_tokens\":31,\"completion_tokens\":3,\"cost\":0.01}}\n\n";
    let (a, count) = provider(vec![Reply(200, body, None, true)], || {});
    let (b, alternate) = provider(vec![], || {});
    let f = Fixture::new(&a, &b);
    let sse = f.chat();
    assert!(sse.contains("may have run"), "{sse}");
    assert_eq!(count.load(Ordering::SeqCst), 1);
    assert_eq!(alternate.load(Ordering::SeqCst), 0);
    let (_, stats) = f.api.handle(
        "GET",
        &format!("/api/stats?project={}&kind=chat", f.project),
        "",
    );
    let stats: Value = serde_json::from_str(&stats).unwrap();
    assert_eq!(stats["totals"]["input"], 31);
    assert_eq!(stats["totals"]["output"], 3);
    assert_eq!(stats["totals"]["errors"], 1);
}

#[test]
fn review_incomplete_anthropic_stream_preserves_reported_input_usage() {
    let start = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":37,\"cache_read_input_tokens\":9}}}\n\n";
    let (a, a_count) = provider(
        vec![Reply(200, start, None, true), Reply(200, DONE, None, true)],
        || {},
    );
    let (b, b_count) = provider(vec![Reply(200, DONE, None, true)], || {});
    let f = Fixture::new(&a, &b);
    let mut p = f.controller.providers.get(&f.a).unwrap().unwrap();
    p.protocol = ProviderProtocol::Anthropic;
    f.controller.providers.upsert(&p).unwrap();
    let sse = f.chat();
    assert!(sse.contains("may have run"), "{sse}");
    assert_eq!(a_count.load(Ordering::SeqCst), 1);
    assert_eq!(b_count.load(Ordering::SeqCst), 0);
    let (_, body) = f.api.handle(
        "GET",
        &format!("/api/stats?project={}&kind=chat", f.project),
        "",
    );
    let stats: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(stats["totals"]["input"], 37);
    assert_eq!(stats["totals"]["cache_read"], 9);
    assert_eq!(stats["totals"]["errors"], 1);
}

#[test]
fn review_retry_does_not_pass_explicit_provider_queue() {
    let (ready, observed) = std::sync::mpsc::channel();
    let (a, calls) = provider(
        vec![
            Reply(503, "", Some("1"), false),
            Reply(200, DONE, None, true),
        ],
        move || {
            let _ = ready.send(());
        },
    );
    let (b, _) = provider(vec![], || {});
    let f = Fixture::new(&a, &b);
    std::thread::scope(|scope| {
        let run = scope.spawn(|| f.chat());
        observed.recv_timeout(TEST_WAIT).unwrap();
        let item = f
            .controller
            .queue
            .enqueue(&f.a, "schedule", "fixture", &f.project)
            .unwrap();
        let jumped_queue = observed.recv_timeout(Duration::from_millis(1500)).is_ok();
        f.controller.queue.remove(&item.id).unwrap();
        let sse = run.join().unwrap();
        assert!(!jumped_queue, "retry passed explicitly queued work");
        assert!(sse.contains("event: delta\ndata: \"done\""), "{sse}");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    });
}

#[test]
fn review_retry_stops_if_the_admitted_endpoint_changes() {
    let (ready, observed) = std::sync::mpsc::channel();
    let (a, calls) = provider(
        vec![
            Reply(503, "", Some("1"), false),
            Reply(200, DONE, None, true),
        ],
        move || {
            let _ = ready.send(());
        },
    );
    let (b, alternate) = provider(vec![Reply(200, DONE, None, true)], || {});
    let f = Fixture::new(&a, &b);
    std::thread::scope(|scope| {
        let run = scope.spawn(|| f.chat());
        observed.recv_timeout(TEST_WAIT).unwrap();
        let mut p = f.controller.providers.get(&f.a).unwrap().unwrap();
        p.endpoint = Some(b);
        f.controller.providers.upsert(&p).unwrap();
        let sse = run.join().unwrap();
        assert!(sse.contains("changed"), "{sse}");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(alternate.load(Ordering::SeqCst), 0);
    });
}

#[test]
fn busy_disabled_and_uncredentialed_targets_are_skipped() {
    let (a, a_count) = provider(vec![Reply(402, "credit exhausted", None, false)], || {});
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
    assert_eq!(a_count.load(Ordering::SeqCst), 1);
    assert_eq!(b_count.load(Ordering::SeqCst), 1);
}

#[test]
fn card_run_records_the_model_switch_in_its_linked_session() {
    let (a, a_count) = provider(vec![Reply(402, "credit exhausted", None, false)], || {});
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
    assert_eq!(a_count.load(Ordering::SeqCst), 1);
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
