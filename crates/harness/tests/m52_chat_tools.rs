//! Chat runs the agent loop: the model receives native schemas for the tools
//! the orchestrator may use, calls them, and answers from the results. Tool
//! calls and results stream as events.

use harness::chat_model::ChatEvent;
use harness::controller::Controller;
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
use harness::server::Api;
use harness::tool_permissions::{PermissionSet, ToolPermission, ToolRule};
use harness::tool_text::{exact, prose};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tiny_http::{Header, Response, Server};

/// Answer successive requests with `replies` in order, recording each body.
fn serve(replies: Vec<impl Into<String>>) -> (String, Arc<Mutex<Vec<Value>>>) {
    let replies: Vec<String> = replies.into_iter().map(Into::into).collect();
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    std::thread::spawn(move || {
        for reply in replies {
            let Ok(mut request) = server.recv() else {
                return;
            };
            let mut body = String::new();
            let _ = request.as_reader().read_to_string(&mut body);
            sink.lock()
                .unwrap()
                .push(serde_json::from_str(&body).unwrap_or(Value::Null));
            let _ = request.respond(Response::from_string(reply).with_header(
                Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap(),
            ));
        }
    });
    (base, seen)
}

const CALL_READ: &str = r#"{"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[{"id":"c1","type":"function","function":{"name":"read","arguments":"{\"path\":\"notes.txt\"}"}}]}}],"usage":{"prompt_tokens":10,"completion_tokens":3}}"#;
const ANSWER: &str = r#"{"choices":[{"message":{"role":"assistant","content":"The file says hello."}}],"usage":{"prompt_tokens":20,"completion_tokens":5}}"#;

fn controller_with_project(label: &str, base: &str) -> (Arc<Controller>, String) {
    let (controller, project) = controller_project(label);
    mock_provider(&controller, base);
    (controller, project)
}

fn controller_project(label: &str) -> (Arc<Controller>, String) {
    let controller = Arc::new(Controller::open_fixture(&Controller::scratch(label), 1).unwrap());
    let repo = harness::fixture::DisposableRepo::new(label);
    std::fs::write(repo.root.join("notes.txt"), "hello from notes\n").unwrap();
    repo.git_ok(&["add", "."]);
    repo.git_ok(&["commit", "-q", "-m", "notes"]);
    let project = controller.board.create_project("demo").unwrap();
    harness::git_projects::locate(&controller.board, &project.id, repo.root.to_str().unwrap())
        .unwrap();
    std::mem::forget(repo);
    (controller, project.id)
}

fn mock_provider(controller: &Controller, base: &str) {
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
}

#[test]
fn chat_model_calls_a_tool_and_answers_from_its_result() {
    let (base, seen) = serve(vec![CALL_READ, ANSWER]);
    let (controller, project) = controller_with_project("m52-call", &base);
    let mut events = Vec::new();
    let response = controller
        .chat_streaming(
            &project,
            None,
            "what is in notes.txt?",
            None,
            None,
            &mut |e| events.push(e),
        )
        .unwrap();
    assert!(response.error.is_none(), "{:?}", response.error);
    assert_eq!(response.text, "The file says hello.");
    assert_eq!(response.tool_calls, vec!["read".to_string()]);

    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 2, "one turn to call, one to answer");
    // The first request offered native tool schemas.
    let names: Vec<&str> = requests[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["function"]["name"].as_str())
        .collect();
    assert!(names.contains(&"read"), "{names:?}");
    // The second request carries the call and its real result.
    let messages = requests[1]["messages"].as_array().unwrap();
    let call = messages
        .iter()
        .find(|m| m["role"] == "assistant" && m["tool_calls"].is_array())
        .expect("assistant tool call replayed");
    assert_eq!(call["tool_calls"][0]["id"], "c1");
    let result = messages
        .iter()
        .find(|m| m["role"] == "tool")
        .expect("tool result sent back");
    assert_eq!(result["tool_call_id"], "c1");
    assert!(
        result["content"]
            .as_str()
            .unwrap()
            .contains("hello from notes"),
        "{result}"
    );

    assert!(events
        .iter()
        .any(|e| matches!(e, ChatEvent::ToolCall { name, .. } if name == "read")));
    assert!(events.iter().any(
        |e| matches!(e, ChatEvent::ToolResult { output, .. } if output.contains("hello from notes"))
    ));
}

/// Interactive chat has no turn, time or cost limit of its own. The operator
/// stops it with Stop. Only card runs use the project run budget.
#[test]
fn a_chat_turn_with_thirty_tool_calls_finishes_normally() {
    let mut replies: Vec<String> = (0..30)
        .map(|n| CALL_READ.replace("\"c1\"", &format!("\"call-{n}\"")))
        .collect();
    replies.push(ANSWER.to_string());
    let (base, seen) = serve(replies);
    let (controller, project) = controller_with_project("m52-many-turns", &base);
    let response = controller
        .chat_streaming(
            &project,
            None,
            "read notes.txt again and again",
            None,
            None,
            &mut |_| {},
        )
        .unwrap();
    assert!(response.error.is_none(), "{:?}", response.error);
    assert_eq!(response.text, "The file says hello.");
    assert_eq!(response.tool_calls.len(), 30);
    assert_eq!(seen.lock().unwrap().len(), 31);
}

#[test]
fn a_denied_tool_is_not_offered_to_the_model() {
    let (base, seen) = serve(vec![ANSWER]);
    let (controller, project) = controller_with_project("m52-deny", &base);
    controller
        .permissions
        .set(
            "orchestrator",
            &PermissionSet {
                order: None,
                default: ToolPermission::Allow,
                rules: vec![ToolRule::legacy("managed_shell", ToolPermission::Deny)],
            },
        )
        .unwrap();
    let response = controller
        .chat(&project, None, "hello", None, None)
        .unwrap();
    assert!(response.error.is_none(), "{:?}", response.error);
    let requests = seen.lock().unwrap();
    let names: Vec<&str> = requests[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["function"]["name"].as_str())
        .collect();
    assert!(!names.contains(&"managed_shell"), "{names:?}");
    assert!(!names.contains(&"resource_run"), "{names:?}");
    assert!(names.contains(&"read"), "{names:?}");
}

const CALL_MISSING: &str = r#"{"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[{"id":"c9","type":"function","function":{"name":"read","arguments":"{\"path\":\"missing.txt\"}"}}]}}]}"#;
const RECOVER: &str =
    r#"{"choices":[{"message":{"role":"assistant","content":"That file does not exist."}}]}"#;

#[test]
fn a_failing_tool_returns_its_error_to_the_model() {
    let (base, seen) = serve(vec![CALL_MISSING, RECOVER]);
    let (controller, project) = controller_with_project("m52-error", &base);
    let response = controller
        .chat(&project, None, "read missing.txt", None, None)
        .unwrap();
    assert!(response.error.is_none(), "{:?}", response.error);
    assert_eq!(response.text, "That file does not exist.");
    let requests = seen.lock().unwrap();
    let result = requests[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "tool")
        .expect("the error went back as a tool result");
    assert!(
        result["content"].as_str().unwrap().starts_with("error:"),
        "{result}"
    );
}

const CALL_TWO: &str = r#"{"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[{"id":"p1","type":"function","function":{"name":"board_inspect","arguments":"{}"}},{"id":"p2","type":"function","function":{"name":"read","arguments":"{\"path\":\"notes.txt\"}"}}]}}]}"#;
const DONE: &str = r#"{"choices":[{"message":{"role":"assistant","content":"done"}}]}"#;

/// Parallel calls run with the real context: board tools work in a batch, and
/// board_inspect without a card lists the project's cards.
#[test]
fn parallel_tool_calls_keep_board_and_services() {
    let (base, seen) = serve(vec![CALL_TWO, DONE]);
    let (controller, project) = controller_with_project("m52-parallel", &base);
    controller
        .board
        .create_card(&project, "visible card", "body", 3, &[])
        .unwrap();
    let response = controller
        .chat(&project, None, "list cards and read notes", None, None)
        .unwrap();
    assert!(response.error.is_none(), "{:?}", response.error);
    let requests = seen.lock().unwrap();
    let results: Vec<&str> = requests[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "tool")
        .filter_map(|m| m["content"].as_str())
        .collect();
    assert_eq!(results.len(), 2, "{results:?}");
    assert!(results[0].contains("visible card"), "{results:?}");
    assert!(results[1].contains("hello from notes"), "{results:?}");
}

/// An Ask-gated tool in chat emits an approval event with the request id the
/// operator approves; the call then runs within the same answer.
#[test]
fn an_ask_gated_tool_waits_for_approval_in_chat() {
    let (base, _seen) = serve(vec![CALL_READ, ANSWER]);
    let (controller, project) = controller_with_project("m52-ask", &base);
    controller
        .permissions
        .set(
            "orchestrator",
            &PermissionSet {
                order: None,
                default: ToolPermission::Allow,
                rules: vec![ToolRule::legacy("read", ToolPermission::Ask)],
            },
        )
        .unwrap();
    let approver = Arc::clone(&controller);
    let mut events = Vec::new();
    let response = controller
        .chat_streaming(&project, None, "read notes", None, None, &mut |event| {
            if let ChatEvent::AwaitingApproval { request_id, .. } = &event {
                approver.permissions.approve(request_id).unwrap();
            }
            events.push(event);
        })
        .unwrap();
    assert!(response.error.is_none(), "{:?}", response.error);
    assert_eq!(response.text, "The file says hello.");
    assert!(events
        .iter()
        .any(|e| matches!(e, ChatEvent::AwaitingApproval { name, .. } if name == "read")));
    assert!(events.iter().any(
        |e| matches!(e, ChatEvent::ToolResult { output, .. } if output.contains("hello from notes"))
    ));
}

/// A recorded chat session keeps each tool call with its result.
#[test]
fn a_recorded_chat_session_keeps_tool_rows() {
    let (base, _seen) = serve(vec![CALL_READ, ANSWER]);
    let (controller, project) = controller_with_project("m52-record", &base);
    let session = controller
        .sessions
        .create("orchestrator", &project, "Operator chat")
        .unwrap();
    let response = controller
        .chat(&project, Some(&session.id), "read notes", None, None)
        .unwrap();
    assert!(response.error.is_none(), "{:?}", response.error);
    let entries = controller.sessions.transcript(&session.id).unwrap();
    let roles: Vec<&str> = entries.iter().map(|e| e.role.as_str()).collect();
    assert_eq!(roles[..3], ["user", "tool", "assistant"], "{entries:?}");
    let row: Value = serde_json::from_str(&entries[1].text).unwrap();
    assert_eq!(row["name"], "read");
    assert_eq!(row["arguments"]["path"], "notes.txt");
    assert!(row["output"].as_str().unwrap().contains("hello from notes"));
}

#[test]
fn tool_text_exact_views_preserve_untyped_output_and_tool_arguments() {
    let path = "notes\u{202e}.txt";
    let (base, seen) = serve(vec![
        json!({"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[
            {"id":"p1","type":"function","function":{"name":"board_inspect","arguments":"{}"}},
            {"id":"p2","type":"function","function":{"name":"read","arguments":json!({"path":path}).to_string()}}
        ]}}]}).to_string(),
        DONE.to_owned(),
    ]);
    let (controller, project) = controller_with_project("m52-tool-text", &base);
    let checkout = controller.board.project(&project).unwrap();
    let checkout = std::path::Path::new(checkout.directory.as_deref().unwrap());
    std::fs::write(checkout.join(path), "exact filename\n").unwrap();
    let visible = "العربية فارسی\u{200c}中文 e\u{301} 👩\u{200d}💻 ✈\u{fe0f}";
    let title = format!("{visible} \u{0085}\u{202e}\\u202e");
    controller
        .board
        .create_card(&project, &title, "body", 3, &[])
        .unwrap();
    let session = controller
        .sessions
        .create("orchestrator", &project, "Operator chat")
        .unwrap();

    let api = Api::new(controller.clone());
    let mut stream = Vec::new();
    api.stream_chat(
        &json!({"project_id":project, "session_id":session.id, "input":"list cards and read notes"})
            .to_string(),
        &mut |frame| stream.push(frame.to_owned()),
    )
    .unwrap();
    let tool_frame = |event, id| {
        let prefix = format!("event: {event}\ndata: ");
        stream
            .iter()
            .filter_map(|frame| frame.strip_prefix(&prefix))
            .map(|data| serde_json::from_str::<Value>(data).unwrap())
            .find(|event| event["id"] == id)
            .unwrap()
    };
    let rows = controller.sessions.transcript(&session.id).unwrap();
    let recorded: Vec<Value> = rows
        .into_iter()
        .filter(|row| row.role == "tool")
        .map(|row| serde_json::from_str(&row.text).unwrap())
        .collect();
    let raw = recorded[0]["output"].as_str().unwrap();
    assert!(raw.contains(&title), "{raw:?}");
    let expected = raw.replace(&title, &format!(r"{visible} \u0085\u202e\\u202e"));
    let requests = seen.lock().unwrap();
    let model_tool = |id| {
        requests[1]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message["role"] == "tool" && message["tool_call_id"] == id)
            .unwrap()["content"]
            .as_str()
            .unwrap()
    };
    assert_eq!(model_tool("p1"), expected);
    assert_eq!(tool_frame("tool_result", "p1")["output"], raw);
    assert!(stream
        .iter()
        .filter(|frame| frame.starts_with("event: tool_result\n"))
        .all(|frame| !frame.contains(['\u{0085}', '\u{202e}'])));
    assert_eq!(tool_frame("tool_result", "p1")["truncated"], false);
    assert!(model_tool("p2").contains("exact filename"));
    assert_eq!(model_tool("p2"), recorded[1]["output"]);
    assert_eq!(
        tool_frame("tool_result", "p2")["output"],
        recorded[1]["output"]
    );
    assert_eq!(
        tool_frame("tool_call", "p2")["arguments"],
        json!({"path":path})
    );
    assert_eq!(recorded[1]["arguments"], json!({"path":path}));
}

#[test]
fn tool_text_json_keeps_selected_scalars_in_values() {
    let (controller, project) = controller_project("m52-tool-json");
    let title = "json \u{202e}\u{007f}\\u202e";
    let card = controller
        .board
        .create_card(&project, title, "body", 3, &[])
        .unwrap();
    let (base, seen) = serve(vec![
        json!({"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[
            {"id":"structured","type":"function","function":{"name":"board_inspect","arguments":json!({"card_id":card.id}).to_string()}}
        ]}}]}).to_string(),
        DONE.to_owned(),
    ]);
    mock_provider(&controller, &base);
    let session = controller
        .sessions
        .create("orchestrator", &project, "Operator chat")
        .unwrap();
    let api = Api::new(controller.clone());
    let mut wire = String::new();
    api.stream_chat(
        &json!({"project_id":project, "session_id":session.id, "input":"inspect card"}).to_string(),
        &mut |frame| {
            if let Some(data) = frame.strip_prefix("event: tool_result\ndata: ") {
                wire = data.to_owned();
            }
        },
    )
    .unwrap();
    let requests = seen.lock().unwrap();
    let result = requests[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "tool")
        .unwrap();
    let preview = result["content"].as_str().unwrap();
    assert!(preview.contains(r"json \u202e\u007f\\u202e"), "{preview:?}");
    assert!(!wire.contains(['\u{202e}', '\u{007f}']));
    let data: Value = serde_json::from_str(preview).unwrap();
    assert_eq!(data["title"], title);
    let entries = controller.sessions.transcript(&session.id).unwrap();
    let raw = entries.iter().find(|entry| entry.role == "tool").unwrap();
    let row: Value = serde_json::from_str(&raw.text).unwrap();
    let raw = row["output"].as_str().unwrap();
    assert!(raw.contains("json \u{202e}\u{007f}"));
    assert_eq!(serde_json::from_str::<Value>(&wire).unwrap()["output"], raw);
    assert_eq!(data, serde_json::from_str::<Value>(raw).unwrap());
}

#[test]
fn tool_text_preserves_language_and_whitespace_in_prose() {
    let raw = "\u{0000}中文 العربية فارسی\u{200c} e\u{301} 👩\u{200d}💻 ✈\u{fe0f}\t\r\n\u{001b}\u{200b}\u{2067}\u{2069}\u{feff}end";
    assert_eq!(
        prose(raw),
        "中文 العربية فارسی\u{200c} e\u{301} 👩\u{200d}💻 ✈\u{fe0f}\t\nend"
    );
    let view = exact(raw);
    assert!(view.contains("\\u000d\n\\u001b\\u200b\\u2067\\u2069\\ufeff"));
    assert_eq!(exact(&view), view);
}

#[test]
fn tool_text_keeps_json_keys_values_and_number_spellings() {
    let raw = "{\r\n \"a\u{202e}\": \"b\u{0085}\\\\u202e\\u0000\", \"n\": 1e+400 }";
    let view = exact(raw);
    assert_eq!(
        view,
        "{\n \"a\\u202e\": \"b\\u0085\\\\u202e\\u0000\", \"n\": 1e+400 }"
    );
    assert_eq!(exact(&view), view);
}
