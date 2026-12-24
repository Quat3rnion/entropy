use harness::{
    agent::{
        AgentLoop, InferenceRouter, ModelAdapter, ModelMessage, ModelResponse, ProjectPolicy,
        RunOptions, ScriptedModel, ToolCall,
    },
    controller::Controller,
    extension_catalog::{ExtensionKind, ExtensionScope},
    provider_config::{AuthSource, ProviderKind, ProviderProtocol},
    sandbox::ProjectSettings,
    tool_permissions::PermissionSet,
    tools::{NetworkPolicy, ToolContext, ToolEgress, ToolRegistry, ToolServices},
    workspace::Workspace,
};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tiny_http::{Header, Request, Response, Server};

const ONLINE: ToolEgress = ToolEgress {
    policy: NetworkPolicy::Online,
};
const PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC";
const BLUE_PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGNgYPgPAAEDAQAIicLsAAAAAElFTkSuQmCC";

fn context(controller: &Controller) -> ToolContext<'_> {
    let root = controller.dir.clone();
    ToolContext {
        workspace: Arc::new(Workspace::new(root.clone())),
        root,
        card_id: "m76-card".into(),
        owner: "m76-agent".into(),
        services: ToolServices {
            extensions: Some(controller.extensions.clone()),
            agent: Some("m76-agent".into()),
            secrets: Some(controller.secrets.clone()),
            ..Default::default()
        },
        board: Some(controller.board.clone()),
        journal: None,
    }
}

fn http(handler: impl Fn(Request) + Send + 'static) -> String {
    let server = Server::http("127.0.0.1:0").unwrap();
    let address = server.server_addr().to_string();
    std::thread::spawn(move || {
        while let Ok(request) = server.recv() {
            handler(request);
        }
    });
    address
}

fn allow(controller: &Controller, hosts: Vec<String>) -> ToolContext<'_> {
    let project = controller.board.create_project("m76").unwrap();
    let mut settings = ProjectSettings::default();
    settings.sandbox.browser_allowlist = hosts;
    controller
        .board
        .set_project_settings(&project.id, &settings)
        .unwrap();
    let mut ctx = context(controller);
    ctx.services.project = Some(project.id);
    ctx
}

fn reply(request: Request, mime: &str, body: &str) {
    request
        .respond(
            Response::from_string(body)
                .with_header(Header::from_bytes(b"Content-Type", mime.as_bytes()).unwrap()),
        )
        .unwrap();
}

#[test]
fn web_fetch_pages_fit_a_32k_model_without_skipping_text() {
    check_web_fetch_model_page(32_768, 3584, false);
}

#[test]
fn web_fetch_long_url_fits_a_16k_model() {
    check_web_fetch_model_page(16_384, 1536, true);
}

fn check_web_fetch_model_page(window: u64, cap: usize, long_url: bool) {
    struct Fetch {
        url: String,
        window: u64,
        cap: usize,
        long_url: bool,
        turn: std::sync::atomic::AtomicUsize,
    }
    impl ModelAdapter for Fetch {
        fn route(&self) -> harness::agent::InferenceRoute {
            harness::agent::InferenceRoute::Scripted
        }
        fn phase_model(&self) -> Option<(String, Option<u64>, usize)> {
            Some(("small".into(), Some(self.window), 0))
        }
        fn infer(
            &self,
            messages: &[ModelMessage],
        ) -> Result<ModelResponse, harness::agent::AgentError> {
            let turn = self.turn.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let args = |offset| {
                let mut args = json!({"url":self.url,"offset":offset});
                if self.long_url {
                    args["max_chars"] = json!(1);
                }
                args
            };
            if turn == 0 {
                return Ok(ModelResponse::ToolCalls(vec![ToolCall {
                    id: "fetch".into(),
                    name: "web_fetch".into(),
                    arguments: args(0),
                }]));
            }
            let Some(ModelMessage::ToolResult { output, .. }) = messages.last() else {
                panic!("no web result")
            };
            assert!(output.len() <= self.cap);
            let (header, body) = output.split_once("\n\n").unwrap();
            let metadata: Value = serde_json::from_str(header.split_once(": ").unwrap().1).unwrap();
            if self.long_url {
                let short_url = metadata["url"].as_str().unwrap();
                assert!(self.url.starts_with(short_url.strip_suffix("...").unwrap()));
                assert!(short_url.contains("/fixture/"));
                assert_eq!(metadata["url_bytes"], self.url.len());
            }
            let (body, continuation) = body
                .rsplit_once("\n\ncontinue with offset=")
                .expect("complete continuation");
            let offset = metadata["offset"].as_u64().unwrap();
            let next = metadata["next_offset"].as_u64().unwrap();
            assert_eq!(metadata["end_offset"], next);
            assert_eq!(next - offset, body.chars().count() as u64);
            assert_eq!(continuation, next.to_string());
            assert!(body.chars().all(|c| c == 'é'));
            if self.long_url {
                assert_eq!(next, turn as u64);
                assert_eq!(body, "é");
            }
            if turn == 1 {
                assert_eq!(offset, 0);
                return Ok(ModelResponse::ToolCalls(vec![ToolCall {
                    id: "fetch-next".into(),
                    name: "web_fetch".into(),
                    arguments: args(next),
                }]));
            }
            assert!(offset > 0);
            Ok(ModelResponse::Text("done".into()))
        }
    }
    let addr = http(|request| reply(request, "text/plain", &"é".repeat(21_000)));
    let ctl = Controller::open_fixture(&Controller::scratch("m76-page-model"), 1).unwrap();
    let ctx = allow(&ctl, vec![addr.clone()]);
    let url = if long_url {
        format!("http://{addr}/fixture/{}", "a".repeat(1600))
    } else {
        format!("http://{addr}/")
    };
    AgentLoop::new(
        InferenceRouter::new(vec![Box::new(Fetch {
            url,
            window,
            cap,
            long_url,
            turn: Default::default(),
        })]),
        ToolRegistry::builtins(),
    )
    .run("read web page", ProjectPolicy::scripted(), &ctx)
    .unwrap();
}

#[test]
fn web_fetch_converts_content_and_pages_by_characters() {
    let addr = http(|request| match request.url() {
        "/html" => reply(
            request,
            "text/html; charset=utf-8",
            r#"
            <!doctype html><title>Ent &amp; Co.</title><p>boilerplate</p>
            <main><h1>Instructions</h1><nav>do not show</nav>
            <script>do not show</script><style>do not show</style>
            <p>A <a href="/guide">useful guide</a> &amp; résumé.</p></main>"#,
        ),
        "/json" => reply(request, "application/problem+json", r#"{"ready":true}"#),
        "/plain" => reply(request, "text/plain", "ö猫a🦀b "),
        "/long" => reply(request, "text/plain", &"a".repeat(20_001)),
        _ => reply(request, "application/pdf", "abcde"),
    });
    let controller = Controller::open_fixture(&Controller::scratch("m76-content"), 1).unwrap();
    let ctx = allow(&controller, vec![addr.clone()]);
    let call = |path, extra: Value| {
        let mut args = extra;
        args["url"] = json!(format!("http://{addr}/{path}"));
        ToolRegistry::builtins()
            .call("web_fetch", &args, &ctx, &ONLINE)
            .unwrap()
            .output
    };
    let html = call("html", json!({}));
    assert!(
        html.contains(&format!("\"url\":\"http://{addr}/html\"")),
        "{html}"
    );
    assert!(
        html.contains("\"title\":\"Ent & Co.\"") && html.contains("\"status\":200"),
        "{html}"
    );
    assert!(
        html.contains("# Instructions\n\n")
            && html.contains(&format!("[useful guide](http://{addr}/guide) & résumé.")),
        "{html}"
    );
    assert!(
        !html.contains("boilerplate") && !html.contains("do not show"),
        "{html}"
    );
    assert!(call("json", json!({})).ends_with("{\n  \"ready\": true\n}"));
    assert!(call("pdf", json!({})).ends_with("binary application/pdf, 5 bytes"));
    let first = call("plain", json!({"max_chars":3}));
    assert!(
        first.ends_with("\n\nö猫a\n\ncontinue with offset=3"),
        "{first}"
    );
    assert!(call("plain", json!({"offset":3})).ends_with("\n\n🦀b "));
    let long = call("long", json!({}));
    let body = long.split_once("\n\n").unwrap().1;
    assert_eq!(
        body,
        format!("{}\n\ncontinue with offset=20000", "a".repeat(20_000))
    );
}

#[test]
fn web_fetch_rechecks_destinations_and_host_permission_on_redirects() {
    let addr = http(|request| {
        let location = match request.url() {
            "/loopback" => "http://127.0.0.2/",
            "/private" => "http://192.168.1.2/",
            "/link-local" => "http://169.254.169.254/",
            "/deny" => "http://localhost:19099/permitted-address-but-denied-host",
            _ => "/final",
        };
        if request.url() == "/final" {
            return reply(request, "text/plain", "Arrived.");
        }
        request
            .respond(
                Response::empty(302).with_header(Header::from_bytes("Location", location).unwrap()),
            )
            .unwrap();
    });
    let controller = Controller::open_fixture(&Controller::scratch("m76-redirect"), 1).unwrap();
    let ctx = allow(&controller, vec![addr.clone(), "localhost:19099".into()]);
    let reg = ToolRegistry::builtins();
    for suffix in ["loopback", "private", "link-local"] {
        let err = reg
            .call(
                "web_fetch",
                &json!({"url":format!("http://{addr}/{suffix}")}),
                &ctx,
                &ONLINE,
            )
            .unwrap_err()
            .to_string();
        assert!(err.contains("blocked non-public destination"), "{err}");
    }
    let ok = reg
        .call(
            "web_fetch",
            &json!({"url":format!("http://{addr}/redirect")}),
            &ctx,
            &ONLINE,
        )
        .unwrap()
        .output;
    assert!(
        ok.contains(&format!("\"url\":\"http://{addr}/final\"")) && ok.ends_with("Arrived."),
        "{ok}"
    );
    let permissions: PermissionSet = serde_json::from_value(json!({
        "default":"allow", "rules":[{"tool":"web_fetch","host":"localhost","permission":"deny"}]
    }))
    .unwrap();
    controller
        .permissions
        .set(&ctx.owner, &permissions)
        .unwrap();
    for (url, expected) in [
        ("http://localhost:19099/".to_string(), "is denied for agent"),
        (
            format!("http://{addr}/deny"),
            "redirect is denied by host permission",
        ),
    ] {
        let script = vec![ModelResponse::ToolCalls(vec![ToolCall {
            id: "fetch".into(),
            name: "web_fetch".into(),
            arguments: json!({"url":url}),
        }])];
        let err = AgentLoop::new(
            InferenceRouter::new(vec![Box::new(ScriptedModel::new(script))]),
            ToolRegistry::builtins(),
        )
        .run_with(
            "Fetch URL",
            ProjectPolicy::scripted(),
            &ctx,
            RunOptions {
                permissions: Some(&controller.permissions),
                ..Default::default()
            },
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains(expected), "{err}");
    }
}

#[test]
fn web_fetch_refuses_oversized_response_and_times_out() {
    let addr = http(|request| {
        if request.url() == "/slow" {
            std::thread::sleep(Duration::from_secs(40));
            let _ = request.respond(Response::from_string("late"));
        } else {
            let _ = request.respond(Response::from_data(vec![b'x'; 5 * 1024 * 1024 + 1]));
        }
    });
    let controller = Controller::open_fixture(&Controller::scratch("m76-bounded"), 1).unwrap();
    let ctx = allow(&controller, vec![addr.clone()]);
    let call = |path| {
        ToolRegistry::builtins()
            .call(
                "web_fetch",
                &json!({"url":format!("http://{addr}/{path}")}),
                &ctx,
                &ONLINE,
            )
            .unwrap_err()
            .to_string()
    };
    assert!(call("big").contains("exceeds 5 MB"));
    let start = Instant::now();
    assert!(call("slow").contains("timed out"));
    assert!(start.elapsed() < Duration::from_secs(35));
}

#[test]
fn mcp_images_are_stored_but_only_two_go_to_vision_and_none_to_records() {
    let addr = http(|mut request| {
        let value: Value = serde_json::from_reader(request.as_reader()).unwrap();
        if value.get("id").is_none() {
            request.respond(Response::empty(202)).unwrap();
            return;
        }
        let result = match value["method"].as_str().unwrap() {
            "initialize" => {
                json!({"protocolVersion":"2025-11-25","capabilities":{"tools":{}},"serverInfo":{"name":"fixture"}})
            }
            "tools/list" => json!({"tools":[{"name":"look","inputSchema":{"type":"object"}}]}),
            _ => {
                json!({"content":[{"type":"image","mimeType":"image/png",
                    "data":if value["params"]["arguments"]["variant"] == 1 { BLUE_PNG } else { PNG }},
                    {"type":"text","text":"ok"}]})
            }
        };
        reply(
            request,
            "application/json",
            &json!({"jsonrpc":"2.0","id":value["id"],"result":result}).to_string(),
        );
    });
    let controller = Controller::open_fixture(&Controller::scratch("m76-mcp"), 1).unwrap();
    let project = controller.board.create_project("MCP images").unwrap();
    let session = controller
        .sessions
        .create("m76-agent", &project.id, "MCP images")
        .unwrap();
    let mut ctx = context(&controller);
    ctx.services.project = Some(project.id);
    ctx.services.attachment_scope = Some((controller.attachments.clone(), session.id.clone()));
    let server = controller
        .extensions
        .add_catalog(
            ExtensionKind::Mcp,
            "fixture",
            "test",
            ExtensionScope::User,
            json!({"url":format!("http://{addr}/mcp")}),
        )
        .unwrap();
    controller
        .extensions
        .install(&server.id, true, "fixture")
        .unwrap();
    assert!(controller.mcp_connect(&server.id).unwrap().ok);
    controller.extensions.set_enabled(&server.id, true).unwrap();
    controller
        .mcp_set_access(&server.id, "look", "read_only")
        .unwrap();

    struct Vision(Mutex<Option<Vec<ToolCall>>>);
    impl ModelAdapter for Vision {
        fn route(&self) -> harness::agent::InferenceRoute {
            harness::agent::InferenceRoute::Scripted
        }
        fn accepts_images(&self) -> bool {
            true
        }
        fn infer(
            &self,
            messages: &[ModelMessage],
        ) -> Result<ModelResponse, harness::agent::AgentError> {
            if let Some(calls) = self.0.lock().unwrap().take() {
                return Ok(ModelResponse::ToolCalls(calls));
            }
            let images: Vec<_> = messages
                .iter()
                .filter_map(|msg| match msg {
                    ModelMessage::UserImages { images, .. } => Some(images.as_slice()),
                    _ => None,
                })
                .flatten()
                .collect();
            assert_eq!(images.len(), 2);
            assert_eq!(images[0].data_base64, BLUE_PNG);
            assert_eq!(images[1].data_base64, PNG);
            assert!(images.iter().all(|image| image.mime == "image/png"));
            assert!(matches!(
                messages.last(),
                Some(ModelMessage::UserImages { .. })
            ));
            assert_eq!(messages.iter().filter(|msg| matches!(msg, ModelMessage::ToolResult { output, .. }
                if output.contains("attachment_id") && !output.contains(PNG) && !output.contains(BLUE_PNG))).count(), 3);
            Ok(ModelResponse::Text("done".into()))
        }
    }
    let calls = (0..3)
        .map(|i| ToolCall {
            id: format!("call-{i}"),
            name: "mcp".into(),
            arguments: json!({"action":"call","server":"fixture","tool":"look","arguments":{"variant":i}}),
        })
        .collect();
    let events = Mutex::new(Vec::new());
    let steps = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(Vision(Mutex::new(Some(calls))))]),
        ToolRegistry::builtins(),
    )
    .run_with(
        "Get images",
        ProjectPolicy::scripted(),
        &ctx,
        RunOptions {
            sessions: Some(&controller.sessions),
            session_id: Some(&session.id),
            traces: Some(&controller.traces),
            observer: Some(&|event| events.lock().unwrap().push(event)),
            ..Default::default()
        },
    )
    .unwrap();
    let attachments = controller.attachments.list(Some(&session.id)).unwrap();
    assert_eq!(attachments.len(), 3);
    let png = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, PNG).unwrap();
    let blue =
        base64::Engine::decode(&base64::engine::general_purpose::STANDARD, BLUE_PNG).unwrap();
    for record in attachments {
        assert_eq!(serde_json::to_value(&record).unwrap()["kind"], "mcp");
        let index = steps
            .iter()
            .position(|step| step.result.output.contains(&record.id))
            .unwrap();
        assert_eq!(
            std::fs::read(&record.path).unwrap(),
            if index == 1 { &blue } else { &png }.as_slice()
        );
    }
    let events = format!("{events:?}");
    assert!(!events.contains(PNG) && !events.contains(BLUE_PNG));
    for entry in std::fs::read_dir(&controller.dir).unwrap().flatten() {
        if entry.file_name().to_string_lossy().contains(".db") {
            let bytes = std::fs::read(entry.path()).unwrap();
            for payload in [PNG, BLUE_PNG] {
                assert!(
                    !bytes
                        .windows(payload.len())
                        .any(|window| window == payload.as_bytes()),
                    "{:?}",
                    entry.path()
                );
            }
        }
    }
}

#[test]
fn web_fetch_refuses_nonpublic_destinations_and_disabled_network() {
    let controller = Controller::open_fixture(&Controller::scratch("m76-refuse"), 1).unwrap();
    let ctx = context(&controller);
    let registry = ToolRegistry::builtins();
    for host in [
        "127.0.0.1",
        "10.1.2.3",
        "169.254.169.254",
        "[::1]",
        "[fe80::1]",
    ] {
        let err = registry
            .call(
                "web_fetch",
                &json!({"url":format!("http://{host}/")}),
                &ctx,
                &ToolEgress {
                    policy: NetworkPolicy::Online,
                },
            )
            .unwrap_err()
            .to_string();
        assert!(err.contains("blocked non-public destination"), "{err}");
    }
    for policy in [NetworkPolicy::Offline, NetworkPolicy::LocalOnly] {
        let err = registry
            .call(
                "web_fetch",
                &json!({"url":"https://example.com/"}),
                &ctx,
                &ToolEgress { policy },
            )
            .unwrap_err()
            .to_string();
        assert!(err.contains("egress"), "{err}");
    }
    let mut project_ctx = allow(&controller, vec!["127.0.0.1:19099".into()]);
    let project = project_ctx.services.project.as_deref().unwrap();
    let url = json!({"url":"http://127.0.0.1:19099/"});
    for settings in [
        ProjectSettings {
            offline: true,
            ..Default::default()
        },
        ProjectSettings {
            local_only: true,
            ..Default::default()
        },
    ] {
        controller
            .board
            .set_project_settings(project, &settings)
            .unwrap();
        assert!(matches!(
            registry.call("web_fetch", &url, &project_ctx, &ONLINE),
            Err(harness::tools::ToolError::EgressDenied(_))
        ));
    }
    controller
        .board
        .set_project_settings(project, &ProjectSettings::default())
        .unwrap();
    project_ctx.services.state_dir = Some(controller.dir.clone());
    assert!(registry
        .call("web_fetch", &url, &project_ctx, &ONLINE)
        .unwrap_err()
        .to_string()
        .contains("requires the permission-checked tool loop"));
}

#[test]
fn chat_tool_intent_respects_web_search_host_deny() {
    let controller =
        Controller::open_fixture(&Controller::scratch("m76-direct-search"), 1).unwrap();
    let ctx = allow(&controller, vec![]);
    let project = ctx.services.project.as_deref().unwrap();
    let set: PermissionSet = serde_json::from_value(json!({
        "default":"allow", "rules":[{"tool":"web_search","host":"search.test","permission":"deny"}]
    }))
    .unwrap();
    controller.permissions.set("orchestrator", &set).unwrap();
    let id = harness::web_search::bundled::ID;
    controller
        .plugins
        .set_config(
            id,
            &json!({"provider":"searxng","base_url":"https://search.test"}),
        )
        .unwrap();
    let result = controller
        .chat(
            project,
            None,
            r#"@web_search {"query":"sample"}"#,
            None,
            None,
        )
        .unwrap();
    assert!(
        result
            .text
            .contains("tool web_search is denied for agent orchestrator"),
        "{:?}",
        result
    );
}

#[test]
fn chat_tool_intent_respects_mcp_server_deny() {
    let controller = Controller::open_fixture(&Controller::scratch("m76-direct-mcp"), 1).unwrap();
    let ctx = allow(&controller, vec![]);
    let project = ctx.services.project.as_deref().unwrap();
    let set: PermissionSet = serde_json::from_value(json!({
        "default":"allow", "rules":[{"tool":"mcp","server":"denied-fixture","name":"look","permission":"deny"}]
    })).unwrap();
    controller.permissions.set("orchestrator", &set).unwrap();
    let result = controller
        .chat(
            project,
            None,
            r#"@mcp {"action":"call","server":"denied-fixture","tool":"look"}"#,
            None,
            None,
        )
        .unwrap();
    assert!(
        result
            .text
            .contains("tool mcp is denied for agent orchestrator"),
        "{:?}",
        result
    );
}

#[test]
fn chat_tool_intent_cannot_send_lookup_to_the_controller_listener() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m76-direct-lookup"), 1).unwrap());
    let server = Server::http("127.0.0.1:0").unwrap();
    let addr = server.server_addr().to_string();
    let ctx = allow(&controller, vec![addr.clone()]);
    let project = ctx.services.project.as_deref().unwrap();
    let mut provider = controller
        .providers
        .create_with_protocol(
            "grounded-fixture",
            ProviderKind::Local,
            "grounded",
            Some(&format!("http://{addr}")),
            AuthSource::None,
            ProviderProtocol::Gemini,
        )
        .unwrap();
    provider.models.push("capability:web_search".into());
    controller.providers.upsert(&provider).unwrap();
    let api = Arc::new(harness::server::Api::new(controller.clone()));
    std::thread::spawn(move || api.serve_bound(server).unwrap());
    let client = reqwest::blocking::Client::new();
    let _: Value = client
        .get(format!("http://{addr}/api/health"))
        .send()
        .unwrap()
        .json()
        .unwrap();
    let result = controller
        .chat(
            project,
            None,
            r#"@web_lookup {"query":"sample"}"#,
            None,
            None,
        )
        .unwrap();
    assert!(
        result.text.contains("blocked controller destination"),
        "{:?}",
        result
    );
    let set: PermissionSet = serde_json::from_value(json!({
        "default":"allow", "rules":[{"tool":"web_lookup","host":"127.0.0.1","permission":"deny"}]
    }))
    .unwrap();
    controller.permissions.set("orchestrator", &set).unwrap();
    let result = controller
        .chat(
            project,
            None,
            r#"@web_lookup {"query":"sample"}"#,
            None,
            None,
        )
        .unwrap();
    assert!(
        result
            .text
            .contains("tool web_lookup is denied for agent orchestrator"),
        "{:?}",
        result
    );
}

#[test]
fn chat_tool_intent_emits_resource_approval_before_network_request() {
    use harness::chat_model::ChatEvent;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let requests = Arc::new(AtomicUsize::new(0));
    let received = requests.clone();
    let addr = http(move |request| {
        received.fetch_add(1, Ordering::Relaxed);
        reply(request, "text/plain", "approval checked");
    });
    let controller = Controller::open_fixture(&Controller::scratch("m76-direct-ask"), 1)
        .unwrap()
        .with_interaction_wait(Duration::from_secs(60));
    let ctx = allow(&controller, vec![addr.clone()]);
    let project = ctx.services.project.as_deref().unwrap();
    let set: PermissionSet = serde_json::from_value(json!({
        "default":"allow", "rules":[{"tool":"web_fetch","host":"127.0.0.1","permission":"ask"}]
    }))
    .unwrap();
    controller.permissions.set("orchestrator", &set).unwrap();
    let mut approval = false;
    let mut fetched = false;
    let result = controller
        .chat_streaming(
            project,
            None,
            &format!("@web_fetch {{\"url\":\"http://{addr}/\"}}"),
            None,
            None,
            &mut |event| match event {
                ChatEvent::AwaitingApproval {
                    request_id,
                    resources,
                    ..
                } => {
                    assert!(!approval);
                    assert_eq!(requests.load(Ordering::Relaxed), 0);
                    assert_eq!(resources[0].host.as_deref(), Some("127.0.0.1"));
                    approval = true;
                    controller.permissions.approve(&request_id).unwrap();
                }
                ChatEvent::ToolResult { name, output, .. } if name == "web_fetch" => {
                    assert!(approval);
                    fetched = output.ends_with("approval checked");
                }
                _ => {}
            },
        )
        .unwrap();
    assert!(approval && fetched, "{:?}", result);
    assert_eq!(requests.load(Ordering::Relaxed), 1);
}
