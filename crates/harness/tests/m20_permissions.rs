use harness::tool_permissions::{
    ApprovalState, PermissionSet, PermissionStore, ToolPermission, ToolRule,
};
use std::path::PathBuf;
use std::sync::Barrier;
use std::thread;
use std::time::Duration;
use ToolPermission::{Allow, Ask, Deny};

fn scratch_db_path() -> PathBuf {
    PathBuf::from("/arboretum").join(format!(
        "entropy-m20-permissions-{}.sqlite",
        uuid::Uuid::new_v4()
    ))
}

#[test]
fn most_specific_rule_wins_or_default_applies() {
    let mut set = PermissionSet {
        default: Ask,
        order: None,
        rules: [
            ("files.*", Deny),
            ("files.read*", Allow),
            ("files.read.secret*", Deny),
            ("files.read", Ask),
        ]
        .into_iter()
        .map(|(pattern, permission)| ToolRule::legacy(pattern, permission))
        .collect(),
    };

    assert_eq!(set.evaluate("files.read"), Ask);
    assert_eq!(set.evaluate("files.read.public"), Allow);
    assert_eq!(set.evaluate("files.read.secret.token"), Deny);
    assert_eq!(set.evaluate("files.write"), Deny);
    assert_eq!(set.evaluate("other"), Ask);
    set.rules.insert(0, ToolRule::legacy("*", Allow));
    assert_eq!(set.evaluate("other"), Allow);
    assert_eq!(set.evaluate("files.write"), Deny);
}

#[test]
fn stores_policy_per_agent_and_denies_when_unset() {
    let store = PermissionStore::open_in_memory().unwrap();
    let set: PermissionSet = serde_json::from_value(serde_json::json!({
        "default": "deny",
        "rules": [
            {"pattern": "files.read", "permission": "allow"},
            {"pattern": "files.*", "permission": "ask"}
        ]
    }))
    .unwrap();

    assert_eq!(store.get("unknown").unwrap().evaluate("files.read"), Deny);
    store.set("agent-a", &set).unwrap();
    assert_eq!(store.get("agent-a").unwrap(), set);
    assert_eq!(
        serde_json::to_value(store.get("agent-a").unwrap()).unwrap()["default"],
        "deny"
    );
    assert_eq!(store.get("agent-b").unwrap().evaluate("files.read"), Deny);

    let replacement = PermissionSet {
        default: Ask,
        order: None,
        rules: vec![],
    };
    store.set("agent-a", &replacement).unwrap();
    assert_eq!(store.get("agent-a").unwrap(), replacement);
}

#[test]
fn requests_are_deduplicated_and_only_pending_requests_can_change() {
    let store = PermissionStore::open_in_memory().unwrap();
    let request = store.request("agent-a", "files.read", "hash-1").unwrap();
    assert_eq!(request.state, ApprovalState::Pending);
    assert_eq!(request.agent, "agent-a");
    assert_eq!(request.tool, "files.read");
    assert_eq!(request.arguments_hash, "hash-1");
    assert_eq!(
        store.request("agent-a", "files.read", "hash-1").unwrap(),
        request
    );

    let approved = store.approve(&request.id).unwrap();
    assert_eq!(approved.state, ApprovalState::Approved);
    assert_eq!(approved.id, request.id);
    assert_eq!(approved.created_at, request.created_at);
    assert!(store.approve(&request.id).is_err());
    assert!(store.deny(&request.id).is_err());
    assert_eq!(
        store.request("agent-a", "files.read", "hash-1").unwrap(),
        approved
    );

    let other = store.request("agent-a", "files.read", "hash-2").unwrap();
    assert_ne!(other.id, request.id);
    let denied = store.deny(&other.id).unwrap();
    assert_eq!(denied.state, ApprovalState::Denied);
    assert!(store.approve(&other.id).is_err());
    assert!(store.deny(&other.id).is_err());
    assert_eq!(
        store.request("agent-a", "files.read", "hash-2").unwrap(),
        denied
    );
    assert!(store.approve("unknown").is_err());
}

#[test]
fn decisions_are_cached_only_for_the_exact_finalized_call() {
    let store = PermissionStore::open_in_memory().unwrap();
    assert_eq!(
        store.decision("agent-a", "files.read", "hash-1").unwrap(),
        None
    );
    let first = store.request("agent-a", "files.read", "hash-1").unwrap();
    assert_eq!(
        store.decision("agent-a", "files.read", "hash-1").unwrap(),
        None
    );
    store.approve(&first.id).unwrap();
    assert_eq!(
        store.decision("agent-a", "files.read", "hash-1").unwrap(),
        Some(true)
    );
    for (agent, tool, hash) in [
        ("agent-b", "files.read", "hash-1"),
        ("agent-a", "files.write", "hash-1"),
        ("agent-a", "files.read", "hash-2"),
    ] {
        assert_eq!(store.decision(agent, tool, hash).unwrap(), None);
    }

    let second = store.request("agent-a", "files.read", "hash-2").unwrap();
    store.deny(&second.id).unwrap();
    assert_eq!(
        store.decision("agent-a", "files.read", "hash-2").unwrap(),
        Some(false)
    );
}

#[test]
fn pending_lists_only_unresolved_requests_for_the_selected_agent() {
    let store = PermissionStore::open_in_memory().unwrap();
    let first = store.request("agent-a", "files.read", "hash-1").unwrap();
    let second = store.request("agent-b", "files.read", "hash-1").unwrap();
    assert_eq!(store.pending(None).unwrap().len(), 2);
    assert_eq!(store.pending(Some("agent-a")).unwrap(), vec![first.clone()]);
    assert!(store.pending(Some("unknown")).unwrap().is_empty());

    store.approve(&first.id).unwrap();
    assert_eq!(store.pending(None).unwrap(), vec![second.clone()]);
    store.deny(&second.id).unwrap();
    assert!(store.pending(None).unwrap().is_empty());
}

#[test]
fn policies_and_approval_records_survive_reopen() {
    let path = scratch_db_path();
    let set = PermissionSet {
        default: Deny,
        order: None,
        rules: vec![ToolRule::legacy("files.*", Ask)],
    };
    let (approved, pending) = {
        let store = PermissionStore::open(&path).unwrap();
        store.set("agent-a", &set).unwrap();
        let created = store.request("agent-a", "files.read", "hash-1").unwrap();
        let approved = store.approve(&created.id).unwrap();
        let pending = store.request("agent-a", "files.read", "hash-2").unwrap();
        (approved, pending)
    };
    {
        let store = PermissionStore::open(&path).unwrap();
        assert_eq!(store.get("agent-a").unwrap(), set);
        assert_eq!(
            store.decision("agent-a", "files.read", "hash-1").unwrap(),
            Some(true)
        );
        assert_eq!(
            store.request("agent-a", "files.read", "hash-1").unwrap(),
            approved
        );
        assert_eq!(store.pending(None).unwrap(), vec![pending]);
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn request_waits_for_another_connection_to_release_the_write_lock() {
    let path = scratch_db_path();
    let store = PermissionStore::open(&path).unwrap();
    let mut blocker = rusqlite::Connection::open(&path).unwrap();
    let write_lock = blocker
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    let start = Barrier::new(2);
    let request = thread::scope(|scope| {
        let requester = scope.spawn(|| {
            start.wait();
            store.request("agent", "files.read", "hash")
        });
        start.wait();
        // Hold the lock past the original five-second busy timeout.
        thread::sleep(Duration::from_secs(7));
        write_lock.rollback().unwrap();
        requester.join().unwrap()
    });

    drop((store, blocker));
    std::fs::remove_file(path).unwrap();
    assert_eq!(
        request
            .expect("request should wait for the write lock")
            .state,
        ApprovalState::Pending
    );
}

#[test]
fn concurrent_connections_share_one_request_and_one_final_decision() {
    let path = scratch_db_path();
    let first = PermissionStore::open(&path).unwrap();
    let second = PermissionStore::open(&path).unwrap();
    let start = Barrier::new(2);
    let resolve = Barrier::new(2);
    let (first_outcome, second_outcome) = thread::scope(|scope| {
        let handle = scope.spawn(|| {
            start.wait();
            let request = first.request("agent", "files.read", "hash");
            resolve.wait();
            let request = request.unwrap();
            let outcome = first.approve(&request.id).ok();
            (request, outcome)
        });
        start.wait();
        let request = second.request("agent", "files.read", "hash");
        resolve.wait();
        let request = request.unwrap();
        let outcome = second.deny(&request.id).ok();
        (handle.join().unwrap(), (request, outcome))
    });
    assert_eq!(first_outcome.0, second_outcome.0);
    let approved = first_outcome.1.is_some();
    assert_ne!(approved, second_outcome.1.is_some());
    assert_eq!(
        first.decision("agent", "files.read", "hash").unwrap(),
        Some(approved)
    );
    drop((first, second));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn inline_at_tool_honors_offline_and_local_only_policy() {
    use harness::controller::Controller;
    use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
    use serde_json::json;
    use std::sync::Arc;
    use tiny_http::{Header, Response, Server};

    let server = Arc::new(Server::http("127.0.0.1:0").unwrap());
    let url = format!("http://{}", server.server_addr());
    let srv = server.clone();
    std::thread::spawn(move || {
        for request in srv.incoming_requests() {
            let _ = request.respond(
                Response::from_string(
                    json!({"choices":[{"message":{"content":"ok"}}]}).to_string(),
                )
                .with_header(Header::from_bytes("Content-Type", "application/json").unwrap()),
            );
        }
    });

    let controller = Controller::open_fixture(&Controller::scratch("inline-at-egress"), 1).unwrap();
    let project = controller.board.create_project("Egress").unwrap().id;
    let mock_provider = controller
        .providers
        .create_with_protocol(
            "mock",
            ProviderKind::Local,
            "model",
            Some(&url),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    controller
        .routes
        .upsert(&harness::model_routing::ModelRoute {
            key: "orchestrator".into(),
            project_id: Some(project.clone()),
            primary: harness::model_routing::ModelTarget {
                provider_id: mock_provider.id,
                model: "model".into(),
            },
            fallbacks: vec![],
        })
        .unwrap();
    for (offline, local_only) in [(true, false), (false, true)] {
        let mut settings = controller.board.project_settings(&project).unwrap();
        settings.offline = offline;
        settings.local_only = local_only;
        controller
            .board
            .set_project_settings(&project, &settings)
            .unwrap();
        for prompt in [
            r#"@web_fetch {"url":"https://example.com"}"#,
            r#"@web_lookup {"query":"test"}"#,
        ] {
            let resp = controller
                .chat_streaming(&project, None, prompt, None, None, &mut |_| {})
                .unwrap();
            let err = resp.error.unwrap_or_default();
            assert!(
                err.contains("egress denied"),
                "offline={offline} local_only={local_only} prompt={prompt}: error={err:?} text={}",
                resp.text
            );
        }
    }
    server.unblock();
}

#[test]
fn tool_check_extracts_path_for_ast_and_host_for_docs_add_and_provider_web_search() {
    use harness::controller::Controller;
    use harness::fixture::DisposableRepo;
    use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
    use serde_json::{json, Value};
    use std::sync::{Arc, Mutex};
    use tiny_http::{Header, Response, Server};

    let next_calls: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
    let results: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    let server = Arc::new(Server::http("127.0.0.1:0").unwrap());
    let url = format!("http://{}", server.server_addr());
    let (srv, calls, rec) = (server.clone(), next_calls.clone(), results.clone());
    std::thread::spawn(move || {
        for mut request in srv.incoming_requests() {
            let body: Value = serde_json::from_reader(request.as_reader()).unwrap();
            for message in body["messages"].as_array().into_iter().flatten() {
                if message["role"] == "tool" {
                    rec.lock().unwrap().push((
                        message["tool_call_id"].as_str().unwrap_or_default().into(),
                        message["content"].as_str().unwrap_or_default().into(),
                    ));
                }
            }
            let pending = std::mem::take(&mut *calls.lock().unwrap());
            let reply = if pending.is_empty() {
                json!({"choices":[{"message":{"content":"done"}}]})
            } else {
                let tool_calls: Vec<Value> = pending
                    .into_iter()
                    .map(|(name, args)| {
                        json!({"id": name, "type": "function", "function": {"name": name, "arguments": args.to_string()}})
                    })
                    .collect();
                json!({"choices":[{"message":{"role":"assistant","content":null,"tool_calls":tool_calls}}]})
            };
            let _ = request.respond(
                Response::from_string(reply.to_string())
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap()),
            );
        }
    });

    let controller =
        Controller::open_fixture(&Controller::scratch("tool-check-extractors"), 1).unwrap();
    let project = controller.board.create_project("Extractors").unwrap().id;
    let repo = DisposableRepo::new("m20-extractors");
    std::fs::create_dir_all(repo.root.join("secrets")).unwrap();
    std::fs::create_dir_all(repo.root.join("src")).unwrap();
    repo.write("secrets/key.rs", "fn secret() {}\n");
    repo.write("src/ok.rs", "fn ok() {}\n");
    repo.git_ok(&["add", "."]);
    repo.git_ok(&["commit", "-qm", "init"]);
    harness::git_projects::locate(&controller.board, &project, repo.root.to_str().unwrap())
        .unwrap();

    let mock_provider = controller
        .providers
        .create_with_protocol(
            "mock",
            ProviderKind::Local,
            "model",
            Some(&url),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    controller
        .routes
        .upsert(&harness::model_routing::ModelRoute {
            key: "orchestrator".into(),
            project_id: Some(project.clone()),
            primary: harness::model_routing::ModelTarget {
                provider_id: mock_provider.id,
                model: "model".into(),
            },
            fallbacks: vec![],
        })
        .unwrap();
    let mut search_provider = controller
        .providers
        .create_with_protocol(
            "gemini-blocked",
            ProviderKind::Hosted,
            "gemini-2.5-flash",
            Some("https://blocked.example/v1beta"),
            AuthSource::Env {
                var: "ENTROPY_M20_TEST_KEY".into(),
            },
            ProviderProtocol::Gemini,
        )
        .unwrap();
    search_provider.models = vec!["capability:web_search".into()];
    controller.providers.upsert(&search_provider).unwrap();
    std::env::set_var("ENTROPY_M20_TEST_KEY", "fixture-key");

    let agent = controller.agents.global().unwrap().name;
    let policy: PermissionSet = serde_json::from_value(json!({
        "default": "allow",
        "order": "last_match",
        "rules": [
            {"tool": "*", "permission": "deny", "project": project, "path": "secrets/*"},
            {"tool": "*", "permission": "deny", "project": project, "host": "blocked.example"}
        ]
    }))
    .unwrap();
    controller.permissions.set(&agent, &policy).unwrap();

    for (name, args) in [
        (
            "ast",
            json!({"action": "search", "pattern": "fn", "paths": ["secrets/key.rs"]}),
        ),
        ("grep", json!({"pattern": "fn"})),
        ("glob", json!({"pattern": "*.rs"})),
        ("symbol_navigation", json!({"pattern": "fn"})),
        (
            "docs_add",
            json!({"name": "blocked-docs", "source": {"kind": "website", "url": "https://blocked.example/docs"}}),
        ),
        (
            "provider_web_search",
            json!({"query": "test", "provider_id": search_provider.id}),
        ),
    ] {
        results.lock().unwrap().clear();
        *next_calls.lock().unwrap() = vec![(name.into(), args)];
        let resp = controller
            .chat_streaming(&project, None, "run", None, None, &mut |_| {})
            .unwrap();
        let err = resp.error.unwrap_or_default();
        assert!(
            err.contains("is denied"),
            "expected permission denial for {name}, got error={err:?} text={}",
            resp.text
        );
    }

    std::env::remove_var("ENTROPY_M20_TEST_KEY");
    server.unblock();
}
