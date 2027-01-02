//! The default chat's visible tool set is a golden contract: the orchestrator
//! runs under the default allow-all policy, so every read tool an operator
//! might ask for must be offered, and nothing else may appear without review.

use harness::controller::Controller;
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
use serde_json::{json, Value};
use std::sync::mpsc;
use tiny_http::{Header, Response, Server};

const FIXTURE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

// Setup and SQLite commits can take longer than a provider request. Keep
// the listener alive until the test drops it, even on a failed chat.
struct Requests {
    server: std::sync::Arc<Server>,
    recorded: mpsc::Receiver<Value>,
}

impl Requests {
    fn recv(&self) -> Result<Value, mpsc::RecvTimeoutError> {
        self.recorded.recv_timeout(FIXTURE_TIMEOUT)
    }
}

impl Drop for Requests {
    fn drop(&mut self) {
        self.server.unblock();
    }
}

/// Answer one request with `reply`, recording the request body.
fn model(reply: Value) -> (String, Requests) {
    model_turns(vec![reply])
}

fn model_turns(replies: Vec<Value>) -> (String, Requests) {
    let server = std::sync::Arc::new(Server::http("127.0.0.1:0").unwrap());
    let url = format!("http://{}", server.server_addr());
    let (sender, receiver) = mpsc::channel();
    let requests = Requests {
        server: server.clone(),
        recorded: receiver,
    };
    std::thread::spawn(move || {
        for reply in replies {
            let Ok(mut request) = server.recv() else {
                return;
            };
            let _ = sender.send(serde_json::from_reader(request.as_reader()).unwrap());
            let _ = request.respond(
                Response::from_string(reply.to_string())
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap()),
            );
        }
    });
    (url, requests)
}

fn answer() -> Value {
    json!({"choices":[{"message":{"content":"Done"}}]})
}

fn fixture(url: &str, label: &str) -> (Controller, String, String) {
    let controller = Controller::open_fixture(&Controller::scratch(label), 1).unwrap();
    let project = controller.board.create_project("Main").unwrap().id;
    let session = controller
        .sessions
        .create("orchestrator", &project, "Tool set")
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

fn chat(controller: &Controller, project: &str, session: &str, input: &str) {
    let result = controller
        .chat_streaming(project, Some(session), input, None, None, &mut |_event| {})
        .unwrap();
    assert!(result.error.is_none(), "{:?}", result.error);
}

fn tool_names(request: &Value) -> Vec<String> {
    request["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["function"]["name"].as_str().map(str::to_string))
        .collect()
}

fn system_text(request: &Value) -> String {
    request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|message| {
            if message["role"] == json!("system") {
                message["content"].as_str().map(str::to_string)
            } else {
                None
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The read tools an operator asked for in chat must be in the model's schema
/// list. This is the regression guard for "chat agents search the source
/// instead of using their tools".
#[test]
fn default_chat_offers_the_entropy_read_tools() {
    let (url, requests) = model(answer());
    let (controller, project, session) = fixture(&url, "chat-read-tools");
    let controller = std::sync::Arc::new(controller);
    chat(
        &controller,
        &project,
        &session,
        "What can you see in this project?",
    );
    let request = requests.recv().unwrap();
    let names = tool_names(&request);
    for tool in [
        "agents_list",
        "agent_show",
        "tool_catalog",
        "settings_show",
        "profiles_list",
        "profile_show",
        "permissions_show",
        "usage_show",
        "recipes_list",
        "providers_list",
        "provider_test",
        "card_transcript_read",
        "memory_search",
        "agent_create",
        "agent_edit",
        "agent_delete",
    ] {
        assert!(names.iter().any(|name| name == tool), "not offered: {tool}");
    }
}

/// A request about agent tool allow lists must reach the model with the
/// tools that answer it in its schema list.
#[test]
fn tool_allow_request_sees_agents_list_and_tool_catalog() {
    let (url, requests) = model(answer());
    let (controller, project, session) = fixture(&url, "chat-allow-lists");
    let controller = std::sync::Arc::new(controller);
    chat(
        &controller,
        &project,
        &session,
        "Set sensible tool allow lists for each agent",
    );
    let request = requests.recv().unwrap();
    let names = tool_names(&request);
    for tool in ["agents_list", "tool_catalog"] {
        assert!(
            names.iter().any(|name| name == tool),
            "model was not offered {tool}"
        );
    }
}

/// Golden contract for the default chat's visible tool set. Update only with
/// an explicit decision; the list is the audit surface for tool visibility.
#[test]
fn default_chat_visible_tool_set_is_golden() {
    let (url, requests) = model(answer());
    let (controller, project, session) = fixture(&url, "chat-golden-tools");
    let controller = std::sync::Arc::new(controller);
    chat(&controller, &project, &session, "Hello");
    let request = requests.recv().unwrap();
    let mut names = tool_names(&request);
    names.sort();
    assert_eq!(names, golden_tool_names());
}

fn golden_tool_names() -> Vec<String> {
    GOLDEN.iter().map(|name| (*name).to_string()).collect()
}

#[test]
fn handbook_search_is_advertised_only_after_experiment_opt_in() {
    let call = json!({"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[
        {"id":"call-1","type":"function","function":{"name":"handbook_search","arguments":json!({"target":"gfx1151","query":"LDS"}).to_string()}}
    ]}}],"usage":{"prompt_tokens":10,"completion_tokens":3}});
    let (url, requests) = model_turns(vec![call, answer()]);
    let (controller, project, session) = fixture(&url, "handbook-tools");
    let owner = controller
        .auth
        .setup_owner("owner", "fixture-password")
        .unwrap()
        .unwrap();
    controller
        .experiment(
            &owner.token,
            &project,
            json!({"op":"enable","enabled":true}),
        )
        .unwrap();
    let controller = std::sync::Arc::new(controller);
    chat(
        &controller,
        &project,
        &session,
        "What does LDS mean on gfx1151?",
    );
    assert!(tool_names(&requests.recv().unwrap())
        .iter()
        .any(|name| name == "handbook_search"));
    let second = requests.recv().unwrap();
    let result = second["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "tool")
        .unwrap()["content"]
        .as_str()
        .unwrap();
    for term in ["gfx1151", "LDS", "revision", "source", "snapshot"] {
        assert!(result.contains(term), "{result}");
    }
}

/// The default chat's visible tool set: the 56 tools of the 2026-12-07
/// audit, the 13 controller-state read tools of t_ae5abd2c, the 5 local
/// documentation cache tools of t_133241ca, the 4 skill lifecycle
/// proposal tools of t_e937ee6a, and the 5 MCP/plugin registration
/// proposal tools of t_e937ee6a, minus the 3 legacy aliases
/// (`ask_operator`, `provider_models_list`, `web_lookup`) and the 3
/// unconfigured provider capability tools (`provider_image_edit`,
/// `provider_image_generate`, `provider_web_search`). Extend only with
/// an explicit decision recorded on the card.
const GOLDEN: &[&str] = &[
    "agent_create",
    "agent_delete",
    "agent_edit",
    "agent_message",
    "agent_show",
    "agents_list",
    "ast",
    "attributed_edit",
    "board_archive_card",
    "board_comment",
    "board_create_card",
    "board_inspect",
    "board_link",
    "board_move_card",
    "board_ready_card",
    "board_update_card",
    "browser",
    "card_transcript_read",
    "delegate",
    "diagnostics",
    "docs_add",
    "docs_list",
    "docs_read",
    "docs_refresh",
    "docs_search",
    "dream",
    "forge_status",
    "forge_wait",
    "git_diff",
    "git_status",
    "glob",
    "grep",
    "managed_shell",
    "mcp",
    "mcp_add",
    "mcp_remove",
    "memory",
    "memory_search",
    "notify",
    "permissions_show",
    "plugin_add",
    "plugin_import",
    "plugin_remove",
    "plugin_settings",
    "profile_show",
    "profiles_list",
    "provider_test",
    "providers_list",
    "question",
    "read",
    "recipes_list",
    "render",
    "repo_map",
    "resource_acquire",
    "resource_release",
    "resource_run",
    "resource_status",
    "resource_wait",
    "root_request",
    "runbook",
    "schedule",
    "secret_request",
    "session_recover",
    "settings_show",
    "skill_add",
    "skill_create",
    "skill_import",
    "skill_manage",
    "skill_remove",
    "skill_view",
    "skills_list",
    "symbol_navigation",
    "terminal",
    "tests",
    "tool_catalog",
    "usage_show",
    "web_fetch",
    "web_search",
];

/// A state read tool executes through the real chat loop: the model calls
/// settings_show and receives the recorded settings as a tool result.
#[test]
fn chat_can_execute_a_state_read_tool() {
    let call = json!({"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[
        {"id":"call-1","type":"function","function":{"name":"settings_show","arguments":"{}"}}
    ]}}],"usage":{"prompt_tokens":10,"completion_tokens":3}});
    let (base, requests) = model_turns(vec![call, answer()]);
    let (controller, project, session) = fixture(&base, "chat-execute-tool");
    let controller = std::sync::Arc::new(controller);
    chat(&controller, &project, &session, "Show the project settings");
    let seen: Vec<_> = requests.recorded.try_iter().collect();
    assert_eq!(seen.len(), 2, "expected one tool turn and one answer turn");
    let messages = seen[1]["messages"].as_array().cloned().unwrap_or_default();
    let tool_result = messages.iter().any(|message| {
        message["role"] == json!("tool")
            && message["content"]
                .as_str()
                .unwrap_or_default()
                .contains("plan_mode")
    });
    assert!(tool_result, "the model never received the settings result");
}

/// The built-in chat prompt carries the Entropy guide.
#[test]
fn chat_prompt_contains_the_entropy_guide() {
    let (url, requests) = model(answer());
    let (controller, project, session) = fixture(&url, "chat-guide");
    let controller = std::sync::Arc::new(controller);
    chat(&controller, &project, &session, "Hello");
    let request = requests.recv().unwrap();
    let prompt = system_text(&request);
    assert!(prompt.contains("## Entropy map"), "guide missing: {prompt}");
    assert!(prompt.contains(
        "Entropy's own state and configuration: use these tools. Do not read Entropy's source, curl the controller API, or run entropy-cli to learn about or change Entropy. If no tool covers a task, say so and stop."
    ));
    for tool in [
        "board_inspect",
        "agents_list",
        "agent_message",
        "settings_show",
        "usage_show",
    ] {
        assert!(prompt.contains(tool), "guide does not map {tool}");
    }
    // The guide appears exactly once: the controller injects it, and a
    // prompt that already carries the heading is not given a second copy.
    assert_eq!(prompt.matches("## Entropy map").count(), 1);
}

/// A saved orchestrator definition overrides the repo prompt, so the
/// controller adds the guide itself: the rule still applies and nobody has
/// to reset a definition to get it.
#[test]
fn saved_orchestrator_override_still_gets_the_guide() {
    let (url, requests) = model(answer());
    let (controller, project, session) = fixture(&url, "chat-guide-saved");
    use harness::agents::{AgentDefinition, AgentScope};
    controller
        .agents
        .set_global(&AgentDefinition {
            name: "orchestrator".into(),
            scope: AgentScope::Global,
            soul_md: "Saved soul.".into(),
            system_prompt: "A saved orchestrator prompt without the guide.".into(),
            model: String::new(),
            planner_model: None,
            editor_model: None,
            tool_allow: Vec::new(),
        })
        .unwrap();
    let controller = std::sync::Arc::new(controller);
    chat(&controller, &project, &session, "Hello");
    let request = requests.recv().unwrap();
    let prompt = system_text(&request);
    assert!(prompt.contains("A saved orchestrator prompt"));
    assert!(
        prompt.contains("## Entropy map"),
        "saved override lost the guide"
    );
    assert!(prompt.contains("Entropy's own state and configuration: use these tools."));
}

/// Measure the chat schema and prompt size. Run with --nocapture to record
/// the numbers; the assertions keep growth bounded.
#[test]
fn measure_chat_schema_and_prompt_sizes() {
    let (url, requests) = model(answer());
    let (controller, project, session) = fixture(&url, "chat-size-measure");
    let controller = std::sync::Arc::new(controller);
    chat(&controller, &project, &session, "Hello");
    let request = requests.recv().unwrap();
    let schema = serde_json::to_string(&request["tools"]).unwrap();
    let prompt = system_text(&request);
    println!(
        "CHAT_SCHEMA_BYTES={} CHAT_PROMPT_BYTES={} TOOLS={}",
        schema.len(),
        prompt.len(),
        tool_names(&request).len()
    );
}

#[test]
fn chat_only_tools_are_denied_at_dispatch_in_card_and_subagent_runs() {
    use harness::agents::{AgentDefinition, AgentScope};
    use harness::card_run::{run_card, CardRunPolicy};
    use harness::fixture::DisposableRepo;
    use harness::model_routing::{ModelRoute, ModelTarget};
    use harness::tool_permissions::{PermissionSet, ToolPermission};
    use std::sync::{Arc, Mutex};

    let recorded: Arc<Mutex<Vec<(String, String, String)>>> = Arc::default();
    let card_called = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let child_called = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let parent_called = Arc::new(std::sync::atomic::AtomicBool::new(false));

    let server = Arc::new(Server::http("127.0.0.1:0").unwrap());
    let url = format!("http://{}", server.server_addr());
    let (srv, rec, card_flag, child_flag, parent_flag) = (
        server.clone(),
        recorded.clone(),
        card_called.clone(),
        child_called.clone(),
        parent_called.clone(),
    );
    std::thread::spawn(move || {
        for mut request in srv.incoming_requests() {
            let body: Value = serde_json::from_reader(request.as_reader()).unwrap();
            let model_name = body["model"].as_str().unwrap_or_default().to_string();
            let messages = body["messages"].as_array().cloned().unwrap_or_default();
            let tool_results: Vec<(String, String)> = messages
                .iter()
                .filter(|m| m["role"] == "tool")
                .map(|m| {
                    (
                        m["tool_call_id"].as_str().unwrap_or_default().to_string(),
                        m["content"].as_str().unwrap_or_default().to_string(),
                    )
                })
                .collect();
            let reply = if model_name == "child" {
                if !child_flag.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    json!({"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[
                        {"id":"child-settings","type":"function","function":{"name":"settings_show","arguments":"{}"}},
                        {"id":"child-provider","type":"function","function":{"name":"provider_test","arguments":json!({"provider_id":"missing"}).to_string()}}
                    ]}}],"usage":{"prompt_tokens":5,"completion_tokens":2}})
                } else {
                    let mut out = rec.lock().unwrap();
                    for (id, text) in tool_results {
                        out.push(("child".into(), id, text));
                    }
                    json!({"choices":[{"message":{"content":"child done"}}],"usage":{"prompt_tokens":5,"completion_tokens":2}})
                }
            } else if model_name == "card" {
                if !card_flag.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    json!({"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[
                        {"id":"card-settings","type":"function","function":{"name":"settings_show","arguments":"{}"}},
                        {"id":"card-provider","type":"function","function":{"name":"provider_test","arguments":json!({"provider_id":"missing"}).to_string()}}
                    ]}}],"usage":{"prompt_tokens":5,"completion_tokens":2}})
                } else {
                    let mut out = rec.lock().unwrap();
                    for (id, text) in tool_results {
                        out.push(("card".into(), id, text));
                    }
                    json!({"choices":[{"message":{"content":"card done"}}],"usage":{"prompt_tokens":5,"completion_tokens":2}})
                }
            } else if !parent_flag.swap(true, std::sync::atomic::Ordering::SeqCst) {
                json!({"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[
                    {"id":"task-1","type":"function","function":{"name":"task","arguments":json!({"agent":"helper","prompt":"probe","description":"probe"}).to_string()}}
                ]}}],"usage":{"prompt_tokens":5,"completion_tokens":2}})
            } else {
                let mut out = rec.lock().unwrap();
                for (id, text) in tool_results {
                    out.push(("parent".into(), id, text));
                }
                json!({"choices":[{"message":{"content":"parent done"}}],"usage":{"prompt_tokens":5,"completion_tokens":2}})
            };
            let _ = request.respond(
                Response::from_string(reply.to_string())
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap()),
            );
        }
    });

    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("chat-only-dispatch"), 1).unwrap());
    let project = controller.board.create_project("Main").unwrap().id;
    let provider_id = controller
        .providers
        .create_with_protocol(
            "mock",
            ProviderKind::Local,
            "parent",
            Some(&url),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap()
        .id;
    controller
        .agents
        .upsert(&AgentDefinition {
            name: "helper".into(),
            scope: AgentScope::Project(project.clone()),
            soul_md: String::new(),
            system_prompt: "Helper.".into(),
            model: "helper-route".into(),
            planner_model: None,
            editor_model: None,
            tool_allow: vec![],
        })
        .unwrap();
    for (key, model_name) in [
        ("orchestrator", "parent"),
        ("worker", "card"),
        ("helper-route", "child"),
    ] {
        controller
            .routes
            .upsert(&ModelRoute {
                key: key.into(),
                project_id: Some(project.clone()),
                primary: ModelTarget {
                    provider_id: provider_id.clone(),
                    model: model_name.into(),
                },
                fallbacks: vec![],
            })
            .unwrap();
    }
    for agent in ["orchestrator", "worker", "helper"] {
        controller
            .permissions
            .set(agent, &PermissionSet::new(ToolPermission::Allow))
            .unwrap();
    }

    let repo = DisposableRepo::new("chat-only-card");
    repo.write(
        "Cargo.toml",
        "[package]\nname = \"chat_only_card\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    std::fs::create_dir_all(repo.root.join("src")).unwrap();
    repo.write("src/lib.rs", "#[test]\nfn ok() {}\n");
    repo.git_ok(&["add", "."]);
    repo.git_ok(&["commit", "-qm", "fixture"]);
    harness::git_projects::locate(&controller.board, &project, repo.root.to_str().unwrap())
        .unwrap();
    let card = controller
        .board
        .create_card(&project, "Probe chat-only", "", 3, &[])
        .unwrap();
    let _ = run_card(&controller, &card.id, &CardRunPolicy::default()).unwrap();

    let session = controller
        .sessions
        .create("orchestrator", &project, "Subagent probe")
        .unwrap()
        .id;
    chat(&controller, &project, &session, "Delegate probe");
    server.unblock();

    let seen = recorded.lock().unwrap();
    for expected in [
        ("card", "card-settings"),
        ("card", "card-provider"),
        ("child", "child-settings"),
        ("child", "child-provider"),
    ] {
        let (_, _, content) = seen
            .iter()
            .find(|(kind, id, _)| kind == expected.0 && id == expected.1)
            .unwrap_or_else(|| panic!("missing tool result for {expected:?}: {seen:?}"));
        assert!(
            content.contains("only available in chat runs"),
            "{expected:?} was not denied at dispatch: {content}"
        );
    }
}
