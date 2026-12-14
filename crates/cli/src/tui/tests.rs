use super::{
    display::{Config, Display, Overrides},
    App, Ask, ChatState, Help, Page, Row, ToolState,
};
use clap::Parser;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use entropy_client::{Auth, Client};
use ratatui::{
    backend::TestBackend,
    buffer::Buffer,
    style::{Color, Modifier},
    Terminal,
};
use serde_json::json;
use std::{
    env,
    fmt::Write,
    fs,
    path::Path,
    time::{Duration, Instant},
};

#[test]
fn tui_accepts_display_overrides() {
    let command = crate::Cli::try_parse_from([
        "entropy-cli",
        "tui",
        "--skin",
        "field-console",
        "--theme",
        "firehouse",
        "--glyphs",
        "ascii",
        "--no-motion",
        "--no-color",
    ]);
    assert!(command.is_ok(), "{}", command.err().unwrap());
}

fn flags(args: &[&str]) -> Overrides {
    match crate::Cli::try_parse_from(
        ["entropy-cli", "tui"]
            .into_iter()
            .chain(args.iter().copied()),
    )
    .unwrap()
    .command
    {
        crate::Cmd::Tui(options) => options,
        _ => unreachable!(),
    }
}

fn display(args: &[&str]) -> Display {
    flags(args).resolve(
        Config::default(),
        "xterm-256color",
        "C.UTF-8",
        "truecolor",
        false,
    )
}

fn fixture(display: Display) -> App {
    let card = |title: &str, status: &str, priority| {
        serde_json::from_value(json!({
            "id": title, "project_id": "p", "title": title, "body": "", "status": status,
            "priority": priority, "dependencies": [],
        }))
        .unwrap()
    };
    App {
        client: Client::new("http://127.0.0.1:1", Auth::None).unwrap(),
        access: serde_json::from_value(json!({
            "required":true,"principal":{"name":"ada","role":"operator"},
        }))
        .unwrap(),
        display,
        activity: Default::default(),
        page: Page::Board,
        previous: Page::Board,
        projects: vec![serde_json::from_value(json!({"id":"p","name":"Motor Workshop"})).unwrap()],
        project: 0,
        cards: vec![
            card("Index service manuals", "ready", 2),
            card("Review task outline", "plan_ready", 1),
            card("Repair bench tests after motor calibration", "running", 2),
            card("Check power meter", "running", 3),
            card("Prepare release notes", "paused", 1),
            card("Replace worn bearing", "blocked", 0),
        ],
        column: 5,
        row: 0,
        inspector: None,
        sessions: vec![],
        filter: String::new(),
        searching: false,
        chat: ChatState {
            id: Some("s_workshop_12".into()),
            profile: Some("operator-default".into()),
            model: Some("halogen-v2-abliterated".into()),
            live: true,
            status: "Streaming".into(),
            context: Some(json!({"tokens": 9216, "window": 16384, "estimated": true})),
            visit: vec![
                Row::User("Which bench is affected?".into()),
                Row::Reply("The motor service bench.".into()),
                Row::User("Check the failing bench tests.".into()),
                Row::Thinking("Inspect files before running the tests.".into()),
                tool("read", "crates/harness/src/lib.rs", ToolState::Done),
                tool("git_diff", "bench/fixtures", ToolState::Done),
                tool("tests", "cargo test -p harness bench", ToolState::Failed),
                tool("grep", "bearing", ToolState::Running),
                Row::Reply("The fixture uses a worn bearing. I found the matching test.".into()),
            ],
            ..ChatState::default()
        },
        asks: vec![],
        ask: 0,
        typing: false,
        draft: String::new(),
        forge_credentials: Default::default(),
        help: Help::Closed,
        updates: Default::default(),
        thinking: false,
        confirm_stop: false,
        notice: String::new(),
        quit: false,
        scrollback: 0,
        in_flight: vec![],
    }
}

fn tool(name: &str, detail: &str, state: ToolState) -> Row {
    Row::Tool {
        id: name.into(),
        name: name.into(),
        detail: detail.into(),
        state,
    }
}

fn draw(app: &App, width: u16, height: u16) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| app.draw(frame)).unwrap();
    terminal.backend().buffer().clone()
}

fn text(buffer: &Buffer) -> String {
    buffer
        .content()
        .chunks(usize::from(buffer.area().width))
        .map(|row| {
            let mut out = String::new();
            let mut x = 0;
            while let Some(cell) = row.get(x) {
                let symbol = cell.symbol();
                out.push_str(symbol);
                x += ratatui::text::Span::raw(symbol).width().max(1);
            }
            out.trim_end().to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

async fn forge_key(app: &mut App, code: KeyCode) {
    app.key(KeyEvent::new(code, KeyModifiers::NONE)).await;
}

fn forge_app(client: Client, role: &str) -> App {
    let mut app = fixture(display(&[]));
    app.client = client;
    app.chat.live = false;
    app.access = serde_json::from_value(json!({
        "required":true,"principal":{"name":"ada","role":role},
    }))
    .unwrap();
    app
}

const FORGE_SOURCE: &str = "/api/projects/p/forge/source";
const FORGE_CREDENTIAL: &str = "/api/projects/p/forge/connected/credential";
const FORGE_REMOVE: &str = "/api/projects/p/forge/connected/credential/remove";
const FORGE_REPOSITORY_KEY: &str = "connected:forgejo:https://example.test/git/org/repo";
const FORGE_TOKEN_FIXTURE: &str = "fixture-secret";

fn forge_source(key: Option<&str>) -> serde_json::Value {
    let mut body = json!({"github":null,"connected":{
        "forge":"forgejo","instance":"https://example.test/git","repository":"org/repo"
    }});
    if let Some(key) = key {
        body["connected"]["repository_key"] = json!(key);
    }
    body
}

#[tokio::test]
async fn connected_forge_token_uses_current_project_and_never_echoes_input() {
    use tiny_http::{Method, Response, Server};

    let server = Server::http("127.0.0.1:0").unwrap();
    let mut app = forge_app(
        Client::loopback(&format!("http://{}", server.server_addr()), Auth::None).unwrap(),
        "admin",
    );
    app.projects.insert(
        0,
        serde_json::from_value(json!({"id":"other","name":"Other workshop"})).unwrap(),
    );
    let mock = std::thread::spawn(move || {
        for (method, path, sent, reply) in [
            (Method::Get, "/api/projects/p/cards", None, json!([])),
            (
                Method::Get,
                FORGE_SOURCE,
                None,
                forge_source(Some(FORGE_REPOSITORY_KEY)),
            ),
            (
                Method::Get,
                FORGE_CREDENTIAL,
                None,
                json!({
                    "repository_key":FORGE_REPOSITORY_KEY,"stored":false,
                }),
            ),
            (
                Method::Put,
                FORGE_CREDENTIAL,
                Some(json!({
                    "repository_key":FORGE_REPOSITORY_KEY,"token":FORGE_TOKEN_FIXTURE,
                })),
                json!({"repository_key":FORGE_REPOSITORY_KEY,"stored":true}),
            ),
            (
                Method::Post,
                FORGE_REMOVE,
                Some(json!({
                    "repository_key":FORGE_REPOSITORY_KEY,
                })),
                json!({"repository_key":FORGE_REPOSITORY_KEY,"stored":false}),
            ),
            (Method::Get, "/api/projects/other/cards", None, json!([])),
            (
                Method::Get,
                "/api/projects/other/forge/source",
                None,
                json!({"connected":null}),
            ),
        ] {
            let mut request = server
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            assert_eq!((request.method(), request.url()), (&method, path));
            if let Some(sent) = sent {
                let body: serde_json::Value = serde_json::from_reader(request.as_reader()).unwrap();
                assert!(body == sent, "Unexpected credential request fields");
            } else {
                let mut body = Vec::new();
                request.as_reader().read_to_end(&mut body).unwrap();
                assert!(body.is_empty());
            }
            request
                .respond(Response::from_string(reply.to_string()))
                .unwrap();
        }
    });
    let screen = |app: &App| text(&draw(app, 52, 18));
    let start = screen(&app);
    for label in [
        "Board",
        "Chat",
        "Inbox",
        "Help",
        "Quit",
        "Admin: Forge token",
    ] {
        assert!(start.contains(label), "Missing {label}");
    }
    forge_key(&mut app, KeyCode::Char('p')).await;
    forge_key(&mut app, KeyCode::Down).await;
    forge_key(&mut app, KeyCode::Enter).await;
    wait_for_idle(&mut app).await;
    forge_key(&mut app, KeyCode::F(6)).await;
    let shown = screen(&app);
    for label in [
        "Motor Workshop",
        "https://example.test/git",
        "org/repo",
        "Not stored",
    ] {
        assert!(shown.contains(label), "Missing {label}");
    }

    forge_key(&mut app, KeyCode::Char('e')).await;
    for c in "discard-me".chars() {
        forge_key(&mut app, KeyCode::Char(c)).await;
    }
    assert!(!screen(&app).contains("discard-me"));
    forge_key(&mut app, KeyCode::Esc).await;
    forge_key(&mut app, KeyCode::Char('e')).await;
    for c in FORGE_TOKEN_FIXTURE.chars() {
        forge_key(&mut app, KeyCode::Char(c)).await;
    }
    let masked = screen(&app);
    assert!(masked.contains("****"));
    assert!(!masked.contains(FORGE_TOKEN_FIXTURE));
    forge_key(&mut app, KeyCode::Enter).await;
    assert!(screen(&app).contains("Token: Stored"));
    assert!(!screen(&app).contains(FORGE_TOKEN_FIXTURE));

    forge_key(&mut app, KeyCode::Char('r')).await;
    assert!(screen(&app).contains("Remove the shared token?"));
    forge_key(&mut app, KeyCode::Esc).await;
    assert!(screen(&app).contains("Token: Stored"));
    forge_key(&mut app, KeyCode::Char('r')).await;
    forge_key(&mut app, KeyCode::Enter).await;
    assert!(screen(&app).contains("Not stored"));
    forge_key(&mut app, KeyCode::Char('e')).await;
    forge_key(&mut app, KeyCode::Char('x')).await;
    forge_key(&mut app, KeyCode::Esc).await;
    forge_key(&mut app, KeyCode::Char('p')).await;
    forge_key(&mut app, KeyCode::Enter).await;
    wait_for_idle(&mut app).await;
    forge_key(&mut app, KeyCode::F(6)).await;
    assert!(screen(&app).contains("Other workshop"));
    assert!(!screen(&app).contains("Token:"));
    mock.join().unwrap();
}

#[tokio::test]
async fn connected_forge_token_fails_closed_for_permission_missing_support_or_stale_source() {
    use tiny_http::{Method, Response, Server};

    let server = Server::http("127.0.0.1:0").unwrap();
    let client = Client::loopback(&format!("http://{}", server.server_addr()), Auth::None).unwrap();
    let screen = |app: &App| text(&draw(app, 52, 18));
    for role in ["viewer", "operator", "unknown"] {
        let mut app = forge_app(client.clone(), role);
        assert!(!screen(&app).contains("Admin: Forge token"));
        forge_key(&mut app, KeyCode::F(6)).await;
        assert!(screen(&app).contains("Sign in as an admin"));
    }
    let mut app = forge_app(client.clone(), "owner");
    app.access.required = false;
    app.access.principal = None;
    forge_key(&mut app, KeyCode::F(6)).await;
    assert!(screen(&app).contains("Sign in as an admin"));
    assert!(server
        .recv_timeout(Duration::from_millis(50))
        .unwrap()
        .is_none());

    let mock = std::thread::spawn(move || {
        for (path, status, reply) in [
            (FORGE_SOURCE, 200, json!({"github":null})),
            (FORGE_SOURCE, 200, json!({"github":null,"connected":null})),
            (FORGE_SOURCE, 200, forge_source(None)),
            (FORGE_SOURCE, 200, forge_source(Some(""))),
            (FORGE_SOURCE, 200, forge_source(Some(FORGE_REPOSITORY_KEY))),
            (FORGE_CREDENTIAL, 404, json!({})),
            (FORGE_SOURCE, 200, forge_source(Some(FORGE_REPOSITORY_KEY))),
            (FORGE_CREDENTIAL, 403, json!({"error":FORGE_TOKEN_FIXTURE})),
            (FORGE_SOURCE, 200, forge_source(Some(FORGE_REPOSITORY_KEY))),
            (FORGE_CREDENTIAL, 200, json!({"stored":true})),
            (FORGE_SOURCE, 200, forge_source(Some(FORGE_REPOSITORY_KEY))),
            (
                FORGE_CREDENTIAL,
                200,
                json!({"stored":true,"repository_key":"different"}),
            ),
        ] {
            let request = server
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            assert_eq!((request.method(), request.url()), (&Method::Get, path));
            request
                .respond(Response::from_string(reply.to_string()).with_status_code(status))
                .unwrap();
        }
        assert!(server
            .recv_timeout(Duration::from_millis(100))
            .unwrap()
            .is_none());
    });
    let mut app = forge_app(client, "owner");
    for expected in [
        "This controller does not support",
        "This project has no connected forge",
        "Cannot load connected forge credentials",
        "Cannot load connected forge credentials",
        "This controller does not support",
        "Sign in as an admin",
        "Cannot load connected forge credentials",
        "Cannot load connected forge credentials",
    ] {
        forge_key(&mut app, KeyCode::F(6)).await;
        let shown = screen(&app);
        assert!(shown.contains(expected), "Missing {expected}\n{shown}");
        assert!(!shown.contains("org/repo"));
        assert!(!shown.contains("Token:"));
        assert!(!shown.contains(FORGE_TOKEN_FIXTURE));
        for code in [KeyCode::Char('e'), KeyCode::Char('r'), KeyCode::Enter] {
            forge_key(&mut app, code).await;
        }
        assert!(!screen(&app).contains("New token"));
    }
    mock.join().unwrap();
}

#[tokio::test]
async fn connected_forge_token_does_not_trust_a_write_reply_with_the_wrong_key() {
    use tiny_http::{Method, Response, Server};

    let server = Server::http("127.0.0.1:0").unwrap();
    let mut app = forge_app(
        Client::loopback(&format!("http://{}", server.server_addr()), Auth::None).unwrap(),
        "admin",
    );
    let mock = std::thread::spawn(move || {
        for (method, path, reply) in [
            (
                Method::Get,
                FORGE_SOURCE,
                forge_source(Some(FORGE_REPOSITORY_KEY)),
            ),
            (
                Method::Get,
                FORGE_CREDENTIAL,
                json!({"repository_key":FORGE_REPOSITORY_KEY,"stored":false}),
            ),
            (
                Method::Put,
                FORGE_CREDENTIAL,
                json!({"repository_key":"other","stored":true,"token":FORGE_TOKEN_FIXTURE}),
            ),
        ] {
            let mut request = server
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            assert_eq!((request.method(), request.url()), (&method, path));
            if method == Method::Put {
                let body: serde_json::Value = serde_json::from_reader(request.as_reader()).unwrap();
                assert!(
                    body == json!({
                        "repository_key":FORGE_REPOSITORY_KEY,"token":FORGE_TOKEN_FIXTURE,
                    }),
                    "Unexpected credential request fields"
                );
            }
            request
                .respond(Response::from_string(reply.to_string()))
                .unwrap();
        }
        assert!(server
            .recv_timeout(Duration::from_millis(100))
            .unwrap()
            .is_none());
    });
    let screen = |app: &App| text(&draw(app, 52, 18));
    forge_key(&mut app, KeyCode::F(6)).await;
    forge_key(&mut app, KeyCode::Char('e')).await;
    for c in FORGE_TOKEN_FIXTURE.chars() {
        forge_key(&mut app, KeyCode::Char(c)).await;
    }
    forge_key(&mut app, KeyCode::Enter).await;
    for code in [KeyCode::Char('e'), KeyCode::Char('r'), KeyCode::Enter] {
        forge_key(&mut app, code).await;
    }
    let shown = screen(&app);
    assert!(shown.contains("Cannot confirm the token change."));
    assert!(!shown.contains("Token saved."));
    assert!(!shown.contains("Token:"));
    assert!(!shown.contains("New token:"));
    assert!(!shown.contains(FORGE_TOKEN_FIXTURE));
    mock.join().unwrap();
}

#[tokio::test]
async fn workshop_keeps_keyboard_help_visible_on_a_short_terminal() {
    let mut app = fixture(display(&[
        "--skin",
        "workshop-powerline",
        "--glyphs",
        "ascii",
    ]));
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let screen = |app: &App| text(&draw(app, 80, 18));
    app.key(key(KeyCode::Char('?'))).await;
    let shown = screen(&app);
    for label in [
        "Approve once / Project if offered / Deny / Answer",
        "Close / Help / Quit",
        "Show update status",
    ] {
        assert!(shown.contains(label), "Missing {label}: {shown}");
    }
    assert!(!shown.contains("Installed CLI:"), "{shown}");

    app.key(key(KeyCode::Char('u'))).await;
    let shown = screen(&app);
    assert!(shown.contains("Updates (Esc returns to Help)"), "{shown}");
    assert!(shown.contains("Installed CLI:"), "{shown}");
    assert!(shown.contains("Check for updates"), "{shown}");

    app.key(key(KeyCode::Esc)).await;
    let shown = screen(&app);
    assert!(shown.contains("Close / Help / Quit"), "{shown}");
}

#[tokio::test]
async fn release_check_keeps_help_responsive_at_startup_and_on_request() {
    use std::{io::Write as _, sync::mpsc};
    use tiny_http::{Method, Response, Server};

    let server = Server::http("127.0.0.1:0").unwrap();
    let addr = server.server_addr().to_ip().unwrap();
    let client = Client::loopback(&format!("http://{addr}"), Auth::None).unwrap();
    let (send_startup, wait_startup) = mpsc::channel();
    let (send_manual, wait_manual) = mpsc::channel();
    let installed = env!("CARGO_PKG_VERSION");
    let major = installed.split('.').next().unwrap().parse::<u64>().unwrap();
    let version = format!("{}.10.0-rc.10+fixture", major + 1);
    let url = format!("https://github.com/Quat3rnion/entropy/releases/tag/v{version}");
    let latest = json!({
        "status":"ok", "checked_at":"2026-12-05T10:00:00Z",
        "release":{"version":version,"tag":format!("v{version}"),"prerelease":true,"url":url},
    });
    let mock = std::thread::spawn(move || {
        let limit = Duration::from_secs(8);
        let recv = || server.recv_timeout(limit).unwrap().unwrap();
        for (path, body) in [
            ("/api/auth/state", r#"{"required":false,"principal":null}"#),
            ("/api/projects", "[]"),
        ] {
            let request = recv();
            assert_eq!(request.url(), path);
            request.respond(Response::from_string(body)).unwrap();
        }
        let request = recv();
        assert_eq!(
            (request.method(), request.url()),
            (&Method::Get, "/api/updates")
        );
        wait_startup.recv_timeout(limit).unwrap();
        request
            .respond(Response::from_string(latest.to_string()))
            .unwrap();

        let mut request = recv();
        assert_eq!(
            (request.method(), request.url()),
            (&Method::Post, "/api/updates/check")
        );
        let mut body = String::new();
        request.as_reader().read_to_string(&mut body).unwrap();
        assert!(body.is_empty(), "Unexpected update request body: {body}");
        wait_manual.recv_timeout(limit).unwrap();
        request
            .respond(Response::from_string(
                r#"{"status":"unavailable","checked_at":null,"release":null}"#,
            ))
            .unwrap();

        let request = recv();
        assert_eq!(request.url(), "/api/updates/check");
        let mut writer = request.into_writer();
        writer
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .unwrap();
        writer.flush().unwrap();
    });

    let limit = Duration::from_secs(5);
    let mut app = tokio::time::timeout(limit, App::open(client, display(&[])))
        .await
        .expect("startup must not wait for release information")
        .unwrap();
    let key = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
    let screen = |app: &App| text(&draw(app, 100, 24));
    app.key(key('?')).await;
    app.key(key('u')).await;
    let shown = screen(&app);
    assert!(
        shown.contains(&format!("Installed CLI: {installed}")),
        "{shown}"
    );
    assert!(shown.contains("Checking for updates"), "{shown}");
    send_startup.send(()).unwrap();
    wait_for_update_text(&mut app, "Update available").await;
    let shown = screen(&app);
    assert!(
        shown.contains(&format!("Newest published: {version} (pre-release)")),
        "{shown}"
    );
    assert!(shown.contains(&url), "{shown}");

    tokio::time::timeout(limit, app.key(key('u')))
        .await
        .expect("the manual key must not wait for release information");
    let shown = screen(&app);
    assert!(shown.contains("Checking for updates"), "{shown}");
    send_manual.send(()).unwrap();
    wait_for_update_text(&mut app, "Update check unavailable").await;

    app.key(key('u')).await;
    wait_for_update_text(&mut app, "This controller does not support update checks").await;
    mock.join().unwrap();

    tokio::time::timeout(limit, async {
        while std::net::TcpStream::connect(addr).is_ok() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("fixture controller must close its listening socket");
    app.key(key('u')).await;
    wait_for_update_text(&mut app, "Cannot reach the controller").await;
}

async fn wait_for_update_text(app: &mut App, expected: &str) {
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            app.drain();
            if text(&draw(app, 100, 24)).contains(expected) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("Missing {expected:?}\n{}", text(&draw(app, 100, 24))));
}

fn style_snapshot(buffer: &Buffer) -> String {
    // Hash the style of every cell, including padding, with an explicit format.
    // The text is stored separately to make layout changes easy to review.
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for cell in buffer.content() {
        for value in [cell.fg, cell.bg] {
            let Color::Rgb(r, g, b) = value else {
                panic!("Unexpected snapshot colour: {value:?}")
            };
            for byte in [r, g, b] {
                hash = (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
            }
        }
        hash = (hash ^ u64::from(cell.modifier.bits())).wrapping_mul(0x100_0000_01b3);
    }
    format!("{hash:016x}")
}

const THEMES: &[&str] = &["night", "day", "firehouse", "firehouse-day"];
const SKINS: &[&str] = &["workshop-powerline", "field-console"];

#[test]
fn review_polish_panels_and_roles() {
    for &skin in SKINS {
        let mut app = fixture(display(&["--skin", skin]));
        let board = text(&draw(&app, 60, 24));
        assert!(
            board.contains("motor calibration") && board.contains("[Running]"),
            "{board}"
        );

        app.page = Page::Chat;
        for (tokens, color) in [
            (59, Color::Rgb(0x3d, 0xdc, 0x97)),
            (60, Color::Rgb(0xf5, 0xb5, 0x44)),
            (85, Color::Rgb(0xf5, 0xb5, 0x44)),
            (86, Color::Rgb(0xff, 0x6b, 0x7a)),
        ] {
            app.chat.context = Some(json!({"tokens": tokens, "window": 100}));
            let buf = draw(&app, 60, 26);
            assert!(text(&buf).contains(&format!("{tokens}%")));
            assert!(buf
                .content()
                .iter()
                .any(|c| c.symbol() == "▰" && c.fg == color));
            assert!(buf
                .content()
                .iter()
                .any(|c| c.modifier.contains(Modifier::DIM)));
            assert!(buf.content().iter().any(|c| c.symbol() == "Y"
                && c.modifier.contains(Modifier::BOLD)
                && if skin == SKINS[0] {
                    c.bg == Color::Rgb(0xb6, 0x9c, 0xff)
                } else {
                    c.fg == Color::Rgb(0xb6, 0x9c, 0xff)
                }));
            let shown = text(&buf);
            let between_turns = shown.split_once("The motor service bench.").unwrap().1;
            assert!(between_turns
                .lines()
                .nth(1)
                .unwrap()
                .trim_matches(['│', ' '])
                .is_empty());
            assert!(between_turns
                .lines()
                .nth(2)
                .unwrap()
                .contains("Check the failing bench tests."));
        }

        app.page = Page::Inbox;
        app.asks.push(Ask::Approval {
            id: "approval".into(),
            name: "attributed_edit".into(),
            arguments: json!({"path":"bench.cfg","old_string":"limit=4\nretry=true","new_string":"limit=5\nretry=false"}),
            resources: vec![json!({"path":"bench.cfg"})],
            remember_project: false,
        });
        let approval = text(&draw(&app, 60, 24));
        assert!(approval.contains("╭ Approval required") && approval.contains("attributed_edit"));
        assert!(
            approval.contains("bench.cfg")
                && approval.contains("- limit=4")
                && approval.contains("+ retry=false")
        );
        assert!(!approval.contains('{') && !approval.contains("[A]"));
        for (name, args, want) in [
            (
                "managed_shell",
                json!({"command":"cargo test -p harness\npwd"}),
                "Command: cargo test -p harness\\npwd",
            ),
            (
                "web_fetch",
                json!({"url":"https://example.test/manual"}),
                "URL: https://example.test/manual",
            ),
        ] {
            app.asks[0] = Ask::Approval {
                id: "check".into(),
                name: name.into(),
                arguments: args,
                resources: vec![],
                remember_project: false,
            };
            let approval = text(&draw(&app, 60, 24));
            assert!(
                approval.contains(want) && !approval.contains('{'),
                "{approval}"
            );
        }
    }
}

#[tokio::test]
async fn spend_segment_uses_card_or_session_scope_and_hides_when_unavailable() {
    use tiny_http::{Response, Server};
    let server = Server::http("127.0.0.1:0").unwrap();
    let client = Client::new(&format!("http://{}", server.server_addr()), Auth::None).unwrap();
    let fixture = std::thread::spawn(move || {
        for (path, status, body) in [
            ("/api/sessions/s1/transcript", 200, "[]"),
            (
                "/api/sessions/s1/spending",
                200,
                r#"{"spend":{"known_usd":1.25,"unpriced_calls":2}}"#,
            ),
            ("/api/sessions/s2/transcript", 200, "[]"),
            (
                "/api/cards/c1/spending",
                200,
                r#"{"spend":{"known_usd":2.75,"unpriced_calls":1}}"#,
            ),
            ("/api/sessions/s3/transcript", 200, "[]"),
            ("/api/sessions/s3/spending", 404, "{}"),
        ] {
            let request = server
                .recv_timeout(Duration::from_secs(4))
                .unwrap()
                .unwrap();
            assert_eq!(request.url(), path);
            request
                .respond(Response::from_string(body).with_status_code(status))
                .unwrap();
        }
    });
    let mut app = fixture_app_for_spend(client);
    for (index, expected) in [
        (0, Some("$1.25 (2 unpriced)")),
        (1, Some("$2.75 (1 unpriced)")),
        (2, None),
    ] {
        app.row = index;
        app.page = Page::Sessions;
        app.request_open_session();
        wait_for_idle(&mut app).await;
        for skin in SKINS {
            app.display = display(&["--skin", skin, "--glyphs", "ascii"]);
            for width in [48, 100] {
                let shown = text(&draw(&app, width, 24));
                if let Some(expected) = expected {
                    assert!(shown.contains(expected), "{shown}");
                } else {
                    assert!(!shown.contains("unpriced"), "{shown}");
                }
            }
        }
    }
    fixture.join().unwrap();
}

async fn wait_for_idle(app: &mut App) {
    tokio::time::timeout(Duration::from_secs(8), async {
        while !app.in_flight.is_empty() {
            app.drain();
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("controller requests did not finish"));
}

fn fixture_app_for_spend(client: Client) -> App {
    let mut app = fixture(display(&[]));
    app.client = client;
    app.chat.live = false;
    app.sessions = [("s1", None), ("s2", Some("c1")), ("s3", None)]
        .into_iter()
        .map(|(id, card_id)| {
            serde_json::from_value(json!({
                "id":id, "project":"p", "agent":"worker", "goal":id,
                "profile_id":"general", "status":"completed", "card_id":card_id,
            }))
            .unwrap()
        })
        .collect();
    app
}

#[tokio::test]
async fn agent_change_approval_directs_the_operator_to_the_exact_preview() {
    let mut app = fixture(display(&[]));
    app.page = Page::Inbox;
    app.asks.push(Ask::Approval {
        id: "approval".into(),
        name: "agent_delete".into(),
        arguments: json!({"scope":"project","name":"reviewer"}),
        resources: vec![],
        remember_project: false,
    });
    let screen = text(&draw(&app, 60, 24));
    assert!(screen.contains("Review in Control Center > Permissions."));
    assert!(!screen.contains("Approve once"));
    app.key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE))
        .await;
    assert_eq!(app.asks.len(), 1);
    assert!(app.notice.contains("Review the exact change"));
}

#[tokio::test]
async fn extension_change_approval_routes_to_control_center_without_allow_once() {
    let mut app = fixture(display(&[]));
    app.page = Page::Inbox;
    app.asks.push(Ask::Approval {
        id: "approval".into(),
        name: "skill_add".into(),
        arguments: json!({"skill":"deploy","markdown":"# Deploy"}),
        resources: vec![],
        remember_project: false,
    });
    let screen = text(&draw(&app, 60, 24));
    assert!(screen.contains("Review in Control Center > Permissions."));
    assert!(!screen.contains("Approve once"));
    app.key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE))
        .await;
    assert_eq!(app.asks.len(), 1);
    assert!(app.notice.contains("Review the exact change"));
    app.key(KeyEvent::new(KeyCode::Char('A'), KeyModifiers::NONE))
        .await;
    assert_eq!(app.asks.len(), 1);
    assert!(app.notice.contains("Review the exact change"));
}

#[tokio::test]
async fn project_approval_only_sends_when_scope_is_advertised() {
    use std::io::Write as _;
    use tiny_http::{Response, Server};
    let server = Server::http("127.0.0.1:0").unwrap();
    let mut app = fixture(display(&[]));
    app.client = Client::new(&format!("http://{}", server.server_addr()), Auth::None).unwrap();
    let fixture = std::thread::spawn(move || {
        let recv = || {
            server
                .recv_timeout(Duration::from_secs(8))
                .unwrap()
                .unwrap()
        };
        let request = recv();
        assert_eq!(request.url(), "/api/chat/stream");
        let mut writer = request.into_writer();
        write!(
            writer,
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        for (id, scopes) in [
            ("once", json!(["once", "session"])),
            ("project", json!(["once", "project"])),
        ] {
            let body = json!({"id":id,"request_id":id,"name":"read","arguments":{"path":"bench.cfg"},"resources":[],"remember_options":scopes});
            write!(writer, "event: approval\ndata: {body}\n\n").unwrap();
        }
        writer.flush().unwrap();
        let mut request = recv();
        assert_eq!(request.url(), "/api/permissions/approvals/project/approve");
        let request_body: serde_json::Value = serde_json::from_reader(request.as_reader()).unwrap();
        assert_eq!(request_body, json!({"remember":"project"}));
        request.respond(Response::from_string("{}")).unwrap();
        drop(writer);
    });
    app.start_chat("Check approval scopes.".into());
    tokio::time::timeout(Duration::from_secs(10), async {
        while app.asks.len() != 2 {
            app.drain();
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    app.page = Page::Inbox;
    let key = KeyEvent::new(KeyCode::Char('A'), KeyModifiers::SHIFT);
    let screen = |app: &App| text(&draw(app, 48, 24));
    assert!(!screen(&app).contains("[A]"));
    app.key(key).await;
    assert_eq!(app.asks.len(), 2);
    app.ask = 1;
    assert!(screen(&app).contains("[A] Always for this project"));
    app.key(KeyEvent {
        kind: KeyEventKind::Repeat,
        ..key
    })
    .await;
    app.key(KeyEvent {
        modifiers: KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        ..key
    })
    .await;
    app.key(key).await;
    wait_for_idle(&mut app).await;
    assert_eq!(app.asks.len(), 1);
    fixture.join().unwrap();
}

#[test]
fn chat_and_board_snapshots() {
    let mut layout = String::new();
    let mut styles = String::new();
    for &skin in SKINS {
        for &theme in THEMES {
            let mut app = fixture(display(&["--skin", skin, "--theme", theme]));
            for (page, name) in [(Page::Board, "board"), (Page::Chat, "chat")] {
                app.page = page;
                let buf = draw(&app, 112, 22);
                if theme == "night" {
                    writeln!(layout, "=== {skin} / {name} ===\n{}", text(&buf)).unwrap();
                }
                writeln!(
                    styles,
                    "{skin} / {theme} / {name}: {}",
                    style_snapshot(&buf)
                )
                .unwrap();
            }
        }
    }
    if let Some(output) = env::var_os("ENTROPY_TUI_CAPTURE") {
        let output = Path::new(&output);
        fs::write(output.join("layout.snap"), &layout).unwrap();
        fs::write(output.join("styles.snap"), &styles).unwrap();
    }
    assert_eq!(layout, include_str!("snapshots/layout.snap"));
    assert_eq!(styles, include_str!("snapshots/styles.snap"));
}

#[test]
fn glyph_tiers_render_distinct_cells_at_60_columns() {
    for (tier, left, tool, border) in [
        ("ascii", "[Entropy]", "| F read", "+"),
        ("unicode", "◀Entropy▶", "┊ ≡ read", "╭"),
        ("nerd", "\u{e0b2}Entropy\u{e0b0}", "┊ \u{f0214} read", "╭"),
    ] {
        let mut app = fixture(display(&["--glyphs", tier]));
        app.projects[0].name = "Workshop café 🧰".into();
        app.chat.visit.push(Row::Reply("Tighten to 1 N·m.".into()));
        app.asks.push(Ask::Approval {
            id: "approval".into(),
            name: "Update fixture".into(),
            arguments: json!({"path":"café.json"}),
            resources: vec![],
            remember_project: false,
        });
        for page in [
            Page::Board,
            Page::Chat,
            Page::Inbox,
            Page::Sessions,
            Page::Projects,
        ] {
            app.page = page;
            let buf = draw(&app, 60, 24);
            let shown = text(&buf);
            assert!(
                shown
                    .lines()
                    .all(|row| ratatui::text::Line::from(row).width() <= 60),
                "{shown}"
            );
            assert!(shown.contains(left) && shown.contains(border), "{shown}");
            if matches!(page, Page::Chat) {
                assert!(
                    shown.contains(tool) && shown.contains("Approval required"),
                    "{shown}"
                );
            }
            if matches!(page, Page::Inbox) {
                assert!(
                    shown.contains("[a] Approve once") && shown.contains("[d] Deny"),
                    "{shown}"
                );
            }
            if tier == "ascii" {
                assert!(buf.content().iter().all(|cell| cell.symbol().is_ascii()));
            }
        }
        app.help = Help::Keyboard;
        let help = text(&draw(&app, 60, 24));
        assert!(
            help.contains("Keyboard help") && help.contains("Ctrl+Enter"),
            "{help}"
        );
        if tier == "ascii" {
            assert!(help.is_ascii());
        }
        app.help = Help::Closed;
        app.page = Page::Chat;
        for (width, height) in [(1, 1), (6, 3), (12, 7)] {
            draw(&app, width, height);
        }
    }
}

#[test]
fn respects_config_and_terminal_colour_capabilities() {
    let config = || {
        toml::from_str(
            r#"
        skin = "field-console"
        theme = "firehouse-day"
        glyphs = "nerd"
        motion = false
    "#,
        )
        .unwrap()
    };
    let configured = flags(&[]).resolve(config(), "xterm-256color", "en_US.UTF-8", "", false);
    let overridden = flags(&[
        "--skin",
        "workshop-powerline",
        "--theme",
        "night",
        "--glyphs",
        "unicode",
    ])
    .resolve(config(), "xterm-256color", "C.UTF-8", "truecolor", true);
    let limited =
        flags(&["--ansi16"]).resolve(Config::default(), "xterm-256color", "C", "truecolor", false);
    let out = |display| text(&draw(&fixture(display), 112, 20));
    assert!(out(configured).contains("Field Console"));
    assert!(out(overridden).contains("◀ Entropy ▶"));
    assert!(out(limited).is_ascii());
    let mut app = fixture(configured);
    app.page = Page::Chat;
    let unicode_nerd = text(&draw(&app, 112, 20));
    assert!(unicode_nerd.contains(" streaming...") || unicode_nerd.contains("\nstreaming..."));
    for (display, mode) in [(configured, "256"), (overridden, "off"), (limited, "16")] {
        let buf = draw(&fixture(display), 112, 20);
        let colors = buf
            .content()
            .iter()
            .flat_map(|cell| [cell.fg, cell.bg])
            .collect::<Vec<_>>();
        assert!(colors.iter().all(|color| match mode {
            "256" => matches!(color, Color::Indexed(16..=255)),
            "off" => *color == Color::Reset,
            _ => !matches!(color, Color::Indexed(_) | Color::Rgb(..) | Color::Reset),
        }));
        if mode != "off" {
            assert!(colors.iter().any(|color| *color != colors[0]));
        }
    }
}

#[test]
fn animation_steps_only_in_view_and_respects_reduced_motion() {
    let mut app = fixture(display(&[]));
    app.chat.visit.pop();
    app.page = Page::Chat;
    let now = Instant::now();
    let shown = |app: &App| text(&draw(app, 112, 20));
    assert!(shown(&app).contains("◐ thinking..."));
    assert!(!app.tick(now, 112, 20));
    assert!(!app.tick(now + Duration::from_millis(100), 112, 20));
    assert!(app.tick(now + Duration::from_millis(310), 112, 20));
    assert!(shown(&app).contains("◓ thinking..."));
    app.help = Help::Keyboard;
    assert!(!app.tick(now + Duration::from_secs(1), 112, 20));
    app.help = Help::Closed;
    assert!(!app.tick(now + Duration::from_secs(2), 112, 20));
    assert!(shown(&app).contains("◓ thinking..."));
    assert!(!app.tick(now + Duration::from_secs(3), 60, 7));
    app.display = display(&["--no-motion"]);
    let before = shown(&app);
    assert!(before.contains("thinking...") && !before.contains("◐ thinking..."));
    assert!(!app.tick(now + Duration::from_secs(10), 112, 20));
    assert_eq!(before, shown(&app));
}

fn capture(directory: &Path, name: &str, frame: &Buffer) {
    let rgb = |color| match color {
        Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
        _ => panic!("preview requires RGB"),
    };
    let mut html = String::from(
        "<!doctype html><meta charset='utf-8'><style>body{margin:0}pre{width:max-content;margin:0;font:17px/1.25 'MesloLGS Nerd Font Mono',monospace}span{white-space:pre}</style><pre>",
    );
    for row in frame.content().chunks(usize::from(frame.area().width)) {
        for cell in row {
            let symbol = cell.symbol().replace('&', "&amp;").replace('<', "&lt;");
            let bold = if cell.modifier.contains(Modifier::BOLD) {
                ";font-weight:700"
            } else {
                ""
            };
            let bg = rgb(cell.bg);
            let mut fg = rgb(cell.fg);
            if cell.modifier.contains(Modifier::DIM) {
                fg = format!("color-mix(in srgb,{fg} 72%,{bg})");
            }
            write!(
                html,
                "<span style='color:{fg};background:{bg}{bold}'>{symbol}</span>",
            )
            .unwrap();
        }
        html.push('\n');
    }
    html.push_str("</pre>");
    fs::write(directory.join(format!("{name}.html")), html).unwrap();
}

#[test]
#[ignore = "writes visual evidence; set ENTROPY_TUI_CAPTURE to a scratch directory"]
fn preview_frames() {
    let directory = env::var_os("ENTROPY_TUI_CAPTURE").unwrap();
    let directory = Path::new(&directory);
    for &skin in SKINS {
        for &theme in THEMES {
            let mut app = fixture(display(&[
                "--skin", skin, "--theme", theme, "--glyphs", "nerd",
            ]));
            capture(
                directory,
                &format!("{skin}-{theme}-board"),
                &draw(&app, 126, 24),
            );
            app.page = Page::Chat;
            capture(
                directory,
                &format!("{skin}-{theme}-chat"),
                &draw(&app, 126, 24),
            );
            if skin == "workshop-powerline" && theme == "night" {
                app.asks.push(Ask::Approval {
                    id: "approval".into(),
                    name: "attributed_edit".into(),
                    arguments: json!({"path":"bench/fixtures/bearing.json","old_string":"  \"limit\": 4,\n  \"retry\": true","new_string":"  \"limit\": 5,\n  \"retry\": false"}),
                    resources: vec![json!({"path":"bench/fixtures/bearing.json"})],
                    remember_project: true,
                });
                app.page = Page::Inbox;
                capture(
                    directory,
                    "workshop-powerline-night-approval",
                    &draw(&app, 126, 24),
                );
                app.help = Help::Keyboard;
                capture(
                    directory,
                    "workshop-powerline-night-help",
                    &draw(&app, 126, 24),
                );
            }
        }
    }
}

#[tokio::test]
#[ignore = "requires access to the local Halogen provider"]
async fn live_workshop_renders_an_in_flight_delta() {
    use harness::{
        controller::Controller,
        model_routing::{ModelRoute, ModelTarget},
        provider_config::{AuthSource, ProviderKind, ProviderProtocol},
        server::Api,
    };
    use std::sync::{mpsc, Arc};
    const MODEL: &str = "halogen-v2-abliterated";
    struct Scratch(std::path::PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let scratch = Scratch(Controller::scratch("m100b-live-halogen"));
    let path = scratch.0.clone();
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        let controller = Controller::open_fixture(&path, 1).unwrap();
        let project = controller.board.create_project("Live Workshop").unwrap();
        let provider = controller
            .providers
            .create_with_protocol(
                "Halogen",
                ProviderKind::Local,
                MODEL,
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
                    model: MODEL.into(),
                },
                fallbacks: vec![],
            })
            .unwrap();
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        send.send(format!("http://{}", server.server_addr()))
            .unwrap();
        Arc::new(Api::new(Arc::new(controller)))
            .serve_bound(server)
            .unwrap();
    });
    let client = Client::new(
        &receive.recv_timeout(Duration::from_secs(15)).unwrap(),
        Auth::None,
    )
    .unwrap();
    let mut app = App::open(client, display(&["--glyphs", "nerd"]))
        .await
        .unwrap();
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    app.key(key(KeyCode::Char('c'))).await;
    app.key(key(KeyCode::Char('e'))).await;
    for c in "Write 24 numbered lines with the exact word WORKSHOPSTREAM on every line. Start with the first line.".chars() {
        app.key(key(KeyCode::Char(c))).await;
    }
    app.key(key(KeyCode::Enter)).await;
    let mut terminal = Terminal::new(TestBackend::new(126, 24)).unwrap();
    let mut streamed = false;
    tokio::time::timeout(Duration::from_secs(75), async {
        loop {
            if app.drain() {
                terminal.draw(|frame| app.draw(frame)).unwrap();
                let buffer = terminal.backend().buffer();
                let shown = text(buffer);
                assert!(!shown.contains("Turn failed:"), "{shown}");
                if !streamed
                    && shown.contains("streaming...")
                    && shown.split_once("Assistant:").is_some_and(|(_, reply)| {
                        reply
                            .lines()
                            .next()
                            .is_some_and(|line| line.contains("WORKSHOPSTREAM"))
                    })
                {
                    assert!(shown.contains("\u{e0b2} Entropy \u{e0b0}"), "{shown}");
                    if let Some(path) = env::var_os("ENTROPY_TUI_CAPTURE") {
                        capture(Path::new(&path), "workshop-powerline-live-halogen", buffer);
                    }
                    streamed = true;
                }
                if shown.contains("Chat · Complete") {
                    assert!(
                        streamed && shown.contains("WORKSHOPSTREAM") && shown.contains(MODEL),
                        "{shown}"
                    );
                    println!(
                        "Workshop Powerline TestBackend displayed a Halogen delta before Complete."
                    );
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

const SLOW_CARD: &str = r#"{"id":"c1","project_id":"p","title":"Slow card","body":"body","status":"ready","priority":1,"dependencies":[]}"#;
const SECOND_CARD: &str = r#"{"id":"c2","project_id":"p","title":"Second card","body":"body","status":"ready","priority":1,"dependencies":[]}"#;

fn slow_mock(
    server: tiny_http::Server,
    held: std::sync::mpsc::Receiver<()>,
) -> std::thread::JoinHandle<()> {
    use tiny_http::Response;
    std::thread::spawn(move || loop {
        let Some(mut request) = server.recv_timeout(Duration::from_secs(8)).unwrap() else {
            break;
        };
        let url = request.url().to_string();
        if url == "/api/cards/c1" {
            held.recv().unwrap();
        }
        let body = match url.as_str() {
            "/api/auth/state" => json!({"required":false,"principal":null}).to_string(),
            "/api/projects" => json!([{"id":"p","name":"Work"}]).to_string(),
            "/api/projects/p/cards" => {
                let cards: Vec<serde_json::Value> = [SLOW_CARD, SECOND_CARD]
                    .iter()
                    .map(|card| serde_json::from_str(card).unwrap())
                    .collect();
                serde_json::to_string(&cards).unwrap()
            }
            "/api/cards/c1" => SLOW_CARD.to_string(),
            "/api/cards/c2" => SECOND_CARD.to_string(),
            "/api/checks/c1" | "/api/checks/c2" => "[]".to_string(),
            "/api/cards/c1/spending" | "/api/cards/c2/spending" => String::new(),
            "/api/updates" => {
                r#"{"status":"unavailable","checked_at":null,"release":null}"#.to_string()
            }
            _ => panic!("unexpected request {url}"),
        };
        let status = if body.is_empty() { 404 } else { 200 };
        request
            .respond(Response::from_string(body).with_status_code(status))
            .unwrap();
    })
}

#[tokio::test]
async fn slow_inspect_keeps_help_navigation_and_quit_responsive() {
    use tiny_http::Server;
    let server = Server::http("127.0.0.1:0").unwrap();
    let client = Client::new(&format!("http://{}", server.server_addr()), Auth::None).unwrap();
    let (send, receive) = std::sync::mpsc::channel();
    let mock = slow_mock(server, receive);
    let mut app = App::open(client, display(&[])).await.unwrap();
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let screen = |app: &App| text(&draw(app, 80, 20));
    // The inspect request is held by the mock; the key must still return at once.
    tokio::time::timeout(Duration::from_secs(2), app.key(key(KeyCode::Enter)))
        .await
        .expect("Enter must not wait for the slow card read");
    tokio::time::timeout(Duration::from_secs(2), app.key(key(KeyCode::Char('?'))))
        .await
        .expect("help must open during the slow read");
    assert!(screen(&app).contains("Keyboard help"));
    tokio::time::timeout(Duration::from_secs(2), app.key(key(KeyCode::Esc)))
        .await
        .expect("help must close during the slow read");
    tokio::time::timeout(Duration::from_secs(2), app.key(key(KeyCode::Down)))
        .await
        .expect("navigation must work during the slow read");
    assert_eq!(app.row, 1);
    tokio::time::timeout(Duration::from_secs(2), app.key(key(KeyCode::Up)))
        .await
        .expect("navigation must work during the slow read");
    assert_eq!(app.row, 0);
    send.send(()).unwrap();
    wait_for_idle(&mut app).await;
    let shown = screen(&app);
    assert!(shown.contains("Slow card"), "{shown}");
    tokio::time::timeout(Duration::from_secs(2), app.key(key(KeyCode::Esc)))
        .await
        .expect("Esc must close the inspector");
    tokio::time::timeout(Duration::from_secs(2), app.key(key(KeyCode::Char('q'))))
        .await
        .expect("quit must work after the slow read");
    assert!(app.quit);
    mock.join().unwrap();
}

#[tokio::test]
async fn late_inspect_does_not_replace_a_new_selection() {
    use tiny_http::Server;
    let server = Server::http("127.0.0.1:0").unwrap();
    let client = Client::new(&format!("http://{}", server.server_addr()), Auth::None).unwrap();
    let (send, receive) = std::sync::mpsc::channel();
    let mock = slow_mock(server, receive);
    let mut app = App::open(client, display(&[])).await.unwrap();
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    tokio::time::timeout(Duration::from_secs(2), app.key(key(KeyCode::Enter)))
        .await
        .expect("Enter must not wait for the slow card read");
    tokio::time::timeout(Duration::from_secs(2), app.key(key(KeyCode::Down)))
        .await
        .expect("navigation must work during the slow read");
    send.send(()).unwrap();
    wait_for_idle(&mut app).await;
    assert!(
        app.inspector.is_none(),
        "late data replaced another selection"
    );
    mock.join().unwrap();
}

#[tokio::test]
async fn stop_receipt_is_kept_and_never_retried() {
    use tiny_http::{Response, Server};
    let server = Server::http("127.0.0.1:0").unwrap();
    let client = Client::new(&format!("http://{}", server.server_addr()), Auth::None).unwrap();
    let (send, receive) = std::sync::mpsc::channel();
    let mock = std::thread::spawn(move || {
        let mut request = server
            .recv_timeout(Duration::from_secs(8))
            .unwrap()
            .unwrap();
        assert_eq!(request.url(), "/api/sessions/s_workshop_12/stop");
        let body: serde_json::Value = serde_json::from_reader(request.as_reader()).unwrap();
        assert_eq!(body, json!({"project_id":"p"}));
        receive.recv().unwrap();
        request
            .respond(Response::from_string(
                json!({"session_id":"s_workshop_12","status":"stopped",
                    "cleanup":{"state":"failed","error":"pool busy"}})
                .to_string(),
            ))
            .unwrap();
        assert!(
            server
                .recv_timeout(Duration::from_millis(300))
                .unwrap()
                .is_none(),
            "the stop was silently retried"
        );
    });
    let mut app = fixture(display(&[]));
    app.client = client;
    app.page = Page::Chat;
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    tokio::time::timeout(Duration::from_secs(2), app.key(key(KeyCode::F(4))))
        .await
        .expect("confirm must not wait");
    tokio::time::timeout(Duration::from_secs(2), app.key(key(KeyCode::F(4))))
        .await
        .expect("stop must not wait for the slow receipt");
    tokio::time::timeout(Duration::from_secs(2), app.key(key(KeyCode::F(4))))
        .await
        .expect("the repeat guard must not wait");
    assert_eq!(app.notice, "Stop already requested.");
    send.send(()).unwrap();
    wait_for_idle(&mut app).await;
    assert!(
        app.notice
            .contains("Stop committed; resource cleanup failed: pool busy"),
        "{}",
        app.notice
    );
    assert_eq!(app.chat.status, "Stopping");
    mock.join().unwrap();
}
