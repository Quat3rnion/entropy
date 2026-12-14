use super::tui::{App, ColorMode, Theme};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use entropy_client::{Auth, Client};
use ratatui::{backend::TestBackend, style::Color, Terminal};
use serde_json::{json, Value};
use std::{io::Write, time::Duration};
use tiny_http::{Header, Response, Server};

fn screen(app: &App, terminal: &mut Terminal<TestBackend>) -> String {
    terminal.draw(|frame| app.draw(frame)).unwrap();
    terminal
        .backend()
        .buffer()
        .content()
        .chunks(96)
        .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn viewer_can_read_but_cannot_send_a_turn() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let client = Client::new(
        &format!("http://{}", server.server_addr()),
        Auth::Bearer("viewer-fixture"),
    )
    .unwrap();
    let mock = std::thread::spawn(move || {
        for (path, body) in [
            (
                "/api/auth/state",
                json!({"required":true,"principal":{"name":"ada","role":"viewer"}}),
            ),
            ("/api/projects", json!([{"id":"p","name":"Work"}])),
            ("/api/projects/p/cards", json!([])),
        ] {
            let req = server
                .recv_timeout(Duration::from_secs(8))
                .unwrap()
                .unwrap();
            assert_eq!(req.url(), path);
            assert_eq!(
                req.headers()
                    .iter()
                    .find(|h| h.field.equiv("Authorization"))
                    .unwrap()
                    .value
                    .as_str(),
                "Bearer viewer-fixture"
            );
            req.respond(Response::from_string(body.to_string()))
                .unwrap();
        }
        let updates = server
            .recv_timeout(Duration::from_secs(8))
            .unwrap()
            .unwrap();
        assert_eq!(updates.url(), "/api/updates");
        updates
            .respond(Response::from_string(
                r#"{"status":"unavailable","checked_at":null,"release":null}"#,
            ))
            .unwrap();
        assert!(server
            .recv_timeout(Duration::from_millis(300))
            .unwrap()
            .is_none());
    });
    let mut app = App::connect(client, Theme::Day, ColorMode::Ansi16)
        .await
        .unwrap();
    let mut terminal = Terminal::new(TestBackend::new(96, 26)).unwrap();
    key(&mut app, KeyCode::Char('c')).await;
    key(&mut app, KeyCode::Char('e')).await;
    text(&mut app, "xyz").await;
    key(&mut app, KeyCode::Enter).await;
    let shown = screen(&app, &mut terminal);
    assert!(
        shown.contains("Viewer")
            && shown.contains("operator role required")
            && !shown.contains("You:")
    );
    key(&mut app, KeyCode::Char('?')).await;
    key(&mut app, KeyCode::Char('u')).await;
    wait_for(&mut app, &mut terminal, "Update check unavailable").await;
    mock.join().unwrap();
}

async fn key(app: &mut App, code: KeyCode) {
    app.key(KeyEvent::new(code, KeyModifiers::NONE)).await;
}

async fn text(app: &mut App, value: &str) {
    for ch in value.chars() {
        key(app, KeyCode::Char(ch)).await;
    }
}

async fn wait_for(app: &mut App, terminal: &mut Terminal<TestBackend>, expected: &str) {
    tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            app.drain();
            if screen(app, terminal).contains(expected) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("Missing {expected:?}\n{}", screen(app, terminal)));
}

#[tokio::test]
async fn keyboard_drives_board_chat_guidance_and_asks() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let client = Client::new(
        &format!("http://{}", server.server_addr()),
        Auth::SessionCookie("fixture-cookie"),
    )
    .unwrap();
    let (actions, observed) = std::sync::mpsc::channel();
    let mock = std::thread::spawn(move || {
        let mut stream = None;
        let card = json!({"id":"c","project_id":"p","title":"Fix build","body":"Repair the test","status":"running","priority":2,"dependencies":[]});
        while let Some(mut request) = server.recv_timeout(Duration::from_secs(12)).unwrap() {
            let path = request.url().to_string();
            assert_eq!(
                request
                    .headers()
                    .iter()
                    .find(|h| h.field.equiv("Cookie"))
                    .unwrap()
                    .value
                    .as_str(),
                "entropy_session=fixture-cookie"
            );
            let response = match path.as_str() {
                "/api/updates" => json!({"status":"unavailable","checked_at":null,"release":null}),
                "/api/auth/state" => {
                    json!({"required":true,"principal":{"name":"ada","role":"operator"}})
                }
                "/api/projects" => json!([{"id":"p","name":"Work"}]),
                "/api/projects/p/cards" => json!([card]),
                "/api/cards/c" => card.clone(),
                "/api/checks/c" => json!([]),
                "/api/cards/c/spending" => json!({"spend":{"known_usd":0.75,"unpriced_calls":1}}),
                "/api/sessions/s/spending" => {
                    json!({"spend":{"known_usd":0.25,"unpriced_calls":0}})
                }
                "/api/chat/stream" => {
                    let mut body = String::new();
                    request.as_reader().read_to_string(&mut body).unwrap();
                    let body: Value = serde_json::from_str(&body).unwrap();
                    assert_eq!(body["input"], "hello");
                    assert_eq!(body["record_session"], true);
                    let mut writer = request.into_writer();
                    write!(writer, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n").unwrap();
                    for (kind, data) in [
                        ("session_started", json!({"session_id":"s"})),
                        ("thinking", json!("private reasoning")),
                        (
                            "tool_call",
                            json!({"id":"x","name":"Read","arguments":{"path":"src/lib.rs"}}),
                        ),
                        (
                            "tool_result",
                            json!({"id":"x","name":"Read","output":"contents","truncated":false}),
                        ),
                        ("context", json!({"tokens":42,"window":100})),
                        ("delta", json!("Hello operator")),
                        (
                            "approval",
                            json!({"id":"x","request_id":"approval-id","name":"Check","arguments":{},"resources":[]}),
                        ),
                        (
                            "interaction",
                            json!({"id":"question-id","kind":"question","payload":{"questions":[{"question":"Which target?","options":[]}]}}),
                        ),
                    ] {
                        write!(writer, "event: {kind}\ndata: {data}\n\n").unwrap();
                    }
                    writer.flush().unwrap();
                    stream = Some(writer);
                    continue;
                }
                "/api/sessions/s/inject"
                | "/api/sessions/s/stop"
                | "/api/interactions/question-id/answer"
                | "/api/permissions/approvals/approval-id/approve" => {
                    let mut body = String::new();
                    request.as_reader().read_to_string(&mut body).unwrap();
                    actions
                        .send((path.clone(), serde_json::from_str::<Value>(&body).unwrap()))
                        .unwrap();
                    if path.ends_with("/stop") {
                        let mut writer = stream.take().unwrap();
                        write!(writer, "event: done\ndata: {{\"text\":\"Hello operator\",\"session_id\":\"s\"}}\n\n").unwrap();
                        writer.flush().unwrap();
                    }
                    if path.ends_with("/stop") {
                        // Legacy receipt shape: no cleanup field.
                        json!({"session_id": "s", "status": "stopped"})
                    } else {
                        json!({})
                    }
                }
                "/api/sessions" => {
                    json!([{"id":"s","project":"p","agent":"orchestrator","goal":"Talk with Ada","profile_id":"general","status":"completed"}])
                }
                _ => panic!("unexpected {path}"),
            };
            request
                .respond(
                    Response::from_string(response.to_string()).with_header(
                        Header::from_bytes("Content-Type", "application/json").unwrap(),
                    ),
                )
                .unwrap();
            if path == "/api/sessions" {
                break;
            }
        }
    });
    let mut app = App::connect(client, Theme::Night, ColorMode::None)
        .await
        .unwrap();
    let mut terminal = Terminal::new(TestBackend::new(96, 26)).unwrap();
    let board = screen(&app, &mut terminal);
    assert!(board.contains("Running") && board.contains("Fix build") && board.contains("P2"));
    key(&mut app, KeyCode::Enter).await;
    wait_for(&mut app, &mut terminal, "Repair the test").await;
    let shown = screen(&app, &mut terminal);
    assert!(shown.contains("not_run"), "{shown}");
    assert!(shown.contains("$0.75 (1 unpriced)"), "{shown}");
    key(&mut app, KeyCode::Esc).await;
    key(&mut app, KeyCode::Char('?')).await;
    assert!(screen(&app, &mut terminal).contains("Keyboard help"));
    assert!(terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .all(|c| c.fg == Color::Reset && c.bg == Color::Reset));
    key(&mut app, KeyCode::Esc).await;
    key(&mut app, KeyCode::Char('c')).await;
    key(&mut app, KeyCode::Char('e')).await;
    text(&mut app, "hello").await;
    key(&mut app, KeyCode::Enter).await;
    wait_for(&mut app, &mut terminal, "Hello operator").await;
    let chat = screen(&app, &mut terminal);
    assert!(chat.contains("Thinking (collapsed)") && !chat.contains("private reasoning"));
    assert!(chat.contains("Read") && chat.contains("42 / 100"));
    key(&mut app, KeyCode::Char('i')).await;
    key(&mut app, KeyCode::Char('a')).await;
    app.notice.clear();
    wait_for(&mut app, &mut terminal, "Response sent.").await;
    key(&mut app, KeyCode::Enter).await;
    text(&mut app, "local").await;
    key(&mut app, KeyCode::Enter).await;
    app.notice.clear();
    wait_for(&mut app, &mut terminal, "Response sent.").await;
    key(&mut app, KeyCode::Esc).await;
    for (message, code, receipt) in [
        ("later", KeyCode::Enter, "Message queued."),
        ("instead", KeyCode::F(2), "Steer requested."),
    ] {
        key(&mut app, KeyCode::Char('e')).await;
        text(&mut app, message).await;
        key(&mut app, code).await;
        app.notice.clear();
        wait_for(&mut app, &mut terminal, receipt).await;
    }
    key(&mut app, KeyCode::F(4)).await;
    key(&mut app, KeyCode::F(4)).await;
    wait_for(&mut app, &mut terminal, "Stopped").await;
    wait_for(&mut app, &mut terminal, "$0.25 (0 unpriced)").await;
    key(&mut app, KeyCode::Char('s')).await;
    wait_for(&mut app, &mut terminal, "Talk with Ada").await;
    mock.join().unwrap();
    let actual: Vec<_> = observed.try_iter().collect();
    assert_eq!(
        actual.iter().map(|(p, _)| p.as_str()).collect::<Vec<_>>(),
        [
            "/api/permissions/approvals/approval-id/approve",
            "/api/interactions/question-id/answer",
            "/api/sessions/s/inject",
            "/api/sessions/s/inject",
            "/api/sessions/s/stop",
        ]
    );
    assert_eq!(actual[1].1["answer"]["answers"], json!(["local"]));
    assert_eq!(actual[2].1, json!({"kind":"queue","text":"later"}));
    assert_eq!(actual[3].1, json!({"kind":"steer","text":"instead"}));
}

#[tokio::test]
#[ignore = "requires access to the local Halogen provider"]
async fn live_halogen_renders_a_streamed_reply() {
    use harness::{
        controller::Controller,
        model_routing::{ModelRoute, ModelTarget},
        provider_config::{AuthSource, ProviderKind, ProviderProtocol},
        server::Api,
    };
    use std::sync::Arc;
    let (address_tx, address_rx) = std::sync::mpsc::channel();
    let root = Controller::scratch("m100-live-halogen");
    let state = root.clone();
    std::thread::spawn(move || {
        let controller = Controller::open_fixture(&state, 1).unwrap();
        let project = controller.board.create_project("Live TUI check").unwrap();
        let model = "halogen-v2-abliterated";
        let provider = controller
            .providers
            .create_with_protocol(
                "Halogen",
                ProviderKind::Local,
                model,
                Some("http://192.168.50.177:8731/v1"),
                AuthSource::None,
                ProviderProtocol::OpenAI,
            )
            .unwrap();
        controller
            .routes
            .upsert(&ModelRoute {
                key: "orchestrator".into(),
                project_id: Some(project.id),
                primary: ModelTarget {
                    provider_id: provider.id,
                    model: model.into(),
                },
                fallbacks: vec![],
            })
            .unwrap();
        let server = Server::http("127.0.0.1:0").unwrap();
        address_tx
            .send(format!("http://{}", server.server_addr()))
            .unwrap();
        Arc::new(Api::new(Arc::new(controller)))
            .serve_bound(server)
            .unwrap();
    });
    let address = address_rx.recv_timeout(Duration::from_secs(15)).unwrap();
    let client = Client::new(&address, Auth::None).unwrap();
    let mut app = App::connect(client, Theme::Night, ColorMode::None)
        .await
        .unwrap();
    let mut terminal = Terminal::new(TestBackend::new(96, 26)).unwrap();
    key(&mut app, KeyCode::Char('c')).await;
    key(&mut app, KeyCode::Char('e')).await;
    text(&mut app, "Reply with exactly this one word: M100STREAM").await;
    key(&mut app, KeyCode::Enter).await;
    tokio::time::timeout(Duration::from_secs(75), async {
        loop {
            app.drain();
            let shown = screen(&app, &mut terminal);
            if shown.contains("Chat · Complete") {
                assert!(shown.contains("Assistant: M100STREAM"), "{shown}");
                println!("Halogen TestBackend rendered Assistant: M100STREAM");
                break;
            }
            assert!(!shown.contains("Turn failed:"), "{shown}");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    let _ = std::fs::remove_dir_all(root);
}
