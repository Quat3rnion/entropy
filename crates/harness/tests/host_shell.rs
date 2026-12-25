//! A chat shell in a project with the sandbox off runs on the host. This
//! binary holds one test, because it sets variables of its own environment.
#![cfg(target_os = "linux")]

use harness::controller::Controller;
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
use harness::server::Api;
use harness::tool_permissions::{PermissionSet, ToolPermission};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tiny_http::{Header, Response, Server};

const SECRETS: [&str; 4] = [
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
    "ENTROPY_TOKEN",
    "ENTROPY_SESSION_COOKIE",
];

#[test]
fn a_host_shell_keeps_its_state_and_gets_no_controller_credentials() {
    for name in SECRETS {
        std::env::set_var(name, format!("canary-{}", name.to_lowercase()));
    }
    let model = Arc::new(Server::http("127.0.0.1:0").unwrap());
    let url = format!("http://{}", model.server_addr());
    let next: Arc<Mutex<Option<(&str, Value)>>> = Arc::default();
    let (send, results) = std::sync::mpsc::channel();
    let (server, call) = (model.clone(), next.clone());
    std::thread::spawn(move || {
        for mut request in server.incoming_requests() {
            let body: Value = serde_json::from_reader(request.as_reader()).unwrap();
            let message = match call.lock().unwrap().take() {
                Some((name, arguments)) => json!({"tool_calls":[{
                    "id":"call-1","type":"function","function":{
                        "name":name,"arguments":arguments.to_string()}}]}),
                None => {
                    let last = body["messages"].as_array().and_then(|m| m.last());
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
    let controller_dir = Controller::scratch("host-shell");
    let controller = Arc::new(Controller::open_fixture(&controller_dir, 1).unwrap());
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
    let project = controller.board.create_project("Host").unwrap().id;
    let (status, body) = Api::new(controller.clone()).handle(
        "PUT",
        &format!("/api/projects/{project}/settings"),
        &json!({"sandbox":{"mode":"off","network":"host"}}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let session = controller
        .sessions
        .create(&agent, &project, "Host shell")
        .unwrap()
        .id;
    let tool = |name: &'static str, arguments: Value| {
        *next.lock().unwrap() = Some((name, arguments));
        let result = controller
            .chat_streaming(&project, Some(&session), "Run", None, None, &mut |_| {})
            .unwrap();
        assert!(result.error.is_none(), "{:?}", result.error);
        results
            .recv_timeout(Duration::from_secs(60))
            .expect("tool result")
    };
    let shell = |command: &str| tool("managed_shell", json!({"command":command,"terminal":""}));

    let first = shell(
        "test \"$HOME\" = \"$(getent passwd \"$(id -u)\" | cut -d: -f6)\" && echo real-home; \
         env; cd /etc; export KEPT=yes; kept() { echo function-kept; }",
    );
    assert!(first.contains("real-home"), "{first}");
    assert!(!first.contains("canary-"), "{first}");
    assert!(
        first.contains("ran on the host as the controller user, with network access")
            && first.contains("can change real systems"),
        "{first}"
    );
    let second = shell("pwd; echo kept=$KEPT; kept");
    assert!(second.contains("/etc\n"), "{second}");
    assert!(second.contains("kept=yes"), "{second}");
    assert!(second.contains("function-kept"), "{second}");
    // A process that leaves the process group must not hold the result.
    let detached = shell("setsid sleep 90 >/dev/null 2>&1 </dev/null & echo started");
    assert!(
        detached.contains("started") && detached.contains("exit 0]"),
        "{detached}"
    );
    // The value of a secret variable is built by the command, so only the
    // environment holds it.
    let exported =
        shell("export API_TOKEN=\"$(printf 'held-%s' value)\"; export NOTE=plain; echo $API_TOKEN");
    assert!(!exported.contains("held-value"), "{exported}");
    let later = shell("echo left=${API_TOKEN:-unset}");
    assert!(later.contains("left=unset"), "{later}");
    let shown = tool("terminal", json!({"action":"show"}));
    assert!(shown.contains("env_count"), "{shown}");
    assert!(
        !shown.contains("held-value") && !shown.contains("plain\"") && !shown.contains("yes\""),
        "{shown}"
    );
    for entry in std::fs::read_dir(&controller_dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if name.starts_with("terminals.db") {
            let data = std::fs::read(&path).unwrap();
            assert!(
                !data.windows(10).any(|bytes| bytes == b"held-value"),
                "{name}"
            );
        }
    }
    let transcript =
        serde_json::to_string(&controller.sessions.transcript(&session).unwrap()).unwrap();
    assert!(!transcript.contains("held-value"), "{transcript}");
    model.unblock();
}
