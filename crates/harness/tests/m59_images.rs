//! Attachment HTTP and multimodal chat contracts.

use base64::Engine;
use harness::provider_config::{AuthSource, ProviderConfig, ProviderKind, ProviderProtocol};
use harness::{controller::Controller, server::Api};
use serde_json::{json, Value};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use tiny_http::{Response, Server};

/// The limit of a wait for something that must come.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

fn controller(label: &str) -> Arc<Controller> {
    Arc::new(Controller::open_fixture(&Controller::scratch(label), 1).unwrap())
}

fn http_api(controller: Arc<Controller>) -> String {
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let api = Arc::new(Api::new(controller));
    std::thread::spawn(move || api.serve_bound(server).unwrap());
    base
}

#[test]
fn content_routes_require_auth_and_serve_only_safe_types_inline() {
    let controller = controller("m59-content");
    let owner = controller
        .auth
        .setup_owner("owner", "m59-test-password")
        .unwrap()
        .unwrap();
    controller.auth.set_required(true).unwrap();
    let base = http_api(controller.clone());
    let client = reqwest::blocking::Client::new();
    let png = b"\x89PNG\r\n\x1a\n";
    for (name, mime, bytes, disposition) in [
        ("test.png", "image/png", png.as_slice(), None),
        (
            "x\".txt",
            "text/plain",
            b"test",
            Some("attachment; filename=\"x_.txt\""),
        ),
        (
            "test.svg",
            "image/svg+xml",
            b"<svg/>",
            Some("attachment; filename=\"test.svg\""),
        ),
    ] {
        let record = controller
            .attachments
            .attach(
                "ses",
                name,
                mime,
                &base64::engine::general_purpose::STANDARD.encode(bytes),
            )
            .unwrap();
        let meta = format!("{base}/api/attachments/{}", record.id);
        let content = format!("{meta}/content");
        for url in [&meta, &content] {
            assert_eq!(client.get(url).send().unwrap().status(), 401);
        }
        let response = client.get(meta).bearer_auth(&owner.token).send().unwrap();
        assert_eq!(response.status(), 200);
        let record: Value = response.json().unwrap();
        assert_eq!(record["kind"], "upload");
        let response = client
            .get(content)
            .bearer_auth(&owner.token)
            .send()
            .unwrap();
        assert_eq!(response.status(), 200);
        let headers = response.headers();
        assert_eq!(
            headers["content-type"],
            if disposition.is_some() {
                "application/octet-stream"
            } else {
                mime
            }
        );
        assert_eq!(
            headers
                .get("content-disposition")
                .map(|v| v.to_str().unwrap()),
            disposition
        );
        assert_eq!(headers["x-content-type-options"], "nosniff");
        assert_eq!(
            headers["content-security-policy"],
            "default-src 'none'; sandbox"
        );
        assert_eq!(headers["cache-control"], "private, max-age=3600");
        assert_eq!(response.bytes().unwrap().as_ref(), bytes);
    }
    for suffix in ["", "/content"] {
        assert_eq!(
            client
                .get(format!("{base}/api/attachments/unknown{suffix}"))
                .bearer_auth(&owner.token)
                .send()
                .unwrap()
                .status(),
            404
        );
    }
}

#[test]
fn legacy_attachment_rows_default_to_upload() {
    let dir = Controller::scratch("m59-legacy");
    std::fs::create_dir_all(&dir).unwrap();
    let db = rusqlite::Connection::open(dir.join("attachments.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE chat_attachments (
        id TEXT PRIMARY KEY, session_id TEXT NOT NULL, name TEXT NOT NULL, mime TEXT NOT NULL,
        size INTEGER NOT NULL, sha256 TEXT NOT NULL, path TEXT NOT NULL, created_at TEXT NOT NULL);
        INSERT INTO chat_attachments VALUES
            ('att-old','ses','old.png','image/png',1,'digest','/old','2026-01-01T00:00:00Z');",
    )
    .unwrap();
    drop(db);
    let api = Api::new(Arc::new(Controller::open_fixture(&dir, 1).unwrap()));
    let (status, body) = api.handle("GET", "/api/chat/attachments?session=ses", "");
    assert_eq!(status, 200, "{body}");
    let records: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(records[0]["id"], "att-old");
    assert_eq!(records[0]["kind"], "upload");
    let mut record = json!(records[0]);
    record.as_object_mut().unwrap().remove("kind");
    let decoded: harness::chat_attachments::ChatAttachment =
        serde_json::from_value(record).unwrap();
    assert_eq!(serde_json::to_value(decoded).unwrap()["kind"], "upload");
}

fn mock(replies: Vec<Value>) -> (String, Receiver<Value>) {
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let (send, recv) = mpsc::channel();
    std::thread::spawn(move || {
        for reply in replies {
            let mut request = server
                .recv_timeout(TEST_WAIT)
                .unwrap()
                .expect("missing mock request");
            let mut bytes = Vec::new();
            request.as_reader().read_to_end(&mut bytes).unwrap();
            let _ = send.send(serde_json::from_slice(&bytes).unwrap_or(Value::Null));
            request
                .respond(Response::from_string(reply.to_string()))
                .unwrap();
        }
    });
    (base, recv)
}

fn provider(controller: &Controller, base: &str, protocol: ProviderProtocol) -> ProviderConfig {
    controller
        .providers
        .create_with_protocol(
            "mock",
            ProviderKind::Local,
            "vision-model",
            Some(base),
            AuthSource::None,
            protocol,
        )
        .unwrap()
}

#[test]
fn discovery_records_reported_modalities_and_put_keeps_them() {
    for protocol in [
        ProviderProtocol::OpenAI,
        ProviderProtocol::Anthropic,
        ProviderProtocol::Gemini,
    ] {
        let (base, _) = mock(vec![json!({"models": [
            {"name":"models/vision-model","architecture":{"input_modalities":["text","image"]}},
            {"id":"text","input_modalities":["text"]},
            {"id":"nested","modalities":{"input":["image"]}},
            {"id":"unknown"}
        ]})]);
        let controller = controller("m59-discovery");
        let provider = provider(&controller, &base, protocol);
        let api = Api::new(controller.clone());
        let route = format!("/api/providers/{}", provider.id);
        assert!(controller.refresh_provider_models(&provider.id).unwrap().ok);
        let stored = controller.providers.get(&provider.id).unwrap().unwrap();
        assert!(stored.accepts_images("vision-model"));
        assert!(!stored.accepts_images("unknown"));
        let mut payload = serde_json::to_value(stored).unwrap();
        let modalities =
            json!({"vision-model":["text","image"],"text":["text"],"nested":["image"]});
        assert_eq!(payload["modalities"], modalities);
        payload.as_object_mut().unwrap().remove("modalities");
        payload["name"] = json!("renamed");
        let (status, body) = api.handle("PUT", &route, &payload.to_string());
        assert_eq!(status, 200, "{body}");
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap()["modalities"],
            modalities
        );
        let stored = controller.providers.get(&provider.id).unwrap().unwrap();
        assert_eq!(
            serde_json::to_value(stored).unwrap()["modalities"],
            modalities
        );
    }
}

const IMAGE: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/G1sAAAAASUVORK5CYII=";

fn finished() -> Value {
    json!({"choices":[{"message":{"content":"Done"}}]})
}

fn tool_call(id: &str, name: &str, arguments: Value) -> Value {
    json!({"id":id,"type":"function","function":{"name":name,"arguments":arguments.to_string()}})
}

fn calling(calls: Vec<Value>) -> Value {
    json!({"choices":[{"message":{"tool_calls":calls}}]})
}

fn chat_fixture(controller: &Controller) -> (String, String) {
    let project = controller.board.create_project("m59").unwrap().id;
    let session = controller
        .sessions
        .create("orchestrator", &project, "images")
        .unwrap()
        .id;
    (project, session)
}

fn configure_vision(controller: &Controller, provider: &mut ProviderConfig) {
    provider
        .models
        .push(format!("capability:vision:{}", provider.model));
    controller.providers.upsert(provider).unwrap();
}

fn no_payload_in_databases(controller: &Controller, data: &str) {
    for entry in std::fs::read_dir(&controller.dir).unwrap() {
        let path = entry.unwrap().path();
        if path.file_name().unwrap().to_string_lossy().contains(".db") {
            let bytes = std::fs::read(&path).unwrap();
            assert!(
                !bytes
                    .windows(data.len())
                    .any(|window| window == data.as_bytes()),
                "found base64 in {}",
                path.display()
            );
        }
    }
}

#[test]
fn vision_chat_uploads_send_image_parts_and_record_ids_not_payloads() {
    let (base, requests) = mock(vec![finished(), finished()]);
    let controller = controller("m59-vision");
    let (project, session) = chat_fixture(&controller);
    let mut provider = provider(&controller, &base, ProviderProtocol::OpenAI);
    configure_vision(&controller, &mut provider);
    assert!(provider.accepts_images(&provider.model)); // operator marker works without discovery
    assert!(!provider.accepts_images("another-model"));
    let image = controller
        .attachments
        .attach(&session, "pixel.png", "image/png", IMAGE)
        .unwrap();
    let text = controller
        .attachments
        .attach(&session, "message.txt", "text/plain", "aGk=")
        .unwrap();
    let api = Api::new(controller.clone());
    let mut frames = String::new();
    api.stream_chat(&json!({
        "project_id":project,"session_id":session,"provider_id":provider.id,"input":"Describe this.",
        "attachment_ids":[image.id, text.id],
    }).to_string(), &mut |frame| frames.push_str(frame)).unwrap();
    assert!(frames.contains("event: done"));
    assert!(!frames.contains(IMAGE));
    let request = requests.recv_timeout(TEST_WAIT).unwrap();
    let user = &request["messages"].as_array().unwrap().last().unwrap()["content"];
    let user_text = user[0]["text"].as_str().unwrap();
    assert!(user_text.contains(&format!("[attachment {}: pixel.png]", image.id)));
    assert!(user_text.contains(&format!("[attachment {}: message.txt]", text.id)));
    assert!(user_text.contains(&format!("attachment \"message.txt\": {}", text.path)));
    assert!(!user_text.contains(&image.path));
    assert_eq!(
        user[1],
        json!({"type":"image_url","image_url":{"url":format!("data:image/png;base64,{IMAGE}")}})
    );
    let transcript = controller.sessions.transcript(&session).unwrap();
    assert_eq!(
        (&transcript[0].role[..], &transcript[0].text[..]),
        ("user", "Describe this.")
    );
    assert_eq!(transcript[1].role, "attachments");
    assert_eq!(
        serde_json::from_str::<Value>(&transcript[1].text).unwrap(),
        json!({"ids":[image.id,text.id]})
    );
    let (status, body) = api.handle("POST", "/api/chat", &json!({
        "project_id":project,"session_id":session,"provider_id":provider.id,"input":"What about its size?"
    }).to_string());
    assert_eq!(status, 200, "{body}");
    let history = requests.recv_timeout(TEST_WAIT).unwrap();
    assert_eq!(
        history["messages"][1]["content"][1], user[1],
        "recorded attachments map back into history"
    );
    no_payload_in_databases(&controller, IMAGE);
}

#[test]
fn non_vision_chat_gets_a_text_note_and_invalid_requests_are_400() {
    let (base, requests) = mock(vec![finished()]);
    let controller = controller("m59-text");
    let (project, session) = chat_fixture(&controller);
    let provider = provider(&controller, &base, ProviderProtocol::OpenAI);
    let image = controller
        .attachments
        .attach(&session, "pixel.png", "image/png", IMAGE)
        .unwrap();
    let api_base = http_api(controller.clone());
    let client = reqwest::blocking::Client::new();
    for route in ["/api/chat", "/api/chat/stream"] {
        for ids in [json!(["unknown"]), json!([1]), json!(vec![&image.id; 9])] {
            let invalid = json!({"project_id":project,"session_id":session,"input":"Invalid","attachment_ids":ids});
            let request = client
                .post(format!("{api_base}{route}"))
                .json(&invalid)
                .send()
                .unwrap();
            assert_eq!(
                request.status(),
                400,
                "{route}: {}",
                request.text().unwrap_or_default()
            );
        }
    }
    let api = Api::new(controller.clone());
    let (status, body) = api.handle("POST", "/api/chat", &json!({
        "project_id":project,"session_id":session,"provider_id":provider.id,"input":"Describe this.",
        "attachment_ids":[image.id],
    }).to_string());
    assert_eq!(status, 200, "{body}");
    let request = requests.recv_timeout(TEST_WAIT).unwrap();
    let user = &request["messages"].as_array().unwrap().last().unwrap()["content"];
    assert!(user
        .as_str()
        .unwrap()
        .contains("[image pixel.png attached; this model cannot see images]"));
    assert!(!request.to_string().contains(IMAGE));
    let transcript = controller.sessions.transcript(&session).unwrap();
    assert_eq!(
        transcript[0].text, "Describe this.",
        "invalid requests do not alter history"
    );
}

#[test]
fn anthropic_and_gemini_encode_user_images() {
    for (protocol, reply) in [
        (
            ProviderProtocol::Anthropic,
            json!({"content":[{"type":"text","text":"done"}]}),
        ),
        (
            ProviderProtocol::Gemini,
            json!({"candidates":[{"content":{"parts":[{"text":"done"}]}}]}),
        ),
    ] {
        let (base, requests) = mock(vec![reply]);
        let controller = controller("m59-wire");
        let project = controller.board.create_project("wire").unwrap().id;
        let mut provider = provider(&controller, &base, protocol);
        configure_vision(&controller, &mut provider);
        let image = controller
            .attachments
            .attach("chat", "pixel.png", "image/png", IMAGE)
            .unwrap();
        let (status, body) = Api::new(controller).handle("POST", "/api/chat", &json!({
            "project_id":project,"provider_id":provider.id,"input":"See this","attachment_ids":[image.id]
        }).to_string());
        assert_eq!(status, 200, "{body}");
        let wire = requests.recv_timeout(TEST_WAIT).unwrap();
        match protocol {
            ProviderProtocol::Anthropic => {
                let content = wire["messages"][0]["content"].as_array().unwrap();
                let see = content
                    .iter()
                    .position(|part| {
                        part["type"] == "text"
                            && part["text"]
                                .as_str()
                                .is_some_and(|text| text.starts_with("See this"))
                    })
                    .unwrap();
                assert_eq!(
                    content[see + 1],
                    json!({"type":"image","source":{
                        "type":"base64","media_type":"image/png","data":IMAGE
                    },"cache_control":{"type":"ephemeral"}})
                );
            }
            ProviderProtocol::Gemini => {
                let parts = wire["contents"][0]["parts"].as_array().unwrap();
                let see = parts
                    .iter()
                    .position(|part| {
                        part["text"]
                            .as_str()
                            .is_some_and(|text| text.starts_with("See this"))
                    })
                    .unwrap();
                assert_eq!(
                    parts[see + 1],
                    json!({"inlineData":{"mimeType":"image/png","data":IMAGE}})
                );
            }
            _ => unreachable!(),
        }
    }
}

fn generated_output(frame: &str) -> (String, String) {
    let output = tool_output(frame).expect("image tool output");
    let id = output
        .lines()
        .find_map(|line| line.strip_prefix("attachment_id: "))
        .unwrap_or_else(|| panic!("no generated attachment: {output}"))
        .to_string();
    (id, output)
}

fn tool_output(frame: &str) -> Option<String> {
    let value: Value =
        serde_json::from_str(frame.strip_prefix("event: tool_result\ndata: ")?).unwrap();
    Some(value["output"].as_str().unwrap().to_string())
}

#[test]
fn generated_and_edited_images_are_saved_and_only_latest_two_feed_back() {
    let gen =
        |id: &str, prompt: &str| tool_call(id, "provider_image_generate", json!({"prompt":prompt}));
    let reply = json!({"data":[{"b64_json":IMAGE}]});
    let (base, requests) = mock(vec![
        calling(vec![
            gen("g1", "First picture"),
            gen("g2", "Second picture"),
        ]),
        reply.clone(),
        reply.clone(),
        calling(vec![tool_call(
            "g3",
            "provider_image_edit",
            json!({
                "prompt":"Change the colour", "image_path":"source.png"
            }),
        )]),
        reply,
        finished(),
    ]);
    let controller = controller("m59-generated");
    let (project, session) = chat_fixture(&controller);
    let root = controller.dir.join("worktree");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("source.png"),
        base64::engine::general_purpose::STANDARD
            .decode(IMAGE)
            .unwrap(),
    )
    .unwrap();
    controller
        .board
        .set_project_location(&project, root.to_str().unwrap(), None, None)
        .unwrap();
    let mut provider = provider(&controller, &base, ProviderProtocol::OpenAI);
    let key = controller.dir.join("mock-key");
    std::fs::write(&key, "mock-credential").unwrap();
    provider.auth = AuthSource::File {
        path: key.to_str().unwrap().into(),
    };
    provider.models.extend([
        "capability:image_generate".into(),
        "capability:image_edit".into(),
    ]);
    configure_vision(&controller, &mut provider);
    let api = Api::new(controller.clone());
    let mut frames = Vec::new();
    api.stream_chat(&json!({"project_id":project,"session_id":session,"provider_id":provider.id,"input":"Make images"}).to_string(),
        &mut |frame| frames.push(frame.to_string())).unwrap();
    let results: Vec<_> = frames
        .iter()
        .filter(|f| f.starts_with("event: tool_result"))
        .map(|f| generated_output(f))
        .collect();
    assert_eq!(results.len(), 3);
    for ((id, output), prompt) in
        results
            .iter()
            .zip(["First picture", "Second picture", "Change the colour"])
    {
        assert!(output.contains(&format!("embed: ![{prompt}](attachment:{id})")));
        let (status, body) = api.handle("GET", &format!("/api/attachments/{id}"), "");
        assert_eq!(status, 200, "{body}");
        let row: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(row["kind"], "generated");
        assert_eq!(row["session_id"], session);
        assert_eq!(
            std::fs::read(row["path"].as_str().unwrap()).unwrap(),
            std::fs::read(root.join("source.png")).unwrap()
        );
    }
    assert!(root
        .join(".entropy-images")
        .read_dir()
        .unwrap()
        .next()
        .is_some());
    let requests: Vec<_> = requests.try_iter().collect();
    let middle = requests[3]["messages"].as_array().unwrap();
    let offset = usize::from(middle.get(1).is_some_and(|msg| {
        msg["content"]
            .as_str()
            .is_some_and(|text| text.starts_with("[terminal brief]"))
    }));
    assert_eq!(
        middle.len(),
        7 + offset,
        "unexpected tool feedback: {:?}",
        &middle[1..]
    );
    assert_eq!(middle[3 + offset]["role"], "tool");
    assert_eq!(middle[4 + offset]["role"], "tool");
    assert_eq!(
        middle[5 + offset]["content"][0]["text"],
        "[image from provider_image_generate]"
    );
    let final_turn = requests[5]["messages"].as_array().unwrap();
    let parts: Vec<_> = final_turn
        .iter()
        .filter(|message| message["content"].is_array())
        .collect();
    assert_eq!(parts.len(), 2);
    assert!(final_turn
        .iter()
        .any(|message| message["content"] == "[earlier image omitted]"));
    assert_eq!(
        parts[1]["content"][0]["text"],
        "[image from provider_image_edit]"
    );
    assert!(!frames.join("").contains(IMAGE));
    assert!(controller
        .sessions
        .transcript(&session)
        .unwrap()
        .iter()
        .any(|row| row.role == "tool" && row.text.contains(&results[0].0)));
    no_payload_in_databases(&controller, IMAGE);
}

#[test]
fn screenshot_is_a_scoped_attachment_and_legacy_png_route_still_works() {
    if harness::browser::find_chromium().is_none() {
        eprintln!("browser live path not_run: no Chromium found");
        return;
    }
    let site = Server::http("127.0.0.1:0").unwrap();
    let address = site.server_addr().to_string();
    let url = format!("http://{address}");
    std::thread::spawn(move || {
        let request = site.recv_timeout(TEST_WAIT).unwrap().unwrap();
        let _ = request.respond(
            Response::from_string("<title>M59 image</title><p>Test</p>")
                .with_header(tiny_http::Header::from_bytes("Content-Type", "text/html").unwrap()),
        );
    });
    let browser = |id, args| calling(vec![tool_call(id, "browser", args)]);
    let (base, requests) = mock(vec![
        browser("b1", json!({"action":"open","url":url})),
        browser("b2", json!({"action":"screenshot"})),
        browser("b3", json!({"action":"close"})),
        finished(),
    ]);
    let controller = controller("m59-screenshot");
    let project = controller.board.create_project("browser").unwrap().id;
    let mut settings = controller.board.project_settings(&project).unwrap();
    settings.sandbox.browser_allowlist = vec![address];
    controller
        .board
        .set_project_settings(&project, &settings)
        .unwrap();
    let provider = provider(&controller, &base, ProviderProtocol::OpenAI);
    let api = Api::new(controller.clone());
    let mut frames = Vec::new();
    api.stream_chat(
        &json!({"project_id":project,"provider_id":provider.id,"input":"Screenshot"}).to_string(),
        &mut |frame| frames.push(frame.to_string()),
    )
    .unwrap();
    let outputs: Vec<_> = frames.iter().filter_map(|f| tool_output(f)).collect();
    assert_eq!(outputs.len(), 3);
    let shot: Value = serde_json::from_str(&outputs[1])
        .unwrap_or_else(|_| panic!("screenshot failed: {}", outputs[1]));
    let id = shot["attachment_id"]
        .as_str()
        .expect("screenshot attachment ID");
    let (status, body) = api.handle("GET", &format!("/api/attachments/{id}"), "");
    assert_eq!(status, 200, "{body}");
    let row: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(row["kind"], "screenshot");
    assert_eq!(row["session_id"], format!("chat:{project}"));
    let png = std::fs::read(row["path"].as_str().unwrap()).unwrap();
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert_eq!(api.screenshot(shot["id"].as_str().unwrap()), Some(png));
    assert!(
        requests
            .try_iter()
            .all(|request| !request.to_string().contains("image_url")),
        "non-vision models never get screenshot image parts"
    );
}

#[test]
fn image_only_stream_and_provider_errors_never_return_the_payload() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let controller = controller("m59-echo");
    let (project, session) = chat_fixture(&controller);
    let mut provider = provider(&controller, &base, ProviderProtocol::OpenAI);
    configure_vision(&controller, &mut provider);
    let record = controller
        .attachments
        .attach(&session, "pixel.png", "image/png", IMAGE)
        .unwrap();
    let api = http_api(controller.clone());
    let model = std::thread::spawn(move || {
        let mut request = server
            .recv_timeout(TEST_WAIT)
            .unwrap()
            .expect("image-only chat did not request the provider");
        let mut text = String::new();
        request.as_reader().read_to_string(&mut text).unwrap();
        assert!(text.contains(IMAGE));
        request
            .respond(Response::from_string(text).with_status_code(400))
            .unwrap();
    });
    let response = reqwest::blocking::Client::new()
        .post(format!("{api}/api/chat/stream"))
        .json(&json!({
            "project_id": project, "session_id": session, "provider_id": provider.id,
            "input":"", "attachment_ids":[record.id],
        }))
        .send()
        .unwrap();
    assert_eq!(response.status(), 200);
    let frames = response.text().unwrap();
    assert!(
        frames.contains("HTTP 400"),
        "{}",
        frames.replace(IMAGE, "[image bytes]")
    );
    assert!(!frames.contains(IMAGE));
    model.join().unwrap();
    no_payload_in_databases(&controller, IMAGE);
}

#[test]
fn card_run_images_use_the_card_run_session() {
    use harness::card_run::{run_card, CardRunPolicy};
    let (base, requests) = mock(vec![
        calling(vec![tool_call(
            "g1",
            "provider_image_generate",
            json!({"prompt":"Card image"}),
        )]),
        json!({"data":[{"b64_json":IMAGE}]}),
        finished(),
    ]);
    let controller = controller("m59-card");
    let repo = harness::fixture::DisposableRepo::new("m59-card");
    let project = controller.board.create_project("card images").unwrap();
    harness::git_projects::locate(&controller.board, &project.id, repo.root.to_str().unwrap())
        .unwrap();
    let card = controller
        .board
        .create_card(&project.id, "Card image", "", 3, &[])
        .unwrap();
    let mut provider = provider(&controller, &base, ProviderProtocol::OpenAI);
    let key = controller.dir.join("mock-key");
    std::fs::write(&key, "mock-credential").unwrap();
    provider.auth = AuthSource::File {
        path: key.to_str().unwrap().into(),
    };
    provider.models.push("capability:image_generate".into());
    configure_vision(&controller, &mut provider);
    let result = run_card(&controller, &card.id, &CardRunPolicy::default()).unwrap();
    let sessions = controller.sessions.card_sessions(&card.id).unwrap();
    assert_eq!(sessions.len(), 1, "{result:?}");
    let records = controller.attachments.list(Some(&sessions[0])).unwrap();
    assert_eq!(records.len(), 1, "{result:?}");
    let reqs: Vec<_> = requests.try_iter().collect();
    assert_eq!(reqs.len(), 3);
    let messages = reqs[2]["messages"].as_array().unwrap();
    assert_eq!(
        messages.last().unwrap()["content"][0]["text"],
        "[image from provider_image_generate]"
    );
    no_payload_in_databases(&controller, IMAGE);
}
