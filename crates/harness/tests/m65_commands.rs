use harness::agents::{AgentDefinition, AgentScope};
use harness::chat_model::ChatEvent;
use harness::controller::Controller;
use harness::model_routing::{ModelRoute, ModelTarget};
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
use harness::server::Api;
use harness::tool_permissions::{PermissionSet, ToolPermission, ToolRule};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tiny_http::{Header, Response, Server};

/// The limit of a wait for something that must come.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

struct Fixture {
    state: PathBuf,
    repo: harness::fixture::DisposableRepo,
    controller: Arc<Controller>,
    project: String,
}

#[test]
fn inline_grep_does_not_advertise_an_expired_artifact() {
    let f = Fixture::new("m65-inline-grep");
    let _ = provider(&f, 1);
    fs::write(f.repo.root.join("example.txt"), "needle source\n").unwrap();
    f.controller
        .permissions
        .set("orchestrator", &PermissionSet::new(ToolPermission::Allow))
        .unwrap();
    let response = f
        .controller
        .chat(
            &f.project,
            None,
            r#"@grep {"pattern":"needle"}"#,
            None,
            None,
        )
        .unwrap();
    assert!(response.error.is_none(), "{:?}", response.error);
    assert!(response.text.contains("needle source"), "{}", response.text);
    assert!(
        response.text.contains("only the excerpt is kept"),
        "{}",
        response.text
    );
    assert!(!response.text.contains("artifact://grep/"));
}

fn provider(f: &Fixture, replies: usize) -> (String, Arc<Mutex<Vec<Value>>>) {
    let server = Server::http("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", server.server_addr());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = seen.clone();
    std::thread::spawn(move || {
        for _ in 0..replies {
            let Ok(Some(mut request)) = server.recv_timeout(TEST_WAIT) else {
                break;
            };
            let mut body = String::new();
            request.as_reader().read_to_string(&mut body).unwrap();
            record
                .lock()
                .unwrap()
                .push(serde_json::from_str(&body).unwrap());
            request
                .respond(
                    Response::from_string(
                        r#"{"choices":[{"message":{"role":"assistant","content":"Finished."}}]}"#,
                    )
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap()),
                )
                .unwrap();
        }
    });
    let id = f
        .controller
        .providers
        .create_with_protocol(
            "mock",
            ProviderKind::Local,
            "default-model",
            Some(&endpoint),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap()
        .id;
    (id, seen)
}

fn user_message(request: &Value) -> &str {
    request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|message| message["role"] == "user")
        .unwrap()["content"]
        .as_str()
        .unwrap()
}

impl Fixture {
    fn new(label: &str) -> Self {
        let state = Controller::scratch(label);
        let repo = harness::fixture::DisposableRepo::new(label);
        let controller = Arc::new(Controller::open_fixture(&state, 1).unwrap());
        let project = controller.board.create_project("demo").unwrap().id;
        harness::git_projects::locate(&controller.board, &project, repo.root.to_str().unwrap())
            .unwrap();
        Self {
            state,
            repo,
            controller,
            project,
        }
    }

    fn command(&self, path: &str, body: &str) {
        write(&self.repo.root.join(".entropy/commands").join(path), body);
    }

    fn get(&self, path: &str) -> (u16, Value) {
        let (status, body) = Api::new(self.controller.clone()).handle(
            "GET",
            &format!("/api/commands{path}?project={}", self.project),
            "",
        );
        (status, serde_json::from_str(&body).unwrap())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.state);
    }
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

#[test]
fn list_and_preview_discover_scoped_commands_and_report_reserved_names() {
    let f = Fixture::new("m65-catalog");
    write(&f.state.join("commands/review/security.md"), "global body");
    write(&f.state.join("commands/ops/report.md"), "global report");
    f.command(
        "review/security.md",
        "---\ndescription: \"Security: review\"\nargument-hint: <area> [level]\nagent: reviewer\nmodel: route:analysis\nsubtask: true\n---\nProject body\n",
    );
    f.command("stop.md", "cannot replace /stop");
    f.command("dispatch.md", "cannot replace /dispatch");
    f.command("catalog.md", "custom catalog body");
    let (status, list) = f.get("");
    assert_eq!(status, 200, "{list}");
    let list = list.as_array().unwrap();
    let review: Vec<_> = list
        .iter()
        .filter(|entry| entry["name"] == "/review:security")
        .collect();
    assert_eq!(review.len(), 1);
    assert_eq!(review[0]["source"], "project");
    assert_eq!(review[0]["description"], "Security: review");
    assert_eq!(review[0]["argument_hint"], "<area> [level]");
    assert_eq!(review[0]["agent"], "reviewer");
    assert_eq!(review[0]["model"], "route:analysis");
    assert!(review[0]["path"]
        .as_str()
        .unwrap()
        .ends_with("review/security.md"));
    assert!(list
        .iter()
        .any(|entry| entry["name"] == "/ops:report" && entry["source"] == "global"));
    for name in ["/stop", "/dispatch"] {
        let entries: Vec<_> = list.iter().filter(|entry| entry["name"] == name).collect();
        assert_eq!(entries.len(), 1, "{name}");
        assert_eq!(entries[0]["source"], "builtin");
        assert!(entries[0]["conflict"]
            .as_str()
            .unwrap()
            .contains("cannot override"));
    }
    let dispatch = f
        .controller
        .chat(&f.project, None, "/dispatch", None, None)
        .unwrap();
    assert_eq!(
        dispatch.actions,
        [harness::orchestrator::OrchestratorAction::Dispatch]
    );
    assert_eq!(f.get("/review%3Asecurity").1["body"], "Project body\n");
    assert_eq!(f.get("/%2Fops%3Areport").1["body"], "global report");
    assert_eq!(f.get("/absent").0, 404);
    assert_eq!(f.get("/catalog").1["body"], "custom catalog body");
    f.command("review/security.md", "updated body");
    assert_eq!(f.get("/review:security").1["body"], "updated body");
    fs::remove_file(f.repo.root.join(".entropy/commands/review/security.md")).unwrap();
    assert_eq!(f.get("/review:security").1["body"], "global body");
}

#[test]
fn a_command_selects_agent_and_model_and_sends_only_the_expanded_user_turn() {
    let f = Fixture::new("m65-chat");
    let (provider, seen) = provider(&f, 2);
    f.controller
        .agents
        .upsert(&AgentDefinition {
            name: "reviewer".into(),
            scope: AgentScope::Project(f.project.clone()),
            soul_md: String::new(),
            system_prompt: "Reviewer-specific system instructions.".into(),
            model: String::new(),
            planner_model: None,
            editor_model: None,
            tool_allow: vec!["read".into()],
        })
        .unwrap();
    f.controller
        .routes
        .upsert(&ModelRoute {
            key: "analysis".into(),
            project_id: Some(f.project.clone()),
            primary: ModelTarget {
                provider_id: provider.clone(),
                model: "routed-model".into(),
            },
            fallbacks: vec![],
        })
        .unwrap();
    f.command("check.md", "---\nagent: reviewer\nmodel: route:analysis\n---\nReview $1 and $2. Raw: $ARGUMENTS\nData: @notes.txt");
    write(&f.repo.root.join("notes.txt"), "PROJECT-DATA");
    let session = f
        .controller
        .sessions
        .create("orchestrator", &f.project, "chat")
        .unwrap();
    let input = r#"/check "two words" 'more args'"#;
    let result = f
        .controller
        .chat(
            &f.project,
            Some(&session.id),
            input,
            Some("unused-provider"),
            None,
        )
        .unwrap();
    assert_eq!(result.error, None);
    assert_eq!(result.commands, ["/check"]);
    assert_eq!(result.text, "Finished.");

    f.command(
        "direct.md",
        &format!("---\nmodel: {provider}\n---\nDirect model"),
    );
    let result = f
        .controller
        .chat(&f.project, None, "/direct", None, Some("analysis"))
        .unwrap();
    assert_eq!(result.text, "Finished.");
    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0]["model"], "routed-model");
    assert_eq!(requests[1]["model"], "default-model");
    assert!(requests[0]["messages"][0]["content"]
        .as_str()
        .unwrap()
        .contains("Reviewer-specific system instructions."));
    assert!(!requests[1]["messages"][0]["content"]
        .as_str()
        .unwrap()
        .contains("Reviewer-specific"));
    assert_eq!(
        user_message(&requests[0]),
        "Review two words and more args. Raw: \"two words\" 'more args'\nData: PROJECT-DATA"
    );
    let transcript = f.controller.sessions.transcript(&session.id).unwrap();
    assert_eq!(transcript[0].role, "user");
    assert_eq!(transcript[0].text, input);
    assert!(transcript
        .iter()
        .any(|entry| entry.role == "system" && entry.text.contains("/check")));
    assert!(!transcript
        .iter()
        .any(|entry| entry.text.contains("PROJECT-DATA")));
    let traces = f.controller.traces.list().unwrap();
    assert!(traces
        .iter()
        .any(|trace| trace.agent == "reviewer" && trace.goal == input));
    assert!(!traces
        .iter()
        .any(|trace| trace.goal.contains("PROJECT-DATA")));
}

#[test]
fn includes_cannot_escape_the_project_or_exceed_32_kib() {
    let f = Fixture::new("m65-files");
    let _ = provider(&f, 0);
    let outside = f.state.join("outside.txt");
    write(&outside, "PRIVATE-DATA");
    write(&f.repo.root.join("large.txt"), &"x".repeat(32 * 1024 + 1));
    std::os::unix::fs::symlink(&outside, f.repo.root.join("linked.txt")).unwrap();
    for (body, error) in [
        ("@../outside.txt".to_string(), "project root"),
        (format!("@{}", outside.display()), "project root"),
        ("@linked.txt".to_string(), "project root"),
        ("@large.txt".to_string(), "32768 bytes"),
    ] {
        f.command("include.md", &body);
        let result = f
            .controller
            .chat(&f.project, None, "/include", None, None)
            .unwrap();
        assert!(
            result
                .error
                .as_deref()
                .is_some_and(|reason| reason.contains(error)),
            "{body}: {result:?}"
        );
        assert!(!result.text.contains("PRIVATE-DATA"));
    }
}

fn shell_policy(f: &Fixture, permission: ToolPermission) {
    f.controller
        .permissions
        .set(
            "orchestrator",
            &PermissionSet {
                default: ToolPermission::Allow,
                order: None,
                rules: vec![ToolRule::legacy("managed_shell", permission)],
            },
        )
        .unwrap();
}

#[test]
fn tool_text_custom_command_shell_preview_escapes_invisible_output() {
    let f = Fixture::new("m65-shell-preview");
    let (_, seen) = provider(&f, 1);
    shell_policy(&f, ToolPermission::Allow);
    f.command(
        "shell.md",
        "before\n!`printf 'café\\342\\200\\256ไทย\\tend\\n'`\nafter",
    );
    let result = f
        .controller
        .chat(&f.project, None, "/shell", None, None)
        .unwrap();
    assert!(result.error.is_none(), "{result:?}");
    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let prompt = user_message(&requests[0]);
    assert!(prompt.contains("café\\u202eไทย\tend\n"), "{prompt:?}");
    assert!(!prompt.contains('\u{202e}'));
}

#[test]
fn managed_shell_output_is_inlined_and_bounded_after_approval() {
    let f = Fixture::new("m65-shell");
    let (_, seen) = provider(&f, 1);
    shell_policy(&f, ToolPermission::Ask);
    f.command(
        "shell.md",
        "Preamble\n!`printf 'SHELL-MARKER:'; printf '%9000s' tail`\nEnd",
    );
    let (approved, answered) = std::sync::mpsc::channel();
    let (resolved, decision) = std::sync::mpsc::channel();
    let controller = Arc::clone(&f.controller);
    let project = f.project.clone();
    let turn = std::thread::spawn(move || {
        controller.chat_streaming(&project, None, "/shell", None, None, &mut |event| {
            if let ChatEvent::AwaitingApproval {
                request_id,
                name,
                resources,
                remember_options,
                ..
            } = event
            {
                assert_eq!(name, "managed_shell");
                assert_eq!(resources.len(), 2);
                assert_eq!(
                    resources[0].command.as_deref(),
                    Some("printf 'SHELL-MARKER:'")
                );
                assert!(remember_options.contains(&harness::tool_permissions::Remember::Project));
                approved.send(request_id).unwrap();
            } else if let ChatEvent::ApprovalResolved {
                request_id, state, ..
            } = event
            {
                resolved.send((request_id, state)).unwrap();
            } else if let ChatEvent::ToolResult { output, .. } = event {
                assert!(
                    !output.contains("SHELL-MARKER"),
                    "expansion must not stream to chat"
                );
            }
        })
    });
    let id = answered.recv_timeout(TEST_WAIT).unwrap();
    assert!(!turn.is_finished());
    assert!(seen.lock().unwrap().is_empty());
    assert_eq!(f.controller.permissions.pending(None).unwrap()[0].id, id);
    f.controller.permissions.approve(&id).unwrap();
    let result = turn.join().unwrap().unwrap();
    assert_eq!(decision.try_recv().unwrap(), (id, "approved".into()));
    assert_eq!(result.error, None);
    let requests = seen.lock().unwrap();
    let text = user_message(&requests[0]);
    let output = text
        .strip_prefix("Preamble\n")
        .unwrap()
        .strip_suffix("\nEnd")
        .unwrap();
    assert!(output.contains("SHELL-MARKER:"), "{output}");
    assert!(output.contains("[output truncated]"));
    assert!(output.len() <= 8 * 1024);
    assert!(!output.contains("tail"));
}

#[test]
fn denied_managed_shell_does_not_run_and_reports_an_error() {
    let f = Fixture::new("m65-denied");
    let (_, seen) = provider(&f, 0);
    shell_policy(&f, ToolPermission::Deny);
    f.command("shell.md", "!`printf 'DO NOT RUN'`");
    let result = f
        .controller
        .chat(&f.project, None, "/shell", None, None)
        .unwrap();
    assert!(result.error.unwrap().contains("managed_shell is denied"));
    assert!(f.controller.permissions.pending(None).unwrap().is_empty());
    assert!(seen.lock().unwrap().is_empty());
}

#[test]
fn denied_command_pattern_blocks_shell_expansion_before_inference() {
    let f = Fixture::new("m67-command-expansion");
    let (_, seen) = provider(&f, 1);
    let set = serde_json::from_value(
        serde_json::json!({"default":"allow","order":"last_match","rules":[
            {"tool":"managed_shell","command":"git push*","permission":"deny"}
        ]}),
    )
    .unwrap();
    f.controller.permissions.set("orchestrator", &set).unwrap();
    f.command("shell.md", "!`git push`");
    let result = f
        .controller
        .chat(&f.project, None, "/shell", None, None)
        .unwrap();
    assert!(result
        .error
        .is_some_and(|err| err.contains("managed_shell is denied")));
    assert!(seen.lock().unwrap().is_empty());
}
