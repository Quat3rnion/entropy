use harness::{controller::Controller, server::Api};
use serde_json::{json, Value};
use std::sync::Arc;

#[cfg(target_os = "linux")]
use {
    harness::{
        agent::{
            AgentLoop, InferenceRouter, ModelResponse, ProjectPolicy, RunOptions, ScriptedModel,
            ToolCall,
        },
        fixture::DisposableRepo,
        sessions::SessionStatus,
        tools::{InteractionContext, ToolContext, ToolRegistry, ToolServices},
        workspace::Workspace,
    },
    std::{
        os::unix::fs::PermissionsExt,
        thread,
        time::{Duration, Instant},
    },
};

fn request(api: &Api, method: &str, path: &str, payload: Value, token: Option<&str>) -> Value {
    let (code, body) = api.handle_with_auth(method, path, &payload.to_string(), token);
    assert_eq!(code, 200, "{method} {path}: {body}");
    serde_json::from_str(&body).unwrap()
}

#[test]
fn status_exposes_defaults_and_persists_operator_capacity() {
    let state = Controller::scratch("resource-guard-capacity");
    let controller = Arc::new(Controller::open_fixture(&state, 1).unwrap());
    let owner = controller
        .auth
        .setup_owner("resource-owner", "fixture-password")
        .unwrap()
        .unwrap();
    let api = Api::new(controller);
    let (code, body) = api.handle("GET", "/api/resources", "");
    assert_eq!(code, 200, "{body}");
    assert_eq!(
        api.handle("PUT", "/api/resources/build", r#"{"capacity":1}"#)
            .0,
        401
    );
    api.controller
        .auth
        .set_password(
            "resource-viewer",
            harness::auth::Role::Viewer,
            "fixture-password",
        )
        .unwrap();
    let viewer = api
        .controller
        .auth
        .authenticate("resource-viewer", "fixture-password")
        .unwrap()
        .unwrap();
    assert_eq!(
        api.handle_with_auth(
            "PUT",
            "/api/resources/build",
            r#"{"capacity":1}"#,
            Some(&viewer.token)
        )
        .0,
        403
    );
    assert_eq!(
        api.handle_with_auth(
            "PUT",
            "/api/resources/build",
            r#"{"capacity":0}"#,
            Some(&owner.token)
        )
        .0,
        400
    );
    let status: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        status["resources"],
        json!([
            {"name":"build","capacity":4,"builtin":true,"capacity_source":"default","holders":[],"queue":[],"history":[]},
            {"name":"docs","capacity":2,"builtin":true,"capacity_source":"default","holders":[],"queue":[],"history":[]},
            {"name":"gpu","capacity":1,"builtin":true,"capacity_source":"default","holders":[],"queue":[],"history":[]}
        ])
    );
    let (code, body) = api.handle_with_auth(
        "PUT",
        "/api/resources/test-db",
        r#"{"capacity":2}"#,
        Some(&owner.token),
    );
    assert_eq!(code, 200, "{body}");
    let mut settings = status["settings"].clone();
    settings["quiet_enabled"] = json!(false);
    settings["build_commands"] = json!(["cargo test"]);
    let (code, body) = api.handle_with_auth(
        "PUT",
        "/api/resources/settings",
        &settings.to_string(),
        Some(&owner.token),
    );
    assert_eq!(code, 200, "{body}");
    drop(api);
    let api = Api::new(Arc::new(Controller::open_fixture(&state, 1).unwrap()));
    let (_, body) = api.handle("GET", "/api/resources", "");
    let status: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(status["resources"][3]["name"], "test-db");
    assert_eq!(status["resources"][3]["capacity"], 2);
    assert_eq!(status["settings"]["quiet_enabled"], false);
    assert_eq!(status["settings"]["build_commands"], json!(["cargo test"]));
    assert_eq!(status["settings_source"]["build_commands"], "saved");
}

#[cfg(target_os = "linux")]
struct Workers {
    api: Arc<Api>,
    project: String,
    token: String,
}

#[cfg(target_os = "linux")]
impl Workers {
    fn new() -> Self {
        let state = Controller::scratch("resource-guard-workers");
        let c = Arc::new(Controller::open_fixture(&state, 4).unwrap());
        let project = c.board.create_project("Builds").unwrap().id;
        let token = c
            .auth
            .setup_owner("resource-owner", "fixture-password")
            .unwrap()
            .unwrap()
            .token;
        let api = Arc::new(Api::new(c));
        request(
            &api,
            "PUT",
            "/api/resources/build",
            json!({"capacity":1}),
            Some(&token),
        );
        Self {
            api,
            project,
            token,
        }
    }

    fn command(
        &self,
        repo: DisposableRepo,
        tool: &str,
        args: Value,
    ) -> (String, thread::JoinHandle<Result<String, String>>) {
        self.commands(repo, None, vec![(tool.to_owned(), args)])
    }

    fn commands(
        &self,
        repo: DisposableRepo,
        card: Option<String>,
        calls: Vec<(String, Value)>,
    ) -> (String, thread::JoinHandle<Result<String, String>>) {
        let c = self.api.controller.clone();
        let project = self.project.clone();
        let session = c
            .sessions
            .create("fixture", &project, "Resource guard fixture")
            .unwrap()
            .id;
        let recorded = session.clone();
        (
            session,
            thread::spawn(move || {
                c.sessions
                    .append(&recorded, "user", "Use the resource guard")
                    .unwrap();
                let boundary = c.sessions.transcript(&recorded).unwrap()[0].index;
                let ctx = ToolContext {
                    root: repo.root.clone(),
                    workspace: Arc::new(Workspace::new(repo.root.clone())),
                    card_id: recorded.clone(),
                    owner: "fixture".into(),
                    services: ToolServices {
                        agent: Some(recorded.clone()),
                        project: Some(project.clone()),
                        state_dir: Some(c.dir.clone()),
                        ..ToolServices::default()
                    },
                    board: Some(c.board.clone()),
                    journal: None,
                };
                let model = ScriptedModel::new(
                    calls
                        .into_iter()
                        .enumerate()
                        .map(|(index, (name, arguments))| {
                            ModelResponse::ToolCalls(vec![ToolCall {
                                id: format!("call-{index}"),
                                name,
                                arguments,
                            }])
                        })
                        .chain([ModelResponse::Text("Done".into())])
                        .collect(),
                );
                AgentLoop::new(
                    InferenceRouter::new(vec![Box::new(model)]),
                    ToolRegistry::builtins(),
                )
                .run_with(
                    "Use the resource guard",
                    ProjectPolicy::scripted(),
                    &ctx,
                    RunOptions {
                        sessions: Some(&c.sessions),
                        session_id: Some(&recorded),
                        initial_user_recorded: true,
                        interactions: Some(InteractionContext {
                            controller: &c,
                            card_id: card.as_deref(),
                            session_id: Some(&recorded),
                        }),
                        tool_errors_to_model: true,
                        checkpoint: Some(harness::checkpoints::RunScope {
                            store: &c.checkpoints,
                            session: Some(&recorded),
                            card: None,
                            message_index: Some(boundary),
                        }),
                        ..Default::default()
                    },
                )
                .map(|steps| {
                    steps
                        .into_iter()
                        .filter(|step| step.tool.is_some())
                        .map(|step| step.result.output)
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .map_err(|err| err.to_string())
            }),
        )
    }

    fn snapshot(&self) -> Value {
        request(
            &self.api,
            "GET",
            "/api/resources",
            Value::Null,
            Some(&self.token),
        )["resources"][0]
            .clone()
    }

    fn wait_for(&self, field: &str, session: &str) -> Value {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let snapshot = self.snapshot();
            if let Some(row) = snapshot[field]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["session_id"] == session || row["run_id"] == session)
            {
                return row.clone();
            }
            assert!(
                Instant::now() < deadline,
                "Missing {session} in {field}: {snapshot}"
            );
            thread::sleep(Duration::from_millis(40));
        }
    }

    fn chat(&self, session: Option<&str>, input: &str) -> Value {
        request(
            &self.api,
            "POST",
            "/api/chat",
            json!({"project_id": self.project, "session_id": session, "input": input}),
            Some(&self.token),
        )
    }

    fn undo(&self, session: &str) {
        request(
            &self.api,
            "POST",
            &format!("/api/sessions/{session}/undo"),
            json!({}),
            Some(&self.token),
        );
    }
}

#[cfg(target_os = "linux")]
fn command_repo(script: &str) -> DisposableRepo {
    let repo = DisposableRepo::new("resource-command");
    repo.write("cargo", script);
    std::fs::set_permissions(repo.path("cargo"), std::fs::Permissions::from_mode(0o700)).unwrap();
    repo
}

#[cfg(target_os = "linux")]
fn blocked_build(output: &str) -> (DisposableRepo, std::path::PathBuf) {
    let repo = command_repo(&format!(
        "#!/bin/sh\nwhile test ! -e target/unblock; do sleep .05; done\nprintf '%s\\n' '{output}'\n"
    ));
    std::fs::create_dir(repo.path("target")).unwrap();
    let unblock = repo.path("target/unblock");
    (repo, unblock)
}

#[cfg(target_os = "linux")]
#[test]
fn automatic_build_slots_wait_fifo_behind_quiet_hold() {
    let w = Workers::new();
    let (first_repo, unblock) = blocked_build("first build");
    let quiet_repo = command_repo("#!/bin/sh\nprintf 'quiet host\\n'\n");
    let last_repo = command_repo("#!/bin/sh\nprintf 'last build\\n'\n");
    let (first, build) = w.command(
        first_repo,
        "managed_shell",
        json!({"command":"./cargo test"}),
    );
    w.wait_for("holders", &first);
    let (quiet, quiet_run) = w.command(
        quiet_repo,
        "resource_run",
        json!({"resource":"build","exclusive":true,"command":"./cargo marker"}),
    );
    let q = w.wait_for("queue", &quiet);
    assert_eq!(q["position"], 1);
    assert_eq!(q["exclusive"], true);
    let (third, next) = w.command(
        last_repo,
        "managed_shell",
        json!({"command":"./cargo test"}),
    );
    assert_eq!(w.wait_for("queue", &third)["position"], 2);
    std::fs::write(unblock, "").unwrap();
    assert!(build.join().unwrap().unwrap().contains("first build"));
    assert!(quiet_run.join().unwrap().unwrap().contains("quiet host"));
    assert!(next.join().unwrap().unwrap().contains("last build"));
    let done = w.snapshot();
    let history = done["history"].as_array().unwrap();
    assert_eq!(
        history
            .iter()
            .map(|r| r["session_id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [&third, &quiet, &first]
    );
    assert!(history[0]["granted_at"].as_str().unwrap() >= history[1]["ended_at"].as_str().unwrap());
    assert!(history[1]["granted_at"].as_str().unwrap() >= history[2]["ended_at"].as_str().unwrap());
    let entries = w.api.controller.sessions.transcript(&third).unwrap();
    let tool = entries.iter().find(|e| e.role == "tool").unwrap();
    let data: Value = serde_json::from_str(&tool.text).unwrap();
    assert_eq!(data["resource_wait"]["resource"], "build");
    assert!(data["resource_wait"]["waited_seconds"].as_u64().unwrap() > 0);
}

#[cfg(target_os = "linux")]
#[test]
fn review_checkpoint_preserves_edits_made_in_queue() {
    let w = Workers::new();
    let (first_repo, unblock) = blocked_build("first");
    let (first, hold) = w.command(
        first_repo,
        "managed_shell",
        json!({"command":"./cargo test"}),
    );
    w.wait_for("holders", &first);
    let repo = command_repo("#!/bin/sh\nprintf 'command\\n'\n");
    let path = repo.path("operator.txt");
    std::fs::write(&path, "before").unwrap();
    let (second, build) = w.command(repo, "managed_shell", json!({"command":"./cargo test"}));
    w.wait_for("queue", &second);
    std::fs::write(&path, "operator edit").unwrap();
    std::fs::write(unblock, "").unwrap();
    hold.join().unwrap().unwrap();
    assert!(build.join().unwrap().unwrap().contains("command"));
    let checkpoints = request(
        &w.api,
        "GET",
        &format!("/api/checkpoints?session={second}"),
        Value::Null,
        Some(&w.token),
    );
    assert_eq!(checkpoints[0]["changed"], json!([]), "{checkpoints}");
}

#[cfg(target_os = "linux")]
#[test]
fn review_heavy_edit_formatter_wait_preserves_operator_edit_on_undo() {
    let w = Workers::new();
    let mut settings =
        request(&w.api, "GET", "/api/resources", Value::Null, Some(&w.token))["settings"].clone();
    settings["build_commands"]
        .as_array_mut()
        .unwrap()
        .push(json!("rustfmt"));
    request(
        &w.api,
        "PUT",
        "/api/resources/settings",
        settings,
        Some(&w.token),
    );
    let (first_repo, unblock) = blocked_build("first");
    let (first, hold) = w.command(
        first_repo,
        "managed_shell",
        json!({"command":"./cargo test"}),
    );
    w.wait_for("holders", &first);

    let repo = DisposableRepo::new("resource-formatter");
    repo.write("Cargo.toml", "[package]\nedition = '2021'\n");
    repo.write("app.rs", "fn main() {}\n");
    repo.write("operator.txt", "before\n");
    harness::git_projects::locate(
        &w.api.controller.board,
        &w.project,
        repo.root.to_str().unwrap(),
    )
    .unwrap();
    let (session, format) = w.command(
        DisposableRepo::wrap(repo.root.clone()),
        "attributed_edit",
        json!({"path":"app.rs","after":"fn main(){println!(\"hello\");}\n"}),
    );
    w.wait_for("queue", &session);
    repo.write("operator.txt", "human edit\n");
    std::fs::write(unblock, "").unwrap();
    hold.join().unwrap().unwrap();
    let output = format.join().unwrap().unwrap();
    assert!(output.contains("formatted with rustfmt"), "{output}");
    request(
        &w.api,
        "POST",
        &format!("/api/sessions/{session}/undo"),
        json!({}),
        Some(&w.token),
    );
    assert_eq!(
        std::fs::read_to_string(repo.path("app.rs")).unwrap(),
        "fn main() {}\n"
    );
    assert_eq!(
        std::fs::read_to_string(repo.path("operator.txt")).unwrap(),
        "human edit\n"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn review_repeated_identical_edits_each_get_their_own_formatter_ticket() {
    let w = Workers::new();
    let mut settings =
        request(&w.api, "GET", "/api/resources", Value::Null, Some(&w.token))["settings"].clone();
    settings["build_commands"]
        .as_array_mut()
        .unwrap()
        .push(json!("rustfmt"));
    request(
        &w.api,
        "PUT",
        "/api/resources/settings",
        settings,
        Some(&w.token),
    );
    let repo = DisposableRepo::new("resource-formatter-repeat");
    repo.write("Cargo.toml", "[package]\nedition = '2021'\n");
    repo.write("app.rs", "fn main() {}\n");
    harness::git_projects::locate(
        &w.api.controller.board,
        &w.project,
        repo.root.to_str().unwrap(),
    )
    .unwrap();
    // Apply, revert, then apply the same edit again in one attempt.
    let apply = json!({"path":"app.rs","after":"fn main(){println!(\"hello\");}\n"});
    let revert = json!({"path":"app.rs","after":"fn main(){}\n"});
    let (_, run) = w.commands(
        DisposableRepo::wrap(repo.root.clone()),
        None,
        vec![
            ("attributed_edit".into(), apply.clone()),
            ("attributed_edit".into(), revert),
            ("attributed_edit".into(), apply),
        ],
    );
    let output = run.join().unwrap().unwrap();
    assert_eq!(
        output.matches("formatted with rustfmt").count(),
        3,
        "an edit landed unformatted: {output}"
    );
    assert_eq!(
        std::fs::read_to_string(repo.path("app.rs")).unwrap(),
        "fn main() {\n    println!(\"hello\");\n}\n"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn review_shell_formatter_wait_preserves_operator_edit_on_undo() {
    assert_chat_formatter_wait_preserves_operator_edit(None);
}

#[cfg(target_os = "linux")]
#[test]
fn review_inline_shell_formatter_wait_preserves_operator_edit_on_undo() {
    assert_chat_formatter_wait_preserves_operator_edit(Some("managed_shell"));
}

#[cfg(target_os = "linux")]
#[test]
fn review_inline_edit_formatter_wait_preserves_operator_edit_on_undo() {
    assert_chat_formatter_wait_preserves_operator_edit(Some("attributed_edit"));
}

#[cfg(target_os = "linux")]
fn assert_chat_formatter_wait_preserves_operator_edit(inline: Option<&'static str>) {
    let w = Arc::new(Workers::new());
    let mut settings =
        request(&w.api, "GET", "/api/resources", Value::Null, Some(&w.token))["settings"].clone();
    settings["build_commands"] = json!(["cargo test", "rustfmt"]);
    request(
        &w.api,
        "PUT",
        "/api/resources/settings",
        settings,
        Some(&w.token),
    );
    let (first_repo, unblock) = blocked_build("first");
    let (first, hold) = w.command(
        first_repo,
        "managed_shell",
        json!({"command":"./cargo test"}),
    );
    w.wait_for("holders", &first);
    let repo = DisposableRepo::new("resource-shell-formatter");
    repo.write("Cargo.toml", "[package]\nedition = '2021'\n");
    repo.write("app.rs", "fn main() {}\n");
    repo.write("operator.txt", "before\n");
    harness::git_projects::locate(
        &w.api.controller.board,
        &w.project,
        repo.root.to_str().unwrap(),
    )
    .unwrap();
    let args = if inline == Some("attributed_edit") {
        json!({"path":"app.rs","after":"fn main(){println!(\"hello\");}\n"})
    } else {
        json!({
            "command":"printf 'fn main(){println!(\"hello\");}\\n' > app.rs",
            "allowed":["app.rs"],
        })
    };
    let (session, run) = if let Some(tool) = inline {
        let id = w
            .api
            .controller
            .sessions
            .create("fixture", &w.project, "Inline format")
            .unwrap()
            .id;
        let w = w.clone();
        let session = id.clone();
        (
            id,
            thread::spawn(move || {
                Ok(w.chat(Some(&session), &format!("@{tool} {args}"))
                    .to_string())
            }),
        )
    } else {
        w.command(
            DisposableRepo::wrap(repo.root.clone()),
            "managed_shell",
            args,
        )
    };
    w.wait_for("queue", &session);
    repo.write("operator.txt", "human edit\n");
    std::fs::write(unblock, "").unwrap();
    hold.join().unwrap().unwrap();
    let output = run.join().unwrap().unwrap();
    assert!(output.contains("formatted with rustfmt"), "{output}");
    assert!(std::fs::read_to_string(repo.path("app.rs"))
        .unwrap()
        .contains("hello"));
    w.undo(&session);
    assert_eq!(
        std::fs::read_to_string(repo.path("app.rs")).unwrap(),
        "fn main() {}\n"
    );
    assert_eq!(
        std::fs::read_to_string(repo.path("operator.txt")).unwrap(),
        "human edit\n"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn review_inline_edit_without_resource_wait_has_undo() {
    let w = Workers::new();
    let repo = DisposableRepo::new("resource-inline-edit");
    repo.write("notes.txt", "start\n");
    harness::git_projects::locate(
        &w.api.controller.board,
        &w.project,
        repo.root.to_str().unwrap(),
    )
    .unwrap();
    let session = w
        .api
        .controller
        .sessions
        .create("fixture", &w.project, "Inline edit")
        .unwrap()
        .id;
    let result = w.chat(
        Some(&session),
        r#"@attributed_edit {"path":"notes.txt","after":"edited\n"}"#,
    );
    assert!(
        result["text"]
            .as_str()
            .unwrap()
            .contains("attributed_edit succeeded"),
        "{result}"
    );
    assert_eq!(
        std::fs::read_to_string(repo.path("notes.txt")).unwrap(),
        "edited\n"
    );
    w.undo(&session);
    assert_eq!(
        std::fs::read_to_string(repo.path("notes.txt")).unwrap(),
        "start\n"
    );
}

/// `ast` writes the workspace but is not a resource-guarded tool, so its
/// inline call has no `ToolRun`. Its undo checkpoint must not depend on one.
#[cfg(target_os = "linux")]
#[test]
fn inline_ast_rewrite_outside_the_guard_has_undo() {
    let w = Workers::new();
    let repo = DisposableRepo::new("resource-inline-ast");
    repo.write("calc.rs", "fn add(a: i32) -> i32 { a }\n");
    harness::git_projects::locate(
        &w.api.controller.board,
        &w.project,
        repo.root.to_str().unwrap(),
    )
    .unwrap();
    let session = w
        .api
        .controller
        .sessions
        .create("fixture", &w.project, "Inline ast")
        .unwrap()
        .id;
    let result = w.chat(
        Some(&session),
        r#"@ast {"action":"rewrite","pattern":"fn add($$$P) -> i32 { $$$B }","rewrite":"fn add_checked($$$P) -> i32 { $$$B }","lang":"rs","glob":"calc.rs","apply":true}"#,
    );
    assert!(
        result["text"].as_str().unwrap().contains("ast succeeded"),
        "{result}"
    );
    assert!(std::fs::read_to_string(repo.path("calc.rs"))
        .unwrap()
        .contains("add_checked"));
    w.undo(&session);
    assert_eq!(
        std::fs::read_to_string(repo.path("calc.rs")).unwrap(),
        "fn add(a: i32) -> i32 { a }\n"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn review_custom_command_shell_wait_preserves_operator_edit_on_undo() {
    let w = Arc::new(Workers::new());
    let (first_repo, unblock) = blocked_build("first");
    let (first, hold) = w.command(
        first_repo,
        "managed_shell",
        json!({"command":"./cargo test"}),
    );
    w.wait_for("holders", &first);
    let repo = command_repo("#!/bin/sh\nprintf 'custom command ran\\n'\n");
    std::fs::create_dir_all(repo.path(".entropy/commands")).unwrap();
    repo.write(
        ".entropy/commands/queued.md",
        "Expand the shell output: !`./cargo test`\n",
    );
    repo.write("operator.txt", "before\n");
    harness::git_projects::locate(
        &w.api.controller.board,
        &w.project,
        repo.root.to_str().unwrap(),
    )
    .unwrap();
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    w.api
        .controller
        .providers
        .create(
            "fixture",
            harness::provider_config::ProviderKind::Local,
            "fixture",
            Some(&format!("http://{}", server.server_addr())),
            harness::provider_config::AuthSource::None,
        )
        .unwrap();
    let model = thread::spawn(move || {
        let response = server
            .recv_timeout(Duration::from_secs(40))
            .unwrap()
            .unwrap();
        response
            .respond(tiny_http::Response::from_string(
                r#"{"choices":[{"message":{"role":"assistant","content":"Done."}}]}"#,
            ))
            .unwrap();
    });
    let session = w
        .api
        .controller
        .sessions
        .create("orchestrator", &w.project, "Custom command")
        .unwrap()
        .id;
    let run = {
        let w = w.clone();
        let session = session.clone();
        thread::spawn(move || w.chat(Some(&session), "/queued"))
    };
    w.wait_for("queue", &session);
    repo.write("operator.txt", "human edit\n");
    std::fs::write(unblock, "").unwrap();
    hold.join().unwrap().unwrap();
    let outcome = run.join().unwrap();
    model.join().unwrap();
    assert!(outcome["error"].is_null(), "{outcome}");
    w.undo(&session);
    assert_eq!(
        std::fs::read_to_string(repo.path("operator.txt")).unwrap(),
        "human edit\n"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn review_sessionless_chats_use_both_build_slots() {
    let w = Arc::new(Workers::new());
    request(
        &w.api,
        "PUT",
        "/api/resources/build",
        json!({"capacity":2}),
        Some(&w.token),
    );
    let (repo, unblock) = blocked_build("sessionless build ran");
    harness::git_projects::locate(
        &w.api.controller.board,
        &w.project,
        repo.root.to_str().unwrap(),
    )
    .unwrap();
    let other = w
        .api
        .controller
        .board
        .create_project("Other build")
        .unwrap()
        .id;
    let (other_repo, unblock_other) = blocked_build("sessionless build ran");
    harness::git_projects::locate(
        &w.api.controller.board,
        &other,
        other_repo.root.to_str().unwrap(),
    )
    .unwrap();
    let build = |w: Arc<Workers>, project: String| {
        thread::spawn(move || {
            request(
                &w.api,
                "POST",
                "/api/chat",
                json!({"project_id":project,"input":"@managed_shell {\"command\":\"./cargo test\"}"}),
                Some(&w.token),
            )
        })
    };
    let first = build(w.clone(), w.project.clone());
    let deadline = Instant::now() + Duration::from_secs(30);
    while w.snapshot()["holders"].as_array().unwrap().is_empty() {
        assert!(
            Instant::now() < deadline,
            "first build never acquired a slot"
        );
        thread::sleep(Duration::from_millis(40));
    }
    let second = build(w.clone(), other);
    let deadline = Instant::now() + Duration::from_secs(20);
    let owners = loop {
        let holders = w.snapshot()["holders"].as_array().unwrap().clone();
        if holders.len() == 2 || second.is_finished() || Instant::now() >= deadline {
            break holders;
        }
        thread::sleep(Duration::from_millis(40));
    };
    std::fs::write(unblock, "").unwrap();
    std::fs::write(unblock_other, "").unwrap();
    let first = first.join().unwrap();
    let second = second.join().unwrap();
    assert_eq!(owners.len(), 2, "{first}\n{second}");
    assert_ne!(owners[0]["run_id"], owners[1]["run_id"]);
    // The unique resource owner must not become terminal state or memory scope.
    let leaked: i64 = rusqlite::Connection::open(w.api.controller.dir.join("terminals.db"))
        .and_then(|db| {
            db.query_row(
                "SELECT count(*) FROM terminal_states WHERE session LIKE 'chat-%'",
                [],
                |row| row.get(0),
            )
        })
        .unwrap_or(0);
    assert_eq!(leaked, 0, "sessionless chats leaked terminal rows");
    for outcome in [first, second] {
        assert!(
            outcome.to_string().contains("sessionless build ran"),
            "{outcome}"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn review_recipe_check_reads_operator_edit_after_slot_wait() {
    recipe_check_with_resource_wait(false);
}

#[cfg(target_os = "linux")]
#[test]
fn review_block_form_stops_sessionless_recipe_check() {
    recipe_check_with_resource_wait(true);
}

#[cfg(target_os = "linux")]
fn recipe_check_with_resource_wait(block: bool) {
    let w = Arc::new(Workers::new());
    let (first_repo, unblock) = blocked_build("first");
    let (first, hold) = w.command(
        first_repo,
        "managed_shell",
        json!({"command":"./cargo test"}),
    );
    w.wait_for("holders", &first);
    let repo = command_repo(if block {
        "#!/bin/sh\nwhile test ! -e target/finish; do sleep .05; done\ncat operator.txt\n"
    } else {
        "#!/bin/sh\ncat operator.txt\n"
    });
    if block {
        std::fs::create_dir(repo.path("target")).unwrap();
    }
    repo.write("operator.txt", "before\n");
    std::fs::create_dir_all(repo.path(".entropy/recipes")).unwrap();
    repo.write(
        ".entropy/recipes/queued.toml",
        r#"
name = "queued"
version = 1
description = "Run a queued check"
agent = "orchestrator"
prompt = "Run the check"
tools = ["managed_shell"]
[checks]
read = "./cargo test"
"#,
    );
    harness::git_projects::locate(
        &w.api.controller.board,
        &w.project,
        repo.root.to_str().unwrap(),
    )
    .unwrap();
    let controller = &w.api.controller;
    controller
        .permissions
        .set(
            "orchestrator",
            &harness::tool_permissions::PermissionSet::new(
                harness::tool_permissions::ToolPermission::Allow,
            ),
        )
        .unwrap();
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    controller
        .providers
        .create(
            "fixture",
            harness::provider_config::ProviderKind::Local,
            "fixture",
            Some(&format!("http://{}", server.server_addr())),
            harness::provider_config::AuthSource::None,
        )
        .unwrap();
    let model = thread::spawn(move || {
        let response = server
            .recv_timeout(Duration::from_secs(40))
            .unwrap()
            .unwrap();
        response
            .respond(tiny_http::Response::from_string(
                r#"{"choices":[{"message":{"role":"assistant","content":"Done."}}]}"#,
            ))
            .unwrap();
    });
    let recipe = {
        let w = w.clone();
        thread::spawn(move || {
            let (code, result) = w.api.handle_with_auth(
                "POST",
                &format!("/api/projects/{}/recipes/queued/run", w.project),
                "{}",
                Some(&w.token),
            );
            assert_eq!(code, 201, "{result}");
            serde_json::from_str::<Value>(&result).unwrap()
        })
    };
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let snapshot = w.snapshot();
        if snapshot["queue"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["tool_call_id"] == "check:read")
        {
            break;
        }
        assert!(
            Instant::now() < deadline && !recipe.is_finished(),
            "recipe check did not queue: {snapshot}"
        );
        thread::sleep(Duration::from_millis(40));
    }
    repo.write("operator.txt", "human edit\n");
    std::fs::write(unblock, "").unwrap();
    hold.join().unwrap().unwrap();
    if block {
        let deadline = Instant::now() + Duration::from_secs(30);
        let held = loop {
            let snapshot = w.snapshot();
            if let Some(ticket) = snapshot["holders"]
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["tool_call_id"] == "check:read")
            {
                break ticket.clone();
            }
            assert!(
                Instant::now() < deadline && !recipe.is_finished(),
                "recipe check did not start: {snapshot}"
            );
            thread::sleep(Duration::from_millis(40));
        };
        assert!(held["session_id"].is_null(), "{held}");
        let card = held["card_id"].as_str().unwrap();
        let blocked = request(
            &w.api,
            "POST",
            &format!("/api/cards/{card}/block"),
            json!({"kind":"needs_input","reason":"Operator blocked fixture"}),
            Some(&w.token),
        );
        assert_eq!(blocked["status"], "blocked", "{blocked}");
        let state = w.snapshot()["holders"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == held["id"])
            .map(|t| t["state"].clone());
        std::fs::write(repo.path("target/finish"), "").unwrap();
        let result = recipe.join().unwrap();
        model.join().unwrap();
        assert_ne!(
            state,
            Some(json!("held")),
            "blocked card still holds build slot: {result}"
        );
        return;
    }
    let result = recipe.join().unwrap();
    model.join().unwrap();
    assert_eq!(
        result["outcome"]["checks"]["check:read"]["state"], "passed",
        "{result}"
    );
    assert!(
        result["outcome"]["checks"]["check:read"]["output"]
            .as_str()
            .unwrap()
            .contains("human edit"),
        "{result}"
    );
    assert_eq!(
        std::fs::read_to_string(repo.path("operator.txt")).unwrap(),
        "human edit\n"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn review_manual_hold_stops_non_build_command() {
    let w = Workers::new();
    let repo = command_repo("#!/bin/sh\nsleep 4\nprintf 'ran after deadline\\n'\n");
    let (_, run) = w.commands(
        repo,
        None,
        vec![
            (
                "resource_acquire".into(),
                json!({"resource":"gpu","max_hold_seconds":1}),
            ),
            ("managed_shell".into(), json!({"command":"./cargo marker"})),
        ],
    );
    let output = run.join().unwrap().unwrap();
    assert!(
        output.contains("exit 124") && !output.contains("ran after deadline"),
        "{output}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn review_timeout_drains_descendants_that_close_output_and_ignore_term() {
    let w = Workers::new();
    let _ = std::fs::remove_dir_all(w.api.controller.dir.join("profile-memory"));
    let root = DisposableRepo::new("resource-escape-witness");
    let witness = root.path("pid");
    request(
        &w.api,
        "PATCH",
        &format!("/api/projects/{}/settings", w.project),
        json!({"sandbox":{"mode":"off","network":"host"}}),
        Some(&w.token),
    );
    let command = format!(
        "trap 'exit 0' TERM; (trap '' TERM; exec sleep 120) </dev/null >/dev/null 2>&1 & \
         echo \"$!\" > '{}'; wait",
        witness.display()
    );
    let (_, run) = w.command(
        DisposableRepo::new("resource-term"),
        "resource_run",
        json!({"resource":"build","max_hold_seconds":5,"command":command}),
    );
    let output = run.join().unwrap().unwrap();
    assert!(output.contains("exit 124"), "{output}");
    let pid: i32 = std::fs::read_to_string(witness)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let alive = std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .is_ok_and(|s| !s.rsplit_once(") ").unwrap().1.starts_with('Z'));
    if alive {
        unsafe {
            libc::kill(pid, libc::SIGKILL);
        }
    }
    assert!(
        !alive,
        "descendant still running after the slot was released"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn review_pausing_card_stops_held_commands() {
    let w = Workers::new();
    let card = w
        .api
        .controller
        .board
        .create_card(&w.project, "Review pause", "", 0, &[])
        .unwrap();
    w.api.controller.board.ready(&card.id).unwrap();
    w.api.controller.board.mark_running(&card.id).unwrap();
    let (repo, unblock) = blocked_build("command survived pause");
    let (session, worker) = w.commands(
        repo,
        Some(card.id.clone()),
        vec![("managed_shell".into(), json!({"command":"./cargo test"}))],
    );
    w.wait_for("holders", &session);
    let status = request(
        &w.api,
        "POST",
        &format!("/api/cards/{}/move", card.id),
        json!({"status":"paused"}),
        Some(&w.token),
    );
    assert_eq!(status["status"], "paused");
    let after = w.snapshot();
    let stopped = ["holders", "history"].into_iter().any(|field| {
        after[field].as_array().unwrap().iter().any(|t| {
            t["session_id"] == session
                && matches!(t["state"].as_str(), Some("stopping" | "canceled"))
        })
    });
    let _ = std::fs::write(unblock, "");
    worker.join().unwrap().unwrap();
    assert!(stopped, "{after}");
}

#[cfg(target_os = "linux")]
#[test]
fn review_verifier_runs_with_its_own_build_ticket_after_manual_hold() {
    use harness::card_run::{run_card, CardRunPolicy};
    let w = Workers::new();
    let repo = command_repo("#!/bin/sh\ngrep -qx 'candidate' app.rs\n");
    repo.git_ok(&["add", "cargo"]);
    repo.git_ok(&["commit", "-qm", "Fixture verifier"]);
    harness::git_projects::locate(
        &w.api.controller.board,
        &w.project,
        repo.root.to_str().unwrap(),
    )
    .unwrap();
    request(
        &w.api,
        "PATCH",
        &format!("/api/projects/{}/settings", w.project),
        json!({"verification_command":"./cargo test"}),
        Some(&w.token),
    );
    let card = w
        .api
        .controller
        .board
        .create_card(&w.project, "Verify manual hold", "", 0, &[])
        .unwrap();
    let policy = CardRunPolicy {
        router_builder: Some(Box::new(|| {
            InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
                ModelResponse::ToolCalls(vec![ToolCall {
                    id: "hold".into(),
                    name: "resource_acquire".into(),
                    arguments: json!({"resource":"build","exclusive":true}),
                }]),
                ModelResponse::ToolCalls(vec![ToolCall {
                    id: "edit".into(),
                    name: "attributed_edit".into(),
                    arguments: json!({"path":"app.rs","after":"candidate\n"}),
                }]),
                ModelResponse::Text("Done".into()),
            ]))])
        })),
        ..Default::default()
    };
    let result = run_card(&w.api.controller, &card.id, &policy).unwrap();
    assert_eq!(result.checks["regression"], "passed", "{result:?}");
    let history = w.snapshot()["history"].as_array().unwrap().clone();
    assert!(
        history.iter().any(|t| t["exclusive"] == true
            && t["tool_call_id"] == "hold"
            && t["reason"] == "The model handed off to verification."),
        "{history:?}"
    );
    assert!(
        history
            .iter()
            .any(|t| t["exclusive"] == false && t["tool_call_id"].is_null()),
        "{history:?}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn stopping_waiter_does_not_start_its_command_and_max_hold_reports_124() {
    let w = Workers::new();
    let (slow_repo, unblock) = blocked_build("first build");
    let fast_repo = command_repo("#!/bin/sh\nprintf 'should not run\\n'\n");
    let (first, build) = w.command(
        slow_repo,
        "resource_run",
        json!({"resource":"build","command":"./cargo marker"}),
    );
    w.wait_for("holders", &first);
    let (waiting, waiter) = w.command(
        fast_repo,
        "managed_shell",
        json!({"command":"./cargo test"}),
    );
    w.wait_for("queue", &waiting);
    w.api
        .controller
        .sessions
        .set_status(&waiting, SessionStatus::Stopped)
        .unwrap();
    let canceled = w.wait_for("history", &waiting);
    assert_eq!(canceled["state"], "canceled");
    std::fs::write(unblock, "").unwrap();
    assert!(build.join().unwrap().unwrap().contains("first build"));
    assert!(!waiter.join().unwrap().unwrap().contains("should not run"));

    let timeout_repo = command_repo(
        "#!/bin/sh\ntrap 'echo stopped; exit 9' TERM\nsleep 60\nprintf 'should not finish\\n'\n",
    );
    let (held, build) = w.command(
        timeout_repo,
        "resource_run",
        json!({"resource":"build","max_hold_seconds":2,"command":"./cargo marker"}),
    );
    let outcome = build.join().unwrap().unwrap();
    assert!(outcome.contains("exit 124"), "{outcome}");
    assert!(!outcome.contains("should not finish"), "{outcome}");
    let expired = w.wait_for("history", &held);
    assert_eq!(expired["state"], "expired");
}

#[cfg(target_os = "linux")]
#[test]
fn restart_reclaims_crashed_holder_without_replaying() {
    const CRASH_STATE: &str = "ENTROPY_TEST_RESOURCE_CRASH_STATE";
    const CRASH_ROOT: &str = "ENTROPY_TEST_RESOURCE_CRASH_ROOT";
    if let (Some(state), Some(root)) = (std::env::var_os(CRASH_STATE), std::env::var_os(CRASH_ROOT))
    {
        let c = Controller::open_fixture(std::path::Path::new(&state), 1).unwrap();
        let _ = std::fs::remove_dir_all(c.dir.join("profile-memory"));
        let project = c.board.create_project("Crash fixture").unwrap().id;
        let api = Api::new(Arc::new(c));
        request(
            &api,
            "PATCH",
            &format!("/api/projects/{project}/settings"),
            json!({"sandbox":{"mode":"off","network":"host"}}),
            None,
        );
        let c = &api.controller;
        let root = std::path::PathBuf::from(root);
        let ctx = ToolContext {
            root: root.clone(),
            workspace: Arc::new(Workspace::new(root)),
            card_id: "crash-run".into(),
            owner: "fixture".into(),
            services: ToolServices {
                project: Some(project),
                resources: Some(c.resources.clone()),
                state_dir: Some(c.dir.clone()),
                ..ToolServices::default()
            },
            board: Some(c.board.clone()),
            journal: None,
        };
        ToolRegistry::builtins()
            .call(
                "managed_shell",
                &json!({"command":"./cargo test"}),
                &ctx,
                &harness::tools::ToolEgress {
                    policy: harness::tools::NetworkPolicy::Online,
                },
            )
            .unwrap();
        panic!("fixture process should be killed before the command returns");
    }
    let repo = command_repo("#!/bin/sh\nsleep 120 </dev/null >/dev/null 2>&1 &\necho \"$!\" > survivor\nprintf 'ran\\n' >> runs\nwait\n");
    // State cannot be a descendant of the worker checkout.
    let state_root = DisposableRepo::new("resource-crash-state");
    let state = state_root.path("state");
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "restart_reclaims_crashed_holder_without_replaying",
        ])
        .env(CRASH_STATE, &state)
        .env(CRASH_ROOT, &repo.root)
        .spawn()
        .unwrap();
    let timeout = Instant::now() + Duration::from_secs(120);
    while !repo.path("runs").exists()
        && Instant::now() < timeout
        && child.try_wait().unwrap().is_none()
    {
        thread::sleep(Duration::from_millis(40));
    }
    let killed = child.kill();
    let _ = child.wait().unwrap();
    killed.unwrap();
    assert_eq!(std::fs::read_to_string(repo.path("runs")).unwrap(), "ran\n");
    let api = Api::new(Arc::new(Controller::open_fixture(&state, 1).unwrap()));
    let status = request(&api, "GET", "/api/resources", Value::Null, None);
    let build = &status["resources"][0];
    assert_eq!(build["holders"], json!([]));
    assert_eq!(build["history"][0]["state"], "expired");
    assert!(build["history"][0]["reason"]
        .as_str()
        .unwrap()
        .contains("restarted"));
    let survivor = std::fs::read_to_string(repo.path("survivor")).unwrap();
    let stat = std::fs::read_to_string(format!("/proc/{}/stat", survivor.trim()));
    let alive = stat.is_ok_and(|s| !s.rsplit_once(") ").unwrap().1.starts_with('Z'));
    if alive {
        unsafe {
            libc::kill(survivor.trim().parse().unwrap(), libc::SIGKILL);
        }
    }
    assert!(!alive, "orphan still running: {survivor}");
    assert_eq!(std::fs::read_to_string(repo.path("runs")).unwrap(), "ran\n");
}
