//! The requests that each provider protocol sends: prompt-cache marks, the
//! output limit, stop reasons and tool data. All providers are loopback
//! fixtures.

use harness::agent::{
    AgentLoop, InferenceRouter, ModelAdapter, ModelMessage, ModelResponse, ProjectPolicy, Reply,
    RunOptions, StopKind, ToolCall,
};
use harness::chat_model::ChatEvent;
use harness::chat_tools::{ContextSink, ProviderAdapter};
use harness::controller::Controller;
use harness::fixture::DisposableRepo;
use harness::provider_config::{
    AuthSource, ProviderConfig, ProviderKind, ProviderProtocol, ProviderStore,
};
use harness::server::Api;
use harness::tools::{ToolContext, ToolRegistry, ToolServices};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tiny_http::{Header, Response, Server};

struct Request {
    headers: Vec<(String, String)>,
    body: Value,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

type Seen = Arc<Mutex<Vec<Request>>>;

struct Reply_ {
    status: u16,
    stream: bool,
    body: String,
    turn_state: Option<&'static str>,
}

fn plain(body: Value) -> Reply_ {
    Reply_ {
        status: 200,
        stream: false,
        body: body.to_string(),
        turn_state: None,
    }
}

fn refused(message: &str) -> Reply_ {
    Reply_ {
        status: 400,
        ..plain(json!({"error": {"message": message}}))
    }
}

fn events(events: &[Value]) -> Reply_ {
    Reply_ {
        status: 200,
        stream: true,
        body: events
            .iter()
            .map(|event| format!("data: {event}\n\n"))
            .collect(),
        turn_state: None,
    }
}

fn serve(replies: Vec<Reply_>) -> (String, Seen) {
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let seen: Seen = Default::default();
    let sink = seen.clone();
    std::thread::spawn(move || {
        for reply in replies {
            let Ok(mut request) = server.recv() else {
                return;
            };
            let mut body = String::new();
            let _ = request.as_reader().read_to_string(&mut body);
            sink.lock().unwrap().push(Request {
                headers: request
                    .headers()
                    .iter()
                    .map(|header| (header.field.to_string(), header.value.to_string()))
                    .collect(),
                body: serde_json::from_str(&body).unwrap_or(Value::Null),
            });
            let kind = if reply.stream {
                "text/event-stream"
            } else {
                "application/json"
            };
            let mut response = Response::from_string(reply.body)
                .with_status_code(reply.status)
                .with_header(Header::from_bytes("Content-Type", kind).unwrap());
            if let Some(state) = reply.turn_state {
                response.add_header(Header::from_bytes("x-codex-turn-state", state).unwrap());
            }
            let _ = request.respond(response);
        }
    });
    (base, seen)
}

fn provider(base: &str, protocol: ProviderProtocol, model: &str) -> ProviderConfig {
    ProviderStore::open_in_memory()
        .unwrap()
        .create_with_protocol(
            "fixture",
            ProviderKind::Local,
            model,
            Some(base),
            AuthSource::None,
            protocol,
        )
        .unwrap()
}

fn oauth(mut provider: ProviderConfig, preset: &str) -> ProviderConfig {
    provider.auth = AuthSource::OAuth {
        preset: preset.into(),
        context: None,
    };
    provider
}

fn read_tool() -> Value {
    json!({"name":"read","description":"Read a file.","input_schema":{
        "type":"object","properties":{"path":{"type":"string"}},"additionalProperties":false}})
}

fn adapter(provider: ProviderConfig, secret: Option<&str>) -> ProviderAdapter {
    ProviderAdapter::new(provider, secret.map(str::to_owned), vec![read_tool()], None)
        .with_context_sink(ContextSink {
            ledger: ledger(),
            scope: "session".into(),
            scope_id: "ses-fixture".into(),
        })
}

fn ledger() -> Arc<harness::usage::UsageLedger> {
    let dir = Controller::scratch("provider-requests");
    Controller::open_fixture(&dir, 1).unwrap().usage.clone()
}

fn user(text: &str) -> ModelMessage {
    ModelMessage::User(text.into())
}

fn call(id: &str) -> ModelMessage {
    ModelMessage::Assistant {
        text: String::new(),
        tool_calls: vec![ToolCall {
            id: id.into(),
            name: "read".into(),
            arguments: json!({"path": "a.txt"}),
        }],
    }
}

fn result(id: &str, output: &str) -> ModelMessage {
    ModelMessage::ToolResult {
        id: id.into(),
        output: output.into(),
    }
}

/// One request with a request-only note as its last message.
fn infer_noted(adapter: &ProviderAdapter, history: &[ModelMessage], note: &str) -> ModelResponse {
    let mut input = history.to_vec();
    input.push(user(note));
    adapter.request_note(true);
    adapter.infer(&input).unwrap()
}

// ------------------------------------------------------------------ Codex --

fn codex_call() -> Reply_ {
    events(&[
        json!({"type":"response.output_item.done","item":{"type":"function_call",
            "call_id":"c1","name":"read","arguments":"{\"path\":\"a.txt\"}"}}),
        json!({"type":"response.completed","response":{"usage":{"input_tokens":100,
            "output_tokens":20,
            "input_tokens_details":{"cached_tokens":60,"cache_write_tokens":30},
            "output_tokens_details":{"reasoning_tokens":7}}}}),
    ])
}

fn codex_text(text: &str) -> Reply_ {
    events(&[
        json!({"type":"response.output_text.delta","delta":text}),
        json!({"type":"response.completed","response":{"usage":{}}}),
    ])
}

fn codex_adapter(base: &str) -> ProviderAdapter {
    adapter(
        oauth(provider(base, ProviderProtocol::OpenAI, "gpt-x"), "codex"),
        None,
    )
}

#[test]
fn codex_keeps_a_stable_cached_prefix() {
    let mut first = codex_call();
    first.turn_state = Some("sticky-1");
    let (base, seen) = serve(vec![first, codex_text("Done."), codex_text("Again.")]);
    let adapter = codex_adapter(&base);
    let mut history = vec![ModelMessage::System("Be brief.".into()), user("Read a.txt")];
    infer_noted(&adapter, &history, "turn 1");
    history.extend([call("c1"), result("c1", "hello")]);
    infer_noted(&adapter, &history, "turn 2");
    history.extend([
        ModelMessage::Assistant {
            text: "Done.".into(),
            tool_calls: vec![],
        },
        user("Once more"),
    ]);
    infer_noted(&adapter, &history, "turn 3");
    let seen = seen.lock().unwrap();
    let (one, two) = (&seen[0].body, &seen[1].body);
    assert!(one.get("instructions").is_none(), "{one}");
    assert_eq!(one["input"][0]["role"], "developer");
    assert_eq!(one["input"][0]["content"][0]["text"], "Be brief.");
    let items = one["input"].as_array().unwrap();
    assert_eq!(items.last().unwrap()["role"], "developer");
    assert_eq!(
        two["input"].as_array().unwrap()[..items.len() - 1],
        items[..items.len() - 1]
    );
    let key = one["prompt_cache_key"].as_str().unwrap();
    assert_eq!(key.len(), 36, "{key}");
    for request in seen.iter() {
        assert_eq!(request.body["prompt_cache_key"], key);
        assert_eq!(request.header("session-id"), Some(key));
    }
    assert_eq!(seen[0].header("x-codex-turn-state"), None);
    assert_eq!(seen[1].header("x-codex-turn-state"), Some("sticky-1"));
    // The answer ended the turn.
    assert_eq!(seen[2].header("x-codex-turn-state"), None);
}

#[test]
fn codex_counts_cache_writes_and_reasoning() {
    let (base, _) = serve(vec![codex_call()]);
    let adapter = codex_adapter(&base);
    adapter.infer(&[user("go")]).unwrap();
    let record = adapter.record();
    let record = record.lock().unwrap();
    assert_eq!(record.sample.cache_write_tokens, 30);
    assert_eq!(record.sample.cache_read_tokens, 60);
    assert_eq!(record.sample.input_tokens, 10);
    assert_eq!(record.reasoning_tokens, 7);
}

#[test]
fn codex_falls_back_to_the_earlier_request_form() {
    let (base, seen) = serve(vec![
        refused("Instructions are required"),
        codex_text("ok"),
        codex_text("ok"),
    ]);
    let adapter = codex_adapter(&base);
    let history = [ModelMessage::System("Be brief.".into()), user("hi")];
    infer_noted(&adapter, &history, "note");
    infer_noted(&adapter, &history, "note");
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 3);
    for request in &seen[1..] {
        assert_eq!(request.body["instructions"], "Be brief.");
        assert!(request.body.get("prompt_cache_key").is_none());
        assert_eq!(request.header("session-id"), None);
        assert_eq!(
            request.body["input"].as_array().unwrap().last().unwrap()["role"],
            "user"
        );
    }
}

// -------------------------------------------------------------- Anthropic --

fn claude_call(id: &str) -> Reply_ {
    plain(
        json!({"content":[{"type":"tool_use","id":id,"name":"read","input":{"path":"a.txt"}}],
        "stop_reason":"tool_use","usage":{"input_tokens":3,"output_tokens":2}}),
    )
}

fn claude_stop(content: Value, reason: &str) -> Reply_ {
    plain(json!({"content":content,"stop_reason":reason,
        "usage":{"input_tokens":3,"output_tokens":2}}))
}

fn claude_text() -> Reply_ {
    claude_stop(json!([{"type":"text","text":"Done."}]), "end_turn")
}

fn marked(value: &Value) -> usize {
    match value {
        Value::Object(fields) => {
            usize::from(fields.contains_key("cache_control"))
                + fields.values().map(marked).sum::<usize>()
        }
        Value::Array(items) => items.iter().map(marked).sum(),
        _ => 0,
    }
}

#[test]
fn claude_falls_back_to_the_earlier_request_form() {
    let (base, seen) = serve(vec![refused("unknown field"), claude_text(), claude_text()]);
    let adapter = adapter(
        provider(&base, ProviderProtocol::Anthropic, "claude-sonnet-5-6"),
        None,
    );
    let history = [ModelMessage::System("Be brief.".into()), user("hi")];
    infer_noted(&adapter, &history, "note");
    infer_noted(&adapter, &history, "note");
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 3);
    for request in &seen[1..] {
        assert_eq!(request.body["system"], "Be brief.");
        assert_eq!(marked(&request.body), 0);
        assert_eq!(request.header("anthropic-beta"), None);
    }
}

// ------------------------------------------------- Data kept in place --

struct Chat {
    controller: Arc<Controller>,
    project: String,
    session: String,
}

/// A chat with one accepted fact and the turn meter on.
fn chat_with_fact(base: &str, protocol: ProviderProtocol, model: &str) -> Chat {
    let repo = DisposableRepo::new("provider-requests-chat");
    std::fs::write(repo.root.join("a.txt"), "hello\n").unwrap();
    let dir = Controller::scratch("provider-requests-chat");
    let controller = Arc::new(Controller::open_event_memory_fixture(&dir, 1).unwrap());
    let project = controller.board.create_project("demo").unwrap().id;
    harness::git_projects::locate(&controller.board, &project, repo.root.to_str().unwrap())
        .unwrap();
    std::mem::forget(repo);
    controller
        .providers
        .create_with_protocol(
            "mock",
            ProviderKind::Local,
            model,
            Some(base),
            AuthSource::None,
            protocol,
        )
        .unwrap();
    let api = Api::new(controller.clone());
    let call = |method: &str, path: String, body: &str| {
        let (status, reply) = api.handle(method, &path, body);
        assert!(status < 300, "{path}: {reply}");
        serde_json::from_str::<Value>(&reply).unwrap_or(Value::Null)
    };
    let profile = format!("/api/projects/{project}/profiles/general");
    call(
        "PUT",
        format!("{profile}/event-memory/mode"),
        r#"{"memory_mode":"event_log"}"#,
    );
    call(
        "PUT",
        format!("{profile}/harness"),
        r#"{"context_mode":"compaction","turn_meter":true}"#,
    );
    let session = controller
        .sessions
        .create("orchestrator", &project, "read the data")
        .unwrap()
        .id;
    controller
        .sessions
        .append(&session, "user", "citation anchor")
        .unwrap();
    let fact = call(
        "POST",
        format!("{profile}/event-memory/facts"),
        r#"{"text":"Always greet with factomega","citations":[1]}"#,
    );
    call(
        "PUT",
        format!(
            "{profile}/event-memory/facts/{}",
            fact["id"].as_str().unwrap()
        ),
        r#"{"accept":true}"#,
    );
    Chat {
        controller,
        project,
        session,
    }
}

impl Chat {
    fn say(&self, text: &str) -> String {
        let reply = self
            .controller
            .chat(&self.project, Some(&self.session), text, None, None)
            .unwrap();
        assert!(reply.error.is_none(), "{:?}", reply.error);
        reply.text
    }
}

/// A request without its cache marks, which say where to cache only.
fn unmarked(value: &Value) -> Value {
    match value {
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .filter(|(key, _)| *key != "cache_control")
                .map(|(key, value)| (key.clone(), unmarked(value)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(unmarked).collect()),
        // A marked string goes as one text block.
        other => other.clone(),
    }
}

#[test]
fn claude_keeps_facts_and_the_meter_inside_tool_results() {
    let (base, seen) = serve(vec![claude_call("t1"), claude_call("t2"), claude_text()]);
    chat_with_fact(&base, ProviderProtocol::Anthropic, "claude-sonnet-5-6").say("Read a.txt");
    let seen = seen.lock().unwrap();
    for request in seen.iter() {
        assert_eq!(request.header("anthropic-beta"), None);
        let body = request.body.to_string();
        assert_eq!(body.matches("factomega").count(), 1, "{body}");
        for message in request.body["messages"].as_array().unwrap() {
            assert_ne!(message["role"], "system");
        }
    }
    // Everything that was sent stays as it was.
    for pair in seen.windows(2) {
        let before = unmarked(&pair[0].body["messages"]);
        let after = unmarked(&pair[1].body["messages"]);
        let before = before.as_array().unwrap();
        assert_eq!(after.as_array().unwrap()[..before.len()], before[..]);
    }
    // The meter sits in the result, after the output.
    let messages = seen[2].body["messages"].as_array().unwrap();
    let last = messages.last().unwrap()["content"].as_array().unwrap();
    assert_eq!(last.len(), 1, "{last:?}");
    assert_eq!(last[0]["type"], "tool_result");
    assert!(last[0]["content"][1]["text"]
        .as_str()
        .unwrap()
        .contains("[meter] turn 2 "));
}

#[test]
fn chat_completions_keeps_facts_in_place_and_the_meter_last() {
    let call = |id: &str| {
        chat(json!({"tool_calls":[{"id":id,"type":"function",
            "function":{"name":"read","arguments":"{\"path\":\"a.txt\"}"}}]}))
    };
    let (base, seen) = serve(vec![
        call("c1"),
        call("c2"),
        chat(json!({"content":"done"})),
    ]);
    chat_with_fact(&base, ProviderProtocol::OpenAI, "model-x").say("Read a.txt");
    let seen = seen.lock().unwrap();
    for (turn, request) in seen.iter().enumerate() {
        let body = request.body.to_string();
        assert_eq!(body.matches("factomega").count(), 1, "{body}");
        assert_eq!(body.matches("[meter]").count(), usize::from(turn > 0));
    }
    let messages = |index: usize| seen[index].body["messages"].as_array().unwrap().clone();
    let position = |index: usize| {
        messages(index)
            .iter()
            .position(|message| message["content"].to_string().contains("factomega"))
            .unwrap()
    };
    // The fact follows the message of the operator and stays there.
    assert_eq!(position(0), messages(0).len() - 1);
    assert_eq!([position(1), position(2)], [position(0); 2]);
    // The first request has no meter; later ones end with it.
    assert_eq!(messages(1)[..messages(0).len()], messages(0)[..]);
    let history = messages(1).len() - 1;
    assert_eq!(messages(2)[..history], messages(1)[..history]);
}

#[test]
fn a_refused_request_form_is_learned_and_reported_once() {
    let (base, seen) = serve(vec![
        refused("cache_control: extra inputs are not permitted"),
        claude_text(),
        claude_text(),
    ]);
    let chat = chat_with_fact(&base, ProviderProtocol::Anthropic, "claude-sonnet-5-6");
    chat.say("one");
    chat.say("two");
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 3, "the second turn pays no refusal");
    assert_eq!(marked(&seen[2].body), 0);
    let api = Api::new(chat.controller.clone());
    let (_, notices) = api.handle("GET", "/api/notifications", "");
    assert_eq!(notices.matches("cache_control").count(), 1, "{notices}");
}

#[test]
fn a_raise_ends_with_the_next_reply_that_is_not_cut() {
    let answer = || chat(json!({"content":"a"}));
    let (base, seen) = serve(vec![answer(), answer()]);
    let mut provider = provider(&base, ProviderProtocol::OpenAI, "m");
    provider.context_windows.insert("m".into(), 200_000);
    let adapter = adapter(provider, None);
    adapter.raise_reply_budget();
    adapter.infer(&[user("go")]).unwrap();
    adapter.infer(&[user("go")]).unwrap();
    let seen = seen.lock().unwrap();
    assert_eq!(seen[0].body["max_tokens"], 100_000);
    assert_eq!(seen[1].body["max_tokens"], 50_000);
}

#[test]
fn codex_keeps_the_old_reserve_because_it_takes_no_limit() {
    let mut provider = oauth(
        provider("http://127.0.0.1:1", ProviderProtocol::OpenAI, "m"),
        "codex",
    );
    provider.context_windows.insert("m".into(), 272_000);
    let adapter = adapter(provider, None);
    assert_eq!(adapter.reply_budget(), Some(16_384));
    adapter.raise_reply_budget();
    assert_eq!(adapter.reply_budget(), Some(16_384));
}

/// A run of the built-in loop against `base`, with a large file to read.
fn run_loop(
    replies: Vec<Reply_>,
    window: u64,
    card: bool,
) -> (Result<usize, String>, Vec<Request>) {
    run_goal("Read a.txt", replies, window, card)
}

fn run_goal(
    goal: &str,
    replies: Vec<Reply_>,
    window: u64,
    card: bool,
) -> (Result<usize, String>, Vec<Request>) {
    let repo = DisposableRepo::new("provider-requests-loop");
    repo.write("a.txt", &"0123456789abcdef\n".repeat(4000));
    let (base, seen) = serve(replies);
    let mut provider = provider(&base, ProviderProtocol::OpenAI, "m");
    provider.context_windows.insert("m".into(), window);
    let adapter = ProviderAdapter::new(provider, None, vec![], None);
    let worker = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(adapter)]),
        ToolRegistry::builtins(),
    );
    let context = ToolContext {
        root: repo.root.clone(),
        workspace: Arc::new(harness::workspace::Workspace::new(repo.root.clone())),
        card_id: "card-loop".into(),
        owner: "tester".into(),
        services: ToolServices::default(),
        board: None,
        journal: None,
    };
    let result = worker
        .run_with(
            goal,
            ProjectPolicy::local(),
            &context,
            RunOptions {
                usage_kind: if card {
                    harness::usage::UsageKind::Card
                } else {
                    Default::default()
                },
                tool_errors_to_model: !card,
                ..Default::default()
            },
        )
        .map(|steps| steps.len())
        .map_err(|error| error.to_string());
    let requests = std::mem::take(&mut *seen.lock().unwrap());
    (result, requests)
}

fn cut() -> Reply_ {
    plain(json!({"choices":[{"message":{"content":"Step ("},"finish_reason":"length"}]}))
}

#[test]
fn a_raised_limit_does_not_shorten_results_that_were_sent() {
    let call = chat(json!({"tool_calls":[{"id":"c1","type":"function",
        "function":{"name":"read","arguments":"{\"path\":\"a.txt\"}"}}]}));
    let (result, seen) = run_loop(
        vec![call, cut(), chat(json!({"content":"done"}))],
        64_000,
        true,
    );
    result.unwrap();
    let output = |index: usize| {
        seen[index].body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message["role"] == "tool")
            .unwrap()["content"]
            .clone()
    };
    assert_eq!(seen[2].body["max_tokens"], 32_000);
    assert_eq!(output(1), output(2));
}

#[test]
fn a_cut_chat_turn_gets_one_raise() {
    let (result, seen) = run_loop(vec![cut(), chat(json!({"content":"done"}))], 64_000, false);
    result.unwrap();
    assert_eq!(seen[0].body["max_tokens"], 16_000);
    assert_eq!(seen[1].body["max_tokens"], 32_000);
    let (result, seen) = run_loop(vec![cut(), cut()], 64_000, false);
    assert!(result.unwrap_err().contains("output limit"));
    assert_eq!(seen.len(), 2);
    // No larger limit is possible: the error at once.
    let (result, seen) = run_loop(vec![cut()], 8_192, false);
    assert!(result.unwrap_err().contains("output limit"));
    assert_eq!(seen.len(), 1);
}

#[test]
fn claude_marks_the_previous_operator_message() {
    let (base, seen) = serve(vec![claude_text()]);
    let adapter = adapter(
        provider(&base, ProviderProtocol::Anthropic, "claude-sonnet-5-6"),
        None,
    );
    let mut history = vec![
        ModelMessage::System("Be brief.".into()),
        user("first"),
        ModelMessage::Assistant {
            text: "ok".into(),
            tool_calls: vec![],
        },
        user("second"),
    ];
    for id in ["t1", "t2", "t3"] {
        history.extend([call(id), result(id, "out")]);
    }
    adapter.infer(&history).unwrap();
    let body = &seen.lock().unwrap()[0].body;
    let messages = body["messages"].as_array().unwrap();
    assert_eq!(marked(body), 4, "{body}");
    assert!(messages[0]["content"][0].get("cache_control").is_some());
}

#[test]
fn a_filtered_reply_runs_no_call() {
    let (base, _) = serve(vec![plain(json!({"choices":[{"message":{"tool_calls":[
        {"id":"c1","type":"function","function":{"name":"read","arguments":"{}"}}]},
        "finish_reason":"content_filter"}]}))]);
    let adapter = adapter(provider(&base, ProviderProtocol::OpenAI, "m"), None);
    let response = adapter.infer(&[user("go")]).unwrap();
    assert!(matches!(response, ModelResponse::Text(_)), "{response:?}");
}

#[test]
fn held_reasoning_comes_out_before_the_answer() {
    let (base, _) = serve(vec![events(&[
        json!({"type":"response.reasoning_summary_text.delta","delta":"think sk-"}),
        json!({"type":"response.output_text.delta","delta":"Hello"}),
        json!({"type":"response.completed","response":{"usage":{}}}),
    ])]);
    let (sender, receiver) = std::sync::mpsc::channel();
    let adapter = ProviderAdapter::new(
        oauth(provider(&base, ProviderProtocol::OpenAI, "m"), "codex"),
        Some("sk-fixture-0123456789".into()),
        vec![],
        Some(sender),
    );
    adapter.infer(&[user("go")]).unwrap();
    let seen: String = receiver
        .try_iter()
        .filter_map(|event| match event {
            ChatEvent::Thinking(text) => Some(format!("T({text})")),
            ChatEvent::Delta(text) => Some(format!("D({text})")),
            _ => None,
        })
        .collect();
    assert_eq!(seen, "T(think )T(sk-)D(Hello)");
}

// ------------------------------------------------------------ Output limit --

fn sent_budget(window: Option<u64>) -> (u64, u64) {
    let (base, seen) = serve(vec![
        plain(json!({"choices":[{"message":{"content":"a"},"finish_reason":"stop"}]})),
        plain(json!({"choices":[{"message":{"content":"a"},"finish_reason":"stop"}]})),
    ]);
    let mut provider = provider(&base, ProviderProtocol::OpenAI, "m");
    if let Some(window) = window {
        provider.context_windows.insert("m".into(), window);
    }
    let adapter = adapter(provider, None);
    adapter.infer(&[user("go")]).unwrap();
    adapter.raise_reply_budget();
    adapter.raise_reply_budget();
    adapter.infer(&[user("go")]).unwrap();
    let seen = seen.lock().unwrap();
    let sent = |index: usize| seen[index].body["max_tokens"].as_u64().unwrap();
    (sent(0), sent(1))
}

#[test]
fn the_output_limit_follows_the_window_and_rises_once() {
    assert_eq!(sent_budget(Some(200_000)), (50_000, 100_000));
    assert_eq!(sent_budget(Some(1_000_000)), (65_536, 131_072));
    assert_eq!(sent_budget(Some(32_768)), (4_096, 8_192));
    assert_eq!(sent_budget(Some(64_000)), (16_000, 32_000));
    assert_eq!(sent_budget(Some(8_192)), (4_096, 4_096));
    assert_eq!(sent_budget(None), (4_096, 8_192));
}

// ------------------------------------------------------------ Stop reasons --

fn stop_of(protocol: ProviderProtocol, reply: Value) -> (ModelResponse, Option<Reply>) {
    let (base, _) = serve(vec![plain(reply)]);
    let adapter = adapter(provider(&base, protocol, "model-x"), None);
    let response = adapter.infer(&[user("go")]).unwrap();
    let reply = adapter.take_reply();
    (response, reply)
}

#[test]
fn every_anthropic_stop_reason_has_a_stop_kind() {
    let partial = json!([{"type":"tool_use","id":"t","name":"read","input":{}}]);
    for (reason, stop) in [
        ("refusal", StopKind::Refused),
        ("schema_enforcement_failed", StopKind::Unknown),
        ("something_new", StopKind::Unknown),
        ("pause_turn", StopKind::Commentary),
        ("model_context_window_exceeded", StopKind::ContextExceeded),
        ("server_timeout", StopKind::ServerTimeout),
        ("end_turn", StopKind::Final),
    ] {
        let (response, reply) = stop_of(
            ProviderProtocol::Anthropic,
            json!({"content":partial,"stop_reason":reason}),
        );
        assert_eq!(reply.unwrap().stop, stop, "{reason}");
        assert_eq!(
            matches!(response, ModelResponse::Text(_)),
            matches!(
                stop,
                StopKind::Refused
                    | StopKind::Unknown
                    | StopKind::ContextExceeded
                    | StopKind::ServerTimeout
            ),
            "{reason}: {response:?}"
        );
    }
    let (response, _) = stop_of(
        ProviderProtocol::Anthropic,
        json!({"content":partial,"stop_reason":"max_tokens"}),
    );
    assert!(
        matches!(response, ModelResponse::Truncated(_)),
        "max_tokens: {response:?}"
    );
}

#[test]
fn every_gemini_stop_reason_has_a_stop_kind() {
    let parts = json!([{"functionCall":{"name":"read","args":{}}}]);
    let candidate =
        |reason: &str| json!({"candidates":[{"content":{"parts":parts},"finishReason":reason}]});
    for (reason, stop) in [
        ("SAFETY", StopKind::Refused),
        ("PROHIBITED_CONTENT", StopKind::Refused),
        ("RECITATION", StopKind::Refused),
        ("MALFORMED_FUNCTION_CALL", StopKind::Empty),
        ("UNEXPECTED_TOOL_CALL", StopKind::Empty),
        ("OTHER", StopKind::Unknown),
    ] {
        let (response, reply) = stop_of(ProviderProtocol::Gemini, candidate(reason));
        assert_eq!(reply.unwrap().stop, stop, "{reason}");
        assert!(
            matches!(response, ModelResponse::Text(_)),
            "{reason}: {response:?}"
        );
    }
    let (_, reply) = stop_of(
        ProviderProtocol::Gemini,
        json!({"promptFeedback":{"blockReason":"SAFETY"}}),
    );
    assert_eq!(reply.unwrap().stop, StopKind::Refused);
}

// ----------------------------------------------------------------- Gemini --

#[test]
fn gemini_sends_json_schema_and_one_content_for_the_results_of_a_step() {
    let done = plain(json!({"candidates":[{"content":{"parts":[{"text":"ok"}]},
        "finishReason":"STOP"}]}));
    let (base, seen) = serve(vec![done]);
    let adapter = adapter(provider(&base, ProviderProtocol::Gemini, "gemini-x"), None);
    let calls = ModelMessage::Assistant {
        text: String::new(),
        tool_calls: ["a", "b"]
            .map(|id| ToolCall {
                id: id.into(),
                name: "read".into(),
                arguments: json!([1]),
            })
            .to_vec(),
    };
    adapter
        .infer(&[user("go"), calls, result("a", "one"), result("b", "two")])
        .unwrap();
    let body = &seen.lock().unwrap()[0].body;
    let declaration = &body["tools"][0]["functionDeclarations"][0];
    assert_eq!(
        declaration["parametersJsonSchema"],
        read_tool()["input_schema"]
    );
    assert!(declaration.get("parameters").is_none());
    let contents = body["contents"].as_array().unwrap();
    assert_eq!(contents.len(), 3, "{contents:?}");
    assert_eq!(contents[2]["parts"].as_array().unwrap().len(), 2);
    assert!(contents[1]["parts"][0]["functionCall"]["args"].is_object());
}

#[test]
fn gemini_needs_a_model_and_gives_missing_arguments_an_object() {
    let (base, seen) = serve(vec![plain(json!({"candidates":[{"content":{"parts":[
        {"functionCall":{"name":"read"}}]},"finishReason":"STOP"}]}))]);
    let without = adapter(provider(&base, ProviderProtocol::Gemini, "x"), None);
    let mut blank = provider(&base, ProviderProtocol::Gemini, "x");
    blank.model = String::new();
    assert!(adapter(blank, None).infer(&[user("go")]).is_err());
    assert!(seen.lock().unwrap().is_empty());
    let response = without.infer(&[user("go")]).unwrap();
    assert!(
        matches!(&response, ModelResponse::ToolCalls(calls) if calls[0].arguments == json!({})),
        "{response:?}"
    );
}

// ------------------------------------------------------- Chat completions --

fn chat(message: Value) -> Reply_ {
    plain(json!({"choices":[{"message":message}]}))
}

#[test]
fn mistral_content_arrays_give_text_and_reasoning() {
    let content = json!([
        {"type":"thinking","thinking":[{"type":"text","text":"plan"}]},
        {"type":"text","text":"Answer."}
    ]);
    for reply in [
        chat(json!({"content": content})),
        events(&[json!({"choices":[{"delta":{"content":content},"finish_reason":"stop"}]})]),
    ] {
        let (base, _) = serve(vec![reply]);
        let adapter = adapter(provider(&base, ProviderProtocol::OpenAI, "magistral"), None);
        let response = adapter.infer(&[user("go")]).unwrap();
        assert_eq!(response, ModelResponse::Text("Answer.".into()));
        assert_eq!(adapter.record().lock().unwrap().thinking, "plan");
    }
}

#[test]
fn tool_calls_without_an_index_stay_apart_and_get_unique_ids() {
    let part = |name: &str| {
        json!({"choices":[{"delta":{"tool_calls":[
            {"function":{"name":name,"arguments":"{}"}}]}}]})
    };
    let end = json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]});
    let turn = || events(&[part("read"), part("glob"), end.clone()]);
    let (base, _) = serve(vec![turn(), turn()]);
    let adapter = adapter(provider(&base, ProviderProtocol::OpenAI, "m"), None);
    let mut ids = std::collections::BTreeSet::new();
    for _ in 0..2 {
        let ModelResponse::ToolCalls(calls) = adapter.infer(&[user("go")]).unwrap() else {
            panic!("expected calls");
        };
        let names: Vec<_> = calls.iter().map(|call| call.name.as_str()).collect();
        assert_eq!(names, ["read", "glob"]);
        ids.extend(calls.into_iter().map(|call| call.id));
    }
    assert_eq!(ids.len(), 4, "{ids:?}");
}

#[test]
fn copilot_marks_agent_requests_and_images() {
    let (base, seen) = serve(vec![
        chat(json!({"content":"ok"})),
        chat(json!({"content":"ok"})),
    ]);
    let adapter = adapter(
        oauth(
            provider(&base, ProviderProtocol::OpenAI, "m"),
            "github_copilot",
        ),
        Some("token-value"),
    );
    let image = ModelMessage::UserImages {
        text: "look".into(),
        images: vec![harness::agent::ImageInput {
            mime: "image/png".into(),
            data_base64: "AA==".into(),
        }],
    };
    adapter.infer(&[image]).unwrap();
    adapter
        .infer(&[user("go"), call("t"), result("t", "hello")])
        .unwrap();
    let seen = seen.lock().unwrap();
    assert_eq!(seen[0].header("x-initiator"), Some("user"));
    assert_eq!(seen[0].header("copilot-vision-request"), Some("true"));
    assert_eq!(seen[1].header("x-initiator"), Some("agent"));
    assert_eq!(seen[1].header("copilot-vision-request"), None);
}

#[test]
fn a_sign_in_provider_streams_and_never_shows_a_split_token() {
    let secret = "sk-fixture-0123456789";
    let (base, _) = serve(vec![events(&[
        json!({"type":"response.output_text.delta","delta":"Hello "}),
        json!({"type":"response.output_text.delta","delta":"world, sk-fixture"}),
        json!({"type":"response.output_text.delta","delta":"-0123456789 and sk-"}),
        json!({"type":"response.completed","response":{"usage":{}}}),
    ])]);
    let (sender, receiver) = std::sync::mpsc::channel();
    let adapter = ProviderAdapter::new(
        oauth(provider(&base, ProviderProtocol::OpenAI, "m"), "codex"),
        Some(secret.into()),
        vec![],
        Some(sender),
    );
    let response = adapter.infer(&[user("go")]).unwrap();
    let deltas: Vec<String> = receiver
        .try_iter()
        .filter_map(|event| match event {
            ChatEvent::Delta(text) => Some(text),
            _ => None,
        })
        .collect();
    let want = "Hello world, [redacted] and sk-";
    assert!(deltas.len() > 1, "{deltas:?}");
    assert_eq!(deltas.concat(), want);
    assert!(deltas.iter().all(|delta| !delta.contains("fixture")));
    assert_eq!(response, ModelResponse::Text(want.into()));
}

#[test]
fn a_tool_call_written_as_text_is_not_an_answer() {
    let text = "I read it.\n<tool_call>{\"name\":\"read\"}</tool_call>";
    let (base, _) = serve(vec![chat(json!({"content": text}))]);
    let adapter = adapter(provider(&base, ProviderProtocol::OpenAI, "m"), None);
    adapter.infer(&[user("go")]).unwrap();
    assert_eq!(adapter.take_reply().unwrap().stop, StopKind::Empty);
}

#[test]
fn a_refusal_that_names_the_output_limit_gets_the_earlier_limit() {
    for (message, requests) in [("max_tokens is too large", 2), ("bad request", 1)] {
        let (base, seen) = serve(vec![refused(message), chat(json!({"content":"ok"}))]);
        let mut provider = provider(&base, ProviderProtocol::OpenAI, "m");
        provider.context_windows.insert("m".into(), 200_000);
        let answer = adapter(provider, None).infer(&[user("go")]);
        assert_eq!(answer.is_ok(), requests == 2, "{message}");
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), requests, "{message}");
        if requests == 2 {
            assert_eq!(seen[1].body["max_tokens"], 16_384);
        }
    }
}

fn context_item(text: &str) -> ModelMessage {
    ModelMessage::Context {
        text: text.into(),
        durable: false,
    }
}

#[test]
fn context_keeps_its_role_and_place_in_each_form() {
    let history = [
        ModelMessage::System("Be brief.".into()),
        user("Read a.txt"),
        call("t1"),
        result("t1", "hello"),
        context_item("fact one"),
    ];
    let (base, seen) = serve(vec![claude_text()]);
    let claude = adapter(
        provider(&base, ProviderProtocol::Anthropic, "claude-sonnet-4-6"),
        None,
    );
    assert!(claude.keeps_meter());
    claude.infer(&history).unwrap();
    let body = &seen.lock().unwrap()[0].body;
    let last = body["messages"].as_array().unwrap().last().unwrap();
    assert_eq!(last["content"].as_array().unwrap().len(), 1, "{last}");
    assert_eq!(last["content"][0]["content"][1]["text"], "fact one");

    let (base, seen) = serve(vec![codex_text("ok")]);
    let codex = codex_adapter(&base);
    assert!(!codex.keeps_meter());
    infer_noted(&codex, &history, "[meter] turn 1");
    let body = &seen.lock().unwrap()[0].body;
    let items = body["input"].as_array().unwrap();
    let roles: Vec<_> = items[items.len() - 2..]
        .iter()
        .map(|item| item["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, ["user", "developer"]);
}

#[test]
fn an_empty_result_with_context_gets_no_empty_text_block() {
    let (base, seen) = serve(vec![refused("unknown field"), claude_text()]);
    let adapter = adapter(
        provider(&base, ProviderProtocol::Anthropic, "claude-sonnet-5-6"),
        None,
    );
    adapter
        .infer(&[
            user("go"),
            call("t1"),
            result("t1", ""),
            context_item("fact one"),
        ])
        .unwrap();
    // The marked form and the earlier form.
    for request in seen.lock().unwrap().iter() {
        let messages = request.body["messages"].as_array().unwrap();
        let content = &messages.last().unwrap()["content"][0]["content"];
        assert_eq!(content, &json!([{"type":"text","text":"fact one"}]));
    }
}

#[test]
fn only_a_named_field_is_learned_for_later_turns() {
    for (message, learned) in [
        ("cache_control: extra inputs are not permitted", true),
        ("bad request", false),
        ("max_tokens is too large", false),
    ] {
        let (base, seen) = serve(vec![refused(message), claude_text(), claude_text()]);
        let chat = chat_with_fact(&base, ProviderProtocol::Anthropic, "claude-sonnet-5-6");
        chat.say("one");
        chat.say("two");
        let seen = seen.lock().unwrap();
        assert_eq!(marked(&seen[2].body) == 0, learned, "{message}");
    }
}

#[test]
fn a_raise_leaves_room_for_the_present_prompt() {
    let goal = format!("Read a.txt. {}", "word ".repeat(32_000));
    let (result, seen) = run_goal(
        &goal,
        vec![cut(), chat(json!({"content":"done"}))],
        64_000,
        false,
    );
    result.unwrap();
    let raised = seen[1].body["max_tokens"].as_u64().unwrap();
    assert!(raised > 16_000 && raised < 32_000, "{raised}");
    // Nothing was compacted to make the room.
    assert!(seen[1].body["messages"].to_string().contains(&goal));
}
