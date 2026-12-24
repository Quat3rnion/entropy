use entropy_client::{
    Auth, Chat, ChatEvent, Client, NewCard, NewProject, NewSession, SessionStatus,
};
use harness::controller::Controller;
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
use harness::server::Api;
use harness::tool_permissions::{PermissionSet, ToolPermission, ToolRule};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{mpsc, Arc};
use std::time::Duration;
use tiny_http::{Request, Response, Server};

const WAIT: Duration = Duration::from_secs(60);

#[test]
fn acp_is_a_cli_subcommand() {
    let output = Command::new(env!("CARGO_BIN_EXE_entropy-cli"))
        .args(["acp", "--help"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

struct Scratch {
    controller: Arc<Controller>,
    dir: PathBuf,
    project: String,
    provider: String,
    url: String,
    token: String,
}

impl Scratch {
    fn new(provider_url: &str, model: &str) -> Self {
        let dir = Controller::scratch("m95-acp");
        let controller = Arc::new(Controller::open_fixture(&dir, 1).unwrap());
        let project = controller.board.create_project("m95").unwrap().id;
        let provider = controller
            .providers
            .create_with_protocol(
                "M95 Local",
                ProviderKind::Local,
                model,
                Some(provider_url),
                AuthSource::None,
                ProviderProtocol::OpenAI,
            )
            .unwrap()
            .id;
        let agent = controller.agents.global().unwrap().name;
        let mut rules = PermissionSet::new(ToolPermission::Allow);
        rules
            .rules
            .push(ToolRule::legacy("editor_read", ToolPermission::Ask));
        controller.permissions.set(&agent, &rules).unwrap();
        let api = Arc::new(Api::new(controller.clone()));
        let (code, body) = api.handle(
            "POST",
            "/api/auth/setup",
            r#"{"name":"m95","password":"m95-fixture-password"}"#,
        );
        assert_eq!(code, 200);
        let token = serde_json::from_str::<Value>(&body).unwrap()["token"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(
            api.handle_with_auth(
                "PUT",
                "/api/auth/settings",
                r#"{"required":true}"#,
                Some(&token)
            )
            .0,
            200
        );
        let server = Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.server_addr());
        std::thread::spawn(move || api.serve_bound(server).unwrap());
        Self {
            controller,
            dir,
            project,
            provider,
            url,
            token,
        }
    }

    fn editor(&self, capabilities: Value) -> (Peer, String) {
        let mut command = Command::new(env!("CARGO_BIN_EXE_entropy-cli"));
        command
            .env("ENTROPY_URL", &self.url)
            .env("ENTROPY_TOKEN", &self.token)
            .env("ENTROPY_ACP_PROJECT", &self.project)
            .env("ENTROPY_ACP_PROVIDER", &self.provider)
            .env_remove("ENTROPY_ACP_PROFILE");
        let (peer, id) = Peer::connect(&mut command, &self.dir, capabilities);
        assert_eq!(
            self.controller.sessions.get(&id).unwrap().unwrap().project,
            self.project
        );
        (peer, id)
    }
}

struct Peer {
    child: Child,
    input: ChildStdin,
    rx: mpsc::Receiver<Value>,
}

impl Peer {
    fn connect(command: &mut Command, cwd: &Path, capabilities: Value) -> (Self, String) {
        let mut child = command
            .arg("acp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in output.lines() {
                let line = line.unwrap();
                let value = serde_json::from_str::<Value>(&line).expect("only JSON-RPC on stdout");
                if tx.send(value).is_err() {
                    break;
                }
            }
        });
        let mut peer = Self { child, input, rx };
        peer.send(json!({"id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":capabilities}}));
        let initialized = peer.recv();
        assert_eq!(initialized["id"], 1);
        assert_eq!(initialized["result"]["protocolVersion"], 1, "{initialized}");
        peer.send(json!({"id":2,"method":"session/new","params":{"cwd":cwd,"mcpServers":[]}}));
        let response = peer.recv();
        let id = response["result"]["sessionId"]
            .as_str()
            .unwrap_or_else(|| panic!("{response}"))
            .to_owned();
        (peer, id)
    }

    fn send(&mut self, mut message: Value) {
        message["jsonrpc"] = json!("2.0");
        writeln!(self.input, "{message}").unwrap();
        self.input.flush().unwrap();
    }
    fn recv(&self) -> Value {
        self.rx.recv_timeout(WAIT).expect("ACP message")
    }
    fn prompt(&mut self, id: u32, session: &str, text: &str) {
        self.send(json!({"id":id,"method":"session/prompt","params":{"sessionId":session,"prompt":[{"type":"text","text":text}]}}));
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn acp_displays_legacy_tool_text_without_changing_structured_input() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_entropy-cli"));
    command
        .env("ENTROPY_URL", format!("http://{}", server.server_addr()))
        .env("ENTROPY_ACP_PROJECT", "p")
        .env_remove("ENTROPY_TOKEN")
        .env_remove("ENTROPY_ACP_PROFILE")
        .env_remove("ENTROPY_ACP_PROVIDER");
    let path = "日本\u{202e}.txt";
    let raw = "e\u{301} سلام\u{200c} 👩\u{200d}💻 ✈\u{fe0f}\t\\u202e\u{1b}\u{85}\u{202e}\n";
    let exact = "e\u{301} سلام\u{200c} 👩\u{200d}💻 ✈\u{fe0f}\t\\\\u202e\\u001b\\u0085\\u202e\n";
    let args = json!({"path":path});
    let fixture = std::thread::spawn(move || {
        let session = json!({"id":"s","project":"p","agent":"client","goal":"test","profile_id":"general","status":"completed"});
        let mut stream = String::new();
        for (event, data) in [
            ("session_started", json!({"session_id":"s"})),
            (
                "tool_call",
                json!({"id":"read","name":"read","arguments":{"path":path}}),
            ),
            (
                "approval",
                json!({"id":"read","request_id":"allow-read","name":"read","arguments":{"path":path},"resources":[]}),
            ),
            (
                "tool_result",
                json!({"id":"read","name":"read","output":raw,"truncated":false}),
            ),
            (
                "tool_result",
                json!({"id":"second","name":"read","output":exact,"truncated":false}),
            ),
            ("done", json!({"text":"","session_id":"s"})),
        ] {
            stream.push_str(&format!("event: {event}\ndata: {data}\n\n"));
        }
        for path in [
            "/api/projects",
            "/api/sessions",
            "/api/chat/stream",
            "/api/permissions/approvals/allow-read/approve",
            "/api/sessions/s",
        ] {
            let req = server.recv_timeout(WAIT).unwrap().unwrap();
            assert_eq!(req.url(), path);
            let (content_type, body) = match path {
                "/api/projects" => (
                    "application/json",
                    json!([{"id":"p","name":"test"}]).to_string(),
                ),
                "/api/chat/stream" => ("text/event-stream", std::mem::take(&mut stream)),
                "/api/permissions/approvals/allow-read/approve" => {
                    ("application/json", "{}".into())
                }
                _ => ("application/json", session.to_string()),
            };
            req.respond(
                Response::from_string(body).with_header(
                    tiny_http::Header::from_bytes("Content-Type", content_type).unwrap(),
                ),
            )
            .unwrap();
        }
    });
    let cwd = std::env::current_dir().unwrap();
    let (mut peer, id) = Peer::connect(&mut command, &cwd, json!({}));
    peer.prompt(3, &id, "Inspect the file");
    let call = peer.recv()["params"]["update"].clone();
    assert_eq!(call["sessionUpdate"], "tool_call");
    assert_eq!(call["rawInput"], args);
    let permission = peer.recv();
    assert_eq!(permission["method"], "session/request_permission");
    peer.send(json!({"id":permission["id"],"result":{"outcome":{"outcome":"selected","optionId":"allow"}}}));
    let result = peer.recv()["params"]["update"].clone();
    let second_call = peer.recv()["params"]["update"].clone();
    let second_result = peer.recv()["params"]["update"].clone();
    let done = peer.recv();
    fixture.join().unwrap();

    assert_eq!(done["result"]["stopReason"], "end_turn", "{done}");
    assert_eq!(call["title"], r"read: 日本\u202e.txt");
    let ask = &permission["params"]["toolCall"];
    assert_eq!(ask["title"], r"Allow read: 日本\u202e.txt?");
    assert_eq!(
        ask["content"][0]["content"]["text"],
        r#"{"path":"日本\u202e.txt"}"#
    );
    for (call, result) in [(call, result), (second_call, second_result)] {
        assert_eq!(result["toolCallId"], call["toolCallId"]);
        assert_eq!(result["status"], "completed");
        assert_eq!(result["content"][0]["content"]["text"], exact);
    }
}

#[test]
fn acp_exact_preview_approval_offers_only_deny_and_points_to_control_center() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_entropy-cli"));
    command
        .env("ENTROPY_URL", format!("http://{}", server.server_addr()))
        .env("ENTROPY_ACP_PROJECT", "p")
        .env_remove("ENTROPY_TOKEN")
        .env_remove("ENTROPY_ACP_PROFILE")
        .env_remove("ENTROPY_ACP_PROVIDER");
    let args = json!({"skill":"deploy","markdown":"# Deploy"});
    let fixture = std::thread::spawn(move || {
        let session = json!({"id":"s","project":"p","agent":"client","goal":"test","profile_id":"general","status":"completed"});
        let mut stream = String::new();
        for (event, data) in [
            ("session_started", json!({"session_id":"s"})),
            (
                "tool_call",
                json!({"id":"skill-1","name":"skill_create","arguments":args}),
            ),
            (
                "approval",
                json!({"id":"skill-1","request_id":"req-skill","name":"skill_create","arguments":args,"resources":[]}),
            ),
            ("done", json!({"text":"","session_id":"s"})),
        ] {
            stream.push_str(&format!("event: {event}\ndata: {data}\n\n"));
        }
        for path in [
            "/api/projects",
            "/api/sessions",
            "/api/chat/stream",
            "/api/permissions/approvals/req-skill/deny",
            "/api/sessions/s",
        ] {
            let req = server.recv_timeout(WAIT).unwrap().unwrap();
            assert_eq!(req.url(), path);
            let (content_type, body) = match path {
                "/api/projects" => (
                    "application/json",
                    json!([{"id":"p","name":"test"}]).to_string(),
                ),
                "/api/chat/stream" => ("text/event-stream", std::mem::take(&mut stream)),
                "/api/permissions/approvals/req-skill/deny" => ("application/json", "{}".into()),
                _ => ("application/json", session.to_string()),
            };
            req.respond(
                Response::from_string(body).with_header(
                    tiny_http::Header::from_bytes("Content-Type", content_type).unwrap(),
                ),
            )
            .unwrap();
        }
    });
    let cwd = std::env::current_dir().unwrap();
    let (mut peer, id) = Peer::connect(&mut command, &cwd, json!({}));
    peer.prompt(3, &id, "add a skill");
    let mut chunks = String::new();
    let mut saw_permission = false;
    loop {
        let message = peer.recv();
        if message.get("method").is_none() && message.get("id").is_some() {
            assert_eq!(message["result"]["stopReason"], "end_turn", "{message}");
            break;
        }
        match message["method"].as_str() {
            Some("session/request_permission") => {
                saw_permission = true;
                let options = message["params"]["options"].as_array().unwrap().clone();
                assert!(
                    !options.iter().any(|option| option["kind"] == "allow_once"),
                    "an exact-preview approval must not offer Allow once: {options:?}"
                );
                assert!(
                    options.iter().any(|option| option["kind"] == "reject_once"),
                    "deny must stay available: {options:?}"
                );
                peer.send(json!({"id":message["id"],"result":{"outcome":{"outcome":"selected","optionId":"deny"}}}));
            }
            Some("session/update") => {
                let update = &message["params"]["update"];
                if update["sessionUpdate"] == "agent_message_chunk" {
                    chunks.push_str(update["content"]["text"].as_str().unwrap());
                }
            }
            other => panic!("unexpected message {other:?}: {message}"),
        }
    }
    fixture.join().unwrap();
    assert!(saw_permission, "the controller asked for a decision");
    assert!(chunks.contains("Control Center"), "{chunks}");
}

fn provider() -> (String, mpsc::Receiver<(Value, Request)>) {
    let server = Server::http("127.0.0.1:0").unwrap();
    let url = format!("http://{}", server.server_addr());
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for mut request in server.incoming_requests() {
            let value = serde_json::from_reader(request.as_reader()).unwrap();
            if tx.send((value, request)).is_err() {
                break;
            }
        }
    });
    (url, rx)
}

fn completion(req: Request, message: Value) {
    req.respond(Response::from_string(
        json!({"choices":[{"message":message}]}).to_string(),
    ))
    .unwrap();
}

fn has_tool(request: &Value, name: &str) -> bool {
    request["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|tool| tool["function"]["name"] == name)
}

#[test]
fn stdio_streams_plan_and_policy_checked_editor_tools_then_stops_a_turn() {
    let (url, provider) = provider();
    let f = Scratch::new(&url, "fixture");
    let (mut peer, id) = f.editor(json!({"fs":{"readTextFile":true,"writeTextFile":true}}));
    peer.prompt(3, &id, "show an editor plan and read and write one buffer");
    let (body, request) = provider.recv_timeout(WAIT).unwrap();
    for tool in [
        "update_plan",
        "editor_read",
        "editor_write",
        "read",
        "attributed_edit",
    ] {
        assert!(has_tool(&body, tool), "{tool}");
    }
    let call = |id: &str, name: &str, args: Value| json!({"id":id,"type":"function","function":{"name":name,"arguments":args.to_string()}});
    completion(
        request,
        json!({"tool_calls":[
            call("plan", "update_plan", json!({"entries":[{"content":"Check the buffer","priority":"high","status":"in_progress"}]})),
            call("read", "editor_read", json!({"path":"note.txt","line":2,"limit":1})),
            call("write", "editor_write", json!({"path":"note.txt","content":"updated"})),
        ]}),
    );
    let mut stages = Vec::new();
    let mut read_id = Value::Null;
    loop {
        let message = peer.recv();
        match message["method"].as_str() {
            Some("session/update") => {
                let update = &message["params"]["update"];
                if update["sessionUpdate"] == "plan" {
                    assert_eq!(update["entries"][0]["content"], "Check the buffer");
                    stages.push("plan");
                }
                if update["sessionUpdate"] == "tool_call" && update["name"] == "editor_read" {
                    read_id = update["toolCallId"].clone();
                }
                if update["sessionUpdate"] == "tool_call_update" && update["toolCallId"] == read_id
                {
                    if update["status"] == "in_progress" {
                        stages.push("in_progress");
                    }
                    if update["status"] == "completed" {
                        stages.push("completed");
                    }
                }
            }
            Some("session/request_permission") => {
                assert_eq!(message["params"]["toolCall"]["toolCallId"], read_id);
                assert_eq!(message["params"]["options"][0]["kind"], "allow_once");
                stages.push("permission");
                peer.send(json!({"id":message["id"],"result":{"outcome":{"outcome":"selected","optionId":"allow"}}}));
            }
            Some("fs/read_text_file") => {
                assert_eq!(message["params"]["line"], 2);
                assert_eq!(message["params"]["limit"], 1);
                assert_eq!(
                    message["params"]["path"],
                    f.dir.join("note.txt").to_str().unwrap()
                );
                stages.push("read");
                peer.send(json!({"id":message["id"],"result":{"content":"unsaved text"}}));
            }
            Some("fs/write_text_file") => {
                assert_eq!(
                    message["params"]["path"],
                    f.dir.join("note.txt").to_str().unwrap()
                );
                assert_eq!(message["params"]["content"], "updated");
                stages.push("write");
                peer.send(json!({"id":message["id"],"result":{}}));
                break;
            }
            _ => panic!("{message}"),
        }
    }
    assert_eq!(
        stages,
        [
            "plan",
            "permission",
            "in_progress",
            "read",
            "completed",
            "write"
        ]
    );
    assert!(
        !f.dir.join("note.txt").exists(),
        "the bridge did not touch the checkout"
    );
    let (body, response) = provider.recv_timeout(WAIT).unwrap();
    assert!(body["messages"].to_string().contains("unsaved text"));
    assert!(body["messages"]
        .to_string()
        .contains("Editor buffer written"));
    response
        .respond(
            Response::from_string(concat!(
                "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"checking\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"hel\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"lo\"}}]}\n\n",
                "data: [DONE]\n\n"
            ))
            .with_header(
                tiny_http::Header::from_bytes("Content-Type", "text/event-stream").unwrap(),
            ),
        )
        .unwrap();
    let mut answer = String::new();
    let mut thought = String::new();
    loop {
        let message = peer.recv();
        if message["id"] == 3 {
            assert_eq!(message["result"]["stopReason"], "end_turn", "{message}");
            break;
        }
        let update = &message["params"]["update"];
        match update["sessionUpdate"].as_str() {
            Some("agent_message_chunk") => {
                answer.push_str(update["content"]["text"].as_str().unwrap())
            }
            Some("agent_thought_chunk") => {
                thought.push_str(update["content"]["text"].as_str().unwrap())
            }
            _ => {}
        }
    }
    assert_eq!(answer, "hello");
    assert_eq!(thought, "checking");

    peer.prompt(4, &id, "leave this turn waiting");
    let (_, request) = provider.recv_timeout(WAIT).unwrap();
    peer.send(json!({"method":"session/cancel","params":{"sessionId":id}}));
    let cancelled = peer.recv();
    assert_eq!(cancelled["id"], 4, "{cancelled}");
    assert_eq!(
        cancelled["result"]["stopReason"], "cancelled",
        "{cancelled}"
    );
    assert_eq!(
        f.controller.sessions.get(&id).unwrap().unwrap().status,
        harness::sessions::SessionStatus::Stopped
    );
    drop(request);
}

#[test]
fn no_editor_tools_in_plain_chat_and_only_advertised_capabilities_in_acp() {
    let (url, provider) = provider();
    let f = Scratch::new(&url, "fixture");
    let plain = Client::new(&f.url, Auth::SessionCookie(&f.token)).unwrap();
    let cookie_client = plain.clone();
    let project = f.project.clone();
    let model = f.provider.clone();
    let requester = std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let mut stream = cookie_client
                    .chat(&Chat {
                        project_id: &project,
                        input: "plain chat",
                        provider_id: Some(&model),
                        ..Chat::default()
                    })
                    .await
                    .unwrap();
                while let Some(event) = stream.next().await.unwrap() {
                    if let ChatEvent::Done(done) = event {
                        assert_eq!(done.text, "plain");
                    }
                }
            });
    });
    let (body, request) = provider.recv_timeout(WAIT).unwrap();
    assert!(has_tool(&body, "read"));
    for tool in ["editor_read", "editor_write", "update_plan"] {
        assert!(!has_tool(&body, tool), "{tool}");
    }
    completion(request, json!({"content":"plain"}));
    requester.join().unwrap();
    let (mut peer, id) = f.editor(json!({"fs":{"readTextFile":true}}));
    peer.prompt(3, &id, "read only editor");
    let (body, request) = provider.recv_timeout(WAIT).unwrap();
    assert!(has_tool(&body, "editor_read"));
    assert!(!has_tool(&body, "editor_write"));
    completion(request, json!({"content":"available"}));
    assert_eq!(
        peer.recv()["params"]["update"]["content"]["text"],
        "available"
    );
    assert_eq!(peer.recv()["result"]["stopReason"], "end_turn");
}

#[tokio::test]
async fn rust_sdk_round_trips_main_resources_and_chat_over_http() {
    let (url, provider) = provider();
    let f = Scratch::new(&url, "fixture");
    let client = Client::new(&f.url, Auth::Bearer(&f.token)).unwrap();
    let bob = Client::new(&f.url, Auth::None).unwrap();
    assert!(matches!(
        bob.projects().await,
        Err(entropy_client::Error::Http(401))
    ));
    let project = client.projects().await.unwrap().pop().unwrap();
    assert_eq!(project.id, f.project);
    assert_eq!(
        client
            .new_project(&NewProject {
                name: "SDK project"
            })
            .await
            .unwrap()
            .name,
        "SDK project"
    );
    let card = client
        .new_card(
            &project.id,
            &NewCard {
                title: "SDK card",
                ..NewCard::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(client.cards(&project.id).await.unwrap()[0].id, card.id);
    assert_eq!(client.card(&card.id).await.unwrap().title, "SDK card");
    let session = client
        .new_session(&NewSession {
            project: &project.id,
            goal: "SDK",
            profile_id: "general",
        })
        .await
        .unwrap();
    assert_eq!(client.sessions().await.unwrap()[0].id, session.id);
    assert_eq!(client.session(&session.id).await.unwrap().goal, "SDK");
    let answer = std::thread::spawn(move || {
        let (_, request) = provider.recv_timeout(WAIT).unwrap();
        completion(request, json!({"content":"SDK reply"}));
    });
    let mut stream = client
        .chat(&Chat {
            project_id: &project.id,
            input: "say SDK reply",
            session_id: Some(&session.id),
            provider_id: Some(&f.provider),
            ..Chat::default()
        })
        .await
        .unwrap();
    assert!(matches!(
        stream.next().await.unwrap(),
        Some(ChatEvent::Started | ChatEvent::SessionStarted { .. })
    ));
    loop {
        if let Some(ChatEvent::Done(value)) = stream.next().await.unwrap() {
            assert_eq!(value.text, "SDK reply");
            assert_eq!(value.error, None);
            break;
        }
    }
    assert!(stream.next().await.unwrap().is_none());
    assert_eq!(
        client.session(&session.id).await.unwrap().status,
        SessionStatus::Completed
    );
    answer.join().unwrap();
}

/// This fixture creates a fresh controller. Run explicitly to use the local model.
#[test]
#[ignore = "uses the shared local Halogen model"]
fn live_halogen_streams_through_stdio() {
    let f = Scratch::new("http://192.168.50.177:8731/v1", "halogen-v2-abliterated");
    let (mut peer, id) = f.editor(json!({}));
    peer.prompt(
        3,
        &id,
        "Reply with only the single word READY. Do not use any tools.",
    );
    let mut answer = String::new();
    loop {
        let message = peer.recv();
        if message["id"] == 3 {
            assert_eq!(message["result"]["stopReason"], "end_turn", "{message}");
            break;
        }
        let update = &message["params"]["update"];
        if update["sessionUpdate"] == "agent_message_chunk" {
            answer.push_str(update["content"]["text"].as_str().unwrap());
        }
    }
    assert!(answer.contains("READY"), "{answer}");
    println!("Halogen ACP stream: {}", answer.trim());
}
