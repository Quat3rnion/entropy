use harness::controller::Controller;
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
use harness::server::Api;
use serde_json::{json, Value};
use std::sync::{mpsc, Arc};
use std::time::Duration;
use tiny_http::{Response, Server};

const WAIT: Duration = Duration::from_secs(60);

struct Fixture {
    controller: Arc<Controller>,
    project: String,
    session: String,
    provider: String,
    requests: mpsc::Receiver<(Value, tiny_http::Request)>,
}

impl Fixture {
    fn new() -> Self {
        let server = Server::http("127.0.0.1:0").unwrap();
        let controller =
            Arc::new(Controller::open_fixture(&Controller::scratch("m81"), 1).unwrap());
        let project = controller.board.create_project("m81").unwrap().id;
        let session = controller
            .sessions
            .create("orchestrator", &project, "m81")
            .unwrap()
            .id;
        let provider = controller
            .providers
            .create_with_protocol(
                "fixture",
                ProviderKind::Local,
                "fixture",
                Some(&format!("http://{}", server.server_addr())),
                AuthSource::None,
                ProviderProtocol::OpenAI,
            )
            .unwrap()
            .id;
        let (send, requests) = mpsc::channel();
        std::thread::spawn(move || {
            while let Ok(mut req) = server.recv() {
                let body = serde_json::from_reader(req.as_reader()).unwrap();
                if send.send((body, req)).is_err() {
                    break;
                }
            }
        });
        Self {
            controller,
            project,
            session,
            provider,
            requests,
        }
    }

    fn start(&self) -> mpsc::Receiver<String> {
        let api = Api::new(self.controller.clone());
        let payload =
            json!({"project_id": self.project, "session_id": self.session, "input": "first turn"});
        let (send, recv) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = api.stream_chat(&payload.to_string(), &mut |frame| {
                let _ = send.send(frame.to_string());
            });
        });
        recv
    }

    fn request(&self, last: &str) -> tiny_http::Request {
        let (body, req) = self.requests.recv_timeout(WAIT).expect(last);
        assert_eq!(
            body["messages"].as_array().unwrap().last().unwrap()["content"],
            last
        );
        req
    }

    fn inject(&self, kind: &str, text: &str) -> Value {
        let (status, body) = Api::new(self.controller.clone()).handle(
            "POST",
            &format!("/api/sessions/{}/inject", self.session),
            &json!({"kind":kind,"text":text}).to_string(),
        );
        assert_eq!(status, 201, "{body}");
        serde_json::from_str(&body).unwrap()
    }
}

fn answer(req: tiny_http::Request, text: &str) {
    req.respond(Response::from_string(
        json!({"choices":[{"message":{"content":text}}]}).to_string(),
    ))
    .unwrap();
}

fn until(events: &mpsc::Receiver<String>, needle: &str) {
    loop {
        if events.recv_timeout(WAIT).expect(needle).contains(needle) {
            return;
        }
    }
}

#[test]
fn steer_cuts_a_hung_provider_and_keeps_the_partial_answer() {
    use std::io::Write;
    let f = Fixture::new();
    let events = f.start();
    let req = f.request("first turn");
    let (release, held) = mpsc::channel::<()>();
    std::thread::spawn(move || {
        let mut writer = req.into_writer();
        writer.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"partial answer\",\"tool_calls\":[{\"index\":0,\"id\":\"incomplete\",\"function\":{\"name\":\"managed_shell\",\"arguments\":\"{\"}}]}}]}\n\n").unwrap();
        writer.flush().unwrap();
        let _ = held.recv_timeout(WAIT * 2);
    });
    until(&events, "partial answer");
    f.inject("steer", "change direction");
    let (body, req) = f
        .requests
        .recv_timeout(WAIT)
        .expect("steer should cut the hung stream");
    let history = body["messages"].as_array().unwrap();
    assert_eq!(history.last().unwrap()["content"], "change direction");
    assert_eq!(history[history.len() - 2]["content"], "partial answer");
    assert!(history.iter().all(|m| m.get("tool_calls").is_none()));
    answer(req, "steered answer");
    until(&events, "event: done");
    drop(release);
    let transcript = f.controller.sessions.transcript(&f.session).unwrap();
    assert!(transcript
        .iter()
        .any(|row| row.role == "assistant_interrupted" && row.text == "partial answer"));
    assert!(transcript
        .iter()
        .any(|row| row.role == "steer" && row.text == "change direction"));
}

#[test]
fn queued_messages_each_follow_a_completed_answer() {
    let f = Fixture::new();
    let events = f.start();
    let first = f.request("first turn");
    f.inject("queue", "second turn");
    f.inject("queue", "third turn");
    assert!(f.requests.recv_timeout(Duration::from_millis(150)).is_err());
    tool(first, "glob", json!({"pattern":"README.md"}));
    let (body, after_tool) = f.requests.recv_timeout(WAIT).unwrap();
    let messages = body["messages"].as_array().unwrap();
    assert_eq!(messages.last().unwrap()["role"], "tool");
    assert!(!messages.iter().any(|msg| msg["content"] == "second turn"));
    answer(after_tool, "first answer");
    let second = f.request("second turn");
    assert!(f.requests.recv_timeout(Duration::from_millis(150)).is_err());
    answer(second, "second answer");
    answer(f.request("third turn"), "third answer");
    until(&events, "event: done");
    let transcript = f.controller.sessions.transcript(&f.session).unwrap();
    let actual: Vec<_> = transcript
        .iter()
        .filter(|row| !matches!(row.role.as_str(), "system" | "tool"))
        .map(|row| (row.role.as_str(), row.text.as_str()))
        .collect();
    assert_eq!(
        actual,
        [
            ("user", "first turn"),
            ("assistant", "first answer"),
            ("queued", "second turn"),
            ("assistant", "second answer"),
            ("queued", "third turn"),
            ("assistant", "third answer"),
        ]
    );
}

#[test]
fn edits_reordering_and_cancellation_apply_only_to_pending_queue_entries() {
    let f = Fixture::new();
    let events = f.start();
    let first = f.request("first turn");
    let stay = f.inject("queue", "stay");
    let drop = f.inject("queue", "cancel me");
    let change = f.inject("queue", "replace me");
    let api = Api::new(f.controller.clone());
    let path = |row: &Value| {
        format!(
            "/api/sessions/{}/injections/{}",
            f.session,
            row["id"].as_str().unwrap()
        )
    };
    let update = json!({"text":"new first", "before_id": stay["id"]});
    assert_eq!(
        api.handle("PATCH", &path(&change), &update.to_string()).0,
        200
    );
    assert_eq!(api.handle("DELETE", &path(&drop), "").0, 200);
    answer(first, "original complete");
    let next = f.request("new first");
    assert_eq!(api.handle("DELETE", &path(&change), "").0, 400);
    answer(next, "new first complete");
    answer(f.request("stay"), "complete");
    until(&events, "event: done");
    assert!(f.requests.recv_timeout(Duration::from_millis(100)).is_err());
    let queue = f.controller.sessions.injections(&f.session).unwrap();
    assert_eq!(
        queue.iter().find(|i| i.id == drop["id"]).unwrap().state,
        harness::sessions::InjectionState::Rejected
    );
}

fn tool(req: tiny_http::Request, name: &str, args: Value) {
    let response = json!({"choices":[{"message":{"tool_calls":[{
        "id":"call-one", "type":"function", "function":{"name":name, "arguments":args.to_string()}
    }]}}]});
    req.respond(Response::from_string(response.to_string()))
        .unwrap();
}

#[test]
#[cfg(target_os = "linux")]
fn steer_kills_the_shell_process_group_before_sending_the_next_turn() {
    use std::time::Instant;
    let f = Fixture::new();
    let repo = harness::fixture::DisposableRepo::new("m81-shell");
    harness::git_projects::locate(&f.controller.board, &f.project, repo.root.to_str().unwrap())
        .unwrap();
    let mut settings = f.controller.board.project_settings(&f.project).unwrap();
    settings.sandbox.mode = harness::sandbox::Mode::Off;
    f.controller
        .board
        .set_project_settings(&f.project, &settings)
        .unwrap();
    let events = f.start();
    tool(
        f.request("first turn"),
        "managed_shell",
        json!({
            "command":"sleep 30 & echo $! > started; wait",
            "allowed":["started"], "timeout":40
        }),
    );
    let deadline = Instant::now() + WAIT;
    let pid = loop {
        if let Ok(pid) = std::fs::read_to_string(repo.root.join("started")) {
            if !pid.trim().is_empty() {
                break pid.trim().to_string();
            }
        }
        assert!(Instant::now() < deadline, "shell did not start");
        std::thread::sleep(Duration::from_millis(25));
    };
    f.inject("steer", "leave the shell");
    let (body, req) = f
        .requests
        .recv_timeout(WAIT)
        .expect("steer should interrupt the shell");
    assert!(body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .any(|message| message["role"] == "tool"
            && message["content"] == "error: interrupted by the operator"));
    assert_eq!(
        body["messages"].as_array().unwrap().last().unwrap()["content"],
        "leave the shell"
    );
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"));
    assert!(
        stat.is_err() || stat.unwrap().contains(") Z "),
        "the shell descendant is still running"
    );
    until(&events, "interrupted by the operator");
    answer(req, "use a different approach");
    until(&events, "event: done");
}

#[test]
fn card_watch_streams_nested_events_and_routes_messages_to_each_session() {
    use harness::agents::{AgentDefinition, AgentScope};
    use harness::model_routing::{ModelRoute, ModelTarget};
    let f = Fixture::new();
    let repo = harness::fixture::DisposableRepo::new("m81-card");
    harness::git_projects::locate(&f.controller.board, &f.project, repo.root.to_str().unwrap())
        .unwrap();
    f.controller
        .agents
        .upsert(&AgentDefinition {
            name: "reader".into(),
            soul_md: "".into(),
            system_prompt: "Read the fixture.".into(),
            model: "reader".into(),
            planner_model: None,
            editor_model: None,
            tool_allow: vec![],
            scope: AgentScope::Project(f.project.clone()),
        })
        .unwrap();
    for (key, model) in [("worker", "worker-model"), ("reader", "reader-model")] {
        f.controller
            .routes
            .upsert(&ModelRoute {
                key: key.into(),
                project_id: Some(f.project.clone()),
                primary: ModelTarget {
                    provider_id: f.provider.clone(),
                    model: model.into(),
                },
                fallbacks: vec![],
            })
            .unwrap();
    }
    let card = f
        .controller
        .board
        .create_card(&f.project, "Fixture card", "Do work", 3, &[])
        .unwrap()
        .id;
    let run_api = Api::new(f.controller.clone());
    let run_card = card.clone();
    let task = std::thread::spawn(move || {
        run_api.handle("POST", &format!("/api/cards/{run_card}/auto-run"), "{}")
    });
    let (body, root) = f.requests.recv_timeout(WAIT).unwrap();
    assert!(
        body["messages"].as_array().unwrap().last().unwrap()["content"]
            .as_str()
            .unwrap()
            .starts_with("Fixture card")
    );
    let watch_api = Arc::new(Api::new(f.controller.clone()));
    let listener = Server::http("127.0.0.1:0").unwrap();
    let watch_url = format!(
        "http://{}/api/cards/{card}/run-stream",
        listener.server_addr()
    );
    std::thread::spawn(move || watch_api.serve_bound(listener).unwrap());
    let (send, events) = mpsc::channel();
    let watch = std::thread::spawn(move || {
        use std::io::{BufRead, BufReader};
        let result = reqwest::blocking::Client::builder()
            .timeout(WAIT * 2)
            .build()
            .unwrap()
            .get(watch_url)
            .send()
            .expect("watch the live card");
        assert_eq!(result.status(), 200);
        assert_eq!(result.headers()["content-type"], "text/event-stream");
        let mut frame = String::new();
        for line in BufReader::new(result).lines() {
            let line = line.unwrap();
            if line.is_empty() {
                send.send(std::mem::take(&mut frame)).unwrap();
            } else {
                frame.push_str(&line);
                frame.push('\n');
            }
        }
    });
    let frame = |event: &str| loop {
        let msg = events.recv_timeout(WAIT).expect(event);
        if let Some(data) = msg.strip_prefix(&format!("event: {event}\ndata: ")) {
            break serde_json::from_str::<Value>(data.trim()).unwrap();
        }
    };
    let parent = frame("session_started")["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    tool(
        root,
        "task",
        json!({"agent":"reader","prompt":"child goal","description":"Read fixture"}),
    );
    let child = frame("subagent_started")["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let first_child = f.request("child goal");
    let api = Api::new(f.controller.clone());
    let inject = |id: &str, kind: &str, text: &str| {
        let (status, body) = api.handle(
            "POST",
            &format!("/api/sessions/{id}/inject"),
            &json!({"kind":kind,"text":text}).to_string(),
        );
        assert_eq!(status, 201, "{body}");
    };
    inject(&child, "steer", "child guidance");
    inject(&parent, "queue", "card guidance");
    let next_child = f.request("child guidance");
    drop(first_child);
    answer(next_child, "child finished");
    let (body, root_next) = f.requests.recv_timeout(WAIT).unwrap();
    let last = body["messages"].as_array().unwrap().last().unwrap();
    assert_eq!(last["role"], "tool");
    assert!(last["content"].as_str().unwrap().contains("child finished"));
    answer(root_next, "card first answer");
    answer(f.request("card guidance"), "card finished");
    let mut child_delivery = false;
    let mut card_delivery = false;
    let mut context = false;
    loop {
        let msg = events.recv_timeout(WAIT).unwrap();
        if msg.starts_with("event: done\n") {
            break;
        }
        context |= msg.starts_with("event: context\n");
        child_delivery |=
            msg.starts_with("event: subagent_event\n") && msg.contains("child guidance");
        card_delivery |=
            msg.starts_with("event: injection_delivered\n") && msg.contains("card guidance");
    }
    assert!(context && child_delivery && card_delivery);
    assert_eq!(task.join().unwrap().0, 200);
    watch.join().unwrap();
}

#[test]
fn only_an_operator_can_inject_or_change_a_pending_message() {
    use harness::auth::Role;
    let f = Fixture::new();
    let auth = &f.controller.auth;
    auth.setup_owner("owner", "secret-password").unwrap();
    let token = |name, role| {
        auth.set_password(name, role, "secret-password").unwrap();
        auth.authenticate(name, "secret-password")
            .unwrap()
            .unwrap()
            .token
    };
    let viewer = token("viewer", Role::Viewer);
    let operator = token("operator", Role::Operator);
    auth.set_required(true).unwrap();
    let api = Api::new(f.controller.clone());
    let session = format!("/api/sessions/{}", f.session);
    let inject = format!("{session}/inject");
    let body = r#"{"kind":"queue","text":"operator only"}"#;
    assert_eq!(
        api.handle_with_auth("POST", &inject, body, Some(&viewer)).0,
        403
    );
    let (status, response) = api.handle_with_auth("POST", &inject, body, Some(&operator));
    assert_eq!(status, 201);
    let row = serde_json::from_str::<Value>(&response).unwrap();
    let queue = format!("{session}/injections");
    let item = format!("{queue}/{}", row["id"].as_str().unwrap());
    assert_eq!(
        api.handle_with_auth("GET", &queue, "", Some(&viewer)).0,
        200
    );
    assert_eq!(
        api.handle_with_auth("PATCH", &item, r#"{"text":"change"}"#, Some(&viewer))
            .0,
        403
    );
    assert_eq!(
        api.handle_with_auth("DELETE", &item, "", Some(&viewer)).0,
        403
    );
    assert_eq!(
        api.handle_with_auth("DELETE", &item, "", Some(&operator)).0,
        200
    );
    assert_eq!(
        api.handle_with_auth("POST", &inject, r#"{"kind":"stop"}"#, Some(&viewer))
            .0,
        403
    );
    assert_eq!(
        api.handle_with_auth("POST", &inject, body, Some(&operator))
            .0,
        201
    );
    let (status, response) =
        api.handle_with_auth("POST", &inject, r#"{"kind":"stop"}"#, Some(&operator));
    assert_eq!(status, 201);
    assert_eq!(
        serde_json::from_str::<Value>(&response).unwrap()["state"],
        "delivered"
    );
    assert!(f.controller.sessions.is_stopped(&f.session));
    assert!(f
        .controller
        .sessions
        .injections(&f.session)
        .unwrap()
        .iter()
        .all(|row| row.state != harness::sessions::InjectionState::Pending));
}
