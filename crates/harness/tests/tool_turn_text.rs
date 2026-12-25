//! Text that a model writes next to its tool calls stays in the history of the
//! run and in the transcript. The next chat turn replays it with its calls.

use harness::controller::Controller;
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

const PLAN: &str = "I read the data file first.";

fn run(protocol: ProviderProtocol, replies: [Value; 4]) -> (Vec<Value>, Vec<(String, String)>) {
    let repo = harness::fixture::DisposableRepo::new("tool-turn-text");
    repo.write("data.txt", "payload");
    let dir = Controller::scratch("tool-turn-text");
    let controller = Arc::new(Controller::open_fixture(&dir, 1).unwrap());
    let project = controller.board.create_project("demo").unwrap();
    harness::git_projects::locate(&controller.board, &project.id, repo.root.to_str().unwrap())
        .unwrap();
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    controller
        .providers
        .create_with_protocol(
            "mock",
            ProviderKind::Local,
            "model-x",
            Some(&base),
            AuthSource::None,
            protocol,
        )
        .unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    std::thread::spawn(move || {
        for reply in replies {
            let Some(mut request) = server
                .recv_timeout(std::time::Duration::from_secs(60))
                .unwrap()
            else {
                return;
            };
            let body: Value = serde_json::from_reader(request.as_reader()).unwrap();
            sink.lock().unwrap().push(body);
            request
                .respond(tiny_http::Response::from_string(reply.to_string()))
                .unwrap();
        }
    });
    let session = controller
        .sessions
        .create("orchestrator", &project.id, "read the data")
        .unwrap();
    for (turn, expected) in [("Read the data file", "done"), ("Thank you", "welcome")] {
        let reply = controller
            .chat(&project.id, Some(&session.id), turn, None, None)
            .unwrap();
        assert_eq!(reply.text, expected, "{:?}", reply.error);
    }
    let rows = controller
        .sessions
        .transcript(&session.id)
        .unwrap()
        .into_iter()
        .filter(|row| ["assistant_progress", "tool", "assistant"].contains(&row.role.as_str()))
        .map(|row| (row.role, row.text))
        .collect();
    let requests = seen.lock().unwrap().clone();
    (requests, rows)
}

/// The transcript has one progress row before the tool row of its turn. A turn
/// with blank text adds no row.
fn check_rows(rows: &[(String, String)]) {
    let roles: Vec<&str> = rows.iter().map(|(role, _)| role.as_str()).collect();
    assert_eq!(
        roles,
        [
            "assistant_progress",
            "tool",
            "tool",
            "assistant",
            "assistant"
        ],
        "{rows:?}"
    );
    assert_eq!(rows[0].1, PLAN);
}

fn check_requests(requests: &[Value]) {
    assert_eq!(requests.len(), 4);
    assert!(
        requests[3].to_string().contains(PLAN),
        "the next chat turn must replay the progress text: {}",
        requests[3]
    );
}

#[test]
fn openai_requests_keep_the_text_with_its_tool_calls() {
    let call = |id: &str, text: &str| {
        json!({"choices":[{"message":{"role":"assistant","content":text,"tool_calls":[
            {"id":id,"type":"function","function":{"name":"read","arguments":json!({"path":"data.txt"}).to_string()}}
        ]}}]})
    };
    let answer = |text: &str| json!({"choices":[{"message":{"role":"assistant","content":text}}]});
    let (requests, rows) = run(
        ProviderProtocol::OpenAI,
        [
            call("c1", PLAN),
            call("c2", "\n\n"),
            answer("done"),
            answer("welcome"),
        ],
    );
    let messages = requests[1]["messages"].as_array().unwrap();
    let turn = messages
        .iter()
        .find(|message| message["tool_calls"].is_array())
        .unwrap();
    assert_eq!(turn["content"], PLAN, "{turn}");
    // Older messages never change.
    let later = requests[2]["messages"].as_array().unwrap();
    let older = &messages[..=messages.iter().position(|m| m["role"] == "tool").unwrap()];
    assert_eq!(&later[..older.len()], older);
    check_requests(&requests);
    check_rows(&rows);
}

#[test]
fn anthropic_requests_keep_the_text_with_its_tool_calls() {
    let call = |id: &str, text: &str| {
        json!({"content":[{"type":"text","text":text},
            {"type":"tool_use","id":id,"name":"read","input":{"path":"data.txt"}}],
            "stop_reason":"tool_use"})
    };
    let answer =
        |text: &str| json!({"content":[{"type":"text","text":text}],"stop_reason":"end_turn"});
    let (requests, rows) = run(
        ProviderProtocol::Anthropic,
        [
            call("t1", PLAN),
            call("t2", "\n\n"),
            answer("done"),
            answer("welcome"),
        ],
    );
    let turn = requests[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "assistant")
        .unwrap();
    assert_eq!(turn["content"][0]["text"], PLAN, "{turn}");
    assert_eq!(turn["content"][1]["type"], "tool_use", "{turn}");
    check_requests(&requests);
    check_rows(&rows);
}

#[test]
fn gemini_requests_keep_the_text_with_its_tool_calls() {
    let reply = |parts: Value| json!({"candidates":[{"content":{"role":"model","parts":parts},"finishReason":"STOP"}]});
    let call = |text: &str| {
        reply(json!([{"text":text},{"functionCall":{"name":"read","args":{"path":"data.txt"}}}]))
    };
    let (requests, rows) = run(
        ProviderProtocol::Gemini,
        [
            call(PLAN),
            call("\n\n"),
            reply(json!([{"text":"done"}])),
            reply(json!([{"text":"welcome"}])),
        ],
    );
    let turn = requests[1]["contents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|content| content["role"] == "model")
        .unwrap();
    assert_eq!(turn["parts"][0]["text"], PLAN, "{turn}");
    assert!(turn["parts"][1]["functionCall"].is_object(), "{turn}");
    check_requests(&requests);
    check_rows(&rows);
}
