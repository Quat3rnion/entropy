//! Chat runs the agent loop: the model receives native schemas for the tools
//! the orchestrator may use, calls them, and answers from the results. Tool
//! calls and results stream as events.

use harness::chat_model::ChatEvent;
use harness::controller::Controller;
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
use harness::tool_permissions::{PermissionSet, ToolPermission, ToolRule};
use serde_json::Value;
use std::io::Read;
use std::sync::{Arc, Mutex};
use tiny_http::{Header, Response, Server};

/// Answer successive requests with `replies` in order, recording each body.
fn serve(replies: Vec<&'static str>) -> (String, Arc<Mutex<Vec<Value>>>) {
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
    let controller = Arc::new(Controller::open(&Controller::scratch(label), 1).unwrap());
    let repo = harness::fixture::DisposableRepo::new(label);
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
    (controller, project.id)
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

#[test]
fn a_denied_tool_is_not_offered_to_the_model() {
    let (base, seen) = serve(vec![ANSWER]);
    let (controller, project) = controller_with_project("m52-deny", &base);
    controller
        .permissions
        .set(
            "orchestrator",
            &PermissionSet {
                default: ToolPermission::Allow,
                rules: vec![ToolRule {
                    pattern: "managed_shell".to_string(),
                    permission: ToolPermission::Deny,
                }],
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
                default: ToolPermission::Allow,
                rules: vec![ToolRule {
                    pattern: "read".to_string(),
                    permission: ToolPermission::Ask,
                }],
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
