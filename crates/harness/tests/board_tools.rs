use harness::controller::Controller;
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
use serde_json::{json, Value};
use std::sync::mpsc;
use tiny_http::{Header, Response, Server};

fn model(replies: impl IntoIterator<Item = Value>) -> (String, mpsc::Receiver<Value>) {
    let server = Server::http("127.0.0.1:0").unwrap();
    let url = format!("http://{}", server.server_addr());
    let (send, receive) = mpsc::channel();
    let replies: Vec<_> = replies.into_iter().collect();
    std::thread::spawn(move || {
        for reply in replies {
            let mut request = server.recv().unwrap();
            let body = serde_json::from_reader(request.as_reader()).unwrap();
            let _ = send.send(body);
            request
                .respond(
                    Response::from_string(reply.to_string()).with_header(
                        Header::from_bytes("Content-Type", "application/json").unwrap(),
                    ),
                )
                .unwrap();
        }
    });
    (url, receive)
}

fn fixture(url: &str) -> (Controller, String) {
    let controller = Controller::open_fixture(&Controller::scratch("board-tools"), 1).unwrap();
    let project = controller.board.create_project("Demo").unwrap().id;
    controller
        .providers
        .create_with_protocol(
            "mock",
            ProviderKind::Local,
            "model",
            Some(url),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    (controller, project)
}

fn call(id: &str, name: &str, arguments: Value) -> Value {
    json!({"choices":[{"message":{"tool_calls":[{
        "id":id,"type":"function","function":{"name":name,"arguments":arguments.to_string()}
    }]}}]})
}

fn answer() -> Value {
    json!({"choices":[{"message":{"content":"Done"}}]})
}

fn outcome(request: &Value) -> &str {
    request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|m| m["role"] == "tool")
        .expect("model receives a tool result")["content"]
        .as_str()
        .unwrap()
}

#[test]
fn chat_plan_mode_hides_and_denies_workspace_writes() {
    let (url, requests) = model([
        call(
            "c1",
            "attributed_edit",
            json!({"path":"new.txt","text":"no"}),
        ),
        answer(),
    ]);
    let (controller, project) = fixture(&url);
    controller
        .board
        .set_project_settings(
            &project,
            &harness::sandbox::ProjectSettings {
                plan_mode: true,
                ..Default::default()
            },
        )
        .unwrap();
    let response = controller
        .chat(&project, None, "Plan the change", None, None)
        .unwrap();
    assert!(response.error.is_none(), "{:?}", response.error);
    assert_eq!(
        response.text, "Done",
        "plain text is valid in chat plan mode"
    );
    let initial = requests.recv().unwrap();
    let result = requests.recv().unwrap();
    assert!(
        outcome(&result).contains("plan mode: read only"),
        "{}",
        outcome(&result)
    );
    let tools = initial["tools"].as_array().unwrap();
    assert!(tools.iter().any(|t| t["function"]["name"] == "read"));
    assert!(!tools
        .iter()
        .any(|t| t["function"]["name"] == "attributed_edit"));
}
