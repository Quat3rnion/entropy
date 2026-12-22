//! Streaming chat: provider deltas reach the caller as they arrive, reasoning
//! is separated from the answer (reasoning_content fields, Anthropic thinking
//! blocks and inline <think> tags), and the final response carries both.

use harness::chat_model::{self, ChatEvent, ChatMessage};
use harness::controller::Controller;
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
use serde_json::{json, Value};
use std::io::Read;
use std::sync::Arc;
use tiny_http::{Header, Response, Server};

/// Serve one streamed completion body verbatim as text/event-stream.
fn serve_stream(body: &'static str) -> String {
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    std::thread::spawn(move || {
        if let Ok(mut request) = server.recv() {
            let mut sink = String::new();
            let _ = request.as_reader().read_to_string(&mut sink);
            let response = Response::from_string(body).with_header(
                Header::from_bytes(&b"Content-Type"[..], &b"text/event-stream"[..]).unwrap(),
            );
            let _ = request.respond(response);
        }
    });
    base
}

const OPENAI_STREAM: &str = concat!(
    "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"Think \"}}]}\n\n",
    "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"hard.\"}}]}\n\n",
    "data: {\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n",
    "data: {\"choices\":[{\"delta\":{\"content\":\"lo\"}}]}\n\n",
    "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":9,\"completion_tokens\":4}}\n\n",
    "data: [DONE]\n\n",
);

#[test]
fn plugin_hook_notices_are_curated_and_recorded_before_streaming() {
    use harness::plugin_api::{PluginManifest, PluginScope};
    let root = Controller::scratch("m51-plugin-notices");
    let controller = Arc::new(Controller::open_fixture(&root, 1).unwrap());
    let project = controller.board.create_project("plugin fixture").unwrap();
    let capabilities = vec!["hooks:observe".into(), "hooks:control".into()];
    controller
        .plugins
        .upsert(
            &PluginManifest {
                id: "private-fixture-id".into(),
                name: "Fixture".into(),
                version: "1.0.0".into(),
                description: String::new(),
                capabilities: capabilities.clone(),
                scope: PluginScope::Global,
                settings: vec![],
            },
            r#"function setup(e)
                e.on({event="model_request", handler=function(event)
                    if event.input ~= "silent" then error("private fixture error") end
                end})
                e.before({event="model_request", handler=function(event)
                    if event.input == "block" then
                        return {block=true, reason="private fixture reason"}
                    end
                end})
            end"#,
            &json!({}),
        )
        .unwrap();
    controller
        .plugins
        .enable("private-fixture-id", true, &capabilities)
        .unwrap();
    let api = harness::server::Api::new(Arc::clone(&controller));
    let mut saved = Vec::new();
    for (input, expected_outcome) in [
        ("block", Some("blocked")),
        ("fail", Some("failed")),
        ("silent", None),
    ] {
        let session = controller
            .sessions
            .create("orchestrator", &project.id, "Fixture")
            .unwrap();
        let mut notices = Vec::new();
        let mut done = None;
        api.stream_chat(
            &json!({"project_id": project.id, "session_id": session.id, "input": input})
                .to_string(),
            &mut |frame| {
                if let Some(data) = frame.strip_prefix("event: done\ndata: ") {
                    done = Some(serde_json::from_str::<Value>(data).unwrap());
                }
                let Some(data) = frame.strip_prefix("event: harness_notice\ndata: ") else {
                    return;
                };
                let notice: Value = serde_json::from_str(data).unwrap();
                let row = controller
                    .sessions
                    .transcript(&session.id)
                    .unwrap()
                    .into_iter()
                    .find(|row| row.role == "harness_notice")
                    .expect("notice must be recorded before sending it");
                assert_eq!(serde_json::from_str::<Value>(&row.text).unwrap(), notice);
                notices.push(notice);
            },
        )
        .unwrap();
        if let Some(outcome) = expected_outcome {
            assert_eq!(notices.len(), 1, "{notices:?}");
            let id = notices[0]["id"].as_str().unwrap();
            assert_eq!(uuid::Uuid::parse_str(id).unwrap().get_version_num(), 4);
            assert_eq!(
                notices[0],
                json!({"id": id, "kind": "plugin", "event": "model_request", "outcome": outcome})
            );
            saved.push((session.id, notices.pop().unwrap()));
        } else {
            assert!(notices.is_empty(), "{notices:?}");
        }
        assert_eq!(
            done.unwrap()["error"].as_str() == Some("private fixture reason"),
            input == "block",
            "the notice must not change whether the hook blocks"
        );
    }
    // A rejected notice write must not stream a record as if it were saved.
    rusqlite::Connection::open(root.join("sessions.db"))
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER reject_notices BEFORE INSERT ON transcript
             WHEN NEW.role = 'harness_notice'
             BEGIN SELECT RAISE(ABORT, 'fixture write failure'); END;",
        )
        .unwrap();
    let mut failed_write_stream = String::new();
    api.stream_chat(
        &json!({"project_id": project.id, "input": "block", "record_session": true}).to_string(),
        &mut |frame| failed_write_stream.push_str(frame),
    )
    .unwrap();
    assert!(!failed_write_stream.contains("event: harness_notice"));
    assert!(failed_write_stream.contains("event: done"));
    assert!(failed_write_stream.contains("private fixture reason"));

    drop(api);
    drop(controller);
    let reopened = Controller::open_fixture(&root, 1).unwrap();
    for (id, notice) in saved {
        let rows = reopened.sessions.transcript(&id).unwrap();
        let row = rows
            .iter()
            .find(|row| row.role == "harness_notice")
            .unwrap();
        assert_eq!(serde_json::from_str::<Value>(&row.text).unwrap(), notice);
    }
}

const TAGGED_STREAM: &str = concat!(
    "data: {\"choices\":[{\"delta\":{\"content\":\"<thi\"}}]}\n\n",
    "data: {\"choices\":[{\"delta\":{\"content\":\"nk>plan it</th\"}}]}\n\n",
    "data: {\"choices\":[{\"delta\":{\"content\":\"ink>Answer\"}}]}\n\n",
    "data: [DONE]\n\n",
);

const ANTHROPIC_STREAM: &str = concat!(
    "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":5}}}\n\n",
    "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"weigh\"}}\n\n",
    "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"Done\"}}\n\n",
    "event: message_delta\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":3}}\n\n",
    "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
);

fn provider(base: &str, protocol: ProviderProtocol) -> harness::provider_config::ProviderConfig {
    harness::provider_config::ProviderConfig {
        id: "prv-test".to_string(),
        name: "mock".to_string(),
        kind: ProviderKind::Local,
        model: "model-x".to_string(),
        endpoint: Some(base.to_string()),
        auth: AuthSource::None,
        protocol,
        models: Vec::new(),
        model_source: None,
        context_windows: Default::default(),
        modalities: Default::default(),
        models_dev_provider: None,
        enabled: true,
        headers: Default::default(),
        request_timeout_secs: None,
        max_retries: None,
        retry_base_delay_ms: None,
        reasoning_effort: Default::default(),
        tls_skip_verify: false,
    }
}

fn collect(base: &str, protocol: ProviderProtocol) -> (chat_model::Completion, Vec<ChatEvent>) {
    let mut events = Vec::new();
    let completion = chat_model::complete_streaming(
        &provider(base, protocol),
        None,
        "system",
        &[ChatMessage::user("hi")],
        &mut |event| events.push(event),
    )
    .unwrap();
    (completion, events)
}

#[test]
fn openai_stream_separates_reasoning_and_streams_deltas() {
    let (completion, events) = collect(&serve_stream(OPENAI_STREAM), ProviderProtocol::OpenAI);
    assert_eq!(completion.text, "Hello");
    assert_eq!(completion.thinking, "Think hard.");
    assert_eq!(completion.sample.output_tokens, 4);
    let deltas: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            ChatEvent::Delta(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(deltas, vec!["Hel", "lo"], "deltas arrive separately");
    assert!(matches!(events[0], ChatEvent::Thinking(_)), "{events:?}");
}

#[test]
fn inline_think_tags_split_across_chunks_become_thinking() {
    let (completion, _) = collect(&serve_stream(TAGGED_STREAM), ProviderProtocol::OpenAI);
    assert_eq!(completion.thinking, "plan it");
    assert_eq!(completion.text, "Answer");
}

#[test]
fn anthropic_stream_reports_thinking_blocks() {
    let (completion, events) =
        collect(&serve_stream(ANTHROPIC_STREAM), ProviderProtocol::Anthropic);
    assert_eq!(completion.thinking, "weigh");
    assert_eq!(completion.text, "Done");
    assert_eq!(completion.sample.input_tokens, 5);
    assert_eq!(completion.sample.output_tokens, 3);
    assert!(events.contains(&ChatEvent::Delta("Done".to_string())));
}

#[test]
fn controller_chat_streams_and_returns_thinking() {
    let base = serve_stream(OPENAI_STREAM);
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m51-chat"), 1).unwrap());
    let project = controller.board.create_project("demo").unwrap();
    controller
        .providers
        .create_with_protocol(
            "mock",
            ProviderKind::Local,
            "model-x",
            Some(&base),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    let mut events = Vec::new();
    let response = controller
        .chat_streaming(&project.id, None, "hello", None, None, &mut |event| {
            events.push(event)
        })
        .unwrap();
    assert!(response.error.is_none(), "{:?}", response.error);
    assert_eq!(response.text, "Hello");
    assert_eq!(response.thinking.as_deref(), Some("Think hard."));
    assert!(events.iter().any(|e| matches!(e, ChatEvent::Delta(_))));
}

#[test]
fn stream_route_emits_server_sent_events() {
    let base = serve_stream(OPENAI_STREAM);
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m51-route"), 1).unwrap());
    let project = controller.board.create_project("demo").unwrap();
    controller
        .providers
        .create_with_protocol(
            "mock",
            ProviderKind::Local,
            "model-x",
            Some(&base),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    let api = harness::server::Api::new(controller);
    let body = serde_json::json!({"project_id": project.id, "input": "hello"}).to_string();
    let mut sse = String::new();
    api.stream_chat(&body, &mut |frame| sse.push_str(frame))
        .unwrap();
    assert!(sse.contains("event: thinking\n"), "{sse}");
    assert!(sse.contains("event: delta\ndata: \"Hel\"\n\n"), "{sse}");
    let done = sse
        .split("event: done\ndata: ")
        .nth(1)
        .expect("a done event");
    let response: serde_json::Value =
        serde_json::from_str(done.trim_end()).expect("done carries the response JSON");
    assert_eq!(response["text"], "Hello");
    assert_eq!(response["thinking"], "Think hard.");
}

#[test]
fn recorded_chat_can_select_an_exact_catalogue_model_without_a_default() {
    let upstream = Server::http("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", upstream.server_addr());
    let models_sent = Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = models_sent.clone();
    // The mock binds before the controller and database setup below, so a
    // loaded host can hold the first model request past the short deadline.
    // Give only that first request an explicit setup allowance; later
    // requests keep the short deadline.
    let setup_allowance = std::time::Duration::from_secs(90);
    let steady_deadline = std::time::Duration::from_secs(15);
    std::thread::spawn(move || {
        let mut first = true;
        while let Some(mut request) = upstream
            .recv_timeout(if first {
                setup_allowance
            } else {
                steady_deadline
            })
            .unwrap()
        {
            first = false;
            let payload: Value = serde_json::from_reader(request.as_reader()).unwrap();
            recorded.lock().unwrap().push(payload);
            request
                .respond(
                    Response::from_string(OPENAI_STREAM).with_header(
                        Header::from_bytes("Content-Type", "text/event-stream").unwrap(),
                    ),
                )
                .unwrap();
        }
    });
    let dir = Controller::scratch("m51-explicit-model");
    let controller = Arc::new(Controller::open_fixture(&dir, 1).unwrap());
    let project = controller.board.create_project("chat fixture").unwrap();
    let mut provider = controller
        .providers
        .create(
            "fixture",
            ProviderKind::Local,
            "temporary",
            Some(&endpoint),
            AuthSource::None,
        )
        .unwrap();
    provider.models = vec!["model-one".into(), "model-two".into()];
    controller.providers.upsert(&provider).unwrap();
    // Seed the shape saved by OAuth discovery without requiring credentials.
    rusqlite::Connection::open(dir.join("providers.db"))
        .unwrap()
        .execute(
            "UPDATE providers SET model = '' WHERE id = ?1",
            [&provider.id],
        )
        .unwrap();

    let api = Arc::new(harness::server::Api::new(controller.clone()));
    let listener = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.server_addr());
    std::thread::spawn(move || api.serve_bound(listener).unwrap());
    let http = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .unwrap();
    let post = |route: &str, body: &Value| {
        http.post(format!("{base}{route}"))
            .json(body)
            .send()
            .unwrap()
            .error_for_status()
            .unwrap()
    };
    let stream = |body: &Value| -> Value {
        let sse = post("/api/chat/stream", body).text().unwrap();
        let (_, data) = sse.split_once("event: done\ndata: ").expect(&sse);
        serde_json::from_str(data).unwrap()
    };
    let failed = stream(&json!({
        "project_id": project.id, "provider_id": provider.id, "profile_id": "general",
        "input": "first turn", "record_session": true
    }));
    assert!(failed["error"]
        .as_str()
        .unwrap()
        .contains("No usable model"));
    assert!(models_sent.lock().unwrap().is_empty());

    let display_id = "4dddf367-ffdd-4a17-aa08-5bec76a5dbe2";
    // The controller reloads the transcript for each turn. An additive
    // display record must not be replayed as a model message.
    let session_id = failed["session_id"].as_str().unwrap();
    controller
        .sessions
        .append(
            session_id,
            "harness_notice",
            &json!({
                "id":display_id,"kind":"compaction","before_tokens":500,"after_tokens":200
            })
            .to_string(),
        )
        .unwrap();
    let mut next = json!({
        "project_id": project.id, "provider_id": provider.id, "session_id": failed["session_id"],
        "input": "next turn", "model": "model-two"
    });
    let answer = stream(&next);
    assert_eq!(answer["text"], "Hello", "{answer}");
    let models = || {
        models_sent
            .lock()
            .unwrap()
            .iter()
            .map(|payload| {
                assert!(!payload.to_string().contains(display_id));
                payload["model"].clone()
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(models(), [json!("model-two")]);

    next["model"] = json!("unknown-model");
    let refused: Value = post("/api/chat", &next).json().unwrap();
    assert!(refused["error"]
        .as_str()
        .unwrap()
        .contains("does not offer"));
    assert_eq!(models(), [json!("model-two")]);

    next["model"] = json!("model-one");
    let answer: Value = post("/api/chat", &next).json().unwrap();
    assert_eq!(answer["text"], "Hello", "{answer}");
    assert_eq!(models(), [json!("model-two"), json!("model-one")]);
    let saved: Value = http
        .get(format!("{base}/api/providers"))
        .send()
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(saved[0]["model"], "");
}

/// A provider that sends its first chunk, then waits for the test. Raw
/// socket writes with explicit chunk framing, so the fixture itself does not
/// buffer (tiny_http's own chunked encoder holds 8 KB).
fn serve_slow_stream() -> (String, std::sync::mpsc::Sender<()>) {
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let (finish, wait) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        if let Ok(mut request) = server.recv() {
            let mut sink = String::new();
            let _ = request.as_reader().read_to_string(&mut sink);
            let mut writer = request.into_writer();
            use std::io::Write;
            let chunk = |text: &str| format!("{:x}\r\n{text}\r\n", text.len());
            let _ = writer.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
            );
            let _ = writer.write_all(
                chunk("data: {\"choices\":[{\"delta\":{\"content\":\"first\"}}]}\n\n").as_bytes(),
            );
            let _ = writer.flush();
            // Bound failure cleanup, but never send the end before the test
            // observes the first delta and an independent health response.
            wait.recv_timeout(std::time::Duration::from_secs(15))
                .unwrap();
            let _ = writer.write_all(
                chunk(
                    "data: {\"choices\":[{\"delta\":{\"content\":\" last\"}}]}\n\ndata: [DONE]\n\n",
                )
                .as_bytes(),
            );
            let _ = writer.write_all(b"0\r\n\r\n");
            let _ = writer.flush();
        }
    });
    (base, finish)
}

#[test]
fn the_served_stream_arrives_incrementally_and_does_not_block_other_requests() {
    let (base, finish) = serve_slow_stream();
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m51-serve"), 1).unwrap());
    let project = controller.board.create_project("demo").unwrap();
    controller
        .providers
        .create_with_protocol(
            "mock",
            ProviderKind::Local,
            "model-x",
            Some(&base),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    let api = Arc::new(harness::server::Api::new(controller));
    let server = Server::http("127.0.0.1:0").unwrap();
    let addr = server.server_addr();
    std::thread::spawn(move || api.serve_bound(server).unwrap());

    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .unwrap();
    let health_url = format!("http://{addr}/api/health");
    // Measure a turn on a prepared host, not the one-time sandbox probe.
    let ready_by = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let health: serde_json::Value = client
            .get(&health_url)
            .send()
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .unwrap();
        match health["sandbox_warmup"].as_str() {
            Some("ready" | "failed") => break,
            Some("preparing") => (),
            _ => panic!("missing sandbox warmup status: {health}"),
        }
        assert!(
            std::time::Instant::now() < ready_by,
            "sandbox warmup did not settle"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let started = std::time::Instant::now();
    let mut response = client
        .post(format!("http://{addr}/api/chat/stream"))
        .header("Content-Type", "application/json")
        .body(serde_json::json!({"project_id": project.id, "input": "hi"}).to_string())
        .send()
        .unwrap();
    assert_eq!(
        response.headers()["content-type"].to_str().unwrap(),
        "text/event-stream"
    );
    // The first delta arrives while the provider is still waiting.
    let mut seen = String::new();
    let mut buffer = [0u8; 256];
    while !seen.contains("\"first\"") {
        let n = response.read(&mut buffer).unwrap();
        assert!(n > 0, "stream ended early: {seen}");
        seen.push_str(&String::from_utf8_lossy(&buffer[..n]));
    }
    assert!(
        started.elapsed() < std::time::Duration::from_millis(1400),
        "first delta was buffered: {:?}",
        started.elapsed()
    );
    // While the stream is open, another request is answered.
    let health = client.get(health_url).send().unwrap();
    assert_eq!(health.status().as_u16(), 200);
    finish.send(()).unwrap();
    let mut rest = String::new();
    response.read_to_string(&mut rest).unwrap();
    seen.push_str(&rest);
    assert!(seen.contains("event: done"), "{seen}");
    assert!(seen.contains("first last"), "{seen}");
}

#[cfg(target_os = "linux")]
#[test]
fn health_answers_while_the_worker_sandbox_probe_is_pending() {
    use std::os::unix::fs::PermissionsExt;

    const CHILD: &str = "M51_SANDBOX_PROBE_FIXTURE";
    if let Some(state) = std::env::var_os(CHILD) {
        let state = std::path::PathBuf::from(state);
        let release = std::fs::File::create(state.join("release")).unwrap();
        release.lock().unwrap();
        let controller = Arc::new(Controller::open_fixture(&state, 1).unwrap());
        let project = controller.board.create_project("cold sandbox").unwrap();
        let provider = Server::http("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", provider.server_addr());
        controller
            .providers
            .create_with_protocol(
                "fixture",
                ProviderKind::Local,
                "fixture",
                Some(&endpoint),
                AuthSource::None,
                ProviderProtocol::OpenAI,
            )
            .unwrap();
        let api = Arc::new(harness::server::Api::new(controller));
        let server = Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        std::thread::spawn(move || api.serve_bound(server).unwrap());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while !state.join("probes").is_file() {
            assert!(
                std::time::Instant::now() < deadline,
                "sandbox probe did not start"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .unwrap();
        let health = || {
            client
                .get(format!("{base}/api/health"))
                .send()
                .expect("health waited for the sandbox probe")
                .error_for_status()
                .unwrap()
                .json::<serde_json::Value>()
                .unwrap()
        };
        assert_eq!(health()["sandbox_warmup"], "preparing");
        let (headers, seen_headers) = std::sync::mpsc::channel();
        let turn_url = format!("{base}/api/chat/stream");
        let turn = std::thread::spawn(move || {
            let response = reqwest::blocking::Client::new()
                .post(turn_url)
                .json(&serde_json::json!({"project_id": project.id, "input": "hi"}))
                .send()
                .unwrap()
                .error_for_status()
                .unwrap();
            headers.send(()).unwrap();
            response.text().unwrap()
        });
        seen_headers
            .recv_timeout(std::time::Duration::from_secs(15))
            .unwrap();
        assert!(
            provider.try_recv().unwrap().is_none(),
            "provider ran during sandbox warmup"
        );
        release.unlock().unwrap();
        let request = provider
            .recv_timeout(std::time::Duration::from_secs(15))
            .unwrap()
            .expect("first turn did not proceed after warmup");
        request
            .respond(
                Response::from_string(OPENAI_STREAM)
                    .with_header(Header::from_bytes("Content-Type", "text/event-stream").unwrap()),
            )
            .unwrap();
        assert!(turn.join().unwrap().contains("\"Hello\""));
        assert_eq!(health()["sandbox_warmup"], "failed");
        assert_eq!(
            std::fs::read_to_string(state.join("probes")).unwrap_or_default(),
            "--version\n"
        );
        return;
    }
    let state = Controller::scratch("m51-probe");
    std::fs::create_dir(&state).unwrap();
    let shim = state.join("bwrap");
    // The fixture reports unavailable after its first probe, with no sandbox
    // privileges or dependence on the host's bubblewrap installation.
    std::fs::write(
        &shim,
        "#!/bin/sh\nprintf '%s\\n' \"$1\" >> \"${0%/*}/probes\"\n/usr/bin/flock --timeout 15 \"${0%/*}/release\" -c 'exit 1'\n",
    )
    .unwrap();
    std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o700)).unwrap();
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "health_answers_while_the_worker_sandbox_probe_is_pending",
            "--nocapture",
        ])
        .env(CHILD, &state)
        .env("ENTROPY_BWRAP", shim)
        .status()
        .unwrap();
    std::fs::remove_dir_all(state).unwrap();
    assert!(result.success());
}
