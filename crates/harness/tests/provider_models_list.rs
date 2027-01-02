use harness::chat_model::ChatEvent;
use harness::controller::Controller;
use harness::provider_config::{AuthSource, ModelSource, ProviderKind, ProviderStore};
use harness::sandbox::ProjectSettings;
use harness::tool_permissions::{ToolPermission, ToolRule};
use harness::tools::{NetworkPolicy, ToolContext, ToolEgress, ToolRegistry};
use harness::workspace::Workspace;
use serde_json::{json, Value};
use std::sync::{mpsc, Arc};
use tiny_http::{Header, Method, Response, Server};

/// The limit of a wait for something that must come.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

const TOOL: &str = "provider_models_list";

fn model(arguments: [&'static str; 3]) -> (String, mpsc::Receiver<Value>) {
    let server = Server::http("127.0.0.1:0").unwrap();
    let url = format!("http://{}", server.server_addr());
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        for (index, arguments) in arguments.into_iter().enumerate() {
            let call = json!({"choices":[{"message":{"tool_calls":[{
                "id":format!("inventory-{index}"),"type":"function",
                "function":{"name":TOOL,"arguments":arguments}
            }]}}]});
            let followup = (index < 2).then(|| json!({"choices":[{"message":{"content":"Done"}}]}));
            for reply in [Some(call), followup].into_iter().flatten() {
                let mut request = server
                    .recv_timeout(TEST_WAIT)
                    .unwrap()
                    .expect("model request");
                assert_eq!(request.method(), &Method::Post);
                assert_eq!(request.url(), "/chat/completions");
                sender
                    .send(serde_json::from_reader(request.as_reader()).unwrap())
                    .unwrap();
                request
                    .respond(Response::from_string(reply.to_string()).with_header(
                        Header::from_bytes("Content-Type", "application/json").unwrap(),
                    ))
                    .unwrap();
            }
        }
    });
    (url, receiver)
}

#[test]
fn recorded_chat_lists_saved_inventory_in_plan_mode_but_honors_denial() {
    let (url, requests) = model(["{}", r#"{"refresh":true}"#, "{}"]);
    let controller =
        Controller::open_fixture(&Controller::scratch("chat-provider-models-list"), 1).unwrap();
    let project = controller.board.create_project("Main").unwrap().id;
    let session = controller
        .sessions
        .create("orchestrator", &project, "Provider inventory")
        .unwrap()
        .id;
    controller
        .board
        .set_project_settings(
            &project,
            &ProjectSettings {
                offline: true,
                plan_mode: true,
                ..Default::default()
            },
        )
        .unwrap();

    let local = controller
        .providers
        .create(
            "Local",
            ProviderKind::Local,
            "chat",
            Some(&url),
            AuthSource::None,
        )
        .unwrap();
    let unused_server = Server::http("127.0.0.1:0").unwrap();
    let unused_endpoint = format!("http://{}/not-for-the-model", unused_server.server_addr());
    let secret = controller.secrets.encrypt("test-inventory-secret").unwrap();
    let mut disabled = controller
        .providers
        .create(
            "Disabled",
            ProviderKind::Hosted,
            "default-not-cached",
            Some(&unused_endpoint),
            AuthSource::Inline { secret },
        )
        .unwrap();
    disabled.enabled = false;
    disabled.models = vec![
        "cached".into(),
        "capability:vision:cached".into(),
        "cached".into(),
    ];
    controller.providers.upsert(&disabled).unwrap();

    let mut no_default = disabled.clone();
    no_default.id = "no-default".into();
    no_default.name = "No default".into();
    no_default.model.clear();
    no_default.model_source = Some(ModelSource::ModelsDev);
    no_default.models = vec!["catalog-only".into()];
    no_default.auth = AuthSource::OAuth {
        preset: "codex".into(),
        context: Some("test-inventory-auth-context".into()),
    };
    controller.providers.upsert(&no_default).unwrap();
    let before = controller.providers.list().unwrap();

    for index in 0..3 {
        let denied = index == 2;
        if denied {
            let mut permissions = controller.permissions.get("orchestrator").unwrap();
            permissions
                .rules
                .push(ToolRule::legacy(TOOL, ToolPermission::Deny));
            controller
                .permissions
                .set("orchestrator", &permissions)
                .unwrap();
        }
        let response = controller
            .chat_streaming(
                &project,
                Some(&session),
                "List configured providers and their models.",
                None,
                None,
                &mut |event| {
                    assert!(!matches!(event, ChatEvent::AwaitingApproval { .. }));
                },
            )
            .unwrap();
        let request = requests.recv_timeout(TEST_WAIT).unwrap();
        let schema = request["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["function"]["name"] == TOOL);
        assert!(
            schema.is_none(),
            "legacy alias {TOOL} must stay hidden from advertised schemas"
        );
        if denied {
            assert_eq!(
                response.error.as_deref(),
                Some("tool error: tool provider_models_list is denied for agent orchestrator")
            );
            continue;
        }
        assert_eq!(response.text, "Done", "{:?}", response.error);
        assert_eq!(
            harness::tools::schema(TOOL).unwrap()["input_schema"],
            json!({"type":"object","properties":{},"required":[],"additionalProperties":false})
        );
        let followup = requests.recv_timeout(TEST_WAIT).unwrap();
        let result = followup["messages"]
            .as_array()
            .unwrap()
            .iter()
            .rev()
            .find(|message| message["role"] == "tool")
            .unwrap()["content"]
            .as_str()
            .unwrap();
        match index {
            0 => assert_eq!(
                serde_json::from_str::<Value>(result).unwrap(),
                json!({"inference_verified":false,"providers":[
                    {"provider_id":disabled.id,"name":"Disabled","enabled":false,
                     "default_model":"default-not-cached","models":["cached","default-not-cached"]},
                    {"provider_id":local.id,"name":"Local","enabled":true,
                     "default_model":"chat","models":["chat"]},
                    {"provider_id":no_default.id,"name":"No default","enabled":false,
                     "default_model":null,"models":["catalog-only"]}
                ]})
            ),
            1 => assert!(result.contains("accepts no arguments"), "{result}"),
            _ => unreachable!(),
        }
        for private in [
            "not-for-the-model",
            "test-inventory-secret",
            "test-inventory-auth-context",
            "ciphertext",
        ] {
            assert!(!result.contains(private), "{result}");
        }
    }
    assert!(unused_server.try_recv().unwrap().is_none());
    assert_eq!(controller.providers.list().unwrap(), before);
}

#[test]
fn registry_distinguishes_empty_inventory_from_an_unavailable_store() {
    let root = Controller::scratch("provider-models-list-no-store");
    let store = ProviderStore::open_in_memory().unwrap();
    let mut ctx = ToolContext {
        workspace: Arc::new(Workspace::new(root.clone())),
        root,
        card_id: String::new(),
        owner: "test".into(),
        services: Default::default(),
        board: None,
        journal: None,
    };
    let registry = ToolRegistry::builtins();
    let egress = ToolEgress {
        policy: NetworkPolicy::Offline,
    };
    let error = registry.call(TOOL, &json!({}), &ctx, &egress).unwrap_err();
    assert_eq!(
        error.to_string(),
        "workspace error: The configured provider inventory is unavailable."
    );
    ctx.services.providers = Some(&store);
    let empty = registry.call(TOOL, &json!({}), &ctx, &egress).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&empty.output).unwrap(),
        json!({"inference_verified":false,"providers":[]})
    );
}
