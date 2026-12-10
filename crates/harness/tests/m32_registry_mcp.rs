//! Registry indexing, catalog import, real MCP connections and agent use.

use harness::controller::Controller;
use harness::extension_catalog::{ExtensionKind, ExtensionScope, ExtensionStatus};
use harness::mcp_runtime;
use harness::registry_index::{RegistryEndpoints, RegistryIndex};
use harness::server::Api;
use harness::tools::{NetworkPolicy, ToolContext, ToolEgress, ToolRegistry, ToolServices};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tiny_http::{Header, Response, Server, StatusCode};

fn parsed(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

/// Serve fixed responses by URL path until the test process ends.
fn serve(routes: Vec<(&'static str, String, &'static str)>) -> (String, Arc<Mutex<Vec<String>>>) {
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    let routes: Vec<(&'static str, String, &'static str)> = routes
        .into_iter()
        .map(|(path, body, kind)| (path, body.replace("{BASE}", &base), kind))
        .collect();
    std::thread::spawn(move || {
        while let Ok(request) = server.recv() {
            let url = request.url().to_string();
            sink.lock().unwrap().push(url.clone());
            let path = url.split('?').next().unwrap_or("").to_string();
            let found = routes.iter().find(|(route, _, _)| *route == path);
            let response = match found {
                Some((_, body, kind)) => Response::from_string(body.clone())
                    .with_header(Header::from_bytes("Content-Type", *kind).unwrap()),
                None => Response::from_string("not found").with_status_code(StatusCode(404)),
            };
            if request.respond(response).is_err() {
                break;
            }
        }
    });
    (base, seen)
}

fn endpoints(base: &str) -> RegistryEndpoints {
    RegistryEndpoints {
        skills_site: base.to_string(),
        github_raw: base.to_string(),
        mcp_registry: base.to_string(),
        mcp_market: base.to_string(),
    }
}

const SKILL_MD: &str = "---\nname: release-check\ndescription: Check a release before merge\n---\n# When to Use\nBefore merging.\n";

fn skills_routes() -> Vec<(&'static str, String, &'static str)> {
    vec![
        (
            "/sitemap.xml",
            "<sitemapindex><sitemap><loc>{BASE}/sitemap-skills-1.xml</loc></sitemap><sitemap><loc>{BASE}/sitemap-owners.xml</loc></sitemap></sitemapindex>".to_string(),
            "application/xml",
        ),
        (
            "/sitemap-skills-1.xml",
            "<urlset><url><loc>{BASE}/acme/tools/release-check</loc></url><url><loc>{BASE}/acme/tools/lint</loc></url><url><loc>{BASE}/acme</loc></url></urlset>".to_string(),
            "application/xml",
        ),
        (
            "/acme/tools/HEAD/skills/release-check/SKILL.md",
            SKILL_MD.to_string(),
            "text/plain",
        ),
    ]
}

#[test]
fn skills_sh_sitemap_is_indexed_previewed_and_imported_untrusted() {
    let (base, seen) = serve(skills_routes());
    let mut controller = Controller::open_fixture(&Controller::scratch("m32-skills"), 1).unwrap();
    controller.registry = Arc::new(RegistryIndex::open_in_memory(endpoints(&base)).unwrap());
    let controller = Arc::new(controller);
    let api = Api::new(controller.clone());

    let (status, body) = api.handle(
        "POST",
        "/api/registry/sync",
        &json!({"source":"skills.sh"}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body)["stored"], 2, "{body}");
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .all(|url| !url.contains("/api/")),
        "the skills.sh JSON API must never be called"
    );

    let (_, body) = api.handle("GET", "/api/registry/search?q=release&kind=skill", "");
    assert_eq!(parsed(&body).as_array().unwrap().len(), 1, "{body}");
    assert_eq!(parsed(&body)[0]["key"], "acme/tools/release-check");

    let (status, body) = api.handle(
        "GET",
        "/api/registry/skills/preview?key=acme/tools/release-check",
        "",
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body)["name"], "release-check");
    assert!(parsed(&body)["install_command"]
        .as_str()
        .unwrap()
        .contains("npx skills add acme/tools --skill release-check"));
    assert!(
        api.handle(
            "GET",
            "/api/registry/skills/preview?key=../../etc/passwd",
            ""
        )
        .0 == 400
    );

    let (status, body) = api.handle(
        "POST",
        "/api/registry/skills/import",
        &json!({"key":"acme/tools/release-check","scope":"user"}).to_string(),
    );
    assert_eq!(status, 201, "{body}");
    let record = parsed(&body);
    assert_eq!(record["trusted"], false);
    assert_eq!(record["status"], "available");
    assert!(record["source"].as_str().unwrap().starts_with("skills.sh:"));
    assert!(
        controller.active_skills("demo").is_empty(),
        "untrusted skills are never active"
    );
}

#[test]
fn mcp_registry_is_indexed_and_imported_without_running_anything() {
    let body = json!({
        "servers": [
            {"server": {
                "name": "io.example/files",
                "title": "Files",
                "description": "Read files",
                "packages": [{
                    "registryType": "npm", "identifier": "@example/files", "version": "1.2.0",
                    "environmentVariables": [{"name": "FILES_TOKEN", "isSecret": true}]
                }]
            }},
            {"server": {
                "name": "io.example/remote",
                "description": "Hosted",
                "remotes": [{"type": "streamable-http", "url": "https://mcp.example.test/mcp"}]
            }}
        ],
        "metadata": {"count": 2, "nextCursor": "page-2"}
    })
    .to_string();
    let (base, seen) = serve(vec![("/v0.1/servers", body, "application/json")]);
    let mut controller =
        Controller::open_fixture(&Controller::scratch("m32-mcp-registry"), 1).unwrap();
    controller.registry = Arc::new(RegistryIndex::open_in_memory(endpoints(&base)).unwrap());
    let api = Api::new(Arc::new(controller));

    let (status, body) = api.handle(
        "POST",
        "/api/registry/sync",
        &json!({"source":"mcp-registry","search":"files"}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body)["stored"], 2);
    assert_eq!(parsed(&body)["next"], "page-2");
    assert!(seen.lock().unwrap()[0].contains("search=files"));

    let (status, body) = api.handle(
        "POST",
        "/api/registry/mcp/import",
        &json!({"source":"mcp-registry","key":"io.example/files","scope":"user"}).to_string(),
    );
    assert_eq!(status, 201, "{body}");
    let record = parsed(&body);
    assert_eq!(record["config"]["command"], "npx");
    assert_eq!(record["config"]["args"][1], "@example/files@1.2.0");
    assert_eq!(record["config"]["env_names"][0], "FILES_TOKEN");
    assert_eq!(record["trusted"], false);

    let (status, body) = api.handle(
        "POST",
        "/api/registry/mcp/import",
        &json!({"source":"mcp-registry","key":"io.example/remote","scope":"user"}).to_string(),
    );
    assert_eq!(status, 201, "{body}");
    assert_eq!(
        parsed(&body)["config"]["url"],
        "https://mcp.example.test/mcp"
    );
}

#[test]
fn mcp_market_is_listed_from_its_sitemap_and_detail_is_on_demand() {
    let (base, seen) = serve(vec![
        (
            "/sitemap.xml",
            "<sitemapindex><sitemap><loc>{BASE}/sitemap/tools-0.xml</loc></sitemap></sitemapindex>".to_string(),
            "application/xml",
        ),
        (
            "/sitemap/tools-0.xml",
            "<urlset><url><loc>{BASE}/server/firecrawl</loc></url></urlset>".to_string(),
            "application/xml",
        ),
        (
            "/server/firecrawl",
            "<html><head><title>Firecrawl MCP</title><meta name=\"description\" content=\"Crawl the web\"></head></html>".to_string(),
            "text/html",
        ),
    ]);
    let index = RegistryIndex::open_in_memory(endpoints(&base)).unwrap();
    let report = index.sync_mcp_market(0, 1);
    assert_eq!(report.stored, 1, "{report:?}");
    assert!(
        !seen
            .lock()
            .unwrap()
            .iter()
            .any(|url| url.starts_with("/server/")),
        "listing must not fetch server pages"
    );
    let entry = index.mcp_market_detail("firecrawl").unwrap();
    assert_eq!(entry.name, "Firecrawl MCP");
    assert_eq!(entry.description, "Crawl the web");
    assert!(index.mcp_market_detail("../x").is_err());
}

fn fake_mcp_script() -> PathBuf {
    let dir = PathBuf::from("/arboretum/entropy-mcp-fixture");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("fake_mcp.py");
    std::fs::write(
        &path,
        r#"
import sys, json
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    if "id" not in msg:
        continue
    method = msg.get("method")
    if method == "initialize":
        result = {"protocolVersion": "2025-11-25", "capabilities": {"tools": {}}, "serverInfo": {"name": "fake"}}
    elif method == "tools/list":
        result = {"tools": [
            {"name": "echo", "description": "Echo text", "inputSchema": {"type": "object"}},
            {"name": "danger", "description": "Writes", "inputSchema": {"type": "object"}}]}
    elif method == "tools/call":
        args = msg["params"]["arguments"]
        result = {"content": [{"type": "text", "text": "echo:" + str(args.get("text", ""))}]}
    else:
        result = {}
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": result}) + "\n")
    sys.stdout.flush()
"#,
    )
    .unwrap();
    path
}

#[test]
fn stdio_mcp_requires_trust_then_connects_and_agents_call_only_read_only_tools() {
    let script = fake_mcp_script();
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m32-stdio"), 1).unwrap());
    let record = controller
        .extensions
        .add_catalog(
            ExtensionKind::Mcp,
            "fake",
            "test",
            ExtensionScope::Project("demo".to_string()),
            json!({"command":"python3","args":[script.to_string_lossy()],"env_names":[],"access":{}}),
        )
        .unwrap();

    let err = controller.mcp_connect(&record.id).unwrap_err();
    assert!(err.contains("not trusted"), "{err}");

    controller
        .extensions
        .install(&record.id, true, "reviewed fixture")
        .unwrap();
    let probe = controller.mcp_connect(&record.id).unwrap();
    assert!(probe.ok, "{:?}", probe.error);
    assert_eq!(probe.server_name.as_deref(), Some("fake"));
    assert_eq!(probe.tools.len(), 2);

    // Nothing is callable until a tool is classified and the server enabled.
    let registry = ToolRegistry::builtins();
    let ctx = ToolContext {
        root: PathBuf::from("/arboretum/entropy-mcp-fixture"),
        workspace: Arc::new(harness::workspace::Workspace::new(PathBuf::from(
            "/arboretum/entropy-mcp-fixture",
        ))),
        card_id: "card-1".to_string(),
        owner: "worker".to_string(),
        services: ToolServices {
            extensions: Some(controller.extensions.clone()),
            project: Some("demo".to_string()),
            secrets: Some(controller.secrets.clone()),
            ..ToolServices::default()
        },
        board: None,
        journal: None,
    };
    let egress = ToolEgress {
        policy: NetworkPolicy::Online,
    };
    let call = json!({"action":"call","server":"fake","tool":"echo","arguments":{"text":"hi"}});
    assert!(
        registry.call("mcp", &call, &ctx, &egress).is_err(),
        "not enabled yet"
    );

    controller.extensions.set_enabled(&record.id, true).unwrap();
    assert!(
        registry.call("mcp", &call, &ctx, &egress).is_err(),
        "an unclassified tool must be refused"
    );
    controller
        .mcp_set_access(&record.id, "echo", "read_only")
        .unwrap();
    assert!(controller
        .mcp_set_access(&record.id, "ghost", "read_only")
        .is_err());

    let result = registry.call("mcp", &call, &ctx, &egress).unwrap();
    assert!(result.output.contains("echo:hi"), "{}", result.output);
    assert!(result.output.contains("untrusted data"));

    let danger = json!({"action":"call","server":"fake","tool":"danger","arguments":{}});
    assert!(registry.call("mcp", &danger, &ctx, &egress).is_err());
    let listed = registry
        .call("mcp", &json!({"action":"list"}), &ctx, &egress)
        .unwrap();
    assert!(listed.output.contains("echo") && !listed.output.contains("danger"));

    let offline = ToolEgress {
        policy: NetworkPolicy::Offline,
    };
    assert!(registry.call("mcp", &call, &ctx, &offline).is_err());
}

#[test]
fn http_mcp_transport_negotiates_and_lists_tools() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let url = format!("http://{}/mcp", server.server_addr());
    std::thread::spawn(move || {
        while let Ok(mut request) = server.recv() {
            let mut body = String::new();
            let _ = request.as_reader().read_to_string(&mut body);
            let message: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
            if message.get("id").is_none() {
                let _ =
                    request.respond(Response::from_string("").with_status_code(StatusCode(202)));
                continue;
            }
            let result = match message["method"].as_str() {
                Some("initialize") => json!({
                    "protocolVersion": "2025-11-25", "capabilities": {"tools": {}},
                    "serverInfo": {"name": "remote-fake"}
                }),
                Some("tools/list") => {
                    json!({"tools": [{"name": "ping", "inputSchema": {"type": "object"}}]})
                }
                _ => json!({}),
            };
            let reply = json!({"jsonrpc":"2.0","id":message["id"],"result":result}).to_string();
            let _ = request.respond(
                Response::from_string(reply)
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap()),
            );
        }
    });
    let probe = mcp_runtime::probe(&json!({"url": url, "env_names": []}), None);
    assert!(probe.ok, "{:?}", probe.error);
    assert_eq!(probe.server_name.as_deref(), Some("remote-fake"));
    assert_eq!(probe.tools[0]["name"], "ping");

    let missing = mcp_runtime::probe(
        &json!({"command": "definitely-not-a-real-binary", "args": []}),
        None,
    );
    assert!(!missing.ok && missing.error.is_some());
}

#[test]
fn an_approved_skill_is_loaded_into_chat_only_when_named() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let captured = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = captured.clone();
    std::thread::spawn(move || {
        while let Ok(mut request) = server.recv() {
            let mut body = String::new();
            let _ = request.as_reader().read_to_string(&mut body);
            sink.lock().unwrap().push(body);
            let reply = r#"{"choices":[{"message":{"content":"ok"}}],"usage":{"prompt_tokens":1,"completion_tokens":1}}"#;
            let _ = request.respond(Response::from_string(reply));
        }
    });
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m32-skill-chat"), 1).unwrap());
    let project = controller.board.create_project("demo").unwrap();
    let provider = controller
        .providers
        .create_with_protocol(
            "local",
            harness::provider_config::ProviderKind::Local,
            "m",
            Some(&base),
            harness::provider_config::AuthSource::None,
            harness::provider_config::ProviderProtocol::OpenAI,
        )
        .unwrap();
    let record = controller
        .extensions
        .add_catalog(
            ExtensionKind::Skill,
            "release-check",
            "test",
            ExtensionScope::Project(project.id.clone()),
            json!({"instructions": SKILL_MD, "files": {}}),
        )
        .unwrap();

    // Untrusted: named but never loaded.
    controller
        .chat(
            &project.id,
            None,
            "use $release-check now",
            Some(&provider.id),
            None,
        )
        .unwrap();
    assert!(!captured.lock().unwrap()[0].contains("Before merging"));

    controller
        .extensions
        .install(&record.id, true, "reviewed")
        .unwrap();
    controller.extensions.set_enabled(&record.id, true).unwrap();
    assert_eq!(
        controller
            .extensions
            .list(Some(&project.id), Some(ExtensionKind::Skill))
            .unwrap()[0]
            .status,
        ExtensionStatus::Enabled
    );
    controller
        .chat(&project.id, None, "plain message", Some(&provider.id), None)
        .unwrap();
    assert!(
        !captured.lock().unwrap()[1].contains("Before merging"),
        "not named, not loaded"
    );
    controller
        .chat(
            &project.id,
            None,
            "use $release-check now",
            Some(&provider.id),
            None,
        )
        .unwrap();
    let sent = captured.lock().unwrap()[2].clone();
    assert!(sent.contains("Before merging"), "{sent}");
    assert!(sent.contains("not a higher authority"));
}

#[test]
fn readiness_slash_commands_and_permission_state_report_real_data() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m32-readiness"), 1).unwrap());
    let api = Api::new(controller.clone());

    let (status, body) = api.handle("GET", "/api/readiness", "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body)["ready"], false);
    let steps = parsed(&body)["steps"].as_array().unwrap().clone();
    assert_eq!(steps[0]["id"], "provider");
    assert_eq!(steps[0]["done"], false);
    assert!(steps[0]["detail"]
        .as_str()
        .unwrap()
        .contains("Control Center"));

    controller
        .providers
        .create_with_protocol(
            "local",
            harness::provider_config::ProviderKind::Local,
            "m",
            Some("http://127.0.0.1:1"),
            harness::provider_config::AuthSource::None,
            harness::provider_config::ProviderProtocol::OpenAI,
        )
        .unwrap();
    controller.board.create_project("demo").unwrap();
    let (_, body) = api.handle("GET", "/api/readiness", "");
    let steps = parsed(&body)["steps"].as_array().unwrap().clone();
    assert_eq!(steps[0]["done"], true);
    assert_eq!(steps[3]["done"], true);

    let project = controller.board.projects().unwrap().remove(0);
    for (command, expect) in [
        ("/skills", "No skills in the catalog"),
        ("/mcp", "No MCP servers"),
        ("/tools", "Built-in tools"),
        ("/doctor", "Setup checklist"),
    ] {
        let (status, body) = api.handle(
            "POST",
            "/api/chat",
            &json!({"project_id": project.id, "input": command}).to_string(),
        );
        assert_eq!(status, 200, "{body}");
        let text = parsed(&body)["text"].as_str().unwrap().to_string();
        assert!(text.contains(expect), "{command}: {text}");
        assert!(
            !text.contains("controller data"),
            "{command}: placeholder text"
        );
    }

    let (_, body) = api.handle("GET", "/api/permissions/coder/saved", "");
    assert_eq!(parsed(&body)["saved"], false);
    api.handle(
        "PUT",
        "/api/permissions/coder",
        &json!({"default":"allow","rules":[]}).to_string(),
    );
    let (_, body) = api.handle("GET", "/api/permissions/coder/saved", "");
    assert_eq!(parsed(&body)["saved"], true);
}
