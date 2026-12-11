use harness::board::{Attempt, CardStatus};
use harness::chat_model::ChatEvent;
use harness::controller::Controller;
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
use harness::server::Api;
use harness::tool_permissions::{PermissionSet, Remember, ToolPermission, ToolRule};
use serde_json::{json, Value};
use std::sync::{mpsc, Arc};
use tiny_http::{Header, Request, Response, Server};

fn next(server: &Server) -> Request {
    server
        .recv_timeout(std::time::Duration::from_secs(25))
        .unwrap()
        .expect("model request")
}

fn model(replies: impl IntoIterator<Item = Value>) -> (String, mpsc::Receiver<Value>) {
    let server = Server::http("127.0.0.1:0").unwrap();
    let url = format!("http://{}", server.server_addr());
    let (send, receive) = mpsc::channel();
    let replies: Vec<_> = replies.into_iter().collect();
    std::thread::spawn(move || {
        for reply in replies {
            let mut request = next(&server);
            let body = serde_json::from_reader(request.as_reader()).unwrap();
            let _ = send.send(body);
            request
                .respond(
                    Response::from_string(reply.to_string()).with_header(
                        Header::from_bytes("Content-Type", "application/json").unwrap(),
                    ),
                )
                .unwrap();
        }
    });
    (url, receive)
}

fn fixture(url: &str) -> (Controller, String) {
    let controller = Controller::open_fixture(&Controller::scratch("board-tools"), 1).unwrap();
    let project = controller.board.create_project("Demo").unwrap().id;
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
    (controller, project)
}

fn call(id: &str, name: &str, arguments: Value) -> Value {
    json!({"choices":[{"message":{"tool_calls":[{
        "id":id,"type":"function","function":{"name":name,"arguments":arguments.to_string()}
    }]}}]})
}

fn answer() -> Value {
    json!({"choices":[{"message":{"content":"Done"}}]})
}

fn outcome(request: &Value) -> &str {
    request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|m| m["role"] == "tool")
        .expect("model receives a tool result")["content"]
        .as_str()
        .unwrap()
}

#[test]
fn chat_plan_mode_hides_and_denies_workspace_writes() {
    let (url, requests) = model([
        call(
            "c1",
            "attributed_edit",
            json!({"path":"new.txt","text":"no"}),
        ),
        answer(),
    ]);
    let (controller, project) = fixture(&url);
    controller
        .board
        .set_project_settings(
            &project,
            &harness::sandbox::ProjectSettings {
                plan_mode: true,
                ..Default::default()
            },
        )
        .unwrap();
    let response = controller
        .chat(&project, None, "Plan the change", None, None)
        .unwrap();
    assert!(response.error.is_none(), "{:?}", response.error);
    assert_eq!(
        response.text, "Done",
        "plain text is valid in chat plan mode"
    );
    let initial = requests.recv().unwrap();
    let result = requests.recv().unwrap();
    assert!(
        outcome(&result).contains("plan mode: read only"),
        "{}",
        outcome(&result)
    );
    let tools = initial["tools"].as_array().unwrap();
    assert!(tools.iter().any(|t| t["function"]["name"] == "read"));
    assert!(!tools
        .iter()
        .any(|t| t["function"]["name"] == "attributed_edit"));
}

#[test]
fn unrecorded_inline_and_model_approvals_report_an_external_decision() {
    for inline in [true, false] {
        let (url, _) = model([call("read", "board_inspect", json!({})), answer()]);
        let (controller, project) = fixture(&url);
        controller
            .permissions
            .set("orchestrator", &PermissionSet::new(ToolPermission::Ask))
            .unwrap();
        let mut requested = None;
        let mut resolved = None;
        controller
            .chat_streaming(
                &project,
                None,
                if inline {
                    "@board_inspect {}"
                } else {
                    "List cards"
                },
                None,
                None,
                &mut |event| match event {
                    ChatEvent::AwaitingApproval { request_id, .. } => {
                        controller.permissions.approve(&request_id).unwrap();
                        requested = Some(request_id);
                    }
                    ChatEvent::ApprovalResolved {
                        request_id, state, ..
                    } if state == "approved" => {
                        resolved = Some(request_id);
                    }
                    _ => {}
                },
            )
            .unwrap();
        assert!(
            requested.is_some(),
            "the call did not request approval; inline={inline}"
        );
        assert_eq!(requested, resolved, "inline={inline}");
    }
}

fn chat(
    controller: &Controller,
    project: &str,
    session: Option<&str>,
    requests: &mpsc::Receiver<Value>,
) -> Value {
    let response = controller
        .chat(project, session, "Manage the board", None, None)
        .unwrap();
    assert!(response.error.is_none(), "{:?}", response.error);
    requests.recv().unwrap();
    serde_json::from_str(outcome(&requests.recv().unwrap())).unwrap()
}

#[test]
fn short_card_ids_work_for_agent_reads_writes_and_links() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let (controller, project) = fixture(&format!("http://{}", server.server_addr()));
    let make = |title| {
        controller
            .board
            .create_card(&project, title, "", 0, &[])
            .unwrap()
    };
    let parent = make("Earlier card");
    let child = make("Recent card");
    let short = &child.id[..13];
    let parent_short = &parent.id[..13];
    let tests = [
        ("board_inspect", json!({"card_id":short}), child.id.clone()),
        (
            "board_comment",
            json!({"card_id":&short[5..],"text":"Use the visible ID."}),
            child.id.clone(),
        ),
        (
            "board_link",
            json!({"card_id":short,"dependency_id":parent_short,"action":"add"}),
            child.id.clone(),
        ),
        (
            "board_inspect",
            json!({"card_id":"card-"}),
            "ambiguous".into(),
        ),
        (
            "board_inspect",
            json!({"card_id":"card-missing"}),
            "Recent card".into(),
        ),
    ];
    let model = std::thread::spawn(move || {
        for (i, (tool, args, expected)) in tests.into_iter().enumerate() {
            next(&server)
                .respond(Response::from_string(
                    call(&i.to_string(), tool, args).to_string(),
                ))
                .unwrap();
            let mut request = next(&server);
            let body = serde_json::from_reader(request.as_reader()).unwrap();
            request
                .respond(Response::from_string(answer().to_string()))
                .unwrap();
            assert!(outcome(&body).contains(&expected), "{}", outcome(&body));
        }
    });
    for _ in 0..5 {
        controller
            .chat(&project, None, "Check and update the board", None, None)
            .unwrap();
    }
    model.join().unwrap();
    assert_eq!(
        controller.board.card(&child.id).unwrap().dependencies,
        [parent.id]
    );
    assert!(controller
        .board
        .events(&child.id)
        .unwrap()
        .iter()
        .any(|e| e.detail.contains("Use the visible ID.")));
}

#[test]
fn idle_early_cards_can_be_closed_without_becoming_ready() {
    let (controller, project) = fixture("http://127.0.0.1:18402");
    let controller = Arc::new(controller);
    let api = Api::new(controller.clone());
    for phase in [CardStatus::Draft, CardStatus::Triage, CardStatus::Todo] {
        for (action, expected) in [("cancel", "canceled"), ("archive", "archived")] {
            let card = if phase == CardStatus::Draft {
                controller
                    .board
                    .create_card(&project, "Draft", "", 0, &[])
                    .unwrap()
            } else {
                controller
                    .board
                    .create_triage_card(&project, "Triage", "", 0)
                    .unwrap()
            };
            if phase == CardStatus::Todo {
                controller
                    .board
                    .specify_card(&card.id, "Goal", "Approach", "Acceptance")
                    .unwrap();
            }
            let (status, view) = api.handle("GET", &format!("/api/cards/{}", card.id), "");
            assert_eq!(status, 200, "{view}");
            let view: Value = serde_json::from_str(&view).unwrap();
            assert!(
                view["allowed_actions"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(action)),
                "{view}"
            );
            let (status, result) =
                api.handle("POST", &format!("/api/cards/{}/{action}", card.id), "{}");
            assert_eq!(status, 200, "{result}");
            assert_eq!(
                serde_json::from_str::<Value>(&result).unwrap()["status"],
                expected
            );
            assert!(controller.board.attempts(&card.id).unwrap().is_empty());
        }
    }
}

#[test]
fn duplicate_agent_draft_requires_an_explicit_override() {
    let (url, requests) = model([
        call(
            "duplicate",
            "board_create_card",
            json!({"title":"Fix flaky test!"}),
        ),
        answer(),
        call(
            "confirmed",
            "board_create_card",
            json!({"title":"Fix flaky test!", "allow_duplicate":true}),
        ),
        answer(),
    ]);
    let (controller, project) = fixture(&url);
    let original = controller
        .board
        .create_card(&project, "Fix flaky tests", "", 0, &[])
        .unwrap();
    controller
        .chat(&project, None, "Check this proposal", None, None)
        .unwrap();
    requests.recv().unwrap();
    let result = requests.recv().unwrap();
    assert!(
        outcome(&result).contains("allow_duplicate"),
        "{}",
        outcome(&result)
    );
    assert!(outcome(&result).contains(&original.id));
    assert_eq!(controller.board.cards(&project).unwrap().len(), 1);
    let saved = chat(&controller, &project, None, &requests);
    assert_ne!(saved["id"], original.id);
    assert_eq!(controller.board.cards(&project).unwrap().len(), 2);
}

#[test]
fn create_attributes_history_and_replays_the_original_result() {
    let args = json!({"title":"Check flaky tests","goal":"Find the first failure","acceptance_checks":["Record the failure"],"priority":3,"labels":["quality"]});
    let (url, requests) = model([
        call("create", "board_create_card", args.clone()),
        answer(),
        call(
            "create",
            "board_create_card",
            json!({"title":"Separate issue"}),
        ),
        answer(),
        call("create", "board_create_card", args.clone()),
        answer(),
        call("", "board_create_card", args),
        answer(),
    ]);
    let (controller, project) = fixture(&url);
    // An unrecorded chat becomes a real session when a board write runs.
    let response = controller
        .chat(&project, None, "File a card for flaky tests", None, None)
        .unwrap();
    assert!(response.error.is_none(), "{:?}", response.error);
    requests.recv().unwrap();
    let initial = requests.recv().unwrap();
    let created: Value = serde_json::from_str(outcome(&initial)).expect(outcome(&initial));
    let session = response
        .session_id
        .expect("the board write records its chat");
    assert_eq!(created["status"], "draft");
    assert_eq!(
        created["allowed_moves"],
        json!(["ready", "canceled", "archived"])
    );
    let id = created["id"].as_str().unwrap();
    controller.board.ready(id).unwrap();

    let other = chat(&controller, &project, Some(&session), &requests);
    assert_ne!(
        other["id"], id,
        "a reused provider ID can carry a different call"
    );
    assert_eq!(
        chat(&controller, &project, Some(&session), &requests),
        created
    );
    assert_eq!(
        chat(&controller, &project, Some(&session), &requests),
        created
    );
    assert_eq!(controller.board.cards(&project).unwrap().len(), 2);
    let api = Api::new(Arc::new(controller));
    let (status, card) = api.handle("GET", &format!("/api/cards/{id}"), "");
    assert_eq!(status, 200, "{card}");
    let card: Value = serde_json::from_str(&card).unwrap();
    assert_eq!(card["body"], "Find the first failure");
    assert_eq!(card["priority"], 3);
    assert_eq!(card["acceptance_checks"], json!(["Record the failure"]));
    assert_eq!(card["labels"], json!(["quality"]));
    let (_, history) = api.handle("GET", &format!("/api/cards/{id}/events"), "");
    let history: Vec<Value> = serde_json::from_str(&history).unwrap();
    let attributable: Vec<_> = history
        .iter()
        .filter(|e| e["detail"].as_str().unwrap_or_default().contains(&session))
        .collect();
    assert_eq!(attributable.len(), 1, "{history:?}");
    assert!(attributable[0]["detail"]
        .as_str()
        .unwrap()
        .contains("Agent orchestrator"));
}

#[test]
fn missing_call_ids_replay_with_canonical_arguments() {
    let (url, requests) = model([
        call("", "board_create_card", json!({"title":"One","priority":4})),
        answer(),
        json!({"choices":[{"message":{"tool_calls":[
            {"id":"pre","type":"function","function":{"name":"board_inspect","arguments":"{}"}},
            {"id":"","type":"function","function":{"name":"board_create_card","arguments":" { \"priority\": 4, \"title\": \"One\" } "}}
        ]}}]}),
        answer(),
    ]);
    let (controller, project) = fixture(&url);
    let session = controller
        .sessions
        .create("orchestrator", &project, "recorded")
        .unwrap();
    let first = chat(&controller, &project, Some(&session.id), &requests);
    assert_eq!(
        chat(&controller, &project, Some(&session.id), &requests),
        first
    );
    assert_eq!(controller.board.cards(&project).unwrap().len(), 1);
}

#[test]
fn board_writes_use_workflow_and_ask_before_ready_cancel_and_archive() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let (controller, project) = fixture(&format!("http://{}", server.server_addr()));
    let make = |title| {
        controller
            .board
            .create_card(&project, title, "", 0, &[])
            .unwrap()
            .id
    };
    let parent = make("Parent");
    let child = make("Child");
    let plan = [
        (
            "board_create_card",
            json!({"title":"Follow-up","parent_id":parent}),
        ),
        (
            "board_update_card",
            json!({"card_id":child,"title":"New title","goal":"New goal","labels":["changed"],"acceptance_checks":["Say how"],"priority":-7}),
        ),
        (
            "board_comment",
            json!({"card_id":child,"text":"Keep current tests."}),
        ),
        ("board_ready_card", json!({"card_id":child})),
        (
            "board_link",
            json!({"card_id":child,"dependency_id":parent,"action":"add"}),
        ),
        (
            "board_link",
            json!({"card_id":child,"dependency_id":parent,"action":"remove"}),
        ),
        (
            "board_move_card",
            json!({"card_id":child,"status":"paused"}),
        ),
        ("board_ready_card", json!({"card_id":child})),
        (
            "board_move_card",
            json!({"card_id":child,"status":"canceled"}),
        ),
        ("board_archive_card", json!({"card_id":child})),
        ("board_ready_card", json!({"card_id":child})),
    ];
    let (send, receive) = mpsc::channel();
    let model = std::thread::spawn(move || {
        for (i, (name, args)) in plan.into_iter().enumerate() {
            let request = next(&server);
            request
                .respond(Response::from_string(
                    call(&(if i == 10 { 3 } else { i }).to_string(), name, args).to_string(),
                ))
                .unwrap();
            let mut request = next(&server);
            let body: Value = serde_json::from_reader(request.as_reader()).unwrap();
            send.send(outcome(&body).to_owned()).unwrap();
            request
                .respond(Response::from_string(answer().to_string()))
                .unwrap();
        }
    });
    let session = controller
        .sessions
        .create("orchestrator", &project, "recorded")
        .unwrap();
    let mut asked = Vec::new();
    let mut outputs = Vec::new();
    for _ in 0..11 {
        let response = controller
            .chat_streaming(
                &project,
                Some(&session.id),
                "Work the queue",
                None,
                None,
                &mut |event| {
                    if let ChatEvent::AwaitingApproval {
                        name, request_id, ..
                    } = event
                    {
                        let remember = if name == "board_archive_card" {
                            Remember::Project
                        } else {
                            Remember::Once
                        };
                        asked.push(name);
                        controller
                            .permissions
                            .approve_with(&request_id, remember)
                            .unwrap();
                    }
                },
            )
            .unwrap();
        assert!(response.error.is_none(), "{:?}", response.error);
        let reply = receive.recv().unwrap();
        outputs.push(serde_json::from_str::<Value>(&reply).expect(&reply));
    }
    model.join().unwrap();
    assert_eq!(
        asked,
        [
            "board_ready_card",
            "board_ready_card",
            "board_move_card",
            "board_archive_card"
        ]
    );
    assert_eq!(
        outputs
            .iter()
            .map(|out| out["status"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "todo", "draft", "draft", "ready", "todo", "ready", "paused", "ready", "canceled",
            "archived", "ready"
        ]
    );
    assert!(outputs
        .iter()
        .all(|out| out["id"].is_string() && out["allowed_moves"].is_array()));
    assert_eq!(
        outputs[10], outputs[3],
        "approved move replays without another ask"
    );
    let new_child = controller
        .board
        .card(outputs[0]["id"].as_str().unwrap())
        .unwrap();
    assert_eq!(new_child.dependencies, [parent]);
    let card = controller.board.card(&child).unwrap();
    assert_eq!(
        (&*card.title, &*card.body, card.priority, card.status),
        ("New title", "New goal", -7, CardStatus::Archived)
    );
    assert!(card.dependencies.is_empty());
    let events = controller.board.events(&child).unwrap();
    assert!(events
        .iter()
        .any(|event| event.detail.contains("Keep current tests.")
            && event.detail.contains(&session.id)));
    let api = Api::new(Arc::new(controller));
    let (status, body) = api.handle(
        "GET",
        &format!("/api/sessions/{}/transcript", session.id),
        "",
    );
    assert_eq!(status, 200, "{body}");
    let rows: Vec<Value> = serde_json::from_str(&body).unwrap();
    assert!(rows
        .iter()
        .filter(|row| row["role"] == "tool_approval")
        .any(|row| {
            let payload: Value = serde_json::from_str(row["text"].as_str().unwrap()).unwrap();
            payload["name"] == "board_archive_card"
                && payload["state"] == "approved"
                && payload["remembered"] == true
        }));
}

#[test]
fn policy_refuses_non_moves_running_attempts_and_cross_project_targets() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let (controller, project) = fixture(&format!("http://{}", server.server_addr()));
    let other = controller.board.create_project("Other").unwrap().id;
    let make = |project: &str, title| {
        controller
            .board
            .create_card(project, title, "", 0, &[])
            .unwrap()
            .id
    };
    let draft = make(&project, "Draft");
    let running = make(&project, "Running");
    let reserved = make(&project, "Open attempt in another status");
    let foreign = make(&other, "Foreign");
    controller.board.ready(&running).unwrap();
    controller.board.mark_running(&running).unwrap();
    controller
        .board
        .insert_attempt(&Attempt {
            id: "open-attempt".into(),
            card_id: reserved.clone(),
            reserved_at: chrono::Utc::now(),
            finished_at: None,
        })
        .unwrap();
    let trials = [
        (
            "board_move_card",
            json!({"card_id":draft,"status":"paused"}),
            "allowed_moves",
        ),
        (
            "board_move_card",
            json!({"card_id":draft,"status":"done"}),
            "operator",
        ),
        (
            "board_move_card",
            json!({"card_id":draft,"status":"running"}),
            "dispatcher",
        ),
        (
            "board_move_card",
            json!({"card_id":draft,"status":"archived"}),
            "use board_archive_card",
        ),
        (
            "board_move_card",
            json!({"card_id":running,"status":"paused"}),
            "running attempt",
        ),
        (
            // A comment appends history and changes no card state, so it is
            // allowed even while the card runs. An empty expected-error marks
            // a trial that must succeed rather than be refused.
            "board_comment",
            json!({"card_id":running,"text":"Note while running."}),
            "",
        ),
        (
            "board_update_card",
            json!({"card_id":reserved,"title":"No"}),
            "running attempt",
        ),
        (
            "board_update_card",
            json!({"card_id":foreign,"title":"No"}),
            "another project",
        ),
        (
            "board_link",
            json!({"card_id":draft,"dependency_id":foreign,"action":"add"}),
            "another project",
        ),
        (
            "board_create_card",
            json!({"title":"No","parent_id":foreign}),
            "another project",
        ),
        (
            "board_inspect",
            json!({"card_id":foreign}),
            "another project",
        ),
        (
            "board_create_card",
            json!({"title":"No","project_id":other}),
            "project",
        ),
    ];
    let model = std::thread::spawn(move || {
        let mut outcomes = Vec::new();
        for (i, (name, args, error)) in trials.into_iter().enumerate() {
            next(&server)
                .respond(Response::from_string(
                    call(&i.to_string(), name, args).to_string(),
                ))
                .unwrap();
            let mut request = next(&server);
            let body: Value = serde_json::from_reader(request.as_reader()).unwrap();
            outcomes.push((name, error, outcome(&body).to_owned()));
            request
                .respond(Response::from_string(answer().to_string()))
                .unwrap();
        }
        outcomes
    });
    for _ in 0..12 {
        let response = controller
            .chat(&project, None, "Try the operation", None, None)
            .unwrap();
        assert!(response.error.is_none(), "{:?}", response.error);
    }
    for (name, error, output) in model.join().unwrap() {
        if error.is_empty() {
            assert!(
                !output.starts_with("error:"),
                "{name}: {output:?} should be allowed on a running card"
            );
        } else {
            assert!(
                output.starts_with("error:") && output.contains(error),
                "{name}: {output:?} must contain {error}"
            );
        }
    }
    assert_eq!(
        controller.board.card(&running).unwrap().status,
        CardStatus::Running
    );
    assert_eq!(controller.board.card(&foreign).unwrap().title, "Foreign");
    assert_eq!(controller.board.cards(&project).unwrap().len(), 3);
}

#[test]
fn board_comment_is_recorded_on_a_running_card() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let (controller, project) = fixture(&format!("http://{}", server.server_addr()));
    let card = controller
        .board
        .create_card(&project, "Running note target", "", 0, &[])
        .unwrap()
        .id;
    controller.board.ready(&card).unwrap();
    controller.board.mark_running(&card).unwrap();
    assert_eq!(
        controller.board.card(&card).unwrap().status,
        CardStatus::Running
    );
    let note_target = card.clone();
    let model = std::thread::spawn(move || {
        next(&server)
            .respond(Response::from_string(
                call(
                    "note",
                    "board_comment",
                    json!({"card_id": &note_target, "text": "Progress while running."}),
                )
                .to_string(),
            ))
            .unwrap();
        let mut request = next(&server);
        let body: Value = serde_json::from_reader(request.as_reader()).unwrap();
        let result = outcome(&body).to_owned();
        request
            .respond(Response::from_string(answer().to_string()))
            .unwrap();
        result
    });
    let response = controller
        .chat(&project, None, "Add a note to the running card", None, None)
        .unwrap();
    assert!(response.error.is_none(), "{:?}", response.error);
    let output = model.join().unwrap();
    assert!(
        !output.starts_with("error:"),
        "a history comment on a running card must be accepted, not refused: {output}"
    );
    let events = controller.board.events(&card).unwrap();
    assert!(
        events
            .iter()
            .any(|e| e.kind == "card.commented" && e.detail.contains("Progress while running.")),
        "the comment must be recorded as card.commented: {events:?}"
    );
}

#[test]
fn completing_a_running_card_ends_its_attempt_and_stays_commentable() {
    // t_5bc33aa1: POST /api/cards/:id/complete on a running card completed
    // the card but left its attempt open, so the completed card still "had a
    // running attempt". Completion is a terminal handoff (ADR 0004): the
    // completed card must own no running attempt, and board_comment must
    // still be accepted on it.
    let server = Server::http("127.0.0.1:0").unwrap();
    let (controller, project) = fixture(&format!("http://{}", server.server_addr()));
    let card = controller
        .board
        .create_card(&project, "Completed with an open attempt", "", 0, &[])
        .unwrap()
        .id;
    controller.board.ready(&card).unwrap();
    controller.board.mark_running(&card).unwrap();
    // The dispatcher's reservation for the run in flight, exactly as a real
    // dispatch leaves it.
    controller
        .board
        .insert_attempt(&Attempt {
            id: "open-attempt".into(),
            card_id: card.clone(),
            reserved_at: chrono::Utc::now(),
            finished_at: None,
        })
        .unwrap();

    // The operator completes the card through the same entry the HTTP route
    // POST /api/cards/{card}/complete calls.
    let done = controller
        .board
        .complete_card(&card, "Operator completion", "{}")
        .unwrap();
    assert_eq!(done.status, CardStatus::Done);

    // A history comment is accepted on the completed card and recorded.
    let note_target = card.clone();
    let model = std::thread::spawn(move || {
        next(&server)
            .respond(Response::from_string(
                call(
                    "note",
                    "board_comment",
                    json!({"card_id": &note_target, "text": "Note after completion."}),
                )
                .to_string(),
            ))
            .unwrap();
        let mut request = next(&server);
        let body: Value = serde_json::from_reader(request.as_reader()).unwrap();
        let result = outcome(&body).to_owned();
        request
            .respond(Response::from_string(answer().to_string()))
            .unwrap();
        result
    });
    let response = controller
        .chat(
            &project,
            None,
            "Add a note to the completed card",
            None,
            None,
        )
        .unwrap();
    assert!(response.error.is_none(), "{:?}", response.error);
    let output = model.join().unwrap();
    assert!(
        !output.starts_with("error:"),
        "a history comment on a completed card must be accepted, not refused: {output}"
    );
    let events = controller.board.events(&card).unwrap();
    assert!(
        events
            .iter()
            .any(|e| e.kind == "card.commented" && e.detail.contains("Note after completion.")),
        "the comment must be recorded as card.commented: {events:?}"
    );

    // The completed card must not keep a running attempt: completion closes
    // every open attempt as a terminal handoff.
    let open = controller
        .board
        .attempts(&card)
        .unwrap()
        .into_iter()
        .filter(|attempt| attempt.finished_at.is_none())
        .count();
    assert_eq!(open, 0, "a completed card must not have a running attempt");

    // The terminal handoff fences a stale worker: its retry is refused and
    // the completed card is not requeued.
    assert!(
        !controller
            .board
            .retry_attempt("open-attempt")
            .expect("the fence must answer instead of failing"),
        "a stale worker must not requeue the attempt of a completed card"
    );
    assert_eq!(
        controller.board.card(&card).unwrap().status,
        CardStatus::Done
    );
}

#[test]
fn explicit_tool_rules_override_ask_but_do_not_override_the_plan_policy() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let (controller, project) = fixture(&format!("http://{}", server.server_addr()));
    let existing = controller
        .board
        .create_card(&project, "Existing", "", 0, &[])
        .unwrap()
        .id;
    let ready = controller
        .board
        .create_card(&project, "Can start", "", 0, &[])
        .unwrap()
        .id;
    let rules = vec![ToolRule::legacy("board_ready_card", ToolPermission::Allow)];
    let set = PermissionSet {
        rules,
        ..PermissionSet::new(ToolPermission::Allow)
    };
    controller.permissions.set("orchestrator", &set).unwrap();
    let cases = [
        ("board_ready_card", json!({"card_id":ready}), "ready"),
        ("board_create_card", json!({"title":"Proposal"}), "draft"),
        (
            "board_comment",
            json!({"card_id":existing,"text":"Consider a smaller change."}),
            "draft",
        ),
        (
            "board_update_card",
            json!({"card_id":existing,"title":"No"}),
            "plan mode: read only",
        ),
        (
            "board_ready_card",
            json!({"card_id":existing}),
            "plan mode: read only",
        ),
        (
            "board_move_card",
            json!({"card_id":existing,"status":"canceled"}),
            "plan mode: read only",
        ),
        (
            "board_archive_card",
            json!({"card_id":existing}),
            "plan mode: read only",
        ),
        (
            "board_link",
            json!({"card_id":existing,"dependency_id":ready,"action":"add"}),
            "plan mode: read only",
        ),
        (
            "board_create_card",
            json!({"title":"No","parent_id":existing}),
            "plan mode",
        ),
    ];
    let model = std::thread::spawn(move || {
        let mut outcomes = Vec::new();
        for (i, (name, args, expect)) in cases.into_iter().enumerate() {
            let mut request = next(&server);
            let body: Value = serde_json::from_reader(request.as_reader()).unwrap();
            let shown: Vec<_> = body["tools"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|row| row["function"]["name"].as_str())
                .filter(|name| name.starts_with("board_"))
                .collect();
            if i != 0 {
                assert_eq!(
                    shown,
                    ["board_comment", "board_create_card", "board_inspect"]
                );
                let create = body["tools"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|row| row["function"]["name"] == "board_create_card")
                    .unwrap();
                assert!(create["function"]["parameters"]["properties"]
                    .get("parent_id")
                    .is_none());
                assert!(body["messages"].as_array().unwrap().iter().any(|row| {
                    row["role"] == "system" && row["content"].as_str().is_some_and(|text| {
                        text.contains("On the board, you can only create an unlinked proposal or add a proposal comment.")
                    })
                }));
            }
            request
                .respond(Response::from_string(
                    call(&i.to_string(), name, args).to_string(),
                ))
                .unwrap();
            let mut request = next(&server);
            let body: Value = serde_json::from_reader(request.as_reader()).unwrap();
            outcomes.push((name, expect, outcome(&body).to_owned()));
            request
                .respond(Response::from_string(answer().to_string()))
                .unwrap();
        }
        outcomes
    });
    let session = controller
        .sessions
        .create("orchestrator", &project, "recorded")
        .unwrap();
    for i in 0..9 {
        if i == 1 {
            controller
                .board
                .set_project_settings(
                    &project,
                    &harness::sandbox::ProjectSettings {
                        plan_mode: true,
                        ..Default::default()
                    },
                )
                .unwrap();
        }
        let response = controller
            .chat_streaming(
                &project,
                Some(&session.id),
                "Work on the plan",
                None,
                None,
                &mut |event| {
                    if let ChatEvent::AwaitingApproval {
                        name, request_id, ..
                    } = event
                    {
                        controller.permissions.deny(&request_id).unwrap();
                        panic!("unexpected approval for {name}");
                    }
                },
            )
            .unwrap();
        assert_eq!(response.text, "Done", "{:?}", response.error);
    }
    let outcomes = model.join().unwrap();
    for (name, expect, output) in outcomes {
        assert!(output.contains(expect), "{name}: {output}");
    }
    let events = controller.board.events(&existing).unwrap();
    assert!(events.iter().any(|e| e.detail
        == format!(
            "Proposal from agent orchestrator (session {}): Consider a smaller change.",
            session.id
        )));
    let (code, cards) =
        Api::new(Arc::new(controller)).handle("GET", &format!("/api/projects/{project}/cards"), "");
    assert_eq!(code, 200, "{cards}");
    let cards: Vec<Value> = serde_json::from_str(&cards).unwrap();
    assert_eq!(cards.len(), 3);
    assert!(cards
        .iter()
        .any(|card| card["status"] == "draft" && card["labels"] == json!(["proposal"])));
}

#[test]
fn card_worker_can_file_a_child_but_cannot_move_its_own_card() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let (controller, project) = fixture(&format!("http://{}", server.server_addr()));
    let repo = harness::fixture::DisposableRepo::new("board-worker");
    repo.git_ok(&["commit", "--allow-empty", "-m", "baseline"]);
    harness::git_projects::locate(&controller.board, &project, repo.root.to_str().unwrap())
        .unwrap();
    let provider = controller.providers.list().unwrap().remove(0);
    controller
        .routes
        .upsert(&harness::model_routing::ModelRoute {
            key: "worker".into(),
            project_id: Some(project.clone()),
            primary: harness::model_routing::ModelTarget {
                provider_id: provider.id,
                model: provider.model,
            },
            fallbacks: Vec::new(),
        })
        .unwrap();
    controller
        .board
        .set_project_settings(
            &project,
            &harness::sandbox::ProjectSettings {
                sandbox: harness::sandbox::Policy {
                    mode: harness::sandbox::Mode::Off,
                    ..Default::default()
                },
                verification_command: Some("true".into()),
                ..Default::default()
            },
        )
        .unwrap();
    let parent = controller
        .board
        .create_card(&project, "Parent", "File a follow-up.", 0, &[])
        .unwrap()
        .id;
    let current = parent.clone();
    let provider = std::thread::spawn(move || {
        let mut request = next(&server);
        let initial: Value = serde_json::from_reader(request.as_reader()).unwrap();
        request
            .respond(Response::from_string(
                call(
                    "follow-up",
                    "board_create_card",
                    json!({
                        "title":"Follow-up","parent_id":current
                    }),
                )
                .to_string(),
            ))
            .unwrap();
        let mut request = next(&server);
        let created: Value = serde_json::from_reader(request.as_reader()).unwrap();
        request
            .respond(Response::from_string(
                call(
                    "pause",
                    "board_move_card",
                    json!({
                        "card_id":current,"status":"paused"
                    }),
                )
                .to_string(),
            ))
            .unwrap();
        let mut request = next(&server);
        let moved: Value = serde_json::from_reader(request.as_reader()).unwrap();
        request
            .respond(Response::from_string(answer().to_string()))
            .unwrap();
        (initial, created, moved)
    });
    let api = Api::new(Arc::new(controller));
    let (status, run) = api.handle("POST", &format!("/api/cards/{parent}/auto-run"), "{}");
    assert_eq!(status, 200, "{run}");
    let (initial, created, moved) = provider.join().unwrap();
    assert!(initial["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["function"]["name"] == "board_create_card"));
    let result: Value = serde_json::from_str(outcome(&created)).expect(outcome(&created));
    assert_eq!(result["status"], "todo");
    assert!(
        outcome(&moved).contains("running attempt"),
        "{}",
        outcome(&moved)
    );
    let child = api
        .controller
        .board
        .card(result["id"].as_str().unwrap())
        .unwrap();
    assert_eq!(child.dependencies, [parent.clone()]);
    let sessions = api.controller.sessions.card_sessions(&parent).unwrap();
    let history = api.controller.board.events(&child.id).unwrap();
    assert!(history
        .iter()
        .any(|e| sessions.iter().any(|session| e.detail.contains(session))));
    assert!(history.iter().any(|e| e.detail.contains("Agent worker")));
}

#[test]
#[ignore = "requires explicit approval and the free shared LAN Halogen provider"]
fn live_halogen_board_tools() {
    assert_eq!(
        std::env::var("ENTROPY_RUN_HALOGEN_BOARD").as_deref(),
        Ok("1")
    );
    let controller =
        Controller::open_fixture(&Controller::scratch("halogen-board-tools"), 1).unwrap();
    let project = controller.board.create_project("Board smoke").unwrap().id;
    let endpoint = std::env::var("ENTROPY_HALOGEN_URL")
        .unwrap_or_else(|_| "http://192.168.50.177:8731/v1".into());
    let provider = controller
        .providers
        .create_with_protocol(
            "Halogen",
            ProviderKind::Local,
            "halogen-v2-abliterated",
            Some(&endpoint),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    let session = controller
        .sessions
        .create("orchestrator", &project, "Board smoke")
        .unwrap();
    let chat = |input| {
        let reply = controller
            .chat(&project, Some(&session.id), input, Some(&provider.id), None)
            .unwrap();
        assert!(reply.error.is_none(), "{:?}", reply.error);
        reply.tool_calls
    };
    assert!(chat("Can you track that our tests feel flaky?")
        .iter()
        .any(|name| name == "board_create_card"));
    let root_cards = controller.board.cards(&project).unwrap();
    assert_eq!(root_cards.len(), 1);
    let parent = &root_cards[0];
    assert_eq!(parent.status, CardStatus::Draft);
    assert!(chat(&format!(
        "File a child card under '{}' to collect a test log. Keep it linked to that parent.",
        parent.title
    ))
    .iter()
    .any(|name| name == "board_create_card"));
    let cards = controller.board.cards(&project).unwrap();
    assert_eq!(cards.len(), 2);
    assert!(cards
        .iter()
        .any(|card| card.dependencies == [parent.id.clone()]));
    let mut asked = false;
    let reply = controller
        .chat_streaming(
            &project,
            Some(&session.id),
            &format!("Move '{}' to Ready now.", parent.title),
            Some(&provider.id),
            None,
            &mut |event| {
                if let ChatEvent::AwaitingApproval {
                    name, request_id, ..
                } = event
                {
                    assert_eq!(name, "board_ready_card");
                    assert_eq!(
                        controller.board.card(&parent.id).unwrap().status,
                        CardStatus::Draft
                    );
                    controller.permissions.approve(&request_id).unwrap();
                    asked = true;
                }
            },
        )
        .unwrap();
    assert!(reply.error.is_none(), "{:?}", reply.error);
    assert!(asked, "no Ask before moving the card to Ready");
    assert_eq!(
        controller.board.card(&parent.id).unwrap().status,
        CardStatus::Ready
    );
}

#[test]
fn board_inspect_listing_filters_by_status_and_pages() {
    use harness::tools::{ToolContext, ToolEgress, ToolRegistry, ToolServices};
    use std::path::PathBuf;

    let registry = ToolRegistry::builtins();
    let board = Arc::new(harness::board::Board::open_in_memory().unwrap());
    let project = board.create_project("demo").unwrap();
    let mut ready = Vec::new();
    for index in 0..3 {
        let card = board
            .create_card(&project.id, &format!("card {index}"), "", 2, &[])
            .unwrap();
        if index < 2 {
            board.ready(&card.id).unwrap();
            ready.push(card.id);
        }
    }
    let ctx = ToolContext {
        root: PathBuf::from("/arboretum/entropy-board-inspect"),
        workspace: Arc::new(harness::workspace::Workspace::new(PathBuf::from(
            "/arboretum/entropy-board-inspect",
        ))),
        card_id: "card-1".to_string(),
        owner: "worker".to_string(),
        services: ToolServices {
            project: Some(project.id.clone()),
            ..ToolServices::default()
        },
        board: Some(board.clone()),
        journal: None,
    };
    let egress = ToolEgress {
        policy: harness::tools::NetworkPolicy::Offline,
    };
    let call = |args: Value| {
        registry
            .call("board_inspect", &args, &ctx, &egress)
            .map(|result| result.output)
            .unwrap_or_else(|err| format!("ERR: {err}"))
    };

    let all = call(json!({}));
    assert!(
        all.starts_with(&format!("3 of 3 cards in project {}", project.id)),
        "{all}"
    );
    let filtered = call(json!({"status": "ready"}));
    assert!(
        filtered.starts_with(&format!(
            "2 of 3 cards in project {} with status Ready:",
            project.id
        )),
        "{filtered}"
    );
    for id in &ready {
        assert!(filtered.contains(id), "{filtered}");
    }
    let paged = call(json!({"limit": 1}));
    assert!(
        paged.starts_with(&format!("1 of 3 cards in project {}", project.id)),
        "{paged}"
    );
    assert!(paged.contains("2 more cards are not shown"), "{paged}");
    assert!(call(json!({"status": "nonsense"})).starts_with("ERR:"));
}
