#![allow(dead_code)]

use harness::fixture::DisposableRepo;
use harness::tools::{NetworkPolicy, ToolContext, ToolEgress, ToolRegistry, ToolServices};
use harness::workspace::Workspace;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

pub struct TerminalFixture {
    pub repo: DisposableRepo,
    _state: DisposableRepo,
    pub ctx: ToolContext<'static>,
    pub controller: Arc<harness::controller::Controller>,
}

impl TerminalFixture {
    pub fn new() -> Self {
        Self::with_capacity(1)
    }

    pub fn with_capacity(capacity: usize) -> Self {
        let repo = DisposableRepo::new("terminal-checkout");
        let state = DisposableRepo::new("terminal-controller");
        let controller = Arc::new(
            harness::controller::Controller::open_fixture(&state.path("state"), capacity).unwrap(),
        );
        let project = controller.board.create_project("terminal tests").unwrap();
        let ctx = ToolContext {
            root: repo.root.clone(),
            workspace: Arc::new(Workspace::new(repo.root.clone())),
            card_id: "terminal-test".into(),
            owner: "worker".into(),
            services: ToolServices {
                project: Some(project.id),
                state_dir: Some(controller.dir.clone()),
                ..Default::default()
            },
            board: Some(controller.board.clone()),
            journal: None,
        };
        Self {
            repo,
            _state: state,
            ctx,
            controller,
        }
    }

    pub fn call(&self, tool: &str, args: Value) -> Result<String, String> {
        ToolRegistry::builtins()
            .call(
                tool,
                &args,
                &self.ctx,
                &ToolEgress {
                    policy: NetworkPolicy::Online,
                },
            )
            .map(|result| result.output)
            .map_err(|error| error.to_string())
    }

    pub fn shell(&self, command: &str) -> String {
        self.call("managed_shell", json!({"command":command}))
            .unwrap()
    }
}

pub fn provider(f: &TerminalFixture, replies: Vec<Value>) -> Arc<Mutex<Vec<Value>>> {
    use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
    use tiny_http::{Header, Response, Server};
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let captured = Arc::new(Mutex::new(Vec::new()));
    let sink = captured.clone();
    std::thread::spawn(move || {
        for reply in replies {
            let Some(mut request) = server
                .recv_timeout(std::time::Duration::from_secs(180))
                .unwrap()
            else {
                return;
            };
            let mut body = String::new();
            request.as_reader().read_to_string(&mut body).unwrap();
            sink.lock()
                .unwrap()
                .push(serde_json::from_str(&body).unwrap());
            request
                .respond(
                    Response::from_string(reply.to_string()).with_header(
                        Header::from_bytes("Content-Type", "application/json").unwrap(),
                    ),
                )
                .unwrap();
        }
    });
    f.controller
        .providers
        .create_with_protocol(
            "m70 mock",
            ProviderKind::Local,
            "mock-model",
            Some(&base),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    captured
}

pub fn shell_reply(command: &str) -> Value {
    json!({"choices":[{"message":{"role":"assistant","tool_calls":[{
        "id":"shell","type":"function","function":{"name":"managed_shell",
        "arguments":json!({"command":command}).to_string()}
    }]}}]})
}

pub fn answer() -> Value {
    json!({"choices":[{"message":{"role":"assistant","content":"Done."}}]})
}
