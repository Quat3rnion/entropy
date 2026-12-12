//! Linked agent memory: provenance, recall, graph traversal and API.

use chrono::Utc;
use harness::controller::Controller;
use harness::memory_graph::{
    LinkDirection, LinkKind, MemoryEntry, MemoryEvidence, MemoryFilter, MemoryGraphStore,
    MemoryKind, MemoryLink, MemoryScope, MemoryStatus,
};
use harness::server::Api;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tiny_http::{Response, Server, StatusCode};

fn entry(title: &str, body: &str, scope: MemoryScope) -> MemoryEntry {
    let now = Utc::now();
    MemoryEntry {
        id: String::new(),
        title: title.to_string(),
        body: body.to_string(),
        kind: MemoryKind::Fact,
        scope,
        tags: Vec::new(),
        source: "session:test".to_string(),
        evidence: vec![MemoryEvidence {
            quote: body.to_string(),
            source: "msg:1".to_string(),
        }],
        salience: 0.8,
        confidence: 0.9,
        status: MemoryStatus::Active,
        superseded_by: None,
        pinned: false,
        access_count: 0,
        created_at: now,
        updated_at: now,
        last_accessed: None,
    }
}

fn link(from: &str, to: &str, kind: LinkKind) -> MemoryLink {
    MemoryLink {
        from: from.to_string(),
        to: to.to_string(),
        kind,
        weight: 0.9,
        note: String::new(),
        created_at: Utc::now(),
    }
}

fn parsed(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

#[test]
fn entries_validate_and_preserve_provenance_counters() {
    let store = MemoryGraphStore::open_in_memory().unwrap();
    let mut original = entry(
        "Token budget",
        "Keep prompts under 8k tokens",
        MemoryScope::Global,
    );
    let saved = store.upsert(&original).unwrap();
    assert!(saved.id.starts_with("mem-"));
    store.touch(&saved.id).unwrap();
    let touched = store.get(&saved.id).unwrap().unwrap();
    assert_eq!(touched.access_count, 1);
    assert!(touched.last_accessed.is_some());

    original.id = saved.id.clone();
    original.title = "Updated budget".to_string();
    let updated = store.upsert(&original).unwrap();
    assert_eq!(updated.access_count, 1);
    assert_eq!(updated.created_at, saved.created_at);
    assert_eq!(updated.title, "Updated budget");

    original.title = "x".repeat(61);
    assert!(store.upsert(&original).is_err());
    original.title = "ok".to_string();
    original.salience = 1.5;
    assert!(store.upsert(&original).is_err());
}

#[test]
fn typed_links_form_a_filterable_graph() {
    let store = MemoryGraphStore::open_in_memory().unwrap();
    let a = store
        .upsert(&entry("A", "first", MemoryScope::Global))
        .unwrap();
    let b = store
        .upsert(&entry(
            "B",
            "second",
            MemoryScope::Project {
                id: "p".to_string(),
            },
        ))
        .unwrap();
    let c = store
        .upsert(&entry("C", "third", MemoryScope::Global))
        .unwrap();
    store.link(&link(&a.id, &b.id, LinkKind::Precedes)).unwrap();
    store
        .link(&link(&b.id, &c.id, LinkKind::DerivesFrom))
        .unwrap();

    let graph = store.graph(&MemoryFilter::default()).unwrap();
    assert_eq!(graph.nodes.len(), 3);
    assert_eq!(graph.edges.len(), 2);

    let global = store
        .graph(&MemoryFilter {
            scope: Some(MemoryScope::Global),
            ..MemoryFilter::default()
        })
        .unwrap();
    assert_eq!(global.nodes.len(), 2);
    assert!(global.edges.is_empty(), "edges must not cross the filter");

    assert_eq!(
        store.links(&b.id, LinkDirection::Incoming).unwrap().len(),
        1
    );
    assert_eq!(
        store.links(&b.id, LinkDirection::Outgoing).unwrap().len(),
        1
    );
    assert!(store
        .link(&link(&a.id, &a.id, LinkKind::RelatesTo))
        .is_err());
    store.unlink(&a.id, &b.id, LinkKind::Precedes).unwrap();
    assert_eq!(
        store.graph(&MemoryFilter::default()).unwrap().edges.len(),
        1
    );
}

#[test]
fn chains_find_a_path_and_bound_cycles() {
    let store = MemoryGraphStore::open_in_memory().unwrap();
    let a = store.upsert(&entry("A", "a", MemoryScope::Global)).unwrap();
    let b = store.upsert(&entry("B", "b", MemoryScope::Global)).unwrap();
    let c = store.upsert(&entry("C", "c", MemoryScope::Global)).unwrap();
    store.link(&link(&a.id, &b.id, LinkKind::Precedes)).unwrap();
    store
        .link(&link(&b.id, &c.id, LinkKind::DerivesFrom))
        .unwrap();
    let chain = store.chain(&a.id, Some(&c.id), 4, 16).unwrap();
    assert_eq!(chain.entries.len(), 3);
    assert_eq!(chain.links.len(), 2);

    store
        .link(&link(&c.id, &a.id, LinkKind::RelatesTo))
        .unwrap();
    let bounded = store.chain(&a.id, None, 4, 3).unwrap();
    assert!(bounded.entries.len() <= 3);
}

#[test]
fn recall_ranks_relevant_entries_and_records_access() {
    let store = MemoryGraphStore::open_in_memory().unwrap();
    let budget = store
        .upsert(&entry(
            "Token budget",
            "keep prompts under 8k tokens; use compaction",
            MemoryScope::Global,
        ))
        .unwrap();
    let runbook = store
        .upsert(&entry(
            "Deploy runbook",
            "restart service with systemctl",
            MemoryScope::Global,
        ))
        .unwrap();
    let hits = store
        .recall("token budget compaction", &MemoryFilter::default())
        .unwrap();
    assert_eq!(hits.first().unwrap().entry.id, budget.id);
    assert_eq!(store.get(&budget.id).unwrap().unwrap().access_count, 1);

    store.retract(&runbook.id).unwrap();
    let hits = store.recall("systemctl", &MemoryFilter::default()).unwrap();
    assert!(hits.is_empty(), "retracted entries must not be recalled");
}

#[test]
fn explain_shows_links_and_supersession() {
    let store = MemoryGraphStore::open_in_memory().unwrap();
    let current = store
        .upsert(&entry("Current", "now", MemoryScope::Global))
        .unwrap();
    let mut old = entry("Old", "before", MemoryScope::Global);
    old.superseded_by = Some(current.id.clone());
    let old = store.upsert(&old).unwrap();
    let explanation = store.explain(&old.id).unwrap();
    assert_eq!(explanation.supersession.len(), 1);
    assert_eq!(explanation.supersession[0].id, current.id);
    assert!(explanation.outgoing.is_empty());
}

#[test]
fn invalid_unlink_kind_keeps_the_existing_relation() {
    let ctl = Arc::new(Controller::open_fixture(&Controller::scratch("m24-unlink"), 1).unwrap());
    let save = |name| {
        ctl.memory
            .upsert(&entry(name, name, MemoryScope::Global))
            .unwrap()
            .id
    };
    let (a, b) = (save("First fact"), save("Second fact"));
    ctl.memory.link(&link(&a, &b, LinkKind::RelatesTo)).unwrap();
    let api = Api::new(ctl.clone());
    let remove = |payload: Value| {
        api.handle("POST", "/api/memory/links/remove", &payload.to_string())
            .0
    };
    for kind in [json!("support"), json!(false), Value::Null] {
        assert_eq!(remove(json!({"from":a,"to":b,"kind":kind})), 400);
        assert_eq!(
            ctl.memory.links(&a, LinkDirection::Outgoing).unwrap().len(),
            1
        );
    }
    assert_eq!(remove(json!({"from":a,"to":b})), 200);
    assert!(ctl
        .memory
        .links(&a, LinkDirection::Outgoing)
        .unwrap()
        .is_empty());
}

#[test]
fn memory_api_round_trips_entries_links_and_chains() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m24-api"), 1).unwrap());
    let api = Api::new(controller);
    let first = entry("Fact A", "the first fact", MemoryScope::Global);
    let (status, body) = api.handle(
        "POST",
        "/api/memory/entries",
        &serde_json::to_string(&first).unwrap(),
    );
    assert_eq!(status, 201, "{body}");
    let a = parsed(&body)["id"].as_str().unwrap().to_string();

    let second = entry("Fact B", "the second fact", MemoryScope::Global);
    let (_, body) = api.handle(
        "POST",
        "/api/memory/entries",
        &serde_json::to_string(&second).unwrap(),
    );
    let b = parsed(&body)["id"].as_str().unwrap().to_string();

    let (status, body) = api.handle(
        "POST",
        "/api/memory/links",
        &json!({
            "from": a, "to": b, "kind": "precedes", "weight": 0.9,
            "note": "next step", "created_at": Utc::now().to_rfc3339()
        })
        .to_string(),
    );
    assert_eq!(status, 201, "{body}");

    let (status, body) = api.handle("GET", "/api/memory/graph", "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body)["nodes"].as_array().unwrap().len(), 2);
    assert_eq!(parsed(&body)["edges"].as_array().unwrap().len(), 1);

    let (status, body) = api.handle(
        "GET",
        &format!("/api/memory/chain/{a}?depth=4&nodes=16"),
        "",
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body)["entries"].as_array().unwrap().len(), 2);

    let (status, body) = api.handle("GET", "/api/memory/recall?q=fact", "");
    assert_eq!(status, 200, "{body}");
    assert!(!parsed(&body).as_array().unwrap().is_empty());

    let (status, body) = api.handle("GET", &format!("/api/memory/explain/{b}"), "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body)["incoming"].as_array().unwrap().len(), 1);

    let (status, _) = api.handle("GET", "/api/memory/stats", "");
    assert_eq!(status, 200);
    let (status, _) = api.handle("POST", &format!("/api/memory/entries/{a}/retract"), "");
    assert_eq!(status, 200);
    let (status, _) = api.handle("DELETE", &format!("/api/memory/entries/{b}"), "");
    assert_eq!(status, 200);
}

#[test]
fn recalled_memory_is_injected_into_the_model_prompt() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let captured = Arc::new(Mutex::new(String::new()));
    let sink = captured.clone();
    std::thread::spawn(move || {
        let mut request = match server.recv() {
            Ok(request) => request,
            Err(_) => return,
        };
        let mut body = String::new();
        let _ = request.as_reader().read_to_string(&mut body);
        *sink.lock().unwrap() = body;
        let response = Response::from_string(
            r#"{"choices":[{"message":{"content":"remembered"}}],"usage":{"prompt_tokens":10,"completion_tokens":2}}"#,
        )
        .with_status_code(StatusCode(200));
        let _ = request.respond(response);
    });

    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m24-chat-memory"), 1).unwrap());
    let project = controller.board.create_project("demo").unwrap();
    std::env::set_var("ENTROPY_M24_TOKEN", "token");
    let provider = controller
        .providers
        .create_with_protocol(
            "mock",
            harness::provider_config::ProviderKind::Hosted,
            "model-x",
            Some(&base),
            harness::provider_config::AuthSource::Env {
                var: "ENTROPY_M24_TOKEN".to_string(),
            },
            harness::provider_config::ProviderProtocol::OpenAI,
        )
        .unwrap();
    controller
        .routes
        .upsert(&harness::model_routing::ModelRoute {
            key: "orchestrator".to_string(),
            project_id: Some(project.id.clone()),
            primary: harness::model_routing::ModelTarget {
                provider_id: provider.id,
                model: "model-x".to_string(),
            },
            fallbacks: Vec::new(),
        })
        .unwrap();
    controller
        .memory
        .upsert(&entry(
            "Token budget",
            "keep prompts under 8k tokens",
            MemoryScope::Global,
        ))
        .unwrap();

    let api = Api::new(controller);
    let (status, body) = api.handle(
        "POST",
        "/api/chat",
        &json!({"project_id": project.id, "input": "token budget"}).to_string(),
    );
    std::env::remove_var("ENTROPY_M24_TOKEN");
    assert_eq!(status, 200, "{body}");
    let sent = captured.lock().unwrap().clone();
    assert!(
        sent.contains("Token budget"),
        "prompt lacked memory: {sent}"
    );
    assert!(
        sent.contains("not instructions"),
        "prompt lacked memory framing: {sent}"
    );
}
