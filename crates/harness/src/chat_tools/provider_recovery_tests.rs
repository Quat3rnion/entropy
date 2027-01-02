use super::*;

/// The limit of a wait for something that must come.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

pub(crate) fn paused_listener() -> (tokio::net::TcpSocket, String) {
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let endpoint = format!("http://{}", socket.local_addr().unwrap());
    (socket, endpoint)
}

pub(crate) fn start_listener(socket: tokio::net::TcpSocket) -> tiny_http::Server {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let listener = runtime.block_on(async { socket.listen(16).unwrap().into_std().unwrap() });
    listener.set_nonblocking(false).unwrap();
    tiny_http::Server::from_listener(listener, None).unwrap()
}

#[test]
fn reconnect_never_replays_uncertain_requests_and_has_no_cutoff() {
    for error in [
        ChatModelError::Timeout,
        ChatModelError::Unknown,
        ChatModelError::StreamIncomplete,
        ChatModelError::Transient {
            message: "HTTP 503".into(),
            retry_after: None,
            rejected_before_inference: false,
        },
    ] {
        assert_eq!(reconnect_delay(&error, false, 0), None);
    }
    assert_eq!(reconnect_delay(&ChatModelError::NotSent, true, 0), None);
    assert_eq!(
        reconnect_delay(&ChatModelError::NotSent, false, 0),
        Some(Duration::from_secs(1))
    );
    for retries in [6, 15, 400, u32::MAX] {
        assert_eq!(
            reconnect_delay(&ChatModelError::NotSent, false, retries),
            Some(Duration::from_secs(10))
        );
    }
}

#[test]
fn pinned_worker_recovers_only_an_unsent_connection() {
    let (socket, endpoint) = paused_listener();
    let providers = Arc::new(ProviderStore::open_in_memory().unwrap());
    let provider = providers
        .create(
            "fixture",
            ProviderKind::Local,
            "model",
            Some(&endpoint),
            crate::provider_config::AuthSource::None,
        )
        .unwrap();
    let gate = Arc::new(ConcurrencyGate::open_in_memory().unwrap());
    let permit = gate.try_acquire_owned(&provider.id).unwrap();
    let id = provider.id.clone();
    let mut adapter = ProviderAdapter::new(provider, None, vec![], None)
        .with_fixed_target(
            permit,
            providers,
            gate.clone(),
            Arc::new(crate::provider_queue::ProviderQueue::open_in_memory().unwrap()),
            true,
        )
        .with_send_validation(|| Ok(()));
    let state = crate::fixture::DisposableRepo::new("worker-recovery");
    state.write(
        "worker-connection-recovery.json",
        &json!({"project":id}).to_string(),
    );
    adapter = adapter.with_worker_recovery(&state.root, "other");
    assert!(!adapter.connection_recovery);
    adapter = adapter.with_worker_recovery(&state.root, "project");
    assert!(adapter.connection_recovery);
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| adapter.infer(&[ModelMessage::User("hello".into())]));
        let deadline = Instant::now() + TEST_WAIT;
        while gate.status(&id).unwrap().in_flight != 0 && !worker.is_finished() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        let server = start_listener(socket);
        let req = server.recv_timeout(TEST_WAIT).unwrap().expect("reconnect");
        req.respond(tiny_http::Response::from_string(
            r#"{"choices":[{"message":{"content":"ok"},"finish_reason":"stop"}]}"#,
        ))
        .unwrap();
        assert!(matches!(worker.join().unwrap(),Ok(ModelResponse::Text(text)) if text=="ok"));
        assert!(server.try_recv().unwrap().is_none());
    });
}

#[test]
fn provider_recovery_stops_first_request_if_provider_was_disabled_after_admission() {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", server.server_addr());
    let providers = Arc::new(ProviderStore::open_in_memory().unwrap());
    let mut provider = providers
        .create(
            "fixture",
            ProviderKind::Local,
            "model",
            Some(&endpoint),
            crate::provider_config::AuthSource::None,
        )
        .unwrap();
    let gate = Arc::new(ConcurrencyGate::open_in_memory().unwrap());
    let permit = gate.try_acquire_owned(&provider.id).unwrap();
    let adapter = ProviderAdapter::new(provider.clone(), None, vec![], None).with_fixed_target(
        permit,
        providers.clone(),
        gate.clone(),
        Arc::new(crate::provider_queue::ProviderQueue::open_in_memory().unwrap()),
        true,
    );
    provider.enabled = false;
    providers.upsert(&provider).unwrap();

    let (result, received) = std::thread::scope(|scope| {
        let request = scope.spawn(|| adapter.infer(&[ModelMessage::User("hello".into())]));
        let received = server
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .map(|mut req| {
                std::io::copy(req.as_reader(), &mut std::io::sink()).unwrap();
                req.respond(tiny_http::Response::from_string(
                    r#"{"choices":[{"message":{"content":"sent"}}]}"#,
                ))
                .unwrap();
            })
            .is_some();
        (request.join().unwrap(), received)
    });
    assert!(
        !received,
        "sent a request after the admitted provider was disabled"
    );
    assert!(
        matches!(result, Err(AgentError::Tool(error)) if error.contains("changed or was disabled"))
    );
    assert_eq!(gate.status(&provider.id).unwrap().in_flight, 0);
}

#[test]
fn provider_recovery_oauth_refresh_keeps_the_admitted_sign_in_between_tool_turns() {
    for fixed in [false, true] {
        for same_sign_in in [true, false] {
            same_oauth_sign_in_fixture(fixed, same_sign_in);
        }
    }
}

fn same_oauth_sign_in_fixture(fixed: bool, same_sign_in: bool) {
    use crate::provider_config::AuthSource;
    use tiny_http::Response;
    let c = crate::controller::Controller::open_fixture(
        &crate::controller::Controller::scratch("provider-recovery-oauth"),
        1,
    )
    .unwrap();
    let providers = &c.providers;
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", server.server_addr());
    crate::provider_oauth::use_mock(providers, &endpoint);
    let auth = AuthSource::OAuth {
        preset: "qwen_code".into(),
        context: None,
    };
    let provider = providers
        .create(
            "fixture",
            ProviderKind::Hosted,
            "model",
            Some(&endpoint),
            auth.clone(),
        )
        .unwrap();
    let initial = crate::provider_oauth::Tokens {
        access: "first-access".into(),
        refresh: Some("first-refresh".into()),
        expires_at: None,
    };
    providers
        .install_oauth_tokens(&provider, &endpoint, auth.clone(), &initial)
        .unwrap();
    let permit = c.gate.try_acquire_owned(&provider.id).unwrap();
    let credential = providers.admit_model_credential(&provider, !fixed).unwrap();
    let adapter = ProviderAdapter::new_admitted(provider.clone(), credential, vec![], None);
    let adapter = if fixed {
        adapter.with_fixed_target(
            permit,
            providers.clone(),
            c.gate.clone(),
            c.queue.clone(),
            true,
        )
    } else {
        adapter.with_failover(
            permit,
            Failover {
                providers: providers.clone(),
                gate: c.gate.clone(),
                queue: c.queue.clone(),
                local_only: false,
            },
            Vec::new(),
        )
    };
    std::thread::scope(|scope| {
        let first = scope.spawn(|| adapter.infer(&[ModelMessage::User("hello".into())]));
        let mut request = server.recv_timeout(TEST_WAIT).unwrap().unwrap();
        std::io::copy(request.as_reader(), &mut std::io::sink()).unwrap();
        assert_eq!(request.url(), "/chat/completions");
        assert!(request
            .headers()
            .iter()
            .any(|h| h.field.equiv("Authorization") && h.value.as_str() == "Bearer first-access"));
        request.respond(Response::from_string(
            r#"{"choices":[{"message":{"tool_calls":[{"id":"call","type":"function","function":{"name":"glob","arguments":"{}"}}]}}]}"#,
        )).unwrap();
        assert!(matches!(
            first.join().unwrap(),
            Ok(ModelResponse::ToolCalls(_))
        ));

        if same_sign_in {
            providers.expire_oauth_fixture_token(&provider.id);
        } else {
            providers.clear_oauth_tokens(&provider.id).unwrap();
            // Even an identical access token must not re-admit a new sign-in.
            providers
                .install_oauth_tokens(&provider, &endpoint, auth, &initial)
                .unwrap();
        }
        let second = scope.spawn(|| {
            let result = adapter.infer(&[ModelMessage::ToolResult {
                id: "call".into(),
                output: "result".into(),
            }]);
            server.unblock();
            result
        });
        let mut paths = Vec::new();
        while let Some(mut request) = server.recv_timeout(TEST_WAIT).unwrap() {
            let mut body = String::new();
            request.as_reader().read_to_string(&mut body).unwrap();
            paths.push(request.url().to_string());
            let reply = if request.url() == "/api/oauth/token" {
                assert!(body.contains("refresh_token=first-refresh"));
                r#"{"access_token":"renewed-access","refresh_token":"rotated-refresh","expires_in":3600}"#
            } else {
                if same_sign_in {
                    assert!(request
                        .headers()
                        .iter()
                        .any(|h| h.field.equiv("Authorization")
                            && h.value.as_str() == "Bearer renewed-access"));
                }
                r#"{"choices":[{"message":{"content":"done"}}]}"#
            };
            request.respond(Response::from_string(reply)).unwrap();
            if paths.last().is_some_and(|path| path == "/chat/completions") {
                break;
            }
        }
        let result = second.join().unwrap();
        if same_sign_in {
            assert_eq!(paths, ["/api/oauth/token", "/chat/completions"]);
            assert!(matches!(result, Ok(ModelResponse::Text(text)) if text == "done"));
        } else {
            assert!(paths.is_empty(), "{paths:?}");
            assert!(
                matches!(result, Err(AgentError::Tool(message)) if message.contains("credential changed"))
            );
        }
    });
}

fn recovery_policy_fixture(
    max_retries: Option<u32>,
    retry_base_delay_ms: Option<u64>,
) -> ProviderConfig {
    let mut provider = ProviderStore::open_in_memory()
        .unwrap()
        .create(
            "fixture",
            ProviderKind::Local,
            "model",
            None,
            crate::provider_config::AuthSource::None,
        )
        .unwrap();
    provider.max_retries = max_retries;
    provider.retry_base_delay_ms = retry_base_delay_ms;
    provider
}

#[test]
fn provider_recovery_honors_retry_after_or_skips_retry() {
    let policy = RetryPolicy::of(&recovery_policy_fixture(Some(4), Some(500)));
    for (seconds, expected) in [(39, Some(39)), (60, Some(60)), (121, None)] {
        let error = ChatModelError::Transient {
            message: "fixture throttle".into(),
            retry_after: Some(Duration::from_secs(seconds)),
            rejected_before_inference: true,
        };
        assert_eq!(
            transient_delay(&error, 0, policy),
            expected.map(Duration::from_secs)
        );
    }
    // The saved base delay and retry count decide when a connector
    // failure is re-sent: one attempt per step, doubling, then stop.
    let policy = RetryPolicy::of(&recovery_policy_fixture(Some(2), Some(7)));
    assert_eq!(
        transient_delay(&ChatModelError::NotSent, 0, policy),
        Some(Duration::from_millis(7))
    );
    assert_eq!(
        transient_delay(&ChatModelError::NotSent, 1, policy),
        Some(Duration::from_millis(14))
    );
    assert_eq!(transient_delay(&ChatModelError::NotSent, 2, policy), None);
    // An unknown outcome is never re-sent, whatever the budget.
    let budget = RetryPolicy::of(&recovery_policy_fixture(Some(4), Some(500)));
    assert!(transient_delay(&ChatModelError::Unknown, 0, budget).is_none());
    assert!(transient_delay(
        &ChatModelError::GatewayRetryAfter {
            retry_after: Duration::from_secs(1)
        },
        0,
        budget
    )
    .is_none());
}

#[test]
fn stop_interrupts_retry_backoff() {
    let sessions = crate::sessions::SessionRegistry::open_in_memory().unwrap();
    let session = sessions.create("test", "project", "Retry").unwrap();
    let token = crate::subagents::Cancellation::new(&sessions, &session.id);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(100));
            sessions.stop(&session.id, None).unwrap();
        });
        let start = Instant::now();
        assert_eq!(
            wait_for_retry(Duration::from_secs(30), Some(&token)),
            Err(AgentError::Tool("session stopped".into()))
        );
        assert!(start.elapsed() < Duration::from_secs(20));
    });
}

#[test]
fn model_only_turn_retries_a_refused_connection_before_its_only_request() {
    // Reserve this port without listening. The first connect must fail
    // until the fixture starts listening on the same socket.
    let (socket, endpoint) = paused_listener();
    let mut provider = ProviderStore::open_in_memory()
        .unwrap()
        .create(
            "fixture",
            ProviderKind::Local,
            "model",
            Some(&endpoint),
            crate::provider_config::AuthSource::None,
        )
        .unwrap();
    // One configured retry: the durable path only re-sends a refused
    // connection under the provider's saved policy. The base delay must
    // outlast the fixture's 200 ms listener start.
    provider.max_retries = Some(1);
    provider.retry_base_delay_ms = Some(300);
    let turn = ModelOnlyTurn::new(true, &provider, None).unwrap();
    let gate = Arc::new(ConcurrencyGate::open_in_memory().unwrap());
    let permit = gate.try_acquire_owned(&provider.id).unwrap();
    std::thread::scope(|scope| {
        let listener = scope.spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            let server = start_listener(socket);
            let request = server.recv_timeout(TEST_WAIT).unwrap().unwrap();
            let reply = r#"{"choices":[{"message":{"content":"ready"},"finish_reason":"stop"}]}"#;
            request
                .respond(tiny_http::Response::from_string(reply))
                .unwrap();
            assert!(server.try_recv().unwrap().is_none());
        });
        let reply = turn
            .run(
                &provider,
                None,
                "system",
                "data".into(),
                &gate,
                &crate::provider_queue::ProviderQueue::open_in_memory().unwrap(),
                permit,
                |_| true,
                || Ok(()),
                || Ok(()),
            )
            .unwrap();
        assert_eq!(reply.text.as_deref(), Some("ready"));
        listener.join().unwrap();
    });
}

/// The saved retry policy decides how many requests one turn sends: zero
/// retries is exactly one request, N retries are one attempt plus N
/// re-sends, and an unknown-outcome failure is never re-sent at any count.
#[test]
fn adapter_retry_requests_follow_the_saved_provider_policy() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    for (status, max_retries, expected) in [
        (429u16, Some(0u32), 1usize),
        // An unset policy is the promise the settings UI makes for an
        // empty field: exactly one attempt, never a silent retry.
        (429, None, 1),
        (429, Some(2), 3),
        // 502 is an unknown outcome: the request may have run.
        (502, Some(2), 1),
    ] {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", server.server_addr());
        let providers = Arc::new(ProviderStore::open_in_memory().unwrap());
        let mut provider = providers
            .create(
                "fixture",
                ProviderKind::Local,
                "model",
                Some(&endpoint),
                crate::provider_config::AuthSource::None,
            )
            .unwrap();
        provider.max_retries = max_retries;
        provider.retry_base_delay_ms = Some(5);
        let gate = Arc::new(ConcurrencyGate::open_in_memory().unwrap());
        let permit = gate.try_acquire_owned(&provider.id).unwrap();
        let adapter = ProviderAdapter::new(provider.clone(), None, vec![], None)
            .with_fixed_target(
                permit,
                providers.clone(),
                gate.clone(),
                Arc::new(crate::provider_queue::ProviderQueue::open_in_memory().unwrap()),
                true,
            )
            .with_send_validation(|| Ok(()));
        let served = Arc::new(AtomicUsize::new(0));
        let counter = served.clone();
        std::thread::spawn(move || {
            while let Ok(Some(mut request)) = server.recv_timeout(TEST_WAIT) {
                counter.fetch_add(1, Ordering::SeqCst);
                let mut body = String::new();
                let _ = request.as_reader().read_to_string(&mut body);
                let mut response =
                    tiny_http::Response::from_string(r#"{"error":{"message":"slow down"}}"#)
                        .with_status_code(tiny_http::StatusCode(status));
                if status == 429 {
                    response = response
                        .with_header(tiny_http::Header::from_bytes("retry-after", "0").unwrap());
                }
                let _ = request.respond(response);
            }
        });
        let result = adapter.infer(&[ModelMessage::User("hello".into())]);
        assert!(
            result.is_err(),
            "a permanently failing endpoint must fail: {result:?}"
        );
        assert_eq!(
            served.load(Ordering::SeqCst),
            expected,
            "status {status}, max_retries {max_retries:?}"
        );
    }
}

/// A cancelled backoff ends the turn during the wait: the requested
/// Retry-After still decides the delay, but a stop releases promptly and
/// the request is never re-sent.
#[test]
fn provider_retry_backoff_stops_on_cancellation_without_resending() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", server.server_addr());
    let mut provider = recovery_policy_fixture(Some(1), Some(5));
    provider.endpoint = Some(endpoint);
    let served = Arc::new(AtomicUsize::new(0));
    let counter = served.clone();
    std::thread::spawn(move || {
        while let Ok(Some(mut request)) = server.recv_timeout(TEST_WAIT) {
            counter.fetch_add(1, Ordering::SeqCst);
            let mut body = String::new();
            let _ = request.as_reader().read_to_string(&mut body);
            let _ = request.respond(
                tiny_http::Response::from_string(r#"{"error":{"message":"slow down"}}"#)
                    .with_status_code(tiny_http::StatusCode(429))
                    .with_header(tiny_http::Header::from_bytes("retry-after", "60").unwrap()),
            );
        }
    });
    let sessions = crate::sessions::SessionRegistry::open_in_memory().unwrap();
    let session = sessions.create("test", "project", "Retry").unwrap();
    let token = crate::subagents::Cancellation::new(&sessions, &session.id);
    let io = RequestIo::build(
        Some(&token),
        RequestIo::provider_client_for(Some(&provider)),
        None,
    )
    .unwrap();
    let start = Instant::now();
    let result = std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(150));
            sessions.stop(&session.id, None).unwrap();
        });
        converse_with_provider_retry(
            &io,
            &provider,
            None,
            &[ModelMessage::User("hello".into())],
            &[],
            &mut |_| {},
        )
    });
    assert!(
        start.elapsed() < Duration::from_secs(20),
        "cancellation must interrupt the Retry-After wait, not sleep through it"
    );
    assert!(
        matches!(result, Err(ChatModelError::Http(_))),
        "a cancelled backoff must end the turn with the cancellation"
    );
    assert_eq!(
        served.load(Ordering::SeqCst),
        1,
        "a cancelled backoff must not re-send"
    );
}

/// The same guarantee for the durable model-only path: a stop during the
/// connector backoff ends the turn without a second connect attempt.
#[test]
fn model_only_turn_backoff_stops_on_cancellation_without_resending() {
    // Reserve this port without listening: every connect attempt is
    // refused, so the only retry is the NotSent backoff.
    let (_socket, endpoint) = paused_listener();
    let mut provider = ProviderStore::open_in_memory()
        .unwrap()
        .create(
            "fixture",
            ProviderKind::Local,
            "model",
            Some(&endpoint),
            crate::provider_config::AuthSource::None,
        )
        .unwrap();
    provider.max_retries = Some(1);
    provider.retry_base_delay_ms = Some(60_000);
    let sessions = crate::sessions::SessionRegistry::open_in_memory().unwrap();
    let session = sessions.create("test", "project", "Model only").unwrap();
    let token = crate::subagents::Cancellation::new(&sessions, &session.id);
    let turn = ModelOnlyTurn::new(true, &provider, Some(&token)).unwrap();
    let gate = Arc::new(ConcurrencyGate::open_in_memory().unwrap());
    let permit = gate.try_acquire_owned(&provider.id).unwrap();
    let start = Instant::now();
    let result = std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(150));
            sessions.stop(&session.id, None).unwrap();
        });
        turn.run(
            &provider,
            None,
            "system",
            "data".into(),
            &gate,
            &crate::provider_queue::ProviderQueue::open_in_memory().unwrap(),
            permit,
            |_| true,
            || Ok(()),
            || Ok(()),
        )
    });
    assert!(
        start.elapsed() < Duration::from_secs(20),
        "cancellation must interrupt the connector backoff, not sleep through it"
    );
    assert!(
        matches!(result, Err(ModelOnlyRequestError::RetryDenied)),
        "a cancelled backoff must end the turn without re-sending"
    );
}

/// Provider output blocks a replay even when the stream then fails: the
/// partial turn stands and the error is returned.
#[test]
fn provider_retry_never_resends_after_provider_output() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", server.server_addr());
    let mut provider = recovery_policy_fixture(Some(2), Some(5));
    provider.endpoint = Some(endpoint);
    let served = Arc::new(AtomicUsize::new(0));
    let counter = served.clone();
    std::thread::spawn(move || {
        while let Ok(Some(mut request)) = server.recv_timeout(TEST_WAIT) {
            counter.fetch_add(1, Ordering::SeqCst);
            let mut body = String::new();
            let _ = request.as_reader().read_to_string(&mut body);
            // One content delta, then the body ends without [DONE]: a
            // partial stream that must never be replayed.
            let _ = request.respond(
                tiny_http::Response::from_string(
                    "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n",
                )
                .with_header(
                    tiny_http::Header::from_bytes("Content-Type", "text/event-stream").unwrap(),
                ),
            );
        }
    });
    let io = RequestIo::build(None, RequestIo::provider_client_for(Some(&provider)), None).unwrap();
    let result = converse_with_provider_retry(
        &io,
        &provider,
        None,
        &[ModelMessage::User("hello".into())],
        &[],
        &mut |_| {},
    );
    assert!(
        matches!(result, Err(ChatModelError::StreamIncomplete)),
        "a stream that ended after its first delta must fail: {result:?}"
    );
    assert_eq!(
        served.load(Ordering::SeqCst),
        1,
        "provider output blocks any replay"
    );
}

#[test]
fn streamed_context_length_exceeded_triggers_compaction_instead_of_stream_incomplete() {
    use crate::agent::{AgentLoop, InferenceRouter, ProjectPolicy};
    use crate::provider_config::{AuthSource, ProviderProtocol};
    use crate::tools::{ToolContext, ToolRegistry, ToolServices};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let sse = |body: &str| {
        tiny_http::Response::from_string(body.to_string()).with_header(
            tiny_http::Header::from_bytes("Content-Type", "text/event-stream").unwrap(),
        )
    };

    // 1. Direct check across OpenAI chat SSE, Anthropic SSE, and Responses SSE.
    for (label, protocol, is_codex, payload) in [
        (
            "openai-chat",
            ProviderProtocol::OpenAI,
            false,
            "event: error\ndata: {\"error\":{\"code\":\"context_length_exceeded\",\"message\":\"maximum context length exceeded\"}}\n\n",
        ),
        (
            "anthropic",
            ProviderProtocol::Anthropic,
            false,
            "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"invalid_request_error\",\"message\":\"prompt is too long: 210000 tokens > 200000 maximum\"}}\n\n",
        ),
        (
            "responses",
            ProviderProtocol::OpenAI,
            true,
            "event: response.failed\ndata: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"context_length_exceeded\",\"message\":\"Your input exceeds the context window\"}}}\n\n",
        ),
    ] {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", server.server_addr());
        let mut provider = ProviderStore::open_in_memory()
            .unwrap()
            .create_with_protocol(
                "fixture",
                ProviderKind::Local,
                "model",
                Some(&endpoint),
                if is_codex {
                    AuthSource::OAuth {
                        preset: "codex".into(),
                        context: None,
                    }
                } else {
                    AuthSource::None
                },
                protocol,
            )
            .unwrap();
        provider.max_retries = Some(0);
        let body = payload.to_string();
        std::thread::spawn(move || {
            if let Ok(Some(mut req)) = server.recv_timeout(TEST_WAIT) {
                let mut sink = String::new();
                let _ = req.as_reader().read_to_string(&mut sink);
                let _ = req.respond(sse(&body));
            }
        });
        let io =
            RequestIo::build(None, RequestIo::provider_client_for(Some(&provider)), None).unwrap();
        let result = converse_with_provider_retry(
            &io,
            &provider,
            None,
            &[ModelMessage::User("hello".into())],
            &[],
            &mut |_| {},
        );
        assert!(
            matches!(&result, Err(ChatModelError::Http(msg)) if msg.contains("context_length_exceeded")),
            "{label}: expected ChatModelError::Http(context_length_exceeded), got {result:?}"
        );
    }

    // 2. End-to-end AgentLoop compaction recovery on streamed Anthropic overflow.
    let repo = crate::fixture::DisposableRepo::new("stream-overflow-compact");
    repo.write(
        "big.txt",
        &"line of fixture text for compaction\n".repeat(400),
    );
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", server.server_addr());
    let provider = ProviderStore::open_in_memory()
        .unwrap()
        .create_with_protocol(
            "fixture",
            ProviderKind::Hosted,
            "claude-test",
            Some(&endpoint),
            AuthSource::None,
            ProviderProtocol::Anthropic,
        )
        .unwrap();
    let bodies: Arc<Mutex<Vec<String>>> = Default::default();
    let sink = bodies.clone();
    let step = Arc::new(AtomicUsize::new(0));
    let step_bg = step.clone();
    let worker = std::thread::spawn(move || {
        while let Ok(Some(mut req)) = server.recv_timeout(TEST_WAIT) {
            let mut body = String::new();
            let _ = req.as_reader().read_to_string(&mut body);
            sink.lock().unwrap().push(body);
            let n = step_bg.fetch_add(1, Ordering::SeqCst);
            let reply = match n {
                0 => concat!(
                    "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":50,\"output_tokens\":0}}}\n\n",
                    "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"c1\",\"name\":\"read\",\"input\":{}}}\n\n",
                    "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\":\\\"big.txt\\\"}\"}}\n\n",
                    "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":10}}\n\n",
                    "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
                ),
                1 => "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"invalid_request_error\",\"message\":\"prompt is too long\"}}\n\n",
                _ => concat!(
                    "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":30,\"output_tokens\":0}}}\n\n",
                    "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"recovered\"}}\n\n",
                    "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":5}}\n\n",
                    "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
                ),
            };
            let _ = req.respond(sse(reply));
            if n >= 2 {
                break;
            }
        }
    });
    let adapter = ProviderAdapter::new(provider, None, vec![], None);
    let ctx = ToolContext {
        root: repo.root.clone(),
        workspace: Arc::new(crate::workspace::Workspace::new(repo.root.clone())),
        card_id: "card-stream-overflow".into(),
        owner: "worker".into(),
        services: ToolServices::default(),
        board: None,
        journal: None,
    };
    let steps = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(adapter)]),
        ToolRegistry::builtins(),
    )
    .run("read big.txt", ProjectPolicy::hosted(), &ctx)
    .expect("streamed context_length_exceeded should compact and retry");
    worker.join().unwrap();
    let seen = bodies.lock().unwrap();
    assert_eq!(
        seen.len(),
        3,
        "expected tool call, overflow, compacted retry"
    );
    assert!(
        seen[2].len() < seen[1].len(),
        "retry request should be compacted: {} vs {}",
        seen[2].len(),
        seen[1].len()
    );
    assert!(!steps.is_empty());
}

#[test]
fn anthropic_model_context_window_exceeded_compacts_instead_of_doubling_max_tokens() {
    use crate::agent::{AgentLoop, InferenceRouter, ProjectPolicy};
    use crate::provider_config::{AuthSource, ProviderProtocol};
    use crate::tools::{ToolContext, ToolRegistry, ToolServices};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let run_case = |replies: Vec<Value>| {
        let repo = crate::fixture::DisposableRepo::new("anthropic-stop-codes");
        repo.write(
            "big.txt",
            &"line of fixture text for compaction\n".repeat(400),
        );
        let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
        let endpoint = format!("http://{}", server.server_addr());
        let provider = ProviderStore::open_in_memory()
            .unwrap()
            .create_with_protocol(
                "fixture",
                ProviderKind::Hosted,
                "claude-test",
                Some(&endpoint),
                AuthSource::None,
                ProviderProtocol::Anthropic,
            )
            .unwrap();
        let seen: Arc<Mutex<Vec<Value>>> = Default::default();
        let sink = seen.clone();
        let count = Arc::new(AtomicUsize::new(0));
        let srv = server.clone();
        let worker = std::thread::spawn(move || {
            for reply in replies {
                let Ok(Some(mut req)) = srv.recv_timeout(TEST_WAIT) else {
                    break;
                };
                let mut body = String::new();
                let _ = req.as_reader().read_to_string(&mut body);
                sink.lock()
                    .unwrap()
                    .push(serde_json::from_str(&body).unwrap());
                count.fetch_add(1, Ordering::SeqCst);
                let _ = req.respond(tiny_http::Response::from_string(reply.to_string()));
            }
        });
        let adapter = ProviderAdapter::new(provider, None, vec![], None);
        let ctx = ToolContext {
            root: repo.root.clone(),
            workspace: Arc::new(crate::workspace::Workspace::new(repo.root.clone())),
            card_id: "card-anthropic-stop".into(),
            owner: "worker".into(),
            services: ToolServices::default(),
            board: None,
            journal: None,
        };
        let result = AgentLoop::new(
            InferenceRouter::new(vec![Box::new(adapter)]),
            ToolRegistry::builtins(),
        )
        .run("read big.txt", ProjectPolicy::hosted(), &ctx);
        server.unblock();
        worker.join().unwrap();
        let sent = seen.lock().unwrap().clone();
        (result, sent)
    };

    let read_big = json!({
        "content": [{"type":"tool_use","id":"c1","name":"read","input":{"path":"big.txt"}}],
        "stop_reason": "tool_use",
        "usage": {"input_tokens": 50, "output_tokens": 10}
    });
    let ctx_exceeded = json!({
        "content": [
            {"type":"text","text":"partial answer"},
            {"type":"tool_use","id":"bad","name":"read","input":{"path":"missing.txt"}}
        ],
        "stop_reason": "model_context_window_exceeded",
        "usage": {"input_tokens": 1000, "output_tokens": 20}
    });
    let done = json!({
        "content": [{"type":"text","text":"recovered"}],
        "stop_reason": "end_turn",
        "usage": {"input_tokens": 200, "output_tokens": 5}
    });

    // Case 1: single model_context_window_exceeded compacts and keeps max_tokens unchanged.
    let (result, sent) = run_case(vec![read_big.clone(), ctx_exceeded.clone(), done]);
    assert!(result.is_ok(), "expected compaction recovery: {result:?}");
    assert_eq!(sent.len(), 3, "partial tool_use must not run: {sent:?}");
    assert_eq!(
        sent[2]["max_tokens"], sent[1]["max_tokens"],
        "model_context_window_exceeded must not double max_tokens"
    );
    assert!(
        sent[2]["messages"].to_string().len() < sent[1]["messages"].to_string().len(),
        "expected compacted prompt on retry"
    );

    // Case 2: repeated model_context_window_exceeded stops cleanly without doubling max_tokens.
    let (result, sent) = run_case(vec![read_big, ctx_exceeded.clone(), ctx_exceeded]);
    assert!(result.is_err(), "repeated context overflow must fail");
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[2]["max_tokens"], sent[1]["max_tokens"]);

    // Case 3: server_timeout must not double max_tokens or blame output length.
    let timeout_reply = json!({
        "content": [
            {"type":"text","text":"partial before timeout"},
            {"type":"tool_use","id":"bad","name":"read","input":{"path":"missing.txt"}}
        ],
        "stop_reason": "server_timeout",
        "usage": {"input_tokens": 50, "output_tokens": 20}
    });
    let (result, sent) = run_case(vec![timeout_reply]);
    assert_eq!(
        sent.len(),
        1,
        "server_timeout must not retry with doubled max_tokens"
    );
    let err = format!("{result:?}").to_ascii_lowercase();
    assert!(
        err.contains("server") && err.contains("tim"),
        "expected server timeout error, got {result:?}"
    );
    assert!(
        !err.contains("output limit") && !err.contains("output token limit"),
        "server_timeout must not blame output length: {result:?}"
    );
}

#[test]
fn http_429_sets_rejected_before_inference_true_and_allows_failover() {
    use crate::provider_config::AuthSource;

    let status_error_for = |status: u16, headers: &[(&str, &str)]| {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", server.server_addr());
        let headers: Vec<(String, String)> = headers
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        std::thread::spawn(move || {
            if let Ok(Some(req)) = server.recv_timeout(TEST_WAIT) {
                let mut response =
                    tiny_http::Response::from_string(r#"{"error":{"message":"slow down"}}"#)
                        .with_status_code(tiny_http::StatusCode(status));
                for (k, v) in headers {
                    response = response.with_header(tiny_http::Header::from_bytes(k, v).unwrap());
                }
                let _ = req.respond(response);
            }
        });
        let io = RequestIo::build(None, RequestIo::provider_client_for(None), None).unwrap();
        let response = io
            .run(|| io.client.post(endpoint).send())
            .expect("HTTP response");
        request_status_error(&io, response, None)
    };

    // 1. Plain 429 Transient sets rejected_before_inference: true.
    let err = status_error_for(429, &[]);
    assert!(
        matches!(
            err,
            ChatModelError::Transient {
                rejected_before_inference: true,
                ..
            }
        ),
        "expected 429 Transient with rejected_before_inference=true, got {err:?}"
    );
    assert!(err.rejected_before_inference());

    // 2. 429 with x-should-retry: false returns RetryRefused with rejected_before_inference: true.
    let err = status_error_for(429, &[("x-should-retry", "false")]);
    assert!(
        matches!(
            err,
            ChatModelError::RetryRefused {
                status: 429,
                rejected_before_inference: true
            }
        ),
        "expected RetryRefused(429, true), got {err:?}"
    );
    assert!(err.rejected_before_inference());

    // 3. Cancellation observing HTTP 429 does not record phantom prompt tokens.
    {
        struct CancelOnRead {
            sessions: Arc<crate::sessions::SessionRegistry>,
            session_id: String,
            body: Cursor<Vec<u8>>,
            cancelled: Arc<std::sync::atomic::AtomicBool>,
        }
        impl Read for CancelOnRead {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if !self
                    .cancelled
                    .swap(true, std::sync::atomic::Ordering::SeqCst)
                {
                    let _ = self.sessions.stop(&self.session_id, None);
                }
                self.body.read(buf)
            }
        }
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", server.server_addr());
        let sessions = Arc::new(crate::sessions::SessionRegistry::open_in_memory().unwrap());
        let session = sessions.create("test", "project", "429-cancel").unwrap();
        let token = crate::subagents::Cancellation::new(&sessions, &session.id);
        let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let provider = ProviderStore::open_in_memory()
            .unwrap()
            .create(
                "fixture",
                ProviderKind::Local,
                "m",
                Some(&endpoint),
                AuthSource::None,
            )
            .unwrap();
        let adapter = ProviderAdapter::new(provider, None, vec![], None).with_cancellation(token);
        let record = adapter.record();
        let res = std::thread::scope(|scope| {
            let stop_sessions = sessions.clone();
            let stop_id = session.id.clone();
            let stop_flag = cancelled.clone();
            scope.spawn(move || {
                if let Ok(Some(mut req)) = server.recv_timeout(TEST_WAIT) {
                    let mut sink = String::new();
                    let _ = req.as_reader().read_to_string(&mut sink);
                    let body = br#"{"error":{"message":"slow down"}}"#.to_vec();
                    let len = body.len();
                    let reader = CancelOnRead {
                        sessions: stop_sessions,
                        session_id: stop_id,
                        body: Cursor::new(body),
                        cancelled: stop_flag,
                    };
                    let headers = vec![
                        tiny_http::Header::from_bytes("x-should-retry", "false").unwrap(),
                        tiny_http::Header::from_bytes("Content-Type", "application/json").unwrap(),
                    ];
                    let _ = req.respond(tiny_http::Response::new(
                        tiny_http::StatusCode(429),
                        headers,
                        reader,
                        Some(len),
                        None,
                    ));
                }
            });
            adapter.infer(&[ModelMessage::User("long prompt ".repeat(100))])
        });
        assert!(res.is_err());
        assert!(cancelled.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(adapter.model_usage().unwrap()[0].sample.input_tokens, 0);
        let rec = record.lock().unwrap();
        assert_eq!(
            rec.sample.input_tokens, 0,
            "cancelled 429 must not bill phantom prompt tokens: {:?}",
            rec.sample
        );
    }

    // 4. Failover triggers on RetryRefused(429, true) but NOT on RetryRefused(503, false).
    for (status, should_failover) in [(429u16, true), (503u16, false)] {
        let primary_srv = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let primary_url = format!("http://{}", primary_srv.server_addr());
        let fallback_srv = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let fallback_url = format!("http://{}", fallback_srv.server_addr());
        std::thread::spawn(move || {
            if let Ok(Some(mut req)) = primary_srv.recv_timeout(TEST_WAIT) {
                let mut sink = String::new();
                let _ = req.as_reader().read_to_string(&mut sink);
                let _ = req.respond(
                    tiny_http::Response::from_string(r#"{"error":{"message":"refused retry"}}"#)
                        .with_status_code(tiny_http::StatusCode(status))
                        .with_header(
                            tiny_http::Header::from_bytes("x-should-retry", "false").unwrap(),
                        ),
                );
            }
        });
        let fallback_wait = if should_failover {
            TEST_WAIT
        } else {
            Duration::from_secs(2)
        };
        std::thread::spawn(move || {
            if let Ok(Some(mut req)) = fallback_srv.recv_timeout(fallback_wait) {
                let mut sink = String::new();
                let _ = req.as_reader().read_to_string(&mut sink);
                let _ = req.respond(tiny_http::Response::from_string(
                    r#"{"choices":[{"message":{"content":"from fallback"},"finish_reason":"stop"}]}"#,
                ));
            }
        });
        let providers = Arc::new(ProviderStore::open_in_memory().unwrap());
        let primary = providers
            .create(
                "p1",
                ProviderKind::Hosted,
                "m1",
                Some(&primary_url),
                AuthSource::None,
            )
            .unwrap();
        let fallback = providers
            .create(
                "p2",
                ProviderKind::Hosted,
                "m2",
                Some(&fallback_url),
                AuthSource::None,
            )
            .unwrap();
        let gate = Arc::new(ConcurrencyGate::open_in_memory().unwrap());
        let queue = Arc::new(crate::provider_queue::ProviderQueue::open_in_memory().unwrap());
        let permit = gate.try_acquire_owned(&primary.id).unwrap();
        let adapter = ProviderAdapter::new(primary, None, vec![], None).with_failover(
            permit,
            Failover {
                providers,
                gate,
                queue,
                local_only: false,
            },
            vec![ModelTarget {
                provider_id: fallback.id,
                model: "m2".into(),
            }],
        );
        let result = adapter.infer(&[ModelMessage::User("hi".into())]);
        if should_failover {
            assert!(
                matches!(result, Ok(ModelResponse::ModelSwitched { .. })),
                "expected failover on RetryRefused({status}, true), got {result:?}"
            );
            let second = adapter.infer(&[ModelMessage::User("hi".into())]);
            assert!(
                matches!(second, Ok(ModelResponse::Text(ref t)) if t == "from fallback"),
                "{second:?}"
            );
        } else {
            assert!(
                result.is_err(),
                "must not fail over on RetryRefused({status}, false): {result:?}"
            );
        }
    }
}
