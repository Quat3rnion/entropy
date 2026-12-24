use harness::auth::Role;
use harness::budget::Budget;
use harness::controller::Controller;
use harness::delegation::{ChildSpec, Delegation};
use harness::fixture::DisposableRepo;
use harness::messaging::Delivery;
use harness::model_routing::{ModelRoute, ModelTarget};
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
use harness::server::Api;
use harness::tool_permissions::{PermissionSet, ToolPermission};
use harness::tools::{NetworkPolicy, ToolContext, ToolEgress, ToolRegistry, ToolServices};
use harness::usage::{UsageRecord, UsageSample};
use serde_json::{json, Value};
use std::sync::Arc;
use tiny_http::{Response, Server};

/// The limit of a wait for something that must come.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

fn get(api: &Api, path: &str) -> Value {
    let (status, body) = api.handle("GET", path, "");
    assert_eq!(status, 200, "{path}: {body}");
    serde_json::from_str(&body).unwrap()
}

fn chat(api: &Api, project: &str, session: &str) -> Vec<(String, Value)> {
    let mut frames = Vec::new();
    api.stream_chat(
        &json!({"project_id":project,"session_id":session,"input":"Use the messaging tool."})
            .to_string(),
        &mut |raw| {
            let (kind, data) = raw.split_once("\ndata: ").unwrap();
            frames.push((
                kind.strip_prefix("event: ").unwrap().to_owned(),
                serde_json::from_str(data.trim()).unwrap(),
            ));
        },
    )
    .unwrap();
    frames
}

#[test]
fn operator_and_viewer_can_list_project_threads_and_recipient_read_states() {
    let repo = DisposableRepo::new("m75-threads");
    let controller = Arc::new(Controller::open_fixture(&repo.path("state"), 1).unwrap());
    let project = controller.board.create_project("Alpha").unwrap().id;
    let other_project = controller.board.create_project("Beta").unwrap().id;
    let alice = controller.messaging.worker(&project, "alice").unwrap();
    let bob = controller.messaging.worker(&project, "bob").unwrap();
    controller.messaging.worker(&other_project, "bob").unwrap();
    let root = alice.ask("bob", "What changed?\nDetails go here.").unwrap();
    let reply = bob
        .process(root, Delivery::Reply("The API changed.".into()))
        .unwrap()
        .unwrap();
    let separate = alice.ask("bob", "An unrelated message").unwrap();
    controller
        .messaging
        .worker(&other_project, "alice")
        .unwrap()
        .ask("bob", "Different project")
        .unwrap();

    let ctx = ToolContext {
        root: repo.root.clone(),
        workspace: Arc::new(repo.workspace()),
        card_id: "card-fixture".into(),
        owner: "eve".into(),
        services: ToolServices {
            project: Some(project.clone()),
            messaging: Some(controller.messaging.clone()),
            ..Default::default()
        },
        board: Some(controller.board.clone()),
        journal: None,
    };
    let registry = ToolRegistry::builtins();
    let tool = |args: Value| {
        registry.call(
            "agent_message",
            &args,
            &ctx,
            &ToolEgress {
                policy: NetworkPolicy::Offline,
            },
        )
    };
    let read = json!({"tool":"read","id":separate,"participant":"bob"});
    assert_eq!(tool(json!({"tool":read})).unwrap().output, "[]");
    assert!(tool(json!({"worker":"bob","tool":read})).is_err());
    assert!(tool(json!({"project":other_project,"tool":read})).is_err());

    let api = Api::new(controller.clone());
    for (name, role) in [
        ("owner", Role::Owner),
        ("op", Role::Operator),
        ("viewer", Role::Viewer),
    ] {
        controller
            .auth
            .set_password(name, role, "a fixture password")
            .unwrap();
    }
    controller.auth.set_required(true).unwrap();
    let token = |name| {
        controller
            .auth
            .authenticate(name, "a fixture password")
            .unwrap()
            .unwrap()
            .token
    };
    let request = |suffix: &str, token: &str| {
        let (status, text) =
            api.handle_with_auth("GET", &format!("/api/messages{suffix}"), "", Some(token));
        assert_eq!(status, 200, "{text}");
        serde_json::from_str::<Value>(&text).unwrap()
    };
    let op = token("op");
    let list = request(&format!("?project={project}&thread={root}"), &op);
    let rows = list.as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["id"], reply);
    assert_eq!(rows[0]["reply_to"], root);
    assert_eq!(rows[0]["read_by"], json!([]));
    assert_eq!(rows[1]["id"], root);
    assert_eq!(rows[1]["read_by"][0]["address"], "bob");
    assert!(rows[1]["read_by"][0]["read_at"]
        .as_str()
        .unwrap()
        .ends_with("+00:00"));

    let ids = |value: Value| {
        value
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["id"].as_i64().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        ids(request(
            &format!("?project={project}&participant=alice"),
            &op
        )),
        [separate, reply, root]
    );
    assert!(ids(request(
        &format!("?project={project}&participant=other"),
        &op
    ))
    .is_empty());
    assert_eq!(
        ids(request(&format!("?project={project}&unread_for=bob"), &op)),
        [separate]
    );
    assert_eq!(
        ids(request(
            &format!("?project={project}&unread_for=alice&thread={root}"),
            &op
        )),
        [reply]
    );

    let threads = request(&format!("/threads?project={project}"), &token("viewer"));
    assert_eq!(threads.as_array().unwrap().len(), 2);
    assert_eq!(threads[0]["root_id"], separate);
    assert_eq!(
        threads[1],
        json!({
            "root_id": root, "channel": null, "participants": ["alice","bob"],
            "last_at": rows[0]["created_at"], "count": 2, "unread_count": 1,
            "subject": "What changed?"
        })
    );

    alice.process(reply, Delivery::Ack).unwrap();
    assert_eq!(
        request(&format!("/threads?project={project}"), &op)[1]["unread_count"],
        0
    );
}

#[test]
fn operator_can_reply_in_the_project_but_cannot_link_a_foreign_message() {
    let repo = DisposableRepo::new("m75-operator-reply");
    let controller = Arc::new(Controller::open_fixture(&repo.path("state"), 1).unwrap());
    let project = controller.board.create_project("Alpha").unwrap().id;
    let other_project = controller.board.create_project("Beta").unwrap().id;
    let alice = controller.messaging.worker(&project, "alice").unwrap();
    let bob = controller.messaging.worker(&project, "bob").unwrap();
    let root = alice.ask("bob", "Question").unwrap();
    let reply = bob
        .process(root, Delivery::Reply("Initial answer".into()))
        .unwrap()
        .unwrap();
    controller.messaging.worker(&other_project, "bob").unwrap();
    let foreign = controller
        .messaging
        .worker(&other_project, "alice")
        .unwrap()
        .ask("bob", "Not for this project.")
        .unwrap();
    let api = Api::new(controller.clone());
    let post = |id| {
        api.handle(
            "POST",
            "/api/messages",
            &json!({
                "project":project, "recipient":"alice", "body":"Follow-up.", "reply_to":id,
            })
            .to_string(),
        )
    };
    for invalid in [foreign, foreign + 1000, 0] {
        assert_eq!(post(invalid).0, 400);
    }
    let (status, body) = post(reply);
    assert_eq!(status, 201, "{body}");
    let id = serde_json::from_str::<Value>(&body).unwrap()["id"].clone();
    let thread = get(
        &api,
        &format!("/api/messages?project={project}&thread={root}"),
    );
    assert_eq!(thread.as_array().unwrap().len(), 3);
    assert_eq!(thread[0]["id"], id);
    assert_eq!(thread[0]["reply_to"], reply);
    assert_eq!(thread[0]["recipients"], json!(["alice"]));
    assert_eq!(thread[0]["read_by"], json!([]));
    let threads = get(&api, &format!("/api/messages/threads?project={project}"));
    assert_eq!(threads[0]["root_id"], root);
    assert_eq!(threads[0]["count"], 3);
    assert_eq!(threads[0]["unread_count"], 2);

    let server = Server::http("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/api/messages", server.server_addr());
    let listener = Arc::new(Api::new(controller.clone()));
    std::thread::spawn(move || listener.serve_bound(server).unwrap());
    let metadata = json!({
        "project":project, "recipient":"bob", "body":"Multipart follow-up.", "reply_to":id,
    });
    let response = reqwest::blocking::Client::builder()
        .timeout(TEST_WAIT)
        .build()
        .unwrap()
        .post(endpoint)
        .multipart(reqwest::blocking::multipart::Form::new().text("metadata", metadata.to_string()))
        .send()
        .unwrap();
    let status = response.status();
    let body = response.text().unwrap();
    assert_eq!(status, 201, "{body}");
    let posted: Value = serde_json::from_str(&body).unwrap();
    let thread = get(
        &api,
        &format!("/api/messages?project={project}&thread={root}"),
    );
    assert_eq!(thread[0]["id"], posted["id"]);
    assert_eq!(thread[0]["reply_to"], id);
}

#[test]
fn a_delegated_child_is_recorded_once_in_its_parent_run_and_updates_in_place() {
    let repo = DisposableRepo::new("m75-child");
    let controller = Arc::new(Controller::open_fixture(&repo.path("state"), 1).unwrap());
    let project = controller.board.create_project("Feature").unwrap().id;
    let parent = controller
        .board
        .create_card(&project, "Parent", "", 0, &[])
        .unwrap();
    let run = controller
        .sessions
        .create("owner", &project, "Run")
        .unwrap();
    controller.sessions.link_card(&parent.id, &run.id).unwrap();
    controller
        .budgets
        .set_budget(&parent.id, &Budget::bounded(30, 12, 1))
        .unwrap();
    let workspace = repo.workspace();
    let service = Delegation::open(
        &controller.dir.join("delegation.db"),
        &controller.board,
        &controller.budgets,
        &workspace,
    )
    .unwrap();
    service
        .name_owner(&parent.id, "owner", &["app.rs", "parser.rs"])
        .unwrap();
    service
        .accept_contract(&parent.id, "owner", None, "Return parser status.")
        .unwrap();
    let child = service
        .delegate(
            &parent.id,
            "owner",
            ChildSpec {
                title: "Parser",
                worker: "reader",
                deliverable: "Check the parser",
                files: &["parser.rs"],
                dependencies: &[],
            },
        )
        .unwrap();
    let api = Api::new(controller.clone());
    let path = format!("/api/cards/{}/transcript", parent.id);
    let snapshots = || {
        get(&api, &path)["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["role"] == "child_card")
            .map(|row| {
                (
                    row["index"].as_i64().unwrap(),
                    serde_json::from_str::<Value>(row["text"].as_str().unwrap()).unwrap(),
                )
            })
            .collect::<Vec<_>>()
    };
    let before = snapshots();
    assert_eq!(before.len(), 1);
    assert_eq!(
        before[0].1,
        json!({"card_id":child.card_id,"title":"Parser",
        "status":"draft","assignee":"reader","result_excerpt":null,"usage":null})
    );
    controller.board.ready(&child.card_id).unwrap();
    controller.board.mark_running(&child.card_id).unwrap();
    let current = snapshots();
    assert_eq!(current.len(), 1);
    assert_eq!(current[0].0, before[0].0);
    assert_eq!(current[0].1["status"], "running");

    let child_run = controller
        .sessions
        .create("reader", &project, "Check")
        .unwrap();
    controller
        .sessions
        .link_card(&child.card_id, &child_run.id)
        .unwrap();
    controller
        .usage
        .record(&UsageRecord {
            id: "fixture".into(),
            session_id: child_run.id,
            attempt_id: "fixture-attempt".into(),
            agent: "reader".into(),
            model: "local".into(),
            recorded_at: chrono::Utc::now(),
            sample: UsageSample {
                input_tokens: 7,
                output_tokens: 2,
                ..UsageSample::default()
            },
        })
        .unwrap();
    controller
        .board
        .complete_card(&child.card_id, "Parser verified.", "{}")
        .unwrap();
    let final_rows = snapshots();
    assert_eq!(final_rows.len(), 1);
    assert_eq!(final_rows[0].0, before[0].0);
    assert_eq!(final_rows[0].1["status"], "done");
    assert_eq!(final_rows[0].1["result_excerpt"], "Parser verified.");
    assert_eq!(final_rows[0].1["usage"], json!({"tokens":9,"cost":null}));
    let raw = controller.sessions.transcript(&run.id).unwrap();
    assert_eq!(raw.iter().filter(|row| row.role == "child_card").count(), 1);
}

#[cfg(target_os = "linux")]
#[test]
fn agent_send_and_read_keep_matching_sse_and_transcript_entries_with_file_references() {
    let repo = DisposableRepo::new("m75-turn");
    let work = repo.path("work");
    std::fs::create_dir(&work).unwrap();
    let controller = Arc::new(Controller::open_fixture(&repo.path("state"), 1).unwrap());
    let project = controller.board.create_project("Conversations").unwrap().id;
    controller
        .board
        .set_project_location(&project, work.to_str().unwrap(), None, None)
        .unwrap();
    std::fs::write(work.join("note.txt"), b"hello").unwrap();
    let writer = controller
        .sessions
        .create("orchestrator", &project, "Send")
        .unwrap();
    let reader = controller
        .sessions
        .create("reader", &project, "Read")
        .unwrap();
    controller.messaging.worker(&project, "reader").unwrap();
    for name in ["orchestrator", "reader"] {
        controller
            .permissions
            .set(name, &PermissionSet::new(ToolPermission::Allow))
            .unwrap();
    }

    let server = Server::http("127.0.0.1:0").unwrap();
    let provider = controller
        .providers
        .create_with_protocol(
            "fixture",
            ProviderKind::Local,
            "model",
            Some(&format!("http://{}", server.server_addr())),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    controller
        .routes
        .upsert(&ModelRoute {
            key: "orchestrator".into(),
            project_id: Some(project.clone()),
            primary: ModelTarget {
                provider_id: provider.id,
                model: "model".into(),
            },
            fallbacks: vec![],
        })
        .unwrap();
    let body = "é".repeat(1025);
    let send = json!({"tool":"send","recipient":"reader","body":body,"files":["note.txt"]});
    let provider = std::thread::spawn(move || {
        for tool in [send, json!({"tool":"read"})] {
            let call = json!({"id":"call","type":"function","function":{
                "name":"agent_message","arguments":json!({"tool":tool}).to_string()
            }});
            for message in [
                json!({"tool_calls":[call]}),
                json!({"content":"Tool complete."}),
            ] {
                let mut request = server.recv_timeout(TEST_WAIT).unwrap().unwrap();
                let _: Value = serde_json::from_reader(request.as_reader()).unwrap();
                request
                    .respond(Response::from_string(
                        json!({"choices":[{"message":message}]}).to_string(),
                    ))
                    .unwrap();
            }
        }
    });

    let api = Api::new(controller.clone());
    let sent = chat(&api, &project, &writer.id);
    let mut orchestrator = controller.agents.global().unwrap();
    orchestrator.name = "reader".into();
    controller.agents.set_global(&orchestrator).unwrap();
    let received = chat(&api, &project, &reader.id);
    provider.join().unwrap();
    let event = |frames: &[(String, Value)], name: &str| {
        frames
            .iter()
            .find(|(kind, _)| kind == name)
            .map(|(_, v)| v.clone())
            .unwrap_or_else(|| panic!("missing {name} frame in {frames:?}"))
    };
    let sent_result = event(&sent, "tool_result");
    let id = sent_result["output"]
        .as_str()
        .unwrap()
        .parse::<i64>()
        .unwrap_or_else(|_| panic!("unexpected send result {sent_result}"));
    let received_result = event(&received, "tool_result");
    assert!(received_result["output"]
        .as_str()
        .unwrap()
        .starts_with("[{"));
    let sent = event(&sent, "message");
    let received = event(&received, "message");
    assert_eq!(sent["id"], id);
    assert_eq!(sent["direction"], "sent");
    assert_eq!(sent["sender"], "orchestrator");
    assert_eq!(sent["recipients"], json!(["reader"]));
    assert_eq!(sent["body_excerpt"], "é".repeat(1024));
    assert!(sent["channel"].is_null());
    assert!(sent["reply_to"].is_null());
    assert!(sent.get("delivered_paths").is_none());
    let file = &sent["files"][0];
    assert_eq!(file["name"], "note.txt");
    assert_eq!(file["size"], 5);
    assert_eq!(
        file["sha256"],
        "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
    );
    assert!(!file["transfer_id"].as_str().unwrap().is_empty());
    let mut expected = sent.clone();
    expected["direction"] = json!("received");
    expected["delivered_paths"] = json!([format!("~/inbox/{id}/note.txt")]);
    assert_eq!(received, expected);
    for (session, expected) in [(&writer.id, sent), (&reader.id, received)] {
        let rows = get(&api, &format!("/api/sessions/{session}/transcript"));
        let events: Vec<Value> = rows
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["role"] == "message")
            .map(|row| serde_json::from_str(row["text"].as_str().unwrap()).unwrap())
            .collect();
        assert_eq!(events, [expected]);
        let listed = get(
            &api,
            &format!("/api/messages?project={project}&session={session}"),
        );
        assert_eq!(listed[0]["id"], id);
    }
}
