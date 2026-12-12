//! Exact trusted HTTP MCP secret bindings.
//!
//! Storage is presence-only and never reads the secret back. Delivery sends
//! the stored secret as the declared header to the exact canonical endpoint
//! without redirects. A retarget, a removal tombstone or a lost approval
//! stops delivery and host-environment fallback instead of guessing.

use harness::controller::Controller;
use harness::extension_catalog::{ExtensionKind, ExtensionRecord, ExtensionScope};
use harness::mcp_secrets::McpBindingState;
use harness::server::Api;
use harness::tools::{NetworkPolicy, ToolContext, ToolEgress, ToolRegistry, ToolServices};
use harness::workspace::Workspace;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tiny_http::{Header, Response, Server, StatusCode};

/// One captured request: its path and its lower-cased header names.
type Captured = (String, Vec<(String, String)>);

/// A loopback MCP endpoint. It answers the handshake, lists one read-only
/// tool and records every request's path and headers. The `/redirect` path
/// answers 302 to `/redirect-sink`, so a client that followed redirects
/// would leak the credential there.
fn serve_mcp() -> (String, Arc<Mutex<Vec<Captured>>>) {
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let sink = Arc::new(Mutex::new(Vec::new()));
    let recorder = sink.clone();
    let thread_base = base.clone();
    std::thread::spawn(move || {
        while let Ok(mut request) = server.recv() {
            let url = request.url().to_string();
            let path = url.split('?').next().unwrap_or("").to_string();
            let mut headers = Vec::new();
            for header in request.headers().iter() {
                headers.push((
                    header.field.to_string().to_lowercase(),
                    header.value.as_str().to_string(),
                ));
            }
            let mut body = String::new();
            let _ = request.as_reader().read_to_string(&mut body);
            recorder.lock().unwrap().push((path.clone(), headers));

            let response = if path == "/redirect" {
                Response::from_string("")
                    .with_status_code(StatusCode(302))
                    .with_header(
                        Header::from_bytes("Location", format!("{thread_base}/redirect-sink"))
                            .unwrap(),
                    )
            } else {
                let message: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                if message.get("id").is_none() {
                    Response::from_string("").with_status_code(StatusCode(202))
                } else {
                    let result = match message["method"].as_str() {
                        Some("initialize") => json!({
                            "protocolVersion": "2025-11-25", "capabilities": {"tools": {}},
                            "serverInfo": {"name": "binding-fixture"}
                        }),
                        Some("tools/list") => {
                            json!({"tools": [{"name": "look", "inputSchema": {"type": "object"}}]})
                        }
                        Some("tools/call") => {
                            json!({"content": [{"type": "text", "text": "look-ok"}]})
                        }
                        _ => json!({}),
                    };
                    Response::from_string(
                        json!({"jsonrpc": "2.0", "id": message["id"], "result": result})
                            .to_string(),
                    )
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
                }
            };
            if request.respond(response).is_err() {
                break;
            }
        }
    });
    (base, sink)
}

fn requests_to(sink: &Arc<Mutex<Vec<Captured>>>, path: &str) -> Vec<Vec<(String, String)>> {
    sink.lock()
        .unwrap()
        .iter()
        .filter(|(captured, _)| captured == path)
        .map(|(_, headers)| headers.clone())
        .collect()
}

/// Captured requests recorded at or after index `start`.
fn requests_to_from(
    sink: &Arc<Mutex<Vec<Captured>>>,
    path: &str,
    start: usize,
) -> Vec<Vec<(String, String)>> {
    sink.lock()
        .unwrap()
        .iter()
        .enumerate()
        .filter(|(index, (captured, _))| *index >= start && captured == path)
        .map(|(_, (_, headers))| headers.clone())
        .collect()
}

fn request_count(sink: &Arc<Mutex<Vec<Captured>>>) -> usize {
    sink.lock().unwrap().len()
}

fn header_in(headers: &[(String, String)], name: &str) -> Option<String> {
    headers
        .iter()
        .find(|(header, _)| header == name)
        .map(|(_, value)| value.clone())
}

/// A trusted remote-HTTP MCP entry with declared host-environment names.
fn trusted_record(
    controller: &Controller,
    name: &str,
    url: String,
    env_names: Vec<&str>,
) -> ExtensionRecord {
    let record = controller
        .extensions
        .add_catalog(
            ExtensionKind::Mcp,
            name,
            "test",
            ExtensionScope::User,
            json!({"url": url, "env_names": env_names, "access": {}}),
        )
        .unwrap();
    controller
        .extensions
        .install(&record.id, true, "reviewed fixture")
        .unwrap();
    record
}

/// Re-read one catalog record from its current stored state.
fn fresh_record(controller: &Controller, id: &str) -> ExtensionRecord {
    controller
        .extensions
        .list(None, Some(ExtensionKind::Mcp))
        .unwrap()
        .into_iter()
        .find(|record| record.id == id)
        .unwrap_or_else(|| panic!("record {id} disappeared"))
}

fn parsed(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

#[test]
fn secret_binding_storage_is_presence_only_and_never_reads_back() {
    let (base, sink) = serve_mcp();
    let controller =
        Controller::open_fixture(&Controller::scratch("mcp-secret-storage"), 1).unwrap();
    let record = trusted_record(
        &controller,
        "storage-fixture",
        format!("{base}/mcp"),
        vec![],
    );
    let panel = Api::new(Arc::new(controller));
    let path = format!("/api/mcp/{}/secret", record.id);

    // No binding at all: an honest empty state.
    let (status, body) = panel.handle("GET", &path, "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body)["present"], false);
    assert!(parsed(&body)["state"].is_null());

    // Saving never connects and never sends HTTP.
    let (status, body) = panel.handle(
        "PUT",
        &path,
        &json!({"header": "X-Test-Token", "value": "secret-one"}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let stored = parsed(&body);
    assert_eq!(stored["present"], true);
    assert_eq!(stored["state"], "active");
    assert_eq!(stored["header"], "X-Test-Token");
    assert_eq!(stored["endpoint"], format!("{base}/mcp"));
    assert_eq!(stored["scope"], "user");
    assert_eq!(stored["stale"], false);
    assert!(
        !body.contains("secret-one"),
        "the status must never read the secret back"
    );
    assert!(sink.lock().unwrap().is_empty(), "saving must not connect");

    // A second set over an active binding is refused; rotation replaces it.
    let (status, body) = panel.handle(
        "PUT",
        &path,
        &json!({"header": "X-Test-Token", "value": "secret-two"}).to_string(),
    );
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("rotate"), "{body}");
    let (status, body) = panel.handle(
        "POST",
        &format!("{path}/rotate"),
        &json!({"value": "secret-two"}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body)["present"], true);
    assert!(!body.contains("secret-two"), "{body}");
    assert!(sink.lock().unwrap().is_empty(), "rotating must not connect");

    // Malformed declarations are refused before anything is stored.
    let (status, _) = panel.handle(
        "PUT",
        &path,
        &json!({"header": "bad header", "value": "x"}).to_string(),
    );
    assert_eq!(status, 400);
    let (status, _) = panel.handle(
        "PUT",
        &path,
        &json!({"header": "X-Test-Token", "value": ""}).to_string(),
    );
    assert_eq!(status, 400);

    // Removal leaves a tombstone; removing twice is refused.
    let (status, body) = panel.handle("DELETE", &path, "");
    assert_eq!(status, 200, "{body}");
    let removed = parsed(&body);
    assert_eq!(removed["present"], false);
    assert_eq!(removed["state"], "removed");
    let (status, body) = panel.handle("DELETE", &path, "");
    assert_eq!(status, 400, "{body}");
    assert!(sink.lock().unwrap().is_empty());
}

#[test]
fn managed_binding_delivers_the_exact_header_and_blocks_host_env_fallback() {
    let (base, sink) = serve_mcp();
    let token_name = "ENTROPY_MCP_TEST_HOST_TOKEN";
    let header_for_token = "x-entropy-mcp-test-host-token";
    std::env::set_var(token_name, "host-env-value");
    let controller =
        Controller::open_fixture(&Controller::scratch("mcp-secret-delivery"), 1).unwrap();
    let record = trusted_record(
        &controller,
        "delivery-fixture",
        format!("{base}/mcp"),
        vec![token_name],
    );

    // Without a binding the declared host-environment reference still works.
    let probe = controller.mcp_connect(&record.id).unwrap();
    assert!(probe.ok, "{:?}", probe.error);
    let legacy = requests_to(&sink, "/mcp");
    assert!(
        legacy
            .iter()
            .any(|headers| header_in(headers, header_for_token)
                == Some("host-env-value".to_string())),
        "host environment must be preserved without a binding: {legacy:?}"
    );

    // A managed binding replaces host-environment delivery completely.
    let managed_start = request_count(&sink);
    let stored = controller
        .mcp_secret_set(&record.id, "X-Managed-Token", "managed-secret")
        .unwrap();
    assert!(stored.present);
    let probe = controller.mcp_connect(&record.id).unwrap();
    assert!(probe.ok, "{:?}", probe.error);
    let managed = requests_to_from(&sink, "/mcp", managed_start);
    assert!(!managed.is_empty());
    assert!(
        managed
            .iter()
            .any(|headers| header_in(headers, "x-managed-token")
                == Some("managed-secret".to_string())),
        "the exact declared header must carry the stored secret: {managed:?}"
    );
    assert!(
        !managed
            .iter()
            .any(|headers| header_in(headers, header_for_token).is_some()),
        "a managed binding must not also send host-environment values: {managed:?}"
    );
}

#[test]
fn managed_delivery_never_follows_a_redirect() {
    let (base, sink) = serve_mcp();
    let controller =
        Controller::open_fixture(&Controller::scratch("mcp-secret-redirect"), 1).unwrap();
    let record = trusted_record(
        &controller,
        "redirect-fixture",
        format!("{base}/redirect"),
        vec![],
    );
    controller
        .mcp_secret_set(&record.id, "X-Managed-Token", "managed-secret")
        .unwrap();
    let probe = controller.mcp_connect(&record.id).unwrap();
    assert!(
        !probe.ok,
        "a 302 answer must not be followed or accepted: {:?}",
        probe.error
    );
    let hit = requests_to(&sink, "/redirect");
    assert!(
        hit.iter()
            .any(|headers| header_in(headers, "x-managed-token")
                == Some("managed-secret".to_string())),
        "the secret must reach the exact endpoint: {hit:?}"
    );
    assert!(
        requests_to(&sink, "/redirect-sink").is_empty(),
        "delivery must not follow the redirect to the sink"
    );
}

#[test]
fn a_removed_binding_tombstones_delivery_and_host_env_fallback() {
    let (base, sink) = serve_mcp();
    let token_name = "ENTROPY_MCP_TEST_TOMBSTONE_TOKEN";
    let header_for_token = "x-entropy-mcp-test-tombstone-token";
    std::env::set_var(token_name, "host-env-value");
    let controller =
        Controller::open_fixture(&Controller::scratch("mcp-secret-tombstone"), 1).unwrap();
    let record = trusted_record(
        &controller,
        "tombstone-fixture",
        format!("{base}/mcp"),
        vec![token_name],
    );

    // Legacy host-environment reference works while nothing is stored.
    assert!(controller.mcp_connect(&record.id).unwrap().ok);
    let before = request_count(&sink);
    assert!(before > 0);

    // Store, then remove: the tombstone stops both delivery and fallback.
    controller
        .mcp_secret_set(&record.id, "X-Managed-Token", "managed-secret")
        .unwrap();
    let removed = controller.mcp_secret_remove(&record.id).unwrap();
    assert!(!removed.present);
    assert!(matches!(removed.state, Some(McpBindingState::Removed)));
    let err = controller.mcp_connect(&record.id).unwrap_err();
    assert!(err.contains("removed"), "{err}");
    assert_eq!(
        request_count(&sink),
        before,
        "a removed binding must stop all HTTP, including host-environment fallback"
    );

    // Another entry without a binding keeps its host-environment reference.
    let other = trusted_record(
        &controller,
        "tombstone-other-fixture",
        format!("{base}/mcp"),
        vec![token_name],
    );
    assert!(controller.mcp_connect(&other.id).unwrap().ok);
    let legacy = requests_to(&sink, "/mcp");
    assert!(
        legacy
            .iter()
            .any(|headers| header_in(headers, header_for_token)
                == Some("host-env-value".to_string())),
        "host references stay compatible for entries without a binding: {legacy:?}"
    );
}

#[test]
fn a_retargeted_binding_fails_closed_until_it_is_set_again() {
    let (base, sink) = serve_mcp();
    let controller =
        Controller::open_fixture(&Controller::scratch("mcp-secret-retarget"), 1).unwrap();
    let record = trusted_record(
        &controller,
        "retarget-fixture",
        format!("{base}/mcp"),
        vec![],
    );
    controller
        .mcp_secret_set(&record.id, "X-Managed-Token", "managed-secret")
        .unwrap();

    // Move the record to another endpoint: the binding no longer matches.
    let mut config = fresh_record(&controller, &record.id).config.clone();
    config["url"] = json!(format!("{base}/moved"));
    controller
        .extensions
        .set_config(&record.id, config)
        .unwrap();

    let status = controller.mcp_secret_status(&record.id).unwrap();
    assert!(status.present, "a stale binding is still present");
    assert!(status.stale, "a retargeted binding must report stale");
    let before = request_count(&sink);
    let err = controller.mcp_connect(&record.id).unwrap_err();
    assert!(err.contains("endpoint"), "{err}");
    assert_eq!(
        request_count(&sink),
        before,
        "a retargeted binding must not send HTTP to the new endpoint"
    );
    assert!(requests_to(&sink, "/moved").is_empty());

    // Rotation cannot rescue a stale binding. Removal plus a new set gives
    // the new identity an explicitly re-approved binding.
    let err = controller
        .mcp_secret_rotate(&record.id, "another-secret")
        .unwrap_err();
    assert!(err.contains("no longer matches"), "{err}");
    controller.mcp_secret_remove(&record.id).unwrap();
    let stored = controller
        .mcp_secret_set(&record.id, "X-Managed-Token", "another-secret")
        .unwrap();
    assert!(stored.present);
    assert!(!stored.stale);
    assert_eq!(stored.endpoint, Some(format!("{base}/moved")));
    let probe = controller.mcp_connect(&record.id).unwrap();
    assert!(probe.ok, "{:?}", probe.error);
    let moved = requests_to(&sink, "/moved");
    assert!(
        moved
            .iter()
            .any(|headers| header_in(headers, "x-managed-token")
                == Some("another-secret".to_string())),
        "the new binding must deliver to the new endpoint: {moved:?}"
    );
}

#[test]
fn mcp_servers_are_matched_by_exact_scope_and_ambiguous_names_fail_closed() {
    let (base, _sink) = serve_mcp();
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("mcp-scope-tool"), 1).unwrap());
    let register = |name: &str, scope: ExtensionScope, access: Value| {
        let record = controller
            .extensions
            .add_catalog(
                ExtensionKind::Mcp,
                name,
                "test",
                scope,
                json!({"url": format!("{base}/mcp"), "access": access}),
            )
            .unwrap();
        controller
            .extensions
            .install(&record.id, true, "reviewed fixture")
            .unwrap();
        controller.extensions.set_enabled(&record.id, true).unwrap();
    };
    register(
        "dup-fixture",
        ExtensionScope::User,
        json!({"look": "read_only"}),
    );
    register(
        "dup-fixture",
        ExtensionScope::Project("proj-scope".into()),
        json!({}),
    );

    let registry = ToolRegistry::builtins();
    let egress = ToolEgress {
        policy: NetworkPolicy::Online,
    };
    let ctx = ToolContext {
        root: PathBuf::from("/arboretum/entropy-mcp-scope-fixture"),
        workspace: Arc::new(Workspace::new(PathBuf::from(
            "/arboretum/entropy-mcp-scope-fixture",
        ))),
        card_id: "card-1".to_string(),
        owner: "worker".to_string(),
        services: ToolServices {
            extensions: Some(controller.extensions.clone()),
            secrets: Some(controller.secrets.clone()),
            project: Some("proj-scope".to_string()),
            ..ToolServices::default()
        },
        board: None,
        journal: None,
    };
    let listed = registry
        .call("mcp", &json!({"action":"list"}), &ctx, &egress)
        .unwrap();
    let entries = parsed(&listed.output)
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(entries.len(), 2, "{}", listed.output);
    assert!(
        entries
            .iter()
            .any(|entry| entry["scope"] == "user" && entry["tools"] == json!(["look"])),
        "list must expose the exact scoped identity: {}",
        listed.output
    );
    assert!(
        entries
            .iter()
            .any(|entry| entry["scope"] == "project:proj-scope" && entry["tools"] == json!([])),
        "{}",
        listed.output
    );

    let ambiguous = registry
        .call(
            "mcp",
            &json!({"action":"call","server":"dup-fixture","tool":"look","arguments":{}}),
            &ctx,
            &egress,
        )
        .unwrap_err();
    assert!(
        ambiguous.to_string().contains("scope"),
        "an ambiguous name must fail closed: {ambiguous}"
    );

    let scoped = registry
        .call(
            "mcp",
            &json!({"action":"call","server":"dup-fixture","scope":"user","tool":"look","arguments":{}}),
            &ctx,
            &egress,
        )
        .unwrap();
    assert!(scoped.output.contains("look-ok"), "{}", scoped.output);

    let other_scope = registry
        .call(
            "mcp",
            &json!({"action":"call","server":"dup-fixture","scope":"project:proj-scope","tool":"look","arguments":{}}),
            &ctx,
            &egress,
        )
        .unwrap_err();
    assert!(
        other_scope.to_string().contains("read-only"),
        "the scoped call must select the exact record: {other_scope}"
    );
}

#[test]
fn the_agent_call_path_delivers_the_binding_and_refuses_a_stale_one() {
    let (base, sink) = serve_mcp();
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("mcp-secret-agent"), 1).unwrap());
    let record = trusted_record(&controller, "agent-fixture", format!("{base}/mcp"), vec![]);
    let probe = controller.mcp_connect(&record.id).unwrap();
    assert!(probe.ok, "{:?}", probe.error);
    controller
        .mcp_set_access(&record.id, "look", "read_only")
        .unwrap();
    controller.extensions.set_enabled(&record.id, true).unwrap();
    controller
        .mcp_secret_set(&record.id, "X-Managed-Token", "managed-secret")
        .unwrap();

    let registry = ToolRegistry::builtins();
    let egress = ToolEgress {
        policy: NetworkPolicy::Online,
    };
    let ctx = ToolContext {
        root: PathBuf::from("/arboretum/entropy-mcp-fixture"),
        workspace: Arc::new(Workspace::new(PathBuf::from(
            "/arboretum/entropy-mcp-fixture",
        ))),
        card_id: "card-1".to_string(),
        owner: "worker".to_string(),
        services: ToolServices {
            extensions: Some(controller.extensions.clone()),
            secrets: Some(controller.secrets.clone()),
            ..ToolServices::default()
        },
        board: None,
        journal: None,
    };
    let call =
        json!({"action": "call", "server": "agent-fixture", "tool": "look", "arguments": {}});
    let result = registry.call("mcp", &call, &ctx, &egress).unwrap();
    assert!(result.output.contains("look-ok"), "{}", result.output);
    let managed = requests_to(&sink, "/mcp");
    assert!(
        managed
            .iter()
            .any(|headers| header_in(headers, "x-managed-token")
                == Some("managed-secret".to_string())),
        "the agent call must deliver the stored secret as the declared header: {managed:?}"
    );

    // Retarget: the call path refuses instead of sending the tool call.
    let mut config = fresh_record(&controller, &record.id).config.clone();
    config["url"] = json!(format!("{base}/moved"));
    controller
        .extensions
        .set_config(&record.id, config)
        .unwrap();
    let before = request_count(&sink);
    let err = registry.call("mcp", &call, &ctx, &egress).unwrap_err();
    assert!(
        format!("{err:?}").contains("endpoint"),
        "a stale binding must fail the call closed: {err:?}"
    );
    assert_eq!(
        request_count(&sink),
        before,
        "a stale binding must not send HTTP to the new endpoint"
    );
}
