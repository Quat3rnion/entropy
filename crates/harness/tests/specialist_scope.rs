//! The forced sandbox applies only to projects with specialist profiles, and
//! empty optional tool arguments do not stop a call.
#![cfg(target_os = "linux")]

use harness::controller::Controller;
use harness::fixture::DisposableRepo;
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
use harness::server::Api;
use harness::tool_permissions::{PermissionSet, ToolPermission};
use harness::tools::{NetworkPolicy, ToolContext, ToolEgress, ToolRegistry, ToolServices};
use harness::workspace::Workspace;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tiny_http::{Header, Response, Server};

/// The next model reply calls this tool. A request that already holds the
/// result ends the turn.
type NextCall = Arc<Mutex<Option<(String, Value)>>>;

struct Fixture {
    controller: Arc<Controller>,
    next: NextCall,
    results: std::sync::mpsc::Receiver<String>,
    model: Arc<Server>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.model.unblock();
    }
}

fn fixture() -> Fixture {
    let model = Arc::new(Server::http("127.0.0.1:0").unwrap());
    let url = format!("http://{}", model.server_addr());
    let next: NextCall = Arc::default();
    let (send, results) = std::sync::mpsc::channel();
    let (server, call) = (model.clone(), next.clone());
    std::thread::spawn(move || {
        for mut request in server.incoming_requests() {
            let body: Value = serde_json::from_reader(request.as_reader()).unwrap();
            let last = body["messages"].as_array().and_then(|m| m.last()).cloned();
            let message = match call.lock().unwrap().take() {
                Some((name, arguments)) => json!({"tool_calls":[{
                    "id":"call-1","type":"function",
                    "function":{"name":name,"arguments":arguments.to_string()}}]}),
                None => {
                    if let Some(last) = last.filter(|last| last["role"] == "tool") {
                        let _ = send.send(last["content"].as_str().unwrap_or_default().to_owned());
                    }
                    json!({"content":"Done"})
                }
            };
            let _ = request.respond(
                Response::from_string(json!({"choices":[{"message":message}]}).to_string())
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap()),
            );
        }
    });
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("specialist-scope"), 2).unwrap());
    controller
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
    let agent = controller.agents.global().unwrap().name;
    controller
        .permissions
        .set(&agent, &PermissionSet::new(ToolPermission::Allow))
        .unwrap();
    Fixture {
        controller,
        next,
        results,
        model,
    }
}

impl Fixture {
    fn api(&self, method: &str, path: &str, body: Value) -> Value {
        let (status, body) =
            Api::new(self.controller.clone()).handle(method, path, &body.to_string());
        assert!(status < 300, "{method} {path}: {status} {body}");
        serde_json::from_str(&body).unwrap()
    }

    fn project(&self, name: &str) -> String {
        let project = self.controller.board.create_project(name).unwrap().id;
        self.api(
            "PUT",
            &format!("/api/projects/{project}/settings"),
            json!({"sandbox":{"mode":"off","network":"host"}}),
        );
        project
    }

    fn specialist(&self, project: &str) -> String {
        self.api(
            "POST",
            &format!("/api/projects/{project}/profiles"),
            json!({"name":"Research"}),
        )["id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    /// One General chat turn that calls one tool. Returns the tool result.
    fn chat_tool(&self, project: &str, name: &str, arguments: Value) -> String {
        *self.next.lock().unwrap() = Some((name.to_owned(), arguments));
        let result = self
            .controller
            .chat_streaming(project, None, "Run the tool", None, None, &mut |_| {})
            .unwrap();
        assert!(result.error.is_none(), "{:?}", result.error);
        self.results
            .recv_timeout(Duration::from_secs(60))
            .expect("tool result")
    }
}

#[test]
fn specialists_restrict_only_their_own_project() {
    let f = fixture();
    let plain = f.project("Plain");
    let guarded = f.project("Guarded");
    f.specialist(&guarded);

    let site = Arc::new(Server::http("127.0.0.1:0").unwrap());
    let listener = site.clone();
    std::thread::spawn(move || {
        for request in listener.incoming_requests() {
            let _ = request.respond(Response::from_string("local fixture\n"));
        }
    });
    let command = json!({"command": format!(
        "curl --noproxy '*' -fs --max-time 5 http://{}/; echo status:$?",
        site.server_addr()
    )});

    let open = f.chat_tool(&plain, "managed_shell", command.clone());
    assert!(open.contains("local fixture"), "{open}");
    let closed = f.chat_tool(&guarded, "managed_shell", command.clone());
    assert!(!closed.contains("local fixture"), "{closed}");
    assert!(
        closed.contains("This project has specialist profiles"),
        "{closed}"
    );

    let view = |project: &str| {
        f.api(
            "GET",
            &format!("/api/projects/{project}/settings"),
            json!(null),
        )
    };
    let open = view(&plain)["effective_sandbox"].clone();
    assert_eq!(
        (&open["mode"], &open["network"], &open["reason"]),
        (&json!("off"), &json!("host"), &json!(null))
    );
    let closed = view(&guarded);
    assert_eq!(closed["sandbox"]["mode"], "off", "the saved setting stays");
    let closed = closed["effective_sandbox"].clone();
    assert_eq!(
        (&closed["mode"], &closed["network"], &closed["reason"]),
        (&json!("required"), &json!("none"), &json!("specialists"))
    );
    let shown: Value =
        serde_json::from_str(&f.chat_tool(&guarded, "settings_show", json!({}))).unwrap();
    assert_eq!(
        shown["effective_sandbox"]["reason"], "specialists",
        "{shown}"
    );

    // A new specialist applies to the next command, and an archived one
    // still counts.
    let id = f.specialist(&plain);
    let next = f.chat_tool(&plain, "managed_shell", command.clone());
    assert!(!next.contains("local fixture"), "{next}");
    f.api(
        "POST",
        &format!("/api/projects/{plain}/profiles/{id}/archive"),
        json!({}),
    );
    let archived = f.chat_tool(&plain, "managed_shell", command);
    assert!(!archived.contains("local fixture"), "{archived}");
    site.unblock();
}

#[test]
fn empty_optional_tool_arguments_count_as_absent() {
    let f = fixture();
    let project = f.project("Arguments");

    let created = f.chat_tool(
        &project,
        "board_create_card",
        json!({"title":"A card","goal":"","parent_id":""}),
    );
    assert_eq!(
        f.controller.board.cards(&project).unwrap().len(),
        1,
        "{created}"
    );
    let empty_title = f.chat_tool(&project, "board_create_card", json!({"title":""}));
    assert!(empty_title.contains("title"), "{empty_title}");
    assert_eq!(f.controller.board.cards(&project).unwrap().len(), 1);

    let card = f.controller.board.cards(&project).unwrap()[0].id.clone();
    let update = |fields: Value| {
        let mut arguments = fields;
        arguments["card_id"] = json!(card);
        f.chat_tool(&project, "board_update_card", arguments)
    };
    let shown = || f.chat_tool(&project, "board_inspect", json!({"card_id":card}));
    update(json!({"acceptance_checks":["cargo test"],"labels":["keep"]}));
    let out = update(json!({"priority":3,"acceptance_checks":[],"labels":[]}));
    let now = shown();
    assert!(
        now.contains("cargo test") && now.contains("keep"),
        "{out} {now}"
    );
    update(json!({"clear":["labels"]}));
    let now = shown();
    assert!(now.contains("cargo test") && !now.contains("keep"), "{now}");

    let listed = f.chat_tool(&project, "docs_list", json!({"query":""}));
    assert!(listed.contains("No documentation libraries"), "{listed}");
    let plugins = f.chat_tool(&project, "plugin_settings", json!({"plugin_id":""}));
    assert!(plugins.contains("\"plugins\""), "{plugins}");

    let repo = DisposableRepo::new("specialist-scope-read");
    repo.write("notes.txt", "one\ntwo\n");
    let ctx = ToolContext {
        root: repo.root.clone(),
        workspace: Arc::new(Workspace::new(repo.root.clone())),
        card_id: "read".into(),
        owner: "fixture".into(),
        services: ToolServices::default(),
        board: None,
        journal: None,
    };
    let read = ToolRegistry::builtins()
        .call(
            "read",
            &json!({"path":"notes.txt","offset":0,"limit":2000,"byte_offset":0,"max_bytes":16384}),
            &ctx,
            &ToolEgress {
                policy: NetworkPolicy::Online,
            },
        )
        .unwrap()
        .output;
    assert!(
        read.contains("two") && read.contains("end of file"),
        "{read}"
    );
}

#[test]
fn specialist_profile_blocks_all_network_builtins() {
    use harness::profiles::{Profile, ProfileConfig};
    use harness::tools::ToolError;

    let repo = DisposableRepo::new("specialist-network-builtins");
    let specialist = Arc::new(Profile {
        id: "specialist".into(),
        project_id: "proj".into(),
        archived: false,
        config: ProfileConfig {
            permissions: PermissionSet::new(ToolPermission::Allow),
            ..ProfileConfig::default()
        },
    });
    let ctx = ToolContext {
        root: repo.root.clone(),
        workspace: Arc::new(Workspace::new(repo.root.clone())),
        card_id: "card".into(),
        owner: "worker".into(),
        services: ToolServices {
            project: Some("proj".into()),
            profile: Some(specialist),
            ..Default::default()
        },
        board: None,
        journal: None,
    };
    let registry = ToolRegistry::builtins();
    let egress = ToolEgress {
        policy: NetworkPolicy::Online,
    };
    for tool in [
        "web_search",
        "provider_web_search",
        "provider_image_generate",
        "provider_image_edit",
        "provider_test",
        "docs_add",
        "docs_refresh",
        "forge_status",
        "forge_wait",
    ] {
        let err = registry.call(tool, &json!({}), &ctx, &egress);
        let expected = if tool == "provider_test" {
            "only available in chat runs"
        } else {
            "denied by the active profile"
        };
        assert!(
            matches!(err, Err(ToolError::EgressDenied(ref msg)) if msg.contains(expected)),
            "expected {expected} for {tool}, got {err:?}"
        );
    }
}
