use super::*;

fn preview(tool: &str) -> Value {
    let mut definition = json!({
        "system_prompt":"Old prompt","soul_md":"","model":"","planner_model":null,"editor_model":null
    });
    let before = definition.clone();
    definition["system_prompt"] = json!("New prompt");
    json!({
        "kind":tool,"scope":"project","project_id":"p","name":"reviewer",
        "before_revision":"a".repeat(64),"before":before,
        "after":if tool == "agent_edit" { definition } else { Value::Null }
    })
}

#[test]
fn exact_expiry_records_one_decision_and_preserves_an_operator_win() {
    use crate::tool_permissions::ApprovalScope;
    let dir = Controller::scratch("approval-expiry-events");
    let c = Controller::open_event_memory_fixture(&dir, 1).unwrap();
    let project = c.board.create_project("Approval events").unwrap();
    let session = c.sessions.create("reviewer", &project.id, "Test").unwrap();
    let proposal = preview("agent_edit");
    let hash = crate::types::revision_of(proposal.to_string().as_bytes());
    for (caller, state) in [("timer", "expired"), ("operator", "approved")] {
        let request = c
            .permissions
            .request_with_proposal(
                "reviewer",
                "agent_edit",
                &hash,
                &ApprovalScope {
                    project: Some(&project.id),
                    session: Some(&session.id),
                    profile: Some("general"),
                    card: None,
                    caller,
                },
                &[],
                &proposal,
            )
            .unwrap();
        if state == "approved" {
            c.permissions.approve(&request.id).unwrap();
        }
        assert_eq!(
            c.permissions.expire_pending(&request.id).unwrap(),
            state == "expired"
        );
        assert!(!c.permissions.expire_pending(&request.id).unwrap());
        let events = c
            .event_log
            .view(&project.id, "general")
            .recent(i64::MAX, 100)
            .unwrap();
        let matching: Vec<_> = events["hits"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|event| event["body"]["id"] == request.id)
            .collect();
        assert_eq!(matching.len(), 2, "{events}");
        assert_eq!(matching[1]["kind"], "approval.request");
        assert_eq!(matching[0]["kind"], "approval.decision");
        assert_eq!(matching[0]["session"], session.id);
        assert_eq!(
            matching[0]["body"],
            json!({"id":request.id,"tool":"agent_edit","state":state})
        );
    }
}

fn api() -> Api {
    let state = Controller::scratch("approval-preview-api");
    let mut api = Api::new(Arc::new(Controller::open_fixture(&state, 1).unwrap()));
    api.require_auth = false;
    api
}

#[test]
fn generic_request_cannot_mint_agent_change_approvals() {
    let api = api();
    for tool in ["agent_edit", "agent_delete"] {
        let body = json!({"tool": tool, "arguments_hash": "forged", "proposal": {}});
        assert_eq!(
            api.handle("POST", "/api/permissions/chat/request", &body.to_string())
                .0,
            400
        );
    }
    assert!(api.controller.permissions.pending(None).unwrap().is_empty());
}

#[test]
fn a_child_transcript_resolves_the_request_in_its_parent_approval_scope() {
    let api = api();
    let c = &api.controller;
    let project = c.board.create_project("Test").unwrap();
    let parent = c
        .sessions
        .create("orchestrator", &project.id, "Parent")
        .unwrap();
    let child = c.sessions.create("reviewer", &project.id, "Child").unwrap();
    let context = crate::run_context::RunContext::chat(
        crate::run_context::RunIdentity::new(
            c.platform,
            &project.id,
            "orchestrator",
            Some(&parent.id),
            "test",
        ),
        Some(&c.permissions),
        false,
        &[],
        &[],
    );
    let child_context = context.child("reviewer", &child.id, &parent.id, &[], &c.permissions);
    let preview = preview("agent_edit");
    let hash = crate::types::revision_of(preview.to_string().as_bytes());
    let request = c
        .permissions
        .request_with_proposal(
            "reviewer",
            "agent_edit",
            &hash,
            &child_context.approval_scope(),
            &[],
            &preview,
        )
        .unwrap();
    assert_eq!(request.session.as_deref(), Some(parent.id.as_str()));
    let mut tracker = crate::approval_transcript::ToolApproval::default();
    let (event, pending) = tracker
        .pending(
            "child",
            &json!({"name":"reviewer","scope":"project"}),
            &request,
            Some((&c.sessions, child.id.as_str())),
        )
        .wire();
    assert_eq!(event, "approval");
    assert_eq!(pending["transcript_session"], child.id);
    assert!(pending.get("approval_session").is_none() && pending.get("proposal").is_none());
    c.permissions.approve(&request.id).unwrap();
    let (event, resolved) = tracker.resolved(Some(&c.permissions)).unwrap().wire();
    assert_eq!(event, "approval_resolved");
    assert_eq!(resolved["state"], "approved");
    assert_eq!(resolved["transcript_session"], child.id);
    assert!(resolved.get("approval_session").is_none() && resolved.get("proposal").is_none());
    let path = format!("/api/sessions/{}/transcript", child.id);
    let (status, entries) = api.handle("GET", &path, "");
    assert_eq!(status, 200, "{entries}");
    let rows: Value = serde_json::from_str(&entries).unwrap();
    let approval: Value = serde_json::from_str(rows[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(approval["state"], "approved");
    assert!(approval.get("approval_session").is_none() && approval.get("review").is_none());
    let owner = c
        .auth
        .setup_owner("owner", "fixture-password")
        .unwrap()
        .unwrap();
    let path = format!("/api/sessions/{}/approvals/{}/review", child.id, request.id);
    assert_eq!(
        api.handle_with_auth("GET", &path, "", Some(&owner.token)).0,
        200
    );

    let socket = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let root = format!("http://{}", socket.server_addr());
    let paths = [
        path,
        format!("/api/sessions/{}/transcript", child.id),
        "/api/cards/unused/transcript".into(),
        "/api/permissions/pending".into(),
    ];
    std::thread::scope(|scope| {
        scope.spawn(move || {
            for _ in 0..4 {
                api.respond(
                    socket
                        .recv_timeout(std::time::Duration::from_secs(60))
                        .unwrap()
                        .unwrap(),
                );
            }
        });
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .build()
            .unwrap();
        for path in paths {
            let response = client
                .get(format!("{root}{path}"))
                .header("Cookie", format!("entropy_session={}", owner.token))
                .send()
                .unwrap();
            assert_eq!(response.headers()["cache-control"], "no-store", "{path}");
            assert!(
                response.headers()["vary"]
                    .to_str()
                    .unwrap()
                    .contains("Cookie"),
                "{path}"
            );
        }
    });
}

#[test]
fn password_checks_have_a_limit() {
    let api = api();
    let held: Vec<_> = std::iter::from_fn(|| api.password_checks.enter()).collect();
    assert_eq!(held.len(), 4);
    let body = json!({"name":"a","password":"fixture-password",
        "link":"1.a","role":"viewer"})
    .to_string();
    for path in ["login", "setup", "redeem", "password"] {
        let (status, text) = api.handle("POST", &format!("/api/auth/{path}"), &body);
        assert_eq!(status, 503, "{path}: {text}");
    }
}

#[test]
fn operator_can_review_exact_agent_change_once_or_deny_without_a_hash() {
    use crate::auth::Role;
    use crate::tool_permissions::{ApprovalScope, Remember};

    let api = api();
    let sign_in = |name, role| {
        api.controller
            .auth
            .set_password(name, role, "fixture-password")
            .unwrap();
        api.controller
            .auth
            .authenticate(name, "fixture-password")
            .unwrap()
            .unwrap()
            .token
    };
    let viewer = sign_in("viewer", Role::Viewer);
    let operator = sign_in("operator", Role::Operator);
    let permissions = &api.controller.permissions;
    let scope = ApprovalScope {
        project: Some("p"),
        session: Some("s"),
        profile: None,
        card: None,
        caller: "chat",
    };
    let proposal = preview("agent_edit");
    let hash = &crate::types::revision_of(proposal.to_string().as_bytes());
    let edit = permissions
        .request_with_proposal("chat", "agent_edit", hash, &scope, &[], &proposal)
        .unwrap();
    let pending = "/api/permissions/pending";
    for token in [None, Some(viewer.as_str()), Some("invalid-token")] {
        assert_eq!(
            api.handle_with_auth("GET", pending, "", token),
            (200, "[]".into())
        );
    }
    let query = format!("{pending}?agent=chat");
    let response = api.handle_with_auth("GET", &query, "", Some(&operator));
    assert_eq!(response.0, 200);
    let rows: Value = serde_json::from_str(&response.1).unwrap();
    assert_eq!(rows[0]["id"], edit.id);
    assert_eq!(rows[0]["proposal"], proposal);
    assert_eq!(rows[0]["arguments_hash"], hash.as_str());
    assert_eq!(rows[0]["remember_options"], json!(["once"]));

    let approve = format!("/api/permissions/approvals/{}/approve", edit.id);
    let valid = json!({"reviewed_hash":hash}).to_string();
    assert_eq!(api.handle("POST", &approve, &valid).0, 401);
    assert_eq!(
        api.handle_with_auth("POST", &approve, &valid, Some(&viewer))
            .0,
        403
    );
    for invalid in [
        json!({}),
        json!({"reviewed_hash":"other"}),
        json!({"reviewed_hash":hash,"remember":"project"}),
    ] {
        assert_eq!(
            api.handle_with_auth("POST", &approve, &invalid.to_string(), Some(&operator))
                .0,
            400
        );
    }
    // A bridge action with a known ID must not bypass signed-in review.
    for approve in [true, false] {
        assert!(permissions
            .resolve_external(&edit.id, approve, Remember::Once, None, Some(hash))
            .is_err());
    }
    let response = api.handle_with_auth("POST", &approve, &valid, Some(&operator));
    assert_eq!(response.0, 200);
    assert!(serde_json::from_str::<Value>(&response.1)
        .unwrap()
        .get("proposal")
        .is_none());
    assert_eq!(
        api.handle_with_auth("POST", &approve, &valid, Some(&operator))
            .0,
        400
    );

    let deletion = preview("agent_delete");
    let delete_hash = &crate::types::revision_of(deletion.to_string().as_bytes());
    let delete = permissions
        .request_with_proposal("chat", "agent_delete", delete_hash, &scope, &[], &deletion)
        .unwrap();
    let deny = format!("/api/permissions/approvals/{}/deny", delete.id);
    assert_eq!(api.handle("POST", &deny, "").0, 401);
    let response = api.handle_with_auth("POST", &deny, "", Some(&operator));
    assert_eq!(response.0, 200);
    assert!(serde_json::from_str::<Value>(&response.1)
        .unwrap()
        .get("proposal")
        .is_none());
    assert!(permissions.pending(None).unwrap().is_empty());
}

#[test]
fn reopening_store_revokes_pending_and_unconsumed_approved_previews() {
    use crate::tool_permissions::{ApprovalDecision, ApprovalScope, PermissionStore, Remember};
    use std::time::Instant;

    let state = Controller::scratch("approval-preview-restart");
    std::fs::create_dir_all(&state).unwrap();
    let path = state.join("permissions.db");
    let store = PermissionStore::open(&path).unwrap();
    let scope = ApprovalScope {
        project: Some("p"),
        session: Some("s"),
        profile: None,
        card: None,
        caller: "chat",
    };
    let edit = preview("agent_edit");
    let edit_hash = &crate::types::revision_of(edit.to_string().as_bytes());
    let pending = store
        .request_with_proposal("chat", "agent_edit", edit_hash, &scope, &[], &edit)
        .unwrap();
    let deletion = preview("agent_delete");
    let delete_hash = &crate::types::revision_of(deletion.to_string().as_bytes());
    let approved = store
        .request_with_proposal("chat", "agent_delete", delete_hash, &scope, &[], &deletion)
        .unwrap();
    store
        .resolve_external(
            &approved.id,
            true,
            Remember::Once,
            Some(crate::auth::Role::Operator),
            Some(delete_hash),
        )
        .unwrap();
    let legacy = store.request("chat", "read", "legacy-hash").unwrap();
    drop(store);

    let store = PermissionStore::open(&path).unwrap();
    assert_eq!(store.pending(None).unwrap(), vec![legacy]);
    for id in [pending.id, approved.id] {
        assert!(matches!(
            store
                .take_decision(&id, Instant::now(), || false, None)
                .unwrap(),
            Some(ApprovalDecision::Denied)
        ));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn approval_preview_keeps_command_visible_when_comment_or_arg_mentions_token() {
    use crate::tool_permissions::{
        display_resources, ApprovalRequest, ApprovalState, PermissionResource, Remember,
    };

    let make_request = |tool: &str, command: &str| {
        let mut resource = PermissionResource::default();
        resource.command = Some(command.into());
        ApprovalRequest {
            id: "req".into(),
            agent: "worker".into(),
            tool: tool.into(),
            arguments_hash: "hash".into(),
            proposal: None,
            state: ApprovalState::Pending,
            created_at: chrono::Utc::now(),
            project: Some("p".into()),
            session: Some("s".into()),
            resources: vec![resource],
            remember_options: vec![Remember::Once],
        }
    };

    for command in ["rm -rf /tmp/x # token", "cargo test token_budget"] {
        let shown = display_resources(
            &make_request("managed_shell", command),
            &json!({"command": command}),
        );
        assert_eq!(shown[0].command.as_deref(), Some(command));
    }

    for (command, expected) in [
        (
            "API_KEY=supersecret123 curl https://example.com",
            "API_KEY=[REDACTED] curl https://example.com",
        ),
        (
            "MY_SECRET=supersecret123 curl https://example.com",
            "MY_SECRET=[REDACTED] curl https://example.com",
        ),
        (
            "export AUTH_TOKEN=\"foo bar\" && echo ok",
            "export AUTH_TOKEN=\"[REDACTED]\" && echo ok",
        ),
        (
            "MY_TOKEN='a'\\''b' curl https://example.com",
            "MY_TOKEN=[REDACTED] curl https://example.com",
        ),
        (
            "MY_TOKEN=$(cat ~/.secret) curl https://example.com",
            "MY_TOKEN=[REDACTED] curl https://example.com",
        ),
        (
            "MY_TOKEN=foo\\ bar curl https://example.com",
            "MY_TOKEN=[REDACTED] curl https://example.com",
        ),
        (
            "tool --token=secret123 --password secret456 --verbose",
            "tool --token=[REDACTED] --password [REDACTED] --verbose",
        ),
        (
            "tool --auth-token \"two words\" --db-password='p w' --token-budget 10",
            "tool --auth-token \"[REDACTED]\" --db-password='[REDACTED]' --token-budget 10",
        ),
        (
            "echo API_KEY= && echo MY_TOKEN=\"\"",
            "echo API_KEY= && echo MY_TOKEN=\"\"",
        ),
        (
            "curl \"https://example.com/?api_key=abc\" && rm -rf /",
            "curl \"https://example.com/?api_key=[REDACTED]\" && rm -rf /",
        ),
        (
            "curl \"https://example.com/?api_key=abc\" -o \"out.txt\" && rm -rf /",
            "curl \"https://example.com/?api_key=[REDACTED]\" -o \"out.txt\" && rm -rf /",
        ),
        (
            "bash -c 'echo API_KEY=foo' && rm -rf / && echo 'ok'",
            "bash -c 'echo API_KEY=[REDACTED]' && rm -rf / && echo 'ok'",
        ),
        (
            "docker run -e \"API_KEY=abc\" img",
            "docker run -e \"API_KEY=[REDACTED]\" img",
        ),
        (
            "echo \"--password foo\" && rm -rf /",
            "echo \"--password [REDACTED]\" && rm -rf /",
        ),
        (
            "echo \"cmd --password foo\" && rm -rf /",
            "echo \"cmd --password [REDACTED]\" && rm -rf /",
        ),
        (
            "bash -c \"API_KEY=\\\"foo bar\\\" && rm -rf /\"",
            "bash -c \"API_KEY=[REDACTED] && rm -rf /\"",
        ),
        (
            "bash -c \"API_KEY='foo bar' && rm -rf /\"",
            "bash -c \"API_KEY='[REDACTED]' && rm -rf /\"",
        ),
        (
            "MY_TOKEN+=supersecret curl https://example.com",
            "MY_TOKEN+=[REDACTED] curl https://example.com",
        ),
        (
            "MY_TOKEN=$'a\\'b' curl https://example.com",
            "MY_TOKEN=$'[REDACTED]' curl https://example.com",
        ),
        (
            "API_KEY=\"unclosed && rm -rf /",
            "API_KEY=[REDACTED] (unclosed quote)",
        ),
        (
            "API_KEY=\"unclosed\nrm -rf /",
            "API_KEY=[REDACTED] (unclosed quote)\nrm -rf /",
        ),
    ] {
        let shown = display_resources(
            &make_request("managed_shell", command),
            &json!({"command": command}),
        );
        assert_eq!(shown[0].command.as_deref(), Some(expected), "{command}");
    }

    for tool in ["managed_shell", "resource_run"] {
        let shown = display_resources(
            &make_request(tool, "echo \"$INPUT\""),
            &json!({"command": "echo \"$INPUT\"", "secret_env": {"INPUT": "ephemeral"}}),
        );
        assert_eq!(
            shown[0].command.as_deref(),
            Some("[REDACTED command]"),
            "{tool}"
        );
    }

    let with_explicit = crate::terminal::redact(
        "export FOO=explicitval; API_KEY=othersecret echo hi",
        &[("FOO", "explicitval")],
    );
    assert_eq!(
        with_explicit,
        "export FOO=[REDACTED]; API_KEY=[REDACTED] echo hi"
    );
    assert_eq!(crate::terminal::redact(&with_explicit, &[]), with_explicit);
}
