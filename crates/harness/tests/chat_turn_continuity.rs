//! A chat turn carries on while the model only comments, keeps the provider's
//! own output items inside the turn, sends the saved thinking level, and shows
//! the tool calls of earlier turns to the model. All providers here are
//! loopback fixtures.

use harness::agent::{
    AgentLoop, InferenceRouter, ModelAdapter, ModelMessage, ModelResponse, ProjectPolicy,
    RunOptions,
};
use harness::chat_tools::ProviderAdapter;
use harness::controller::Controller;
use harness::fixture::DisposableRepo;
use harness::provider_config::{
    AuthSource, ProviderConfig, ProviderKind, ProviderProtocol, ProviderStore,
};
use harness::server::Api;
use harness::sessions::SessionRegistry;
use harness::tools::{ToolContext, ToolRegistry, ToolServices};
use harness::traces::TraceStore;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tiny_http::{Header, Response, Server};

type Seen = Arc<Mutex<Vec<Value>>>;

/// Answer successive requests with `(status, content type, body)`.
fn serve(replies: Vec<(u16, &'static str, String)>) -> (String, Seen) {
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let seen: Seen = Default::default();
    let sink = seen.clone();
    std::thread::spawn(move || {
        for (status, kind, reply) in replies {
            let Ok(mut request) = server.recv() else {
                return;
            };
            let mut body = String::new();
            let _ = request.as_reader().read_to_string(&mut body);
            sink.lock()
                .unwrap()
                .push(serde_json::from_str(&body).unwrap_or(Value::Null));
            let _ = request.respond(
                Response::from_string(reply)
                    .with_status_code(status)
                    .with_header(Header::from_bytes(&b"Content-Type"[..], kind).unwrap()),
            );
        }
    });
    (base, seen)
}

fn provider(base: &str, protocol: ProviderProtocol, codex: bool) -> ProviderConfig {
    let mut provider = ProviderStore::open_in_memory()
        .unwrap()
        .create_with_protocol(
            "fixture",
            ProviderKind::Local,
            "model-x",
            Some(base),
            AuthSource::None,
            protocol,
        )
        .unwrap();
    if codex {
        provider.auth = AuthSource::OAuth {
            preset: "codex".into(),
            context: None,
        };
    }
    provider
}

fn codex_reply(items: &[Value]) -> (u16, &'static str, String) {
    let mut body = String::new();
    for item in items {
        if item["type"] == "message" {
            let delta =
                json!({"type":"response.output_text.delta","delta":item["content"][0]["text"]});
            body.push_str(&format!("data: {delta}\n\n"));
        }
        let done = json!({"type":"response.output_item.done","item":item});
        body.push_str(&format!("data: {done}\n\n"));
    }
    body.push_str("data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":5,\"output_tokens\":3}}}\n\n");
    (200, "text/event-stream", body)
}

fn message(phase: &str, text: &str) -> Value {
    json!({"type":"message","id":"msg_1","status":"completed","role":"assistant","phase":phase,
        "content":[{"type":"output_text","text":text,"annotations":[]}]})
}

fn reasoning() -> Value {
    json!({"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":"SECRETBLOB"})
}

fn read_call() -> Value {
    json!({"type":"function_call","id":"fc_1","call_id":"call_1","name":"read",
        "arguments":"{\"path\":\"notes.txt\"}"})
}

struct Run {
    result: Result<(), String>,
    rows: Vec<(String, String)>,
    traces: String,
}

fn run(provider: ProviderConfig) -> Run {
    let repo = DisposableRepo::new("chat-continuity");
    std::fs::write(repo.root.join("notes.txt"), "hello from notes\n").unwrap();
    let sessions = SessionRegistry::open_in_memory().unwrap();
    let session = sessions.create("worker", "project", "go").unwrap();
    let traces = TraceStore::open_in_memory().unwrap();
    let route = ProviderAdapter::route_for(&provider);
    let tools = ToolRegistry::builtins();
    let adapter = ProviderAdapter::new(provider, None, vec![], None);
    let loop_ = AgentLoop::new(InferenceRouter::new(vec![Box::new(adapter)]), tools);
    let ctx = ToolContext {
        root: repo.root.clone(),
        workspace: Arc::new(harness::workspace::Workspace::new(repo.root.clone())),
        card_id: session.id.clone(),
        owner: "tester".into(),
        services: ToolServices::default(),
        board: None,
        journal: None,
    };
    let result = loop_
        .run_with(
            "go",
            ProjectPolicy {
                inference: route,
                local_only: false,
                offline: false,
            },
            &ctx,
            RunOptions {
                sessions: Some(&sessions),
                session_id: Some(&session.id),
                traces: Some(&traces),
                tool_errors_to_model: true,
                ..Default::default()
            },
        )
        .map(|_| ())
        .map_err(|err| err.to_string());
    let rows = sessions
        .transcript(&session.id)
        .unwrap()
        .into_iter()
        .map(|row| (row.role, row.text))
        .collect();
    let traces = traces
        .list()
        .unwrap()
        .iter()
        .map(|trace| traces.export_jsonl(&trace.id).unwrap())
        .collect();
    Run {
        result,
        rows,
        traces,
    }
}

fn of_type<'a>(request: &'a Value, kind: &str) -> Vec<&'a Value> {
    request["input"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["type"] == kind)
        .collect()
}

fn assistant_items(request: &Value) -> Vec<&Value> {
    request["input"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["role"] == "assistant")
        .collect()
}

#[test]
fn commentary_without_a_tool_call_does_not_end_the_turn() {
    let (base, seen) = serve(vec![
        codex_reply(&[reasoning(), message("commentary", "Next up is the file.")]),
        codex_reply(&[message("final_answer", "Done.")]),
    ]);
    let run = run(provider(&base, ProviderProtocol::OpenAI, true));
    run.result.unwrap();
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2, "one follow-up request");
    assert_eq!(seen[0]["include"], json!(["reasoning.encrypted_content"]));
    assert_eq!(assistant_items(&seen[1])[0]["phase"], "commentary");
    assert_eq!(
        of_type(&seen[1], "reasoning")[0]["encrypted_content"],
        "SECRETBLOB"
    );
    assert!(of_type(&seen[1], "reasoning")[0].get("id").is_none());
    let roles: Vec<_> = run.rows.iter().map(|(role, _)| role.as_str()).collect();
    assert_eq!(roles, ["user", "assistant_progress", "assistant"]);
    assert!(run.traces.contains("turn.ended") && run.traces.contains("final_answer"));
    assert!(!run.traces.contains("SECRETBLOB"));
    assert!(run
        .rows
        .iter()
        .all(|(_, text)| !text.contains("SECRETBLOB")));
}

#[test]
fn follow_ups_are_bounded_and_the_state_says_so() {
    let commentary = codex_reply(&[message("commentary", "Next up is more.")]);
    let (base, seen) = serve(vec![commentary.clone(); 6]);
    let run = run(provider(&base, ProviderProtocol::OpenAI, true));
    run.result.unwrap();
    assert_eq!(seen.lock().unwrap().len(), 4);
    assert!(run.traces.contains("followup_limit"), "{}", run.traces);
    assert!(run
        .rows
        .iter()
        .any(|(role, text)| role == "system" && text.contains("without a final answer")));
}

#[test]
fn end_turn_false_continues_the_turn() {
    let mut first = codex_reply(&[message("final_answer", "Part one.")]);
    first.2 = first
        .2
        .replace("\"usage\":", "\"end_turn\":false,\"usage\":");
    let (base, seen) = serve(vec![
        first,
        codex_reply(&[message("final_answer", "Done.")]),
    ]);
    run(provider(&base, ProviderProtocol::OpenAI, true))
        .result
        .unwrap();
    assert_eq!(seen.lock().unwrap().len(), 2);
}

#[test]
fn items_keep_their_order_around_a_tool_call() {
    let (base, seen) = serve(vec![
        codex_reply(&[
            reasoning(),
            message("commentary", "I read it."),
            read_call(),
        ]),
        codex_reply(&[message("final_answer", "Done.")]),
    ]);
    run(provider(&base, ProviderProtocol::OpenAI, true))
        .result
        .unwrap();
    let seen = seen.lock().unwrap();
    let kinds: Vec<_> = seen[1]["input"]
        .as_array()
        .unwrap()
        .iter()
        // The system prompt leads the input, then the goal.
        .skip(2)
        .map(|item| item["type"].as_str().unwrap_or("?"))
        .collect();
    assert_eq!(
        kinds,
        [
            "reasoning",
            "message",
            "function_call",
            "function_call_output"
        ]
    );
    assert!(of_type(&seen[1], "function_call")[0].get("id").is_none());
    assert_eq!(assistant_items(&seen[1])[0]["phase"], "commentary");
}

#[test]
fn a_rejected_stale_item_is_left_out_once_and_for_the_rest_of_the_run() {
    let refused = || {
        (
            400,
            "application/json",
            r#"{"error":{"message":"Encrypted content could not be verified."}}"#.to_string(),
        )
    };
    let (base, seen) = serve(vec![
        codex_reply(&[reasoning(), read_call()]),
        // The earlier request form is tried first, then without the items.
        refused(),
        refused(),
        codex_reply(&[reasoning(), read_call()]),
        codex_reply(&[message("final_answer", "Done.")]),
    ]);
    run(provider(&base, ProviderProtocol::OpenAI, true))
        .result
        .unwrap();
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 5);
    assert_eq!(of_type(&seen[1], "reasoning").len(), 1);
    assert_eq!(of_type(&seen[2], "reasoning").len(), 1);
    assert!(of_type(&seen[3], "reasoning").is_empty());
    assert!(of_type(&seen[4], "reasoning").is_empty());
    assert_eq!(of_type(&seen[4], "function_call").len(), 2);
    // The items were the cause: the current form stays.
    assert!(seen[4].get("instructions").is_none());
}

#[test]
fn anthropic_thinking_blocks_go_back_with_their_signature() {
    let call = json!({"content":[
        {"type":"thinking","thinking":"plan","signature":"SIG"},
        {"type":"redacted_thinking","data":"HIDDEN"},
        {"type":"tool_use","id":"t1","name":"read","input":{"path":"notes.txt"}}],
        "stop_reason":"tool_use","usage":{"input_tokens":3,"output_tokens":2}});
    let done = json!({"content":[{"type":"text","text":"Done."}],"stop_reason":"end_turn",
        "usage":{"input_tokens":3,"output_tokens":2}});
    let (base, seen) = serve(vec![
        (200, "application/json", call.to_string()),
        (200, "application/json", done.to_string()),
    ]);
    run(provider(&base, ProviderProtocol::Anthropic, false))
        .result
        .unwrap();
    let seen = seen.lock().unwrap();
    let assistant = &seen[1]["messages"][1];
    assert_eq!(assistant["role"], "assistant");
    assert_eq!(assistant["content"], call["content"]);
}

/// The request of one plain inference with a saved level of `high`, or none.
fn effort_request(protocol: ProviderProtocol, codex: bool, level: Option<&str>) -> Value {
    let reply = if codex {
        codex_reply(&[message("final_answer", "ok")])
    } else {
        (200, "application/json", "{}".to_string())
    };
    let (base, seen) = serve(vec![reply]);
    let mut provider = provider(&base, protocol, codex);
    if let Some(level) = level {
        provider
            .reasoning_effort
            .insert("model-x".into(), level.into());
    }
    let adapter = ProviderAdapter::new(provider, None, vec![], None);
    let _ = adapter.infer(&[ModelMessage::User("hello".into())]);
    let request = seen.lock().unwrap()[0].clone();
    request
}

#[test]
fn the_saved_thinking_level_is_sent_in_each_protocols_field() {
    use ProviderProtocol::{Anthropic, Gemini, OpenAI};
    let level = Some("high");
    assert_eq!(
        effort_request(OpenAI, true, level)["reasoning"]["effort"],
        "high"
    );
    assert_eq!(
        effort_request(OpenAI, false, level)["reasoning_effort"],
        "high"
    );
    assert_eq!(
        effort_request(Anthropic, false, level)["output_config"]["effort"],
        "high"
    );
    assert_eq!(
        effort_request(Gemini, false, level)["generationConfig"]["thinkingConfig"]["thinkingLevel"],
        "high"
    );
    for (protocol, codex) in [
        (OpenAI, true),
        (OpenAI, false),
        (Anthropic, false),
        (Gemini, false),
    ] {
        let text = effort_request(protocol, codex, None).to_string();
        assert!(
            !text.contains("effort") && !text.contains("thinkingConfig"),
            "{text}"
        );
    }
}

#[test]
fn a_refused_thinking_level_shows_the_provider_error() {
    let (base, _) = serve(vec![(
        400,
        "application/json",
        r#"{"error":{"message":"Unsupported value: 'max' is not supported for reasoning.effort."}}"#
            .to_string(),
    )]);
    let mut provider = provider(&base, ProviderProtocol::OpenAI, false);
    provider
        .reasoning_effort
        .insert("model-x".into(), "max".into());
    let adapter = ProviderAdapter::new(provider, None, vec![], None);
    let error = adapter
        .infer(&[ModelMessage::User("hello".into())])
        .map(|response| matches!(response, ModelResponse::Text(_)))
        .unwrap_err()
        .to_string();
    assert!(error.contains("Unsupported value: 'max'"), "{error}");
}

const OPENAI_CALL: &str = r#"{"choices":[{"message":{"role":"assistant","content":"I read it.","tool_calls":[{"id":"c1","type":"function","function":{"name":"read","arguments":"{\"path\":\"notes.txt\"}"}}]}}],"usage":{"prompt_tokens":10,"completion_tokens":3}}"#;
const OPENAI_ANSWER: &str = r#"{"choices":[{"message":{"role":"assistant","content":"The file says hello."}}],"usage":{"prompt_tokens":20,"completion_tokens":5}}"#;

fn controller_with_chat(label: &str, base: &str) -> (Arc<Controller>, String, String) {
    let controller = Arc::new(Controller::open_fixture(&Controller::scratch(label), 1).unwrap());
    let repo = DisposableRepo::new(label);
    std::fs::write(repo.root.join("notes.txt"), "hello from notes\n").unwrap();
    repo.git_ok(&["add", "."]);
    repo.git_ok(&["commit", "-q", "-m", "notes"]);
    let project = controller.board.create_project("demo").unwrap();
    harness::git_projects::locate(&controller.board, &project.id, repo.root.to_str().unwrap())
        .unwrap();
    std::mem::forget(repo);
    controller
        .providers
        .create_with_protocol(
            "mock",
            ProviderKind::Local,
            "model-x",
            Some(base),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    let session = controller
        .sessions
        .create("orchestrator", &project.id, "chat")
        .unwrap();
    (controller, project.id, session.id)
}

fn send(controller: &Arc<Controller>, project: &str, session: &str, text: &str) {
    let response = controller
        .chat_streaming(project, Some(session), text, None, None, &mut |_| {})
        .unwrap();
    assert!(response.error.is_none(), "{:?}", response.error);
}

#[test]
fn a_later_turn_shows_the_earlier_tool_calls_and_results() {
    let answer = || (200, "application/json", OPENAI_ANSWER.to_string());
    let (base, seen) = serve(vec![
        (200, "application/json", OPENAI_CALL.to_string()),
        answer(),
        answer(),
        answer(),
    ]);
    let (controller, project, session) = controller_with_chat("continuity-history", &base);
    send(&controller, &project, &session, "what is in notes.txt?");
    send(&controller, &project, &session, "and again?");
    send(&controller, &project, &session, "once more");
    let seen = seen.lock().unwrap();
    let messages = seen[2]["messages"].as_array().unwrap();
    let call = messages
        .iter()
        .position(|m| m["tool_calls"].is_array())
        .expect("earlier call replayed");
    assert_eq!(messages[call]["content"], "I read it.");
    assert_eq!(messages[call + 1]["role"], "tool");
    assert_eq!(
        messages[call + 1]["tool_call_id"],
        messages[call]["tool_calls"][0]["id"]
    );
    assert!(messages[call + 1]["content"]
        .as_str()
        .unwrap()
        .contains("hello from notes"));
    // The next request starts with the same bytes.
    let next = seen[3]["messages"].as_array().unwrap();
    assert_eq!(&next[1..messages.len()], &messages[1..]);
}

/// About 100 rows like a real chat: 12 turns of commentary and tool calls.
#[test]
fn a_long_chat_stays_bounded() {
    let (base, seen) = serve(vec![(200, "application/json", OPENAI_ANSWER.to_string())]);
    let (controller, project, session) = controller_with_chat("continuity-long", &base);
    let sessions = &controller.sessions;
    let body = "fn item() { /* a line of source text */ }\n".repeat(150);
    for turn in 0..12 {
        sessions
            .append(
                &session,
                "user",
                &format!("step {turn}: look at the source"),
            )
            .unwrap();
        sessions
            .append(&session, "assistant_progress", "I look at the files.")
            .unwrap();
        for file in 0..5 {
            let row = json!({"name":"read","arguments":{"path":format!("src/{turn}_{file}.rs")},"output":body});
            sessions.append(&session, "tool", &row.to_string()).unwrap();
        }
        sessions
            .append(&session, "assistant", "The files are in order.")
            .unwrap();
    }
    send(&controller, &project, &session, "summarize");
    let seen = seen.lock().unwrap();
    let request = seen[0].to_string();
    let messages = &seen[0]["messages"];
    let history: usize = messages
        .as_array()
        .unwrap()
        .iter()
        .skip(1)
        .map(|m| m.to_string().len())
        .sum();
    println!(
        "request bytes {}, messages after system {history}",
        request.len()
    );
    // The newest result is there; 250 kB of old results are not.
    assert!(request.contains("src/11_4.rs"));
    assert!(history < 130_000, "{history}");
}

#[test]
fn the_orchestrator_prompt_says_to_carry_on() {
    let prompt = include_str!("../prompts/orchestrator.md");
    assert!(prompt.contains("A step is not the goal"));
}

#[test]
fn the_store_accepts_the_higher_thinking_levels() {
    for level in ["xhigh", "max"] {
        assert!(harness::provider_config::REASONING_EFFORT_LEVELS.contains(&level));
    }
}

fn chat_reply(message: Value, finish: &str) -> (u16, &'static str, String) {
    let body = json!({"choices":[{"message":message,"finish_reason":finish}]});
    (200, "application/json", body.to_string())
}

#[test]
fn an_empty_reply_is_asked_again_and_then_fails() {
    let empty = chat_reply(json!({"role":"assistant","content":""}), "stop");
    let (base, seen) = serve(vec![empty; 6]);
    let run = run(provider(&base, ProviderProtocol::OpenAI, false));
    assert!(run.result.unwrap_err().contains("empty reply"));
    assert_eq!(seen.lock().unwrap().len(), 4);
    assert!(run.traces.contains("turn.ended"));
}

#[test]
fn a_tool_stop_without_a_call_is_asked_again() {
    let (base, seen) = serve(vec![
        chat_reply(
            json!({"role":"assistant","content":"Let me look."}),
            "tool_calls",
        ),
        chat_reply(json!({"role":"assistant","content":"Done."}), "stop"),
    ]);
    run(provider(&base, ProviderProtocol::OpenAI, false))
        .result
        .unwrap();
    assert_eq!(seen.lock().unwrap().len(), 2);
}

#[test]
fn a_content_filter_fails_at_once() {
    let (base, seen) = serve(vec![
        chat_reply(
            json!({"role":"assistant","content":""}),
            "content_filter"
        );
        3
    ]);
    let run = run(provider(&base, ProviderProtocol::OpenAI, false));
    assert!(run.result.unwrap_err().contains("refused"));
    assert_eq!(seen.lock().unwrap().len(), 1);
}

fn reasoned_call() -> (u16, &'static str, String) {
    chat_reply(
        json!({"role":"assistant","content":"","reasoning_content":"I must read.",
            "tool_calls":[{"id":"c1","type":"function","function":{"name":"read","arguments":"{\"path\":\"notes.txt\"}"}}]}),
        "tool_calls",
    )
}

#[test]
fn chat_completions_reasoning_goes_back_with_its_tool_call() {
    let done = chat_reply(json!({"role":"assistant","content":"Done."}), "stop");
    let (base, seen) = serve(vec![reasoned_call(), done]);
    run(provider(&base, ProviderProtocol::OpenAI, false))
        .result
        .unwrap();
    assert_eq!(
        seen.lock().unwrap()[1]["messages"][2]["reasoning_content"],
        "I must read."
    );
}

#[test]
fn a_server_that_refuses_the_reasoning_field_gets_the_request_without_it() {
    let refused = (
        400,
        "application/json",
        r#"{"error":{"message":"unknown field"}}"#.to_string(),
    );
    let done = chat_reply(json!({"role":"assistant","content":"Done."}), "stop");
    let (base, seen) = serve(vec![reasoned_call(), refused, reasoned_call(), done]);
    run(provider(&base, ProviderProtocol::OpenAI, false))
        .result
        .unwrap();
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 4);
    for request in &seen[2..] {
        assert!(!request["messages"]
            .to_string()
            .contains("reasoning_content"));
    }
}

#[test]
fn saved_levels_are_mapped_to_the_values_a_protocol_has() {
    use ProviderProtocol::{Anthropic, Gemini};
    for level in ["none", "minimal"] {
        let request = effort_request(Anthropic, false, Some(level));
        assert_eq!(request["output_config"]["effort"], "low");
    }
    for (level, sent) in [("none", "minimal"), ("max", "xhigh")] {
        let request = effort_request(Gemini, false, Some(level));
        assert_eq!(
            request["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            sent
        );
    }
}

#[test]
fn a_streamed_anthropic_signature_goes_back() {
    let events = [
        json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"SIG"}}),
        json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"t1","name":"read","input":{}}}),
        json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\"notes.txt\"}"}}),
        json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":2}}),
        json!({"type":"message_stop"}),
    ];
    let stream: String = events
        .iter()
        .map(|event| format!("data: {event}\n\n"))
        .collect();
    let done = json!({"content":[{"type":"text","text":"Done."}],"stop_reason":"end_turn"});
    let (base, seen) = serve(vec![
        (200, "text/event-stream", stream),
        (200, "application/json", done.to_string()),
    ]);
    run(provider(&base, ProviderProtocol::Anthropic, false))
        .result
        .unwrap();
    assert_eq!(
        seen.lock().unwrap()[1]["messages"][1]["content"],
        json!([
            {"type":"thinking","thinking":"","signature":"SIG"},
            {"type":"tool_use","id":"t1","name":"read","input":{"path":"notes.txt"}}
        ])
    );
}

#[test]
fn gemini_parts_go_back_with_their_signature_and_call_id() {
    let parts = json!([{"functionCall":{"id":"g1","name":"read","args":{"path":"notes.txt"}},"thoughtSignature":"SIG"}]);
    let call =
        json!({"candidates":[{"content":{"role":"model","parts":parts},"finishReason":"STOP"}]});
    let done =
        json!({"candidates":[{"content":{"parts":[{"text":"Done."}]},"finishReason":"STOP"}]});
    let (base, seen) = serve(vec![
        (200, "application/json", call.to_string()),
        (200, "application/json", done.to_string()),
    ]);
    run(provider(&base, ProviderProtocol::Gemini, false))
        .result
        .unwrap();
    let seen = seen.lock().unwrap();
    assert_eq!(seen[1]["contents"][1]["parts"], parts);
    assert_eq!(
        seen[1]["contents"][2]["parts"][0]["functionResponse"]["id"],
        "g1"
    );
}

#[test]
fn history_never_puts_operator_text_directly_after_a_result() {
    let (base, seen) = serve(vec![(200, "application/json", OPENAI_ANSWER.to_string())]);
    let (controller, project, session) = controller_with_chat("continuity-cut", &base);
    let sessions = &controller.sessions;
    sessions.append(&session, "user", "read it").unwrap();
    let row = json!({"name":"read","arguments":{"path":"notes.txt"},"output":"hello"});
    sessions.append(&session, "tool", &row.to_string()).unwrap();
    let asked = json!({"name":"managed_shell","arguments":{"command":"make"}});
    sessions
        .append(&session, "tool_approval", &asked.to_string())
        .unwrap();
    send(&controller, &project, &session, "go on");
    let seen = seen.lock().unwrap();
    let messages = seen[0]["messages"].as_array().unwrap();
    assert!(seen[0].to_string().contains("result not recorded"));
    let roles: Vec<_> = messages
        .iter()
        .map(|m| m["role"].as_str().unwrap())
        .collect();
    assert_eq!(
        roles[1..],
        ["user", "assistant", "tool", "tool", "assistant", "user"]
    );
}

const OPENAI_SILENT_CALL: &str = r#"{"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[{"id":"c1","type":"function","function":{"name":"read","arguments":"{\"path\":\"notes.txt\"}"}}]}}]}"#;

fn empty_reply() -> (u16, &'static str, String) {
    chat_reply(json!({"role":"assistant","content":""}), "stop")
}

fn ok_json(body: &str) -> (u16, &'static str, String) {
    (200, "application/json", body.to_string())
}

fn last_message(request: &Value) -> &Value {
    request["messages"].as_array().unwrap().last().unwrap()
}

#[test]
fn a_blank_reply_after_tool_work_is_nudged_once_and_does_not_fail_the_turn() {
    let (base, seen) = serve(vec![
        ok_json(OPENAI_SILENT_CALL),
        empty_reply(),
        empty_reply(),
        empty_reply(),
    ]);
    let run = run(provider(&base, ProviderProtocol::OpenAI, false));
    run.result.unwrap();
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 3, "one call, one blank reply, one nudge");
    assert_eq!(last_message(&seen[2])["role"], "user");
    assert!(last_message(&seen[2])["content"]
        .as_str()
        .unwrap()
        .contains("no tool call and no final answer"));
    assert!(run
        .rows
        .iter()
        .any(|(role, text)| role == "system" && text.contains("without a final answer")));
    assert!(run.traces.contains("empty_after_tools"), "{}", run.traces);
}

#[test]
fn a_follow_up_for_nothing_never_repeats_a_request_or_ends_with_the_assistant() {
    let (base, seen) = serve(vec![empty_reply(); 6]);
    run(provider(&base, ProviderProtocol::OpenAI, false))
        .result
        .unwrap_err();
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 4);
    for pair in seen.windows(2) {
        assert_ne!(pair[0]["messages"], pair[1]["messages"]);
        assert_eq!(last_message(&pair[1])["role"], "user");
    }

    let (base, seen) = serve(vec![
        chat_reply(
            json!({"role":"assistant","content":"Let me look."}),
            "tool_calls",
        ),
        chat_reply(json!({"role":"assistant","content":"Done."}), "stop"),
    ]);
    run(provider(&base, ProviderProtocol::OpenAI, false))
        .result
        .unwrap();
    assert_eq!(last_message(&seen.lock().unwrap()[1])["role"], "user");
}

#[test]
fn a_queued_message_is_delivered_after_a_blank_reply() {
    let repo = DisposableRepo::new("continuity-queued");
    let sessions = SessionRegistry::open_in_memory().unwrap();
    let session = sessions.create("worker", "project", "go").unwrap();
    sessions
        .inject(&session.id, harness::sessions::InjectionKind::Queue, "next")
        .unwrap();
    let (base, seen) = serve(vec![
        empty_reply(),
        chat_reply(json!({"role":"assistant","content":"Done."}), "stop"),
    ]);
    let provider = provider(&base, ProviderProtocol::OpenAI, false);
    let route = ProviderAdapter::route_for(&provider);
    let loop_ = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(ProviderAdapter::new(
            provider,
            None,
            vec![],
            None,
        ))]),
        ToolRegistry::builtins(),
    );
    let ctx = ToolContext {
        root: repo.root.clone(),
        workspace: Arc::new(harness::workspace::Workspace::new(repo.root.clone())),
        card_id: session.id.clone(),
        owner: "tester".into(),
        services: ToolServices::default(),
        board: None,
        journal: None,
    };
    loop_
        .run_with(
            "go",
            ProjectPolicy {
                inference: route,
                local_only: false,
                offline: false,
            },
            &ctx,
            RunOptions {
                sessions: Some(&sessions),
                session_id: Some(&session.id),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(seen.lock().unwrap().len(), 2);
    assert_eq!(last_message(&seen.lock().unwrap()[1])["content"], "next");
}

/// A session that holds `rows`, then one more chat turn. Returns that request.
fn next_request(label: &str, rows: &[(&str, Value)]) -> Value {
    let (base, seen) = serve(vec![ok_json(OPENAI_ANSWER)]);
    let (controller, project, session) = controller_with_chat(label, &base);
    for (role, row) in rows {
        let text = row.as_str().map_or_else(|| row.to_string(), str::to_owned);
        controller.sessions.append(&session, role, &text).unwrap();
    }
    send(&controller, &project, &session, "go on");
    let request = seen.lock().unwrap()[0].clone();
    request
}

fn tool_row(name: &str, argument: &str, output: &str) -> Value {
    json!({"name":name,"arguments":{"path":argument},"output":output})
}

#[test]
fn tool_rows_that_the_operator_ran_are_not_replayed() {
    let mut marked = tool_row("read", "MARKED", "x");
    marked["origin"] = json!("operator");
    let request = next_request(
        "continuity-operator",
        &[
            ("user", json!("look")),
            ("tool", marked),
            ("assistant", json!("Seen.")),
            ("user", json!("@read it")),
            ("assistant", json!("Run.")),
            (
                "tool_approval",
                json!({"name":"read","arguments":{"path":"ASKED"}}),
            ),
            ("tool", tool_row("read", "OLDROW", "x")),
        ],
    )
    .to_string();
    for absent in ["MARKED", "OLDROW", "ASKED"] {
        assert!(!request.contains(absent), "{absent}: {request}");
    }

    let (base, _) = serve(vec![ok_json(OPENAI_ANSWER); 3]);
    let (controller, project, session) = controller_with_chat("continuity-mark", &base);
    send(
        &controller,
        &project,
        &session,
        r#"@read {"path":"notes.txt"}"#,
    );
    let rows = controller.sessions.transcript(&session).unwrap();
    let row = rows
        .iter()
        .find(|row| row.role == "tool")
        .expect("tool row");
    let row: Value = serde_json::from_str(&row.text).unwrap();
    assert_eq!(row["origin"], "operator");
}

#[test]
fn private_tools_keep_their_arguments_out_of_the_history() {
    let request = next_request(
        "continuity-private",
        &[
            ("user", json!("look")),
            ("tool", tool_row("secret_request", "PRIVATE1", "x")),
            ("tool", tool_row("event_memory_search", "PRIVATE2", "x")),
            ("assistant", json!("Seen.")),
        ],
    )
    .to_string();
    assert!(!request.contains("PRIVATE"), "{request}");
}

#[test]
fn steps_without_text_stay_apart() {
    let (base, seen) = serve(vec![
        ok_json(OPENAI_SILENT_CALL),
        ok_json(&OPENAI_SILENT_CALL.replace("\"c1\"", "\"c2\"")),
        ok_json(OPENAI_ANSWER),
        ok_json(OPENAI_ANSWER),
    ]);
    let (controller, project, session) = controller_with_chat("continuity-steps", &base);
    send(&controller, &project, &session, "read twice");
    send(&controller, &project, &session, "go on");
    let seen = seen.lock().unwrap();
    let calls: Vec<usize> = seen[3]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|message| message["tool_calls"].as_array().map(Vec::len))
        .collect();
    assert_eq!(calls, [1, 1]);
}

fn api(controller: &Arc<Controller>, method: &str, path: &str, body: Value) -> Value {
    let (status, body) = Api::new(controller.clone()).handle(method, path, &body.to_string());
    assert!(status < 300, "{method} {path}: {status} {body}");
    serde_json::from_str(&body).unwrap()
}

/// A chat in a specialist profile with a memory result and an ACP result,
/// then switched to General.
#[test]
fn another_profile_gets_only_the_text_of_earlier_turns() {
    let (base, seen) = serve(vec![ok_json(OPENAI_ANSWER); 2]);
    let (controller, project, _) = controller_with_chat("continuity-profile", &base);
    let specialist = api(
        &controller,
        "POST",
        &format!("/api/projects/{project}/profiles"),
        json!({"name":"Research"}),
    );
    let session = api(
        &controller,
        "POST",
        "/api/sessions",
        json!({"project":project,"goal":"chat","profile_id":specialist["id"]}),
    );
    let session = session["id"].as_str().unwrap().to_owned();
    let sessions = &controller.sessions;
    sessions.append(&session, "user", "remember").unwrap();
    let row =
        json!({"name":"memory","arguments":{"text":"SPECIALIST-ARG"},"output":"SPECIALIST-SECRET"});
    sessions
        .append(&session, "assistant_progress", "SPECIALIST-PROGRESS")
        .unwrap();
    sessions.append(&session, "tool", &row.to_string()).unwrap();
    sessions.append(&session, "assistant", "Noted.").unwrap();
    sessions
        .set_status(&session, harness::sessions::SessionStatus::Completed)
        .unwrap();
    api(
        &controller,
        "PUT",
        &format!("/api/sessions/{session}/profile"),
        json!({"profile_id":"general"}),
    );
    send(&controller, &project, &session, "what did you do?");
    let request = seen.lock().unwrap()[0].to_string();
    assert!(request.contains("Noted."), "{request}");
    assert!(!request.contains("SPECIALIST-"), "{request}");

    let request = next_request(
        "continuity-acp",
        &[
            ("user", json!("use the other agent")),
            ("tool", json!({"name":"Run","tool_call_id":"a1","status":"completed","output":"ACP-SECRET"})),
            ("assistant", json!("Noted.")),
        ],
    )
    .to_string();
    assert!(!request.contains("ACP-SECRET"), "{request}");
}

#[test]
fn a_self_managed_context_gets_much_less_of_the_earlier_traffic() {
    let (base, seen) = serve(vec![ok_json(OPENAI_ANSWER); 2]);
    let (controller, project, _) = controller_with_chat("continuity-managed", &base);
    let profile = api(
        &controller,
        "POST",
        &format!("/api/projects/{project}/profiles"),
        json!({"name":"Managed","context_mode":"self_managed"}),
    );
    let session = api(
        &controller,
        "POST",
        "/api/sessions",
        json!({"project":project,"goal":"chat","profile_id":profile["id"]}),
    );
    let session = session["id"].as_str().unwrap().to_owned();
    let sessions = &controller.sessions;
    sessions.append(&session, "user", "read").unwrap();
    for n in 0..40 {
        let row = tool_row("read", &format!("f{n}"), &"a line of text\n".repeat(130));
        sessions.append(&session, "tool", &row.to_string()).unwrap();
    }
    sessions.append(&session, "assistant", "Read.").unwrap();
    send(&controller, &project, &session, "go on");
    let request = seen.lock().unwrap()[0].clone();
    let traffic: usize = request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "tool" || message["tool_calls"].is_array())
        .map(|message| message.to_string().len())
        .sum();
    assert!(traffic < 16_000, "{traffic}");
}

#[test]
fn a_blank_reply_to_a_correction_ends_with_the_first_reply() {
    const BAD: &str = "Here.\n```openui-lang\nroot = Stack([a])\n```";
    let (base, _) = serve(
        std::iter::once(chat_reply(
            json!({"role":"assistant","content":BAD}),
            "stop",
        ))
        .chain(vec![empty_reply(); 5])
        .collect(),
    );
    let (controller, project, session) = controller_with_chat("continuity-correct", &base);
    let response = controller
        .chat_streaming(&project, Some(&session), "show it", None, None, &mut |_| {})
        .unwrap();
    assert!(response.error.is_none(), "{:?}", response.error);
    assert_eq!(response.text, BAD);
}

#[test]
fn another_400_is_not_reported_as_a_refused_thinking_level() {
    let (base, _) = serve(vec![(
        400,
        "application/json",
        r#"{"error":{"message":"The reasoning_content of earlier turns is required."}}"#
            .to_string(),
    )]);
    let mut provider = provider(&base, ProviderProtocol::OpenAI, false);
    provider
        .reasoning_effort
        .insert("model-x".into(), "high".into());
    let error = ProviderAdapter::new(provider, None, vec![], None)
        .infer(&[ModelMessage::User("hello".into())])
        .unwrap_err()
        .to_string();
    assert!(!error.contains("thinking level"), "{error}");
}
