use harness::chat_model::ChatEvent;
use harness::controller::Controller;
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
use harness::server::Api;
use harness::tool_permissions::{PermissionSet, Remember, ToolPermission, ToolRule};
use serde_json::{json, Value};
use std::sync::{mpsc, Arc};
use std::time::Duration;
use tiny_http::{Header, Response, Server};

fn model(replies: impl IntoIterator<Item = Value>) -> (String, mpsc::Receiver<Value>) {
    let server = Server::http("127.0.0.1:0").unwrap();
    let url = format!("http://{}", server.server_addr());
    let (sender, receiver) = mpsc::channel();
    let replies: Vec<_> = replies.into_iter().collect();
    std::thread::spawn(move || {
        for reply in replies {
            let mut request = server
                .recv_timeout(Duration::from_secs(20))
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

fn create_visible(request: &Value) -> bool {
    request["tools"].as_array().is_some_and(|tools| {
        tools
            .iter()
            .any(|tool| tool["function"]["name"] == "agent_create")
    })
}

fn tool_results(request: &Value) -> Vec<&str> {
    request["messages"]
        .as_array()
        .unwrap()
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
        let expected = if i < 3 {
            "native recorded"
        } else {
            "Invalid agent"
        };
        assert!(result.contains(expected), "{result}");
        assert!(controller.agents.get("reviewer").unwrap().is_none());
    }
}
