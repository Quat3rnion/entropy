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
