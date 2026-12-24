use harness::controller::Controller;
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
use harness::server::Api;
use serde_json::{json, Value};
use std::sync::{mpsc, Arc};
use std::time::Duration;
use tiny_http::{Header, Response, Server};

/// The limit of a wait for something that must come.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

#[cfg(not(target_os = "android"))]
#[path = "support/surreal.rs"]
mod surreal;

fn tool(name: &str, arguments: Value) -> Value {
    json!({"tool_calls":[{"index":0,"id":"call-1","type":"function",
        "function":{"name":name,"arguments":arguments.to_string()}}]})
}

fn mock(replies: Vec<Value>) -> (String, mpsc::Receiver<String>) {
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        for reply in replies {
            let Some(mut request) = server.recv_timeout(TEST_WAIT).unwrap() else {
                break;
            };
            let mut body = String::new();
            request.as_reader().read_to_string(&mut body).unwrap();
            let _ = send.send(body);
            let body = format!(
                "data: {}\n\ndata: [DONE]\n\n",
                json!({"choices":[{"delta":reply,"message":reply}]})
            );
            let _ = request.respond(
                Response::from_string(body)
                    .with_header(Header::from_bytes("Content-Type", "text/event-stream").unwrap()),
            );
        }
    });
    (base, receive)
}

fn setup(base: &str) -> (Arc<Controller>, String, String) {
    setup_with(base, |controller| controller)
}

fn setup_with(
    base: &str,
    configure: impl FnOnce(Controller) -> Controller,
) -> (Arc<Controller>, String, String) {
    setup_controller(
        base,
        configure(Controller::open_fixture(&Controller::scratch("m58"), 1).unwrap()),
    )
}

fn setup_controller(base: &str, controller: Controller) -> (Arc<Controller>, String, String) {
    let controller = Arc::new(controller);
    let project = controller.board.create_project("interactions").unwrap().id;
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
        .create("operator", &project, "M58")
        .unwrap()
        .id;
    (controller, project, session)
}

fn question() -> Value {
    tool(
        "question",
        json!({"questions":[{"header":"Color","question":"What color?",
        "options":[{"label":"Blue","description":"Use blue"}]}]}),
    )
}

fn chat(
    api: Arc<Api>,
    project: &str,
    session: &str,
) -> (mpsc::Receiver<String>, std::thread::JoinHandle<String>) {
    let body =
        json!({"project_id":project,"session_id":session,"input":"Make the design"}).to_string();
    let (send, receive) = mpsc::channel();
    let join = std::thread::spawn(move || {
        let mut all = String::new();
        api.stream_chat(&body, &mut |frame| {
            all.push_str(frame);
            let _ = send.send(frame.to_string());
        })
        .unwrap();
        all
    });
    (receive, join)
}

fn interaction(frames: mpsc::Receiver<String>) -> Value {
    for frame in frames.iter() {
        if let Some(payload) = frame.strip_prefix("event: interaction\ndata: ") {
            return serde_json::from_str(payload.trim()).unwrap();
        }
    }
    panic!("chat finished without an interaction SSE frame")
}

fn post(api: &Api, id: &str, action: &str, data: Value) -> Value {
    let (status, body) = api.handle(
        "POST",
        &format!("/api/interactions/{id}/{action}"),
        &data.to_string(),
    );
    assert_eq!(status, 200, "{body}");
    serde_json::from_str(&body).unwrap()
}

#[test]
fn question_waits_for_api_answer_and_emits_resolved_frame() {
    let (base, requests) = mock(vec![question(), json!({"content":"Done"})]);
    let (controller, project, session) = setup(&base);
    let api = Arc::new(Api::new(controller.clone()));
    let (frames, join) = chat(api.clone(), &project, &session);
    let event = interaction(frames);
    assert_eq!(event["kind"], "question");
    assert_eq!(event["payload"]["questions"][0]["header"], "Color");
    assert!(!join.is_finished());
    let id = event["id"].as_str().unwrap();
    let row = post(
        &api,
        id,
        "answer",
        json!({"answer":{"answers":[["Blue"]],"note":"Cobalt"}}),
    );
    assert_eq!(row["state"], "answered");
    let output = join.join().unwrap();
    assert!(output.contains("event: interaction_resolved\n"), "{output}");
    assert!(output.contains("Cobalt"), "{output}");
    let request = requests.iter().nth(1).unwrap();
    assert!(
        request.contains("Blue") && request.contains("Cobalt"),
        "{request}"
    );
    let transcript = controller.sessions.transcript(&session).unwrap();
    assert!(transcript
        .iter()
        .any(|entry| entry.role == "interaction" && entry.text.contains(id)));
}

#[test]
fn question_decline_reaches_the_model() {
    let (base, requests) = mock(vec![question(), json!({"content":"Done"})]);
    let (controller, project, session) = setup(&base);
    let api = Arc::new(Api::new(controller));
    let (frames, join) = chat(api.clone(), &project, &session);
    let event = interaction(frames);
    let row = post(&api, event["id"].as_str().unwrap(), "decline", json!({}));
    assert_eq!(row["state"], "declined");
    join.join().unwrap();
    assert!(requests
        .iter()
        .nth(1)
        .unwrap()
        .contains("the operator declined to answer"));
}

#[test]
fn renders_now_later_and_display_only() {
    for mode in ["now", "later", "none"] {
        let (base, requests) = mock(vec![
            tool(
                "render",
                json!({"title":"Mockup","html":"<p>Demo</p>","await":mode}),
            ),
            json!({"content":"Done"}),
            json!({"content":"Continued"}),
        ]);
        let (controller, project, session) = setup(&base);
        let api = Arc::new(Api::new(controller.clone()));
        let (frames, join) = chat(api.clone(), &project, &session);
        let event = interaction(frames);
        let id = event["id"].as_str().unwrap();
        assert_eq!(event["kind"], "render");
        assert_eq!(event["payload"]["await"], mode);
        if mode == "now" {
            post(
                &api,
                id,
                "answer",
                json!({"answer":{"button":"Accept"},"summary":"Mockup approved"}),
            );
            join.join().unwrap();
            assert!(requests.iter().nth(1).unwrap().contains("Mockup approved"));
        } else {
            join.join().unwrap();
            let (status, row) = api.handle("GET", &format!("/api/interactions/{id}"), "");
            assert_eq!(status, 200);
            let row: Value = serde_json::from_str(&row).unwrap();
            assert_eq!(
                row["state"],
                if mode == "later" {
                    "pending"
                } else {
                    "answered"
                }
            );
            assert_eq!(row["answer"], Value::Null);
            if mode == "later" {
                post(
                    &api,
                    id,
                    "answer",
                    json!({"answer":{"button":"Accept"},"summary":"Late mockup approval"}),
                );
                chat(api, &project, &session).1.join().unwrap();
                assert!(requests
                    .iter()
                    .nth(2)
                    .unwrap()
                    .contains("Late mockup approval"));
            }
        }
    }
}

#[test]
fn render_rejects_external_resources() {
    let (base, requests) = mock(vec![
        tool(
            "render",
            json!({"title":"Unsafe","await":"none","html":"<SCRIPT SRC = 'https://example.test/script.js'></SCRIPT>"}),
        ),
        json!({"content":"Done"}),
    ]);
    let (controller, project, session) = setup(&base);
    let (_, join) = chat(Arc::new(Api::new(controller)), &project, &session);
    assert!(!join.join().unwrap().contains("event: interaction\n"));
    assert!(requests.iter().nth(1).unwrap().contains("external"));
}

#[test]
fn secret_endpoint_and_shell_do_not_disclose_value() {
    let dir = Controller::scratch("m58-secret");
    let (controller, marker) = secret_endpoint_scenario(&dir);
    if dir.join("surreal").is_dir() {
        assert!(scan_surreal_files(&dir.join("surreal"), &marker) > 0);
        assert_no_secret(&dir.join("secrets.db"), &marker);
    } else {
        for file in ["interactions.db", "sessions.db", "traces.db", "secrets.db"] {
            assert_no_secret(&dir.join(file), &marker);
        }
    }
    drop(controller);
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(not(target_os = "android"))]
#[test]
fn external_secret_endpoint_and_shell_do_not_disclose_value() {
    if std::env::var_os("ENTROPY_STORE_BACKEND").is_some() {
        // The unforced workspace run provides the external credentials.
        return;
    }
    let dir = Controller::scratch("m58-secret-external");
    if let Some(external) = surreal::Fixture::prepare(&dir) {
        let (controller, marker) = secret_endpoint_scenario(&dir);
        assert_no_secret(&dir.join("secrets.db"), &marker);
        let export = external.export();
        assert!(export.contains("INSERT"));
        assert!(export.contains("m58-token"), "interaction was not exported");
        assert!(
            !export.contains(&marker),
            "external export includes the private value"
        );
        drop(controller);
        drop(external);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

fn assert_no_secret(path: &std::path::Path, marker: &str) {
    fn check(path: &std::path::Path, marker: &str) {
        let data = std::fs::read(path).unwrap();
        assert!(
            !data
                .windows(marker.len())
                .any(|row| row == marker.as_bytes()),
            "private value found in {}",
            path.display()
        );
    }
    check(path, marker);
    for suffix in ["-wal", "-journal"] {
        let sidecar = path.with_file_name(format!(
            "{}{suffix}",
            path.file_name().unwrap().to_string_lossy()
        ));
        if sidecar.is_file() {
            check(&sidecar, marker);
        }
    }
}

fn scan_surreal_files(dir: &std::path::Path, marker: &str) -> usize {
    let mut count = 0;
    for file in std::fs::read_dir(dir).unwrap() {
        let file = file.unwrap();
        let kind = file.file_type().unwrap();
        if kind.is_dir() {
            count += scan_surreal_files(&file.path(), marker);
        } else if kind.is_file() && file.metadata().unwrap().len() > 0 {
            assert_no_secret(&file.path(), marker);
            count += 1;
        }
    }
    count
}

fn secret_endpoint_scenario(dir: &std::path::Path) -> (Arc<Controller>, String) {
    // Start the mock request deadline after opening durable state.
    let controller = Controller::open_fixture(dir, 1).unwrap();
    let (base, requests) = mock(vec![
        tool(
            "secret_request",
            json!({"label":"Credential","reason":"Test the env", "env":"TEST_TOKEN","save_as":"m58-token"}),
        ),
        tool(
            "managed_shell",
            json!({"command":"printf '%s' \"$TEST_TOKEN\"; test -n \"$TEST_TOKEN\"", "secret_env":{"TEST_TOKEN":"m58-token"}}),
        ),
        json!({"content":"Done"}),
    ]);
    let (controller, project, session) = setup_controller(&base, controller);
    let api = Arc::new(Api::new(controller.clone()));
    let (frames, join) = chat(api.clone(), &project, &session);
    let event = interaction(frames);
    assert_eq!(event["kind"], "secret");
    let id = event["id"].as_str().unwrap();
    let marker = format!("m58-secret-value-{}", uuid::Uuid::new_v4());
    let row = post(&api, id, "secret", json!({"value":marker}));
    assert!(!row.to_string().contains(&marker));
    assert_eq!(
        controller
            .secrets
            .resolve_named(&project, "m58-token")
            .unwrap(),
        marker
    );
    let output = join.join().unwrap();
    assert!(output.contains("secret stored as m58-token"), "{output}");
    assert!(
        output.contains("exit 0") && output.contains("[REDACTED]"),
        "{output}"
    );
    assert!(!output.contains(&marker));
    assert!(!format!("{:?}", controller.sessions.transcript(&session).unwrap()).contains(&marker));
    let requests: Vec<_> = requests.iter().collect();
    assert_eq!(requests.len(), 3);
    assert!(requests.iter().all(|body| !body.contains(&marker)));
    (controller, marker)
}

#[test]
fn notify_creates_notification() {
    let (base, _) = mock(vec![
        tool(
            "notify",
            json!({"title":"Checkpoint","body":"Ready to review","level":"warning"}),
        ),
        json!({"content":"Done"}),
    ]);
    let (controller, project, session) = setup(&base);
    controller
        .discord
        .bind("m58-thread", &session, &["operator"])
        .unwrap();
    chat(Arc::new(Api::new(controller.clone())), &project, &session)
        .1
        .join()
        .unwrap();
    assert!(controller
        .notifications
        .list(false)
        .unwrap()
        .iter()
        .any(|note| note.title == "Checkpoint"));
    assert!(controller
        .discord
        .outbox()
        .iter()
        .any(|item| item.text.contains("Checkpoint")));
}

#[test]
fn streaming_http_does_not_block_the_answer_request() {
    use std::io::{BufRead, BufReader, Read};
    let (base, _) = mock(vec![question(), json!({"content":"Done"})]);
    let (controller, project, session) =
        setup_with(&base, |ctl| ctl.with_interaction_wait(TEST_WAIT));
    let api = Arc::new(Api::new(controller));
    let server = Server::http("127.0.0.1:0").unwrap();
    let address = format!("http://{}", server.server_addr());
    std::thread::spawn(move || api.serve_bound(server).unwrap());
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(90))
        .build()
        .unwrap();
    let response = client
        .post(format!("{address}/api/chat/stream"))
        .header("Content-Type", "application/json")
        .body(
            json!({"project_id":project,"session_id":session,"input":"Tell me a color"})
                .to_string(),
        )
        .send()
        .unwrap();
    let mut stream = BufReader::new(response);
    let mut line = String::new();
    loop {
        line.clear();
        assert_ne!(
            stream.read_line(&mut line).unwrap(),
            0,
            "stream closed before interaction"
        );
        if line.trim_end() == "event: interaction" {
            break;
        }
    }
    line.clear();
    stream.read_line(&mut line).unwrap();
    let event: Value =
        serde_json::from_str(line.trim_end().strip_prefix("data: ").unwrap()).unwrap();
    let id = event["id"].as_str().unwrap();
    let url = format!("{address}/api/interactions/{id}/answer");
    let answer = client
        .post(&url)
        .header("Content-Type", "application/json")
        .body(json!({"answer":{"answers":[["Blue"]]}}).to_string())
        .send()
        .unwrap();
    assert_eq!(answer.status().as_u16(), 200);
    let duplicate = client
        .post(url)
        .header("Content-Type", "application/json")
        .body(json!({"answer":{"answers":[["Blue"]]}}).to_string())
        .send()
        .unwrap();
    assert_eq!(duplicate.status().as_u16(), 409);
    let mut rest = String::new();
    stream.read_to_string(&mut rest).unwrap();
    assert!(
        rest.contains("event: interaction_resolved\n") && rest.contains("event: done\n"),
        "{rest}"
    );
}

#[test]
fn interaction_routes_require_operator_for_mutations() {
    use harness::auth::Role;
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m58-auth"), 1).unwrap());
    for (name, role) in [
        ("owner", Role::Owner),
        ("viewer", Role::Viewer),
        ("operator", Role::Operator),
    ] {
        controller
            .auth
            .set_password(name, role, "fixture password")
            .unwrap();
    }
    controller.auth.set_required(true).unwrap();
    let viewer = controller
        .auth
        .authenticate("viewer", "fixture password")
        .unwrap()
        .unwrap();
    let operator = controller
        .auth
        .authenticate("operator", "fixture password")
        .unwrap()
        .unwrap();
    let api = Api::new(controller);
    let call = |method, path, body, session| api.handle_with_auth(method, path, body, session).0;
    assert_eq!(call("GET", "/api/interactions", "", None), 401);
    assert_eq!(
        call("GET", "/api/interactions", "", Some(viewer.token.as_str())),
        200
    );
    for (action, body) in [
        ("answer", "{\"answer\":{}}"),
        ("decline", ""),
        ("secret", "{\"value\":\"fixture\"}"),
    ] {
        let path = format!("/api/interactions/missing/{action}");
        assert_eq!(
            api.handle_with_auth("POST", &path, body, Some(&viewer.token))
                .0,
            403
        );
        assert_eq!(
            api.handle_with_auth("POST", &path, body, Some(&operator.token))
                .0,
            404
        );
    }
}

#[test]
fn timed_out_question_stays_pending_and_is_injected_once() {
    let (base, requests) = mock(vec![
        question(),
        json!({"content":"Waiting"}),
        json!({"content":"Resumed"}),
        json!({"content":"Done"}),
    ]);
    let (controller, project, session) = setup_with(&base, |ctl| {
        ctl.with_interaction_wait(Duration::from_millis(30))
    });
    let api = Arc::new(Api::new(controller));
    let (frames, join) = chat(api.clone(), &project, &session);
    let event = interaction(frames);
    let output = join.join().unwrap();
    assert!(
        output.contains("the question stays open") && output.contains("\"state\":\"pending\""),
        "{output}"
    );
    let path = format!("/api/interactions?project={project}&session={session}&state=pending");
    let (status, rows) = api.handle("GET", &path, "");
    assert_eq!(status, 200);
    let rows: Value = serde_json::from_str(&rows).unwrap();
    assert_eq!(rows[0]["id"], event["id"]);
    post(
        &api,
        event["id"].as_str().unwrap(),
        "answer",
        json!({"answer":{"answers":["Use midnight blue"]}}),
    );
    chat(api.clone(), &project, &session).1.join().unwrap();
    chat(api, &project, &session).1.join().unwrap();
    let requests: Vec<_> = requests.iter().collect();
    assert!(requests[2].contains("Operator answers:") && requests[2].contains("Use midnight blue"));
    assert!(!requests[3].contains("Use midnight blue"));
}

#[test]
fn card_releases_attempt_and_resumes_with_operator_answer() {
    use harness::board::{BlockKind, CardStatus};
    use harness::card_run::{run_card, CardRunPolicy};
    let (base, requests) = mock(vec![question(), json!({"content": "Made a decision"})]);
    let (controller, project, _) = setup(&base);
    let repo = harness::fixture::DisposableRepo::new("m58-card");
    harness::git_projects::locate(&controller.board, &project, repo.root.to_str().unwrap())
        .unwrap();
    let card = controller
        .board
        .create_card(&project, "Decide color", "", 3, &[])
        .unwrap();
    let policy = CardRunPolicy {
        approval_wait: Some(Duration::from_millis(20)),
        ..Default::default()
    };
    let first = run_card(&controller, &card.id, &policy).unwrap();
    assert_eq!(first.card_state, CardStatus::Blocked, "{first:?}");
    assert_eq!(first.status, "waiting_for_operator");
    assert!(controller
        .board
        .attempts(&card.id)
        .unwrap()
        .iter()
        .all(|attempt| attempt.finished_at.is_some()));
    assert!(controller
        .board
        .blocks(&card.id)
        .unwrap()
        .iter()
        .any(|block| block.kind == BlockKind::NeedsInput
            && block.reason.contains("waiting for the operator: Color")));
    assert!(controller
        .notifications
        .list(false)
        .unwrap()
        .iter()
        .any(|notice| notice.title == "Waiting for the operator"));
    let reserved = controller.board.attempts(&card.id).unwrap().len();
    let still_waiting = run_card(&controller, &card.id, &policy).unwrap();
    assert_eq!(still_waiting.status, "waiting_for_operator");
    assert_eq!(controller.board.attempts(&card.id).unwrap().len(), reserved);
    let dir = controller.dir.clone();
    drop(controller);
    let controller = Arc::new(Controller::open_fixture(&dir, 1).unwrap());
    assert_eq!(
        controller.board.card(&card.id).unwrap().status,
        CardStatus::Blocked
    );
    let api = Api::new(controller.clone());
    let (status, rows) = api.handle(
        "GET",
        &format!("/api/interactions?card={}&state=pending", card.id),
        "",
    );
    assert_eq!(status, 200);
    let rows: Value = serde_json::from_str(&rows).unwrap();
    post(
        &api,
        rows[0]["id"].as_str().unwrap(),
        "answer",
        json!({"answer":{"answers":[["Blue"]],"note":"Use a darker shade"}}),
    );
    assert_eq!(
        controller.board.card(&card.id).unwrap().status,
        CardStatus::Ready
    );
    let _ = run_card(&controller, &card.id, &policy).unwrap();
    let request = requests.iter().nth(1).unwrap();
    assert!(
        request.contains("Operator answers:") && request.contains("Use a darker shade"),
        "{request}"
    );
}

#[test]
fn browser_refuses_invalid_url_and_reports_missing_chromium() {
    let (base, requests) = mock(vec![
        tool(
            "browser",
            json!({"action":"open","url":"file:///etc/hosts"}),
        ),
        tool(
            "browser",
            json!({"action":"open","url":"http://127.0.0.1:12345"}),
        ),
        json!({"content":"Done"}),
    ]);
    let (controller, project, session) = setup_with(&base, |mut ctl| {
        ctl.browser = harness::browser::Browser::with_executable(
            &ctl.dir,
            ctl.dir.join("nonexistent-chromium"),
        );
        ctl
    });
    let mut settings = controller.board.project_settings(&project).unwrap();
    settings.sandbox.browser_allowlist = vec!["127.0.0.1:12345".into()];
    controller
        .board
        .set_project_settings(&project, &settings)
        .unwrap();
    chat(Arc::new(Api::new(controller)), &project, &session)
        .1
        .join()
        .unwrap();
    let requests: Vec<_> = requests.iter().collect();
    assert!(requests[1].contains("only http and https"));
    assert!(requests[2].contains("no Chromium found; set ENTROPY_CHROMIUM"));
}

#[test]
fn offline_card_refuses_browser_egress() {
    use harness::agent::{InferenceRouter, ModelResponse, ScriptedModel, ToolCall};
    use harness::card_run::{run_card, CardRunPolicy};
    let controller = Controller::open_fixture(&Controller::scratch("m58-offline"), 1).unwrap();
    let project = controller.board.create_project("offline").unwrap();
    let repo = harness::fixture::DisposableRepo::new("m58-offline");
    harness::git_projects::locate(&controller.board, &project.id, repo.root.to_str().unwrap())
        .unwrap();
    let card = controller
        .board
        .create_card(&project.id, "No egress", "", 3, &[])
        .unwrap();
    let policy = CardRunPolicy {
        offline: true,
        router_builder: Some(Box::new(|| {
            InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
                ModelResponse::ToolCalls(vec![ToolCall {
                    id: "offline".into(),
                    name: "browser".into(),
                    arguments: json!({"action":"open","url":"http://127.0.0.1:12345"}),
                }]),
            ]))])
        })),
        ..Default::default()
    };
    let result = run_card(&controller, &card.id, &policy).unwrap();
    assert!(result
        .error
        .unwrap()
        .contains("egress denied for tool: browser"));
}

#[test]
fn chromium_read_fits_a_32k_model_and_supports_followup_pages() {
    check_chromium_read_pages(32_768, 3584, false);
}

// The chat schema and guide no longer fit a 16k window together with a
// replayed browser page. This test pins bounded paging for the 32k
// window instead; the controller gives an honest error for a window
// that truly cannot fit the request.
#[test]
fn chromium_read_with_a_long_cjk_title_fits_a_32k_model() {
    check_chromium_read_pages(32_768, 3584, true);
}

fn check_chromium_read_pages(window: u64, cap: usize, long_title: bool) {
    if harness::browser::find_chromium().is_none() {
        eprintln!("browser paging not_run: no Chromium found");
        return;
    }
    let site = Server::http("127.0.0.1:0").unwrap();
    let address = site.server_addr().to_string();
    let url = format!("http://{address}/");
    std::thread::spawn(move || {
        if let Some(request) = site.recv_timeout(TEST_WAIT).unwrap() {
            let _ = request.respond(
                Response::from_string(format!(
                    "<title>{}</title><p>{}</p>",
                    if long_title {
                        "漢".repeat(500)
                    } else {
                        "Paging".into()
                    },
                    "🦀é".repeat(4000)
                ))
                .with_header(
                    Header::from_bytes("Content-Type", "text/html; charset=utf-8").unwrap(),
                ),
            );
        }
    });
    let (base, requests) = mock(vec![
        tool("browser", json!({"action":"open","url":url})),
        tool(
            "browser",
            if long_title {
                json!({"action":"read","offset":2,"limit":1})
            } else {
                json!({"action":"read"})
            },
        ),
        tool("browser", json!({"action":"read","offset":5,"limit":4})),
        json!({"content":"Done"}),
    ]);
    let (ctl, project, session) = setup(&base);
    let mut provider = ctl.providers.list().unwrap().remove(0);
    provider.context_windows.insert("model-x".into(), window);
    ctl.providers.upsert(&provider).unwrap();
    let mut settings = ctl.board.project_settings(&project).unwrap();
    settings.sandbox.browser_allowlist = vec![address];
    ctl.board.set_project_settings(&project, &settings).unwrap();
    let result = chat(Arc::new(Api::new(ctl)), &project, &session)
        .1
        .join()
        .unwrap();
    assert!(result.contains("Done"), "chat did not finish: {result}");
    let payloads: Vec<_> = requests
        .try_iter()
        .map(|body| serde_json::from_str::<Value>(&body).unwrap())
        .collect();
    let page = |i: usize| {
        let output = payloads[i]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .rev()
            .find(|m| m["role"] == "tool")
            .unwrap()["content"]
            .as_str()
            .unwrap();
        assert!(output.len() <= cap);
        serde_json::from_str::<Value>(output).expect("complete browser page")
    };
    let first = page(2);
    let first_text = first["text"].as_str().unwrap();
    if long_title {
        assert_eq!(first_text, "é");
        assert_eq!(first["offset"], 2);
        assert_eq!(first["next_offset"], 3);
        let title = first["title"].as_str().unwrap();
        // The browser tool caps the title at 500 characters. A small
        // preview window truncates it with an ellipsis; the 32k window
        // fits the whole title. Either way it stays bounded and the page
        // stays well-formed.
        assert!(title.starts_with('漢') && title.chars().count() <= 500);
    } else {
        assert_eq!(first["offset"], 0);
        assert!(!first_text.is_empty());
        assert_eq!(first["next_offset"], first_text.encode_utf16().count());
    }
    let next = page(3);
    assert_eq!(next["offset"], 5);
    let text = next["text"].as_str().unwrap();
    assert_eq!(text, "é🦀é");
    assert_eq!(
        next["next_offset"].as_u64().unwrap(),
        next["offset"].as_u64().unwrap() + text.encode_utf16().count() as u64
    );
}

#[test]
fn chromium_opens_reads_screenshots_and_closes() {
    if harness::browser::find_chromium().is_none() {
        eprintln!("browser live path not_run: no Chromium found");
        return;
    }
    let site = Server::http("127.0.0.1:0").unwrap();
    let address = site.server_addr().to_string();
    let url = format!("http://{address}");
    std::thread::spawn(move || {
        // Controller setup precedes the browser's own 20-second deadline.
        if let Some(request) = site.recv_timeout(Duration::from_secs(60)).unwrap() {
            let _ = request.respond(Response::from_string("<title>M58 Page</title><p>Hello Chromium</p><input id='field'><button id='save' onclick=\"document.querySelector('p').innerText=document.querySelector('input').value\">Save</button>").with_header(
                Header::from_bytes("Content-Type", "text/html").unwrap(),
            ));
        }
    });
    let (base, _) = mock(vec![
        tool("browser", json!({"action":"open","url":url})),
        tool("browser", json!({"action":"read"})),
        tool(
            "browser",
            json!({"action":"type","selector":"#field","text":"Saved by M58"}),
        ),
        tool("browser", json!({"action":"click","selector":"#save"})),
        tool("browser", json!({"action":"read"})),
        tool("browser", json!({"action":"screenshot"})),
        tool("browser", json!({"action":"close"})),
        json!({"content":"Done"}),
    ]);
    let (controller, project, session) = setup(&base);
    let mut settings = controller.board.project_settings(&project).unwrap();
    settings.sandbox.browser_allowlist = vec![address];
    controller
        .board
        .set_project_settings(&project, &settings)
        .unwrap();
    let output = chat(Arc::new(Api::new(controller.clone())), &project, &session)
        .1
        .join()
        .unwrap();
    let outputs: Vec<_> = output
        .split("\n\n")
        .filter_map(|frame| frame.strip_prefix("event: tool_result\ndata: "))
        .map(|data| {
            serde_json::from_str::<Value>(data).unwrap()["output"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
    let structured = |index: usize| {
        serde_json::from_str::<Value>(&outputs[index]).unwrap_or_else(|err| {
            panic!(
                "browser result {index}: {err}: {}",
                outputs[index].chars().take(300).collect::<String>()
            )
        })
    };
    assert_eq!(structured(0)["title"], "M58 Page");
    assert!(structured(1)["text"]
        .as_str()
        .unwrap()
        .contains("Hello Chromium"));
    assert_eq!(outputs[2], "typed");
    assert_eq!(outputs[3], "clicked");
    assert!(structured(4)["text"]
        .as_str()
        .unwrap()
        .contains("Saved by M58"));
    assert_eq!(outputs[6], "browser closed");
    let screenshot = structured(5);
    assert_eq!(screenshot["title"], "M58 Page");
    let png = controller
        .dir
        .join("screenshots")
        .join(format!("{}.png", screenshot["id"].as_str().unwrap()));
    // Windows can return a short user name in TEMP and a verbatim path
    // for the saved screenshot. Both must resolve to the expected file.
    assert_eq!(
        std::fs::canonicalize(screenshot["path"].as_str().unwrap()).unwrap(),
        png.canonicalize().unwrap()
    );
    assert!(std::fs::read(png)
        .unwrap()
        .starts_with(b"\x89PNG\r\n\x1a\n"));
}

/// Screenshots are served by exact id only; no path can be named.
#[test]
fn screenshots_are_served_by_id_only() {
    let dir = harness::controller::Controller::scratch("m58-shot");
    let controller =
        std::sync::Arc::new(harness::controller::Controller::open_fixture(&dir, 1).unwrap());
    let id = format!("shot-{}", uuid::Uuid::new_v4());
    std::fs::create_dir_all(dir.join("screenshots")).unwrap();
    std::fs::write(
        dir.join("screenshots").join(format!("{id}.png")),
        b"\x89PNG",
    )
    .unwrap();
    std::fs::write(dir.join("secret.png"), b"nope").unwrap();
    let api = harness::server::Api::new(controller);
    assert_eq!(api.screenshot(&id).as_deref(), Some(&b"\x89PNG"[..]));
    assert!(api.screenshot("../secret").is_none());
    assert!(api.screenshot("shot-../../secret").is_none());
    assert!(api.screenshot("shot-not-a-uuid").is_none());
}
