use harness::chat_model::ChatEvent;
use harness::controller::Controller;
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
use harness::server::Api;
use harness::tool_permissions::{PermissionSet, Remember, ToolPermission, ToolRule};
use serde_json::{json, Value};
use std::sync::{mpsc, Arc};
use std::time::Duration;
use tiny_http::{Header, Response, Server};

const FIXTURE_TIMEOUT: Duration = Duration::from_secs(60);

fn model(replies: impl IntoIterator<Item = Value>) -> (String, mpsc::Receiver<Value>) {
    let server = Server::http("127.0.0.1:0").unwrap();
    let url = format!("http://{}", server.server_addr());
    let (sender, receiver) = mpsc::channel();
    let replies: Vec<_> = replies.into_iter().collect();
    std::thread::spawn(move || {
        for reply in replies {
            let mut request = server
                .recv_timeout(FIXTURE_TIMEOUT)
                .unwrap()
                .expect("model request");
            sender
                .send(serde_json::from_reader(request.as_reader()).unwrap())
                .unwrap();
            request
                .respond(
                    Response::from_string(reply.to_string()).with_header(
                        Header::from_bytes("Content-Type", "application/json").unwrap(),
                    ),
                )
                .unwrap();
        }
    });
    (url, receiver)
}

fn fixture(url: &str) -> (Controller, String, String) {
    let controller =
        Controller::open_fixture(&Controller::scratch("chat-agent-create"), 1).unwrap();
    let project = controller.board.create_project("Main").unwrap().id;
    let session = controller
        .sessions
        .create("orchestrator", &project, "Native Chat")
        .unwrap()
        .id;
    controller
        .providers
        .create_with_protocol(
            "mock",
            ProviderKind::Local,
            "model",
            Some(url),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    (controller, project, session)
}

fn invocation(id: &str, args: &Value) -> Value {
    json!({
        "id":id, "type":"function",
        "function":{"name":"agent_create","arguments":args.to_string()}
    })
}

fn calls(invocations: Vec<Value>) -> Value {
    json!({"choices":[{"message":{"tool_calls":invocations}}]})
}

fn answer() -> Value {
    json!({"choices":[{"message":{"content":"Done"}}]})
}

fn policy_edit_call(args: &Value) -> Value {
    calls(vec![json!({
        "id":"edit", "type":"function",
        "function":{"name":"agent_edit","arguments":args.to_string()}
    })])
}

#[test]
fn native_chat_can_edit_and_delete_only_after_signed_in_exact_approval() {
    use harness::agents::{AgentDefinition, AgentScope};

    let proposed = json!({"scope":"project","name":"reviewer","system_prompt":"New prompt"});
    let deletion = json!({"scope":"project","name":"reviewer"});
    let call = |tool: &str, args: &Value| {
        calls(vec![json!({
            "id":"reused", "type":"function",
            "function":{"name":tool,"arguments":args.to_string()}
        })])
    };
    let (url, requests) = model([
        call("agent_edit", &proposed),
        answer(),
        call("agent_delete", &deletion),
        answer(),
    ]);
    let (controller, project, session) = fixture(&url);
    let original = AgentDefinition {
        name: "reviewer".into(),
        scope: AgentScope::Project(project.clone()),
        system_prompt: "Old prompt".into(),
        soul_md: "Unchanged".into(),
        model: "model".into(),
        planner_model: None,
        editor_model: None,
        tool_allow: vec!["read".into()],
    };
    controller.create_named_agent(&original).unwrap();
    let owner = controller
        .auth
        .setup_owner("owner", "fixture-password")
        .unwrap()
        .unwrap();
    let controller = Arc::new(controller);
    let api = Api::new(controller.clone());

    for (tool, prompt) in [("agent_edit", "Old prompt"), ("agent_delete", "New prompt")] {
        let mut seen = false;
        let result = controller
            .chat_streaming(
                &project,
                Some(&session),
                "Manage the reviewer",
                None,
                None,
                &mut |event| {
                    if let ChatEvent::AwaitingApproval {
                        name,
                        request_id,
                        arguments,
                        remember_options,
                        ..
                    } = event
                    {
                        assert_eq!(name, tool);
                        assert_eq!(arguments, json!({"name":"reviewer","scope":"project"}));
                        assert_eq!(remember_options, [Remember::Once]);
                        let current = controller
                            .agents
                            .resolve("reviewer", &project)
                            .unwrap()
                            .unwrap();
                        assert_eq!(current.system_prompt, prompt);
                        assert_eq!(current.tool_allow, ["read"]);
                        let path = format!("/api/permissions/approvals/{request_id}/approve");
                        assert_eq!(api.handle_with_auth("POST", &path, "{}", None).0, 401);
                        let (_, anonymous) = api.handle("GET", "/api/permissions/pending", "");
                        assert!(!anonymous.contains(&request_id));
                        let (status, pending) = api.handle_with_auth(
                            "GET",
                            "/api/permissions/pending",
                            "",
                            Some(&owner.token),
                        );
                        assert_eq!(status, 200, "{pending}");
                        let pending: Vec<Value> = serde_json::from_str(&pending).unwrap();
                        let row = pending.iter().find(|r| r["id"] == request_id).unwrap();
                        assert_eq!(row["proposal"]["before"]["system_prompt"], prompt);
                        assert_eq!(row["proposal"]["project_id"], project);
                        if tool == "agent_edit" {
                            assert_eq!(row["proposal"]["after"]["system_prompt"], "New prompt");
                        } else {
                            assert!(row["proposal"]["after"].is_null());
                        }
                        assert_eq!(
                            api.handle_with_auth("POST", &path, "{}", Some(&owner.token))
                                .0,
                            400
                        );
                        let approval = json!({"reviewed_hash":row["arguments_hash"]}).to_string();
                        let (status, body) =
                            api.handle_with_auth("POST", &path, &approval, Some(&owner.token));
                        assert_eq!(status, 200, "{body}");
                        seen = true;
                    }
                },
            )
            .unwrap();
        assert!(result.error.is_none(), "{result:?}");
        let request = requests.recv().unwrap();
        assert!(
            request["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["function"]["name"] == tool),
            "model was not offered {tool}"
        );
        assert!(seen, "no exact approval requested for {tool}");
        requests.recv().unwrap();
    }
    let path = format!("/api/sessions/{session}/transcript");
    let read = |token| {
        let (status, body) = api.handle_with_auth("GET", &path, "", token);
        assert_eq!(status, 200, "{body}");
        let rows: Vec<Value> = serde_json::from_str(&body).unwrap();
        rows.iter()
            .filter(|entry| entry["role"] == "tool_approval")
            .map(|entry| serde_json::from_str::<Value>(entry["text"].as_str().unwrap()).unwrap())
            .collect::<Vec<_>>()
    };
    let unsigned = read(None);
    assert_eq!(unsigned.len(), 2);
    assert!(unsigned
        .iter()
        .all(|row| row["state"] == "approved" && row.get("review").is_none()));
    let signed = read(Some(&owner.token));
    assert_eq!(
        signed, unsigned,
        "never put a proposal into transcript text"
    );
    let id = signed[0]["request_id"].as_str().unwrap();
    let path = format!("/api/sessions/{session}/approvals/{id}/review");
    assert_eq!(api.handle("GET", &path, "").0, 401);
    let (status, body) = api.handle_with_auth("GET", &path, "", Some(&owner.token));
    assert_eq!(status, 200, "{body}");
    let preview: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(preview["proposal"]["before"]["system_prompt"], "Old prompt");
    let other = controller
        .sessions
        .create("orchestrator", &project, "Other")
        .unwrap();
    let unrelated = format!("/api/sessions/{}/approvals/{id}/review", other.id);
    assert_eq!(
        api.handle_with_auth("GET", &unrelated, "", Some(&owner.token))
            .0,
        404
    );
    assert!(controller
        .agents
        .resolve("reviewer", &project)
        .unwrap()
        .is_none());
}

/// Chat shows agent_edit and agent_delete by default, outside the native
/// recorded turn as well: an "@"-prefixed message is not a native turn, but
/// the orchestrator still runs under the default allow-all policy.
/// agent_create stays native-only.
#[test]
fn default_chat_shows_agent_changes_on_non_native_turns() {
    let (url, requests) = model([answer()]);
    let (controller, project, session) = fixture(&url);
    let controller = Arc::new(controller);
    let reply = controller
        .chat_streaming(
            &project,
            Some(&session),
            "@ghost list the agents",
            None,
            None,
            &mut |_| {},
        )
        .unwrap();
    assert!(reply.error.is_none(), "{reply:?}");
    let request = requests.recv().unwrap();
    let tools: Vec<String> = request["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["function"]["name"].as_str().map(str::to_string))
        .collect();
    for tool in ["agent_edit", "agent_delete"] {
        assert!(tools.iter().any(|name| name == tool), "not offered: {tool}");
    }
    assert!(
        !tools.iter().any(|name| name == "agent_create"),
        "agent_create must stay a native recorded-turn tool"
    );
}

/// A saved policy still controls the default: an explicit Deny hides the
/// tool from chat while the rest of the default allow-all stays visible.
#[test]
fn saved_policy_can_deny_agent_changes_in_chat() {
    let (url, requests) = model([answer()]);
    let (controller, project, session) = fixture(&url);
    let controller = Arc::new(controller);
    controller
        .permissions
        .set(
            "orchestrator",
            &PermissionSet {
                default: ToolPermission::Allow,
                rules: vec![ToolRule::legacy("agent_edit", ToolPermission::Deny)],
                order: None,
            },
        )
        .unwrap();
    let reply = controller
        .chat_streaming(&project, Some(&session), "Hello", None, None, &mut |_| {})
        .unwrap();
    assert!(reply.error.is_none(), "{reply:?}");
    let request = requests.recv().unwrap();
    let tools: Vec<String> = request["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["function"]["name"].as_str().map(str::to_string))
        .collect();
    assert!(
        !tools.iter().any(|name| name == "agent_edit"),
        "a denied tool must stay hidden"
    );
    assert!(
        tools.iter().any(|name| name == "agent_delete"),
        "agent_delete must stay visible under the allow-all default"
    );
}

/// A non-native chat turn can still propose an agent edit: the exact
/// approval is requested and the change commits only after it.
#[test]
fn non_native_chat_agent_edit_needs_exact_approval() {
    use harness::agents::{AgentDefinition, AgentScope};

    let proposed = json!({"scope":"project","name":"reviewer","system_prompt":"New prompt"});
    let (url, requests) = model([
        calls(vec![json!({
            "id":"edit", "type":"function",
            "function":{"name":"agent_edit","arguments":proposed.to_string()}
        })]),
        answer(),
    ]);
    let (controller, project, session) = fixture(&url);
    let original = AgentDefinition {
        name: "reviewer".into(),
        scope: AgentScope::Project(project.clone()),
        system_prompt: "Old prompt".into(),
        soul_md: "Unchanged".into(),
        model: "model".into(),
        planner_model: None,
        editor_model: None,
        tool_allow: vec!["read".into()],
    };
    controller.create_named_agent(&original).unwrap();
    let controller = Arc::new(controller);
    let mut seen = false;
    let result = controller
        .chat_streaming(
            &project,
            Some(&session),
            "@ghost edit the reviewer",
            None,
            None,
            &mut |event| {
                if let ChatEvent::AwaitingApproval {
                    name, request_id, ..
                } = event
                {
                    assert_eq!(name, "agent_edit");
                    controller.permissions.approve(&request_id).unwrap();
                    seen = true;
                }
            },
        )
        .unwrap();
    assert!(result.error.is_none(), "{result:?}");
    assert!(seen, "the exact approval was never requested");
    let first = requests.recv().unwrap();
    let tools: Vec<String> = first["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["function"]["name"].as_str().map(str::to_string))
        .collect();
    assert!(tools.iter().any(|name| name == "agent_edit"));
    let current = controller
        .agents
        .resolve("reviewer", &project)
        .unwrap()
        .unwrap();
    assert_eq!(current.system_prompt, "New prompt");
    assert_eq!(current.tool_allow, ["read"]);
    requests.recv().unwrap();
}

#[test]
fn agent_name_policy_needs_exact_admin_approval_and_rejects_stale_writes() {
    use harness::agents::{AgentDefinition, AgentScope};
    use harness::auth::Role;

    let replacement = json!({
        "default":"deny","order":"last_match",
        "rules":[{"tool":"read","path":"policy-test-marker/**","permission":"ask"}]
    });
    let mut newer = replacement.clone();
    newer["rules"][0]["permission"] = json!("allow");
    let call = |policy: &Value| {
        policy_edit_call(&json!({"scope":"project","name":"reviewer","permissions":policy}))
    };
    let (url, requests) = model([
        call(&replacement),
        answer(),
        call(&newer),
        answer(),
        call(&newer),
        answer(),
    ]);
    let (controller, project, session) = fixture(&url);
    let original = AgentDefinition {
        name: "reviewer".into(),
        scope: AgentScope::Project(project.clone()),
        system_prompt: "Unchanged prompt".into(),
        soul_md: "Unchanged voice".into(),
        model: String::new(),
        planner_model: None,
        editor_model: None,
        tool_allow: vec!["read".into()],
    };
    controller.create_named_agent(&original).unwrap();
    let sign_in = |name, role| {
        controller
            .auth
            .set_password(name, role, "fixture-password")
            .unwrap();
        controller
            .auth
            .authenticate(name, "fixture-password")
            .unwrap()
            .unwrap()
            .token
    };
    let operator = sign_in("operator", Role::Operator);
    let admin = sign_in("admin", Role::Admin);
    let controller = Arc::new(controller);
    let api = Api::new(controller.clone());
    let policy_path = "/api/permissions/reviewer";
    let manual = json!({"default":"ask","order":"last_match","rules":[]});
    let default = json!({"default":"deny","order":"last_match","rules":[]});
    for (case, before, after, saved) in [
        ("write", &default, &replacement, &replacement),
        ("manual edit", &replacement, &newer, &manual),
        ("recreated definition", &manual, &newer, &manual),
    ] {
        let mut seen = false;
        let response = controller.chat_streaming(
            &project, Some(&session), "Propose new tool access", None, None,
            &mut |event| {
                if let ChatEvent::AwaitingApproval { request_id, arguments, remember_options, .. } = event {
                    assert_eq!(arguments, json!({"name":"reviewer","scope":"project"}));
                    assert_eq!(remember_options, [Remember::Once]);
                    let path = format!("/api/permissions/approvals/{request_id}/approve");
                    let pending = api.handle_with_auth("GET", "/api/permissions/pending", "", Some(&admin));
                    assert_eq!(pending.0, 200);
                    let rows: Vec<Value> = serde_json::from_str(&pending.1).unwrap();
                    let row = rows.iter().find(|r| r["id"] == request_id).unwrap();
                    assert_eq!(row["proposal"], json!({
                        "kind":"agent_edit","scope":"project","project_id":project,"name":"reviewer",
                        "before_revision":row["proposal"]["before_revision"],"policy_scope":"agent_name",
                        "before":{"saved":case!="write","policy":before},
                        "after":{"saved":true,"policy":after}
                    }));
                    assert_eq!(row["proposal"]["before_revision"].as_str().unwrap().len(), 64);
                    assert_eq!(controller.permissions.saved("reviewer").unwrap(), case != "write");
                    assert_eq!(&json!(controller.permissions.get("reviewer").unwrap()), before);
                    let reviewed = json!({"reviewed_hash":row["arguments_hash"]});
                    let post = |token, body: &Value| api.handle_with_auth("POST", &path, &body.to_string(), token);
                    assert_eq!(post(None, &reviewed).0, 401);
                    assert_eq!(post(Some(&operator), &reviewed).0, 403);
                    assert!(controller.permissions.approve(&request_id).is_err());
                    for invalid in [
                        json!({}),
                        json!({"reviewed_hash":"wrong"}),
                        json!({"reviewed_hash":row["arguments_hash"],"remember":"session"}),
                        json!({"reviewed_hash":row["arguments_hash"],"remember":"project"}),
                    ] {
                        assert_eq!(post(Some(&admin), &invalid).0, 400);
                    }
                    match case {
                        "manual edit" => {
                            let manual_edit = api.handle_with_auth("PUT", policy_path, &manual.to_string(), Some(&admin));
                            assert_eq!(manual_edit.0, 200, "{manual_edit:?}");
                        }
                        "recreated definition" => {
                            let deleted = api.handle_with_auth("DELETE", &format!("/api/agents/reviewer?scope={project}"), "", Some(&admin));
                            assert_eq!(deleted.0, 200, "{deleted:?}");
                            let restored = api.handle_with_auth("POST", &format!("/api/projects/{project}/agents"), &json!(original).to_string(), Some(&admin));
                            assert_eq!(restored.0, 201, "{restored:?}");
                        }
                        _ => {}
                    }
                    let approved = post(Some(&admin), &reviewed);
                    assert_eq!(approved.0, 200, "{approved:?}");
                    assert!(!approved.1.contains("policy-test-marker"));
                    assert_eq!(post(Some(&admin), &reviewed).0, 400);
                    seen = true;
                }
            }
        ).unwrap();
        assert!(response.error.is_none(), "{:?}", response.error);
        assert!(seen, "the agent should request exact approval");
        requests.recv().unwrap();
        let followup = requests.recv().unwrap();
        assert!(!followup.to_string().contains("policy-test-marker"));
        if case != "write" {
            assert!(tool_results(&followup)[0].contains("Request a new approval."));
        }
        let readback = api.handle_with_auth("GET", policy_path, "", Some(&admin));
        assert_eq!(readback.0, 200);
        assert_eq!(&serde_json::from_str::<Value>(&readback.1).unwrap(), saved);
        assert_eq!(
            controller.agents.resolve("reviewer", &project).unwrap(),
            Some(original.clone())
        );
    }
    assert!(controller
        .sessions
        .transcript(&session)
        .unwrap()
        .iter()
        .all(|entry| !entry.text.contains("policy-test-marker")));
}

#[test]
fn invalid_or_sensitive_agent_policy_edits_never_ask_for_approval() {
    use harness::agents::{AgentDefinition, AgentScope};
    use harness::messaging::gateway::{save_credential, Platform};

    let args = |policy| json!({"name":"reviewer","scope":"project","permissions":policy});
    let valid = json!({"default":"deny","rules":[]});
    let mut combined = args(valid.clone());
    combined["editor_model"] = Value::Null;
    let mut unknown = args(valid);
    unknown["tool_allow"] = json!(["read"]);
    let probes = [
        combined,
        unknown,
        args(Value::Null),
        args(json!({"default":"deny","rules":[],"unexpected":true})),
        args(json!({"default":"deny","rules":[],"order":null})),
        args(json!({"default":"deny","rules":[{"tool":"read","permission":"allow","path":null}]})),
        args(
            json!({"default":"deny","rules":[{"tool":"read","permission":"allow","unexpected":true}]}),
        ),
        args(
            json!({"default":"deny","order":"legacy","rules":[{"tool":"read","permission":"allow"}]}),
        ),
    ];
    let marker = "glpat-FakeOnlyForPolicyTest";
    let stored = "nonpatterned-fixture-password";
    let api_key = "fixture-provider-value";
    let sensitive = args(json!({"default":"deny","rules":[
        {"tool":"bash","command":marker,"permission":"deny","literal":true}
    ]}));
    let known = args(json!({"default":"deny","rules":[
        {"tool":"bash","command":stored,"permission":"deny","literal":true}
    ]}));
    let provider_value = args(json!({"default":"deny","rules":[
        {"tool":"bash","command":api_key,"permission":"deny","literal":true}
    ]}));
    let truncated = calls(vec![json!({
        "id":"edit", "type":"function",
        "function":{"name":"agent_edit","arguments":format!("{{\"permissions\":\"{marker}")}
    })]);
    let (url, requests) = model(
        probes
            .iter()
            .chain([&sensitive, &known, &provider_value])
            .flat_map(|probe| [policy_edit_call(probe), answer()])
            .chain([truncated, answer()]),
    );
    let (controller, project, session) = fixture(&url);
    save_credential(&controller.dir, Platform::Email, "smtp_password", stored).unwrap();
    let mut provider = controller.providers.list().unwrap().pop().unwrap();
    provider.auth = AuthSource::Inline {
        secret: controller.secrets.encrypt(api_key).unwrap(),
    };
    controller.providers.upsert(&provider).unwrap();
    controller
        .create_named_agent(&AgentDefinition {
            name: "reviewer".into(),
            scope: AgentScope::Project(project.clone()),
            system_prompt: "Original prompt.".into(),
            soul_md: String::new(),
            model: String::new(),
            planner_model: None,
            editor_model: None,
            tool_allow: vec![],
        })
        .unwrap();
    for expected in std::iter::repeat_n("Invalid agent policy edit", probes.len()).chain([
        "recognized as a secret",
        "recognized as a secret",
        "recognized as a secret",
        "Invalid agent edit fields.",
    ]) {
        let reply = controller
            .chat_streaming(
                &project,
                Some(&session),
                "Propose new tool access",
                None,
                None,
                &mut |event| {
                    assert!(!matches!(event, ChatEvent::AwaitingApproval { .. }));
                },
            )
            .unwrap();
        assert!(reply.error.is_none(), "{:?}", reply.error);
        requests.recv().unwrap();
        let followup = requests.recv().unwrap();
        assert!(tool_results(&followup)[0].contains(expected));
        assert!(!followup.to_string().contains(marker));
        assert!(!followup.to_string().contains(stored));
        assert!(!followup.to_string().contains(api_key));
        assert!(!controller.permissions.saved("reviewer").unwrap());
    }
}

#[test]
fn a_project_agent_needs_an_explicit_grant_and_cannot_change_global_agents() {
    use harness::agents::{AgentDefinition, AgentScope};

    let call = |scope: &str| {
        calls(vec![json!({
            "id":"same-model-id",
            "type":"function",
            "function":{"name":"agent_edit","arguments":json!({
                "scope":scope,"name":"reviewer","system_prompt":"Review the next change."
            }).to_string()}
        })])
    };
    let (url, requests) = model([
        call("project"),
        answer(),
        call("project"),
        answer(),
        call("global"),
        answer(),
        call("project"),
        answer(),
    ]);
    let (controller, project, _) = fixture(&url);
    for name in ["proposer", "reviewer"] {
        controller
            .create_named_agent(&AgentDefinition {
                name: name.into(),
                scope: AgentScope::Project(project.clone()),
                system_prompt: "Original prompt.".into(),
                soul_md: String::new(),
                model: String::new(),
                planner_model: None,
                editor_model: None,
                tool_allow: Vec::new(),
            })
            .unwrap();
    }
    let owner = controller
        .auth
        .setup_owner("owner", "fixture-password")
        .unwrap()
        .unwrap();
    let controller = Arc::new(controller);
    let api = Api::new(controller.clone());
    let create = |path: &str, value: Value| {
        let (status, body) =
            api.handle_with_auth("POST", path, &value.to_string(), Some(&owner.token));
        assert_eq!(status, 201, "{body}");
        serde_json::from_str::<Value>(&body).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let profile = create(
        &format!("/api/projects/{project}/profiles"),
        json!({
            "name":"Proposer","agent":"proposer","permissions":{"default":"allow","rules":[]}
        }),
    );
    let session = create(
        "/api/sessions",
        json!({"project":project,"profile_id":profile,"goal":"Review"}),
    );

    for (grant, should_ask, report) in [
        ("none", false, "denied"),
        ("unscoped", false, "denied"),
        (
            "scoped",
            false,
            "only propose changes to agents in its project",
        ),
        ("scoped", true, "\"operation\":\"agent_edit\""),
    ] {
        let rules = match grant {
            "scoped" => vec![
                json!({"tool":"agent_edit","project":project,"agent":"reviewer","permission":"allow"}),
            ],
            "unscoped" => vec![json!({"pattern":"agent_edit","permission":"allow"})],
            _ => Vec::new(),
        };
        let policy = serde_json::from_value::<PermissionSet>(json!({
            "default":"allow","order":"last_match","rules":rules,
        }))
        .unwrap();
        controller.permissions.set("proposer", &policy).unwrap();
        let mut asked = false;
        let response = controller
            .chat_streaming(
                &project,
                Some(&session),
                "Review the agent",
                None,
                None,
                &mut |event| {
                    if let ChatEvent::AwaitingApproval {
                        request_id,
                        remember_options,
                        ..
                    } = event
                    {
                        assert!(should_ask);
                        assert_eq!(remember_options, [Remember::Once]);
                        let (_, response) = api.handle_with_auth(
                            "GET",
                            "/api/permissions/pending",
                            "",
                            Some(&owner.token),
                        );
                        let rows: Vec<Value> = serde_json::from_str(&response).unwrap();
                        let row = rows.iter().find(|r| r["id"] == request_id).unwrap();
                        assert_eq!(row["agent"], "proposer");
                        let path = format!("/api/permissions/approvals/{request_id}/approve");
                        let payload = json!({"reviewed_hash":row["arguments_hash"]}).to_string();
                        let (status, body) =
                            api.handle_with_auth("POST", &path, &payload, Some(&owner.token));
                        assert_eq!(status, 200, "{body}");
                        asked = true;
                    }
                },
            )
            .unwrap();
        assert!(response.error.is_none(), "{response:?}");
        let advertised = requests.recv().unwrap();
        assert_eq!(
            advertised["tools"].as_array().is_some_and(|tools| tools
                .iter()
                .any(|item| item["function"]["name"] == "agent_edit")),
            grant == "scoped"
        );
        let followup = requests.recv().unwrap();
        assert!(
            tool_results(&followup).last().unwrap().contains(report),
            "{followup}"
        );
        assert_eq!(asked, should_ask);
    }
    assert_eq!(
        controller
            .agents
            .resolve("reviewer", &project)
            .unwrap()
            .unwrap()
            .system_prompt,
        "Review the next change."
    );
}

#[test]
fn approved_default_model_edit_is_used_by_the_next_specialist_chat() {
    use harness::agents::{AgentDefinition, AgentScope};

    let server = Server::http("127.0.0.1:0").unwrap();
    let (controller, project, general) = fixture(&format!("http://{}", server.server_addr()));
    let provider = controller.providers.list().unwrap().pop().unwrap();
    let mut configured = provider.clone();
    configured.models = vec!["model".into(), "new-model".into()];
    controller.providers.upsert(&configured).unwrap();
    let (send, requests) = mpsc::channel();
    let args = json!({"scope":"project","name":"reviewer","model":"MOCK/new-model"});
    std::thread::spawn(move || {
        let reply = calls(vec![
            json!({"id":"edit","type":"function","function":{"name":"agent_edit","arguments":args.to_string()}}),
        ]);
        for reply in [reply, answer(), answer()] {
            let mut request = server.recv_timeout(FIXTURE_TIMEOUT).unwrap().unwrap();
            send.send(serde_json::from_reader::<_, Value>(request.as_reader()).unwrap())
                .unwrap();
            request
                .respond(
                    Response::from_string(reply.to_string()).with_header(
                        Header::from_bytes("Content-Type", "application/json").unwrap(),
                    ),
                )
                .unwrap();
        }
    });
    controller
        .create_named_agent(&AgentDefinition {
            name: "reviewer".into(),
            scope: AgentScope::Project(project.clone()),
            system_prompt: "Review tests.".into(),
            soul_md: String::new(),
            model: String::new(),
            planner_model: None,
            editor_model: None,
            tool_allow: vec![],
        })
        .unwrap();
    let owner = controller
        .auth
        .setup_owner("owner", "fixture-password")
        .unwrap()
        .unwrap();
    let controller = Arc::new(controller);
    let api = Api::new(controller.clone());
    let post = |path: &str, payload: Value| {
        api.handle_with_auth("POST", path, &payload.to_string(), Some(&owner.token))
    };
    let edited = controller
        .chat_streaming(
            &project,
            Some(&general),
            "Choose new-model for reviewer.",
            None,
            None,
            &mut |event| {
                if let ChatEvent::AwaitingApproval { request_id, .. } = event {
                    let (_, body) = api.handle_with_auth(
                        "GET",
                        "/api/permissions/pending",
                        "",
                        Some(&owner.token),
                    );
                    let rows: Vec<Value> = serde_json::from_str(&body).unwrap();
                    let row = rows.iter().find(|row| row["id"] == request_id).unwrap();
                    let (status, body) = post(
                        &format!("/api/permissions/approvals/{request_id}/approve"),
                        json!({"reviewed_hash":row["arguments_hash"]}),
                    );
                    assert_eq!(status, 200, "{body}");
                }
            },
        )
        .unwrap();
    assert!(edited.error.is_none(), "{edited:?}");
    requests.recv().unwrap();
    let completion = requests.recv().unwrap();
    assert!(
        tool_results(&completion)[0].contains("\"operation\":\"agent_edit\""),
        "{completion}"
    );

    let new_id = |(status, body): (u16, String)| {
        assert_eq!(status, 201, "{body}");
        serde_json::from_str::<Value>(&body).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let profile = new_id(post(
        &format!("/api/projects/{project}/profiles"),
        json!({"name":"Reviewer","agent":"reviewer"}),
    ));
    let session = new_id(post(
        "/api/sessions",
        json!({"project":project,"profile_id":profile,"goal":"Review"}),
    ));
    let answered = controller
        .chat_streaming(
            &project,
            Some(&session),
            "Review these changes.",
            None,
            None,
            &mut |_| {},
        )
        .unwrap();
    assert!(answered.error.is_none(), "{answered:?}");
    let actual = requests.recv().unwrap();
    assert_eq!(actual["model"], "new-model");
}

fn create_visible(request: &Value) -> bool {
    request["tools"].as_array().is_some_and(|tools| {
        tools
            .iter()
            .any(|tool| tool["function"]["name"] == "agent_create")
    })
}

/// The results of the turn in progress. Earlier turns come before it.
fn tool_results(request: &Value) -> Vec<&str> {
    let messages = request["messages"].as_array().unwrap();
    let start = messages
        .iter()
        .rposition(|message| message["role"] == "user")
        .unwrap_or(0);
    messages[start..]
        .iter()
        .filter(|message| message["role"] == "tool")
        .map(|message| message["content"].as_str().unwrap())
        .collect()
}

#[test]
fn native_recorded_chat_requires_once_approval_for_both_scopes() {
    use harness::agents::AgentScope;
    let global = json!({"scope":"global","name":"global-review","system_prompt":"  Review tests.\n","soul_md":"A reviewer."});
    let project_only =
        json!({"scope":"project","name":"project-review","system_prompt":"Review changes."});
    let (url, requests) = model([
        calls(vec![invocation("provider-id", &global)]),
        answer(),
        calls(vec![invocation("provider-id", &project_only)]),
        answer(),
    ]);
    let (controller, project, session) = fixture(&url);
    let other_project = controller.board.create_project("Other").unwrap().id;
    let mut approval_ids = Vec::new();
    for (args, scope) in [
        (&global, AgentScope::Global),
        (&project_only, AgentScope::Project(project.clone())),
    ] {
        let name = args["name"].as_str().unwrap();
        let mut seen = false;
        let response = controller
            .chat_streaming(
                &project,
                Some(&session),
                "Create the reviewer",
                None,
                None,
                &mut |event| {
                    if let ChatEvent::AwaitingApproval {
                        name: tool,
                        request_id,
                        arguments,
                        remember_options,
                        ..
                    } = event
                    {
                        assert_eq!(tool, "agent_create");
                        assert_eq!(arguments, *args);
                        assert_eq!(remember_options, [Remember::Once]);
                        assert!(controller.agents.get(name).unwrap().is_none());
                        assert!(controller
                            .permissions
                            .approve_with(&request_id, Remember::Session)
                            .is_err());
                        assert!(controller
                            .permissions
                            .approve_with(&request_id, Remember::Project)
                            .is_err());
                        controller.permissions.approve(&request_id).unwrap();
                        approval_ids.push(request_id);
                        seen = true;
                    }
                },
            )
            .unwrap();
        assert!(create_visible(&requests.recv().unwrap()));
        assert_eq!(response.text, "Done", "{:?}", response.error);
        assert!(seen);
        let saved = controller.agents.resolve(name, &project).unwrap().unwrap();
        assert_eq!(saved.scope, scope);
        assert_eq!(saved.system_prompt, args["system_prompt"]);
        assert_eq!(saved.soul_md, args["soul_md"].as_str().unwrap_or_default());
        assert!(saved.model.is_empty());
        assert!(saved.tool_allow.is_empty());
        assert!(saved.planner_model.is_none() && saved.editor_model.is_none());
        assert!(!controller.permissions.saved(name).unwrap());
        assert_eq!(
            controller
                .agents
                .resolve(name, &other_project)
                .unwrap()
                .is_some(),
            scope == AgentScope::Global
        );
        requests.recv().unwrap();
    }
    assert_ne!(approval_ids[0], approval_ids[1]);
}

#[test]
fn reused_model_id_cannot_reuse_approval_or_replace_an_agent() {
    let first = json!({"scope":"global","name":"reviewer","system_prompt":"First version."});
    let changed = json!({"scope":"global","name":"reviewer","system_prompt":"Different version."});
    let (url, requests) = model([
        calls(vec![invocation("reused", &first)]),
        calls(vec![invocation("reused", &first)]),
        calls(vec![invocation("reused", &changed)]),
        answer(),
    ]);
    let (controller, project, session) = fixture(&url);
    let mut approvals: Vec<String> = Vec::new();
    let response = controller
        .chat_streaming(
            &project,
            Some(&session),
            "Create a reviewer",
            None,
            None,
            &mut |event| {
                if let ChatEvent::AwaitingApproval {
                    request_id,
                    arguments,
                    ..
                } = event
                {
                    assert!(approvals.iter().all(|id| *id != request_id));
                    match approvals.len() {
                        0 => {
                            assert_eq!(arguments, first);
                            controller.permissions.approve(&request_id).unwrap();
                        }
                        1 => {
                            assert_eq!(arguments, first);
                            assert!(controller.permissions.approve(&approvals[0]).is_err());
                            controller.permissions.deny(&request_id).unwrap();
                        }
                        2 => {
                            assert_eq!(arguments, changed);
                            controller.permissions.approve(&request_id).unwrap();
                        }
                        other => panic!("unexpected approval {other}"),
                    }
                    approvals.push(request_id);
                }
            },
        )
        .unwrap();
    assert_eq!(response.text, "Done", "{:?}", response.error);
    assert_eq!(approvals.len(), 3);
    assert_eq!(
        controller
            .agents
            .get("reviewer")
            .unwrap()
            .unwrap()
            .system_prompt,
        "First version."
    );
    requests.recv().unwrap();
    assert!(tool_results(&requests.recv().unwrap())[0].contains("\"name\":\"reviewer\""));
    assert!(tool_results(&requests.recv().unwrap())
        .last()
        .unwrap()
        .contains("denied"));
    assert!(tool_results(&requests.recv().unwrap())
        .last()
        .unwrap()
        .contains("already in use"));
}

#[test]
fn deny_and_current_plan_mode_win_even_with_other_tools_allowed() {
    let names = ["denied", "unapproved", "plan", "became-plan"];
    let replies = names.iter().flat_map(|name| {
        let args = json!({"scope":"project","name":name,"system_prompt":"Review tests."});
        [calls(vec![invocation("reused", &args)]), answer()]
    });
    let (url, requests) = model(replies);
    let (controller, project, session) = fixture(&url);
    let mut rules = PermissionSet::new(ToolPermission::Allow);
    let allow = PermissionSet::new(ToolPermission::Allow);
    rules
        .rules
        .push(ToolRule::legacy("agent_create", ToolPermission::Deny));
    let set_plan = |plan_mode| {
        controller
            .board
            .set_project_settings(
                &project,
                &harness::sandbox::ProjectSettings {
                    plan_mode,
                    ..Default::default()
                },
            )
            .unwrap();
    };
    for (i, name) in names.iter().enumerate() {
        controller
            .permissions
            .set("orchestrator", if i == 0 { &rules } else { &allow })
            .unwrap();
        set_plan(i == 2);
        let mut asked = false;
        let response = controller
            .chat_streaming(
                &project,
                Some(&session),
                "Create a reviewer",
                None,
                None,
                &mut |event| {
                    if let ChatEvent::AwaitingApproval { request_id, .. } = event {
                        if i == 3 {
                            set_plan(true);
                            controller.permissions.approve(&request_id).unwrap();
                        } else {
                            controller.permissions.deny(&request_id).unwrap();
                        }
                        asked = true;
                    }
                },
            )
            .unwrap();
        assert_eq!(response.text, "Done", "{:?}", response.error);
        assert_eq!(create_visible(&requests.recv().unwrap()), i % 2 == 1);
        let request = requests.recv().unwrap();
        let result = tool_results(&request)[0];
        let expected = [
            "is denied for agent",
            "denied by the operator",
            "plan mode",
            "plan mode",
        ];
        assert!(result.contains(expected[i]), "{result}");
        assert_eq!(asked, i % 2 == 1);
        assert!(controller.agents.get(name).unwrap().is_none());
    }
}

#[test]
fn http_approval_requires_signed_in_operator_even_when_panel_auth_is_off() {
    use harness::auth::Role;
    let args = json!({"scope":"global","name":"reviewer","system_prompt":"Review tests."});
    let (url, requests) = model([calls(vec![invocation("create", &args)]), answer()]);
    let (controller, project, session) = fixture(&url);
    let controller = Arc::new(controller);
    let api = Api::new(controller.clone());
    let sign_in = |name, role| {
        controller
            .auth
            .set_password(name, role, "fixture-password")
            .unwrap();
        controller
            .auth
            .authenticate(name, "fixture-password")
            .unwrap()
            .unwrap()
            .token
    };
    let viewer = sign_in("viewer", Role::Viewer);
    let operator = sign_in("operator", Role::Operator);
    let body = json!({"project_id":project,"session_id":session,"input":"Create a reviewer"});
    let mut done = false;
    api.stream_chat(&body.to_string(), &mut |frame| {
        let (event, data) = frame.split_once("\ndata: ").unwrap();
        if event == "event: approval" {
            let data: Value = serde_json::from_str(data).unwrap();
            let id = data["request_id"].as_str().unwrap();
            let path = format!("/api/permissions/approvals/{id}/approve");
            let deny = format!("/api/permissions/approvals/{id}/deny");
            let pending = api.handle("GET", "/api/permissions/pending", "");
            assert_eq!(pending.0, 200);
            assert_eq!(
                serde_json::from_str::<Value>(&pending.1).unwrap(),
                json!([])
            );
            assert_eq!(api.handle("POST", &deny, "").0, 401);
            let anonymous = api.handle("POST", &path, "{}");
            assert_eq!(anonymous.0, 401, "{anonymous:?}");
            let read_only = api.handle_with_auth("POST", &path, "{}", Some(&viewer));
            assert_eq!(read_only.0, 403, "{read_only:?}");
            let signed_in = api.handle_with_auth("POST", &path, "{}", Some(&operator));
            assert_eq!(signed_in.0, 200, "{signed_in:?}");
        }
        if event == "event: done" {
            let data: Value = serde_json::from_str(data).unwrap();
            assert_eq!(data["text"], "Done", "{data}");
            done = true;
        }
    })
    .unwrap();
    assert!(done);
    assert!(controller.agents.get("reviewer").unwrap().is_some());
    requests.recv().unwrap();
    requests.recv().unwrap();
}

#[test]
fn nonstreaming_chat_cannot_request_approval() {
    let args = json!({"scope":"project","name":"reviewer","system_prompt":"Review tests."});
    let (url, requests) = model([calls(vec![invocation("create", &args)]), answer()]);
    let (controller, project, session) = fixture(&url);
    let api = Api::new(Arc::new(controller));
    let body = json!({"project_id":project,"session_id":session,"input":"Create a reviewer"});
    let response = api.handle("POST", "/api/chat", &body.to_string());
    assert_eq!(response.0, 200, "{response:?}");
    assert!(!create_visible(&requests.recv().unwrap()));
    assert!(tool_results(&requests.recv().unwrap())[0].contains("native recorded"));
    assert!(api.controller.permissions.pending(None).unwrap().is_empty());
    assert!(api.controller.agents.get("reviewer").unwrap().is_none());
}

#[test]
fn recorded_general_chat_uses_current_orchestrator_without_inheriting_named_grants() {
    let names = ["bound-identity", "fresh-reviewer"];
    let replies = names.iter().flat_map(|name| {
        let args = json!({"scope":"project","name":name,"system_prompt":"Review tests."});
        [calls(vec![invocation("id", &args)]), answer()]
    });
    let (url, requests) = model(replies);
    let (controller, project, session) = fixture(&url);
    let mut current = controller.agents.global().unwrap();
    current.name = "renamed-orchestrator".into();
    controller.agents.set_global(&current).unwrap();
    let saved = PermissionSet::new(ToolPermission::Allow);
    controller.permissions.set(names[0], &saved).unwrap();

    for name in names {
        let reply = controller
            .chat_streaming(
                &project,
                Some(&session),
                "Create a reviewer",
                None,
                None,
                &mut |event| {
                    if let ChatEvent::AwaitingApproval { request_id, .. } = event {
                        let request = controller.permissions.approve(&request_id).unwrap();
                        assert_eq!(request.agent, current.name);
                    }
                },
            )
            .unwrap();
        assert_eq!(reply.text, "Done", "{:?}", reply.error);
        assert!(create_visible(&requests.recv().unwrap()));
        let request = requests.recv().unwrap();
        assert_eq!(
            controller.agents.get(name).unwrap().is_some(),
            name == names[1],
            "{:?}",
            tool_results(&request)
        );
    }
    assert_eq!(controller.permissions.get(names[0]).unwrap(), saved);
}

#[test]
fn unrecorded_custom_batch_and_extra_authority_fields_cannot_create() {
    let args = json!({"scope":"project","name":"reviewer","system_prompt":"Review tests."});
    let probe = || calls(vec![invocation("model-id", &args)]);
    let extra = ["project_id", "tool_allow", "model", "planner_model"].map(|key| {
        let mut with_extra = args.clone();
        with_extra[key] = json!("untrusted");
        calls(vec![invocation("model-id", &with_extra)])
    });
    let (url, requests) = model(
        [
            probe(),
            probe(),
            calls(vec![
                invocation("batch", &args),
                json!({"id":"read","type":"function","function":{"name":"board_inspect","arguments":"{}"}}),
            ]),
        ]
        .into_iter()
        .chain(extra)
        .flat_map(|probe| [probe, answer()]),
    );
    let (controller, project, session) = fixture(&url);
    let root = controller.dir.join("commands");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("create-probe.md"), "Create a reviewer.").unwrap();
    for (i, (session, input)) in [
        (None, "Create a reviewer"),
        (Some(session.as_str()), "/create-probe"),
        (Some(session.as_str()), "Run tools in a batch"),
        (Some(session.as_str()), "Reject project_id"),
        (Some(session.as_str()), "Reject tool_allow"),
        (Some(session.as_str()), "Reject model"),
        (Some(session.as_str()), "Reject planner_model"),
    ]
    .into_iter()
    .enumerate()
    {
        let response = controller
            .chat_streaming(&project, session, input, None, None, &mut |event| {
                if let ChatEvent::AwaitingApproval { request_id, .. } = event {
                    controller.permissions.deny(&request_id).unwrap();
                    panic!("ineligible call asked for approval");
                }
            })
            .unwrap();
        assert_eq!(response.text, "Done", "{:?}", response.error);
        assert_eq!(create_visible(&requests.recv().unwrap()), i >= 2);
        let request = requests.recv().unwrap();
        let result = tool_results(&request)[0];
        let expected = if i == 2 {
            assert!(tool_results(&request)[1].contains("cards in project"));
            assert!(result.contains("Other calls in this turn"), "{result}");
            "next model turn"
        } else if i < 2 {
            "native recorded"
        } else {
            "Invalid agent"
        };
        assert!(result.contains(expected), "{result}");
        assert!(controller.agents.get("reviewer").unwrap().is_none());
    }
}

#[test]
fn expired_exact_approval_reports_elapsed_window_and_how_to_retry() {
    let args = json!({"scope":"project","name":"reviewer","system_prompt":"Review tests."});
    let (url, requests) = model([calls(vec![invocation("expire", &args)]), answer()]);
    let (controller, project, session) = fixture(&url);
    let controller = controller.with_interaction_wait(Duration::from_millis(25));
    let mut pending = None;
    let mut expired = None;
    controller
        .chat_streaming(
            &project,
            Some(&session),
            "Propose a reviewer",
            None,
            None,
            &mut |event| match event {
                ChatEvent::AwaitingApproval { request_id, .. } => pending = Some(request_id),
                ChatEvent::ApprovalResolved {
                    request_id, state, ..
                } if state == "expired" => expired = Some(request_id),
                _ => {}
            },
        )
        .unwrap();
    assert!(pending.is_some());
    assert_eq!(pending, expired);
    requests.recv().unwrap();
    let response = requests.recv().unwrap();
    let result = tool_results(&response)[0];
    assert!(
        result.contains("25 milliseconds")
            && result.contains("Nobody decided")
            && result.contains("new approval request"),
        "{result}"
    );
    assert!(controller.agents.get("reviewer").unwrap().is_none());
}
