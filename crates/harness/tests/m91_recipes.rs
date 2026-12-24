#[path = "support/docker.rs"]
mod docker_fixture;

use harness::{controller::Controller, fixture::DisposableRepo, server::Api};
use serde_json::{json, Value};
use std::sync::Arc;
use tiny_http::{Response, Server};

/// The limit of a wait for something that must come.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

const RECIPE: &str = r#"
name = "example"
version = 1
description = "Run a fixture"
agent = "orchestrator"
prompt = "Inspect {{item}}"
[parameters.item]
type = "string"
"#;

struct Fixture {
    controller: Arc<Controller>,
    project: String,
    repo: DisposableRepo,
}

#[test]
fn run_pins_definition_and_renders_typed_parameters() {
    let f = Fixture::new();
    let requests = f.provider();
    f.write("example", RECIPE);
    assert_eq!(
        f.call(
            "POST",
            &f.recipes("/example/run"),
            json!({"parameters":{"item":42}})
        )
        .0,
        400
    );
    let (status, body) = f.call(
        "POST",
        &f.recipes("/example/run"),
        json!({"parameters":{"item":"the report"}, "start":false}),
    );
    assert_eq!(status, 201, "{body}");
    let card = body["card"]["id"].as_str().unwrap();
    assert_eq!(body["card"]["recipe"]["version"], 1);
    assert_eq!(body["card"]["recipe"]["parameters"]["item"], "the report");
    assert_eq!(body["card"]["recipe"]["hash"].as_str().unwrap().len(), 64);
    f.write(
        "example",
        &RECIPE
            .replace("version = 1", "version = 2")
            .replace("Inspect", "Ignore"),
    );
    let (status, body) = f.call("POST", &format!("/api/cards/{card}/auto-run"), json!({}));
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["status"], "review", "{body}");
    assert_eq!(body["checks"]["checks"]["state"], "not_run");
    assert!(requests
        .recv_timeout(TEST_WAIT)
        .unwrap()
        .contains("Inspect the report"));
}

#[test]
fn a_recipe_waits_while_a_card_owns_the_same_checkout() {
    use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
    let repo = DisposableRepo::new("m91-shared-checkout");
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m91-shared"), 2).unwrap());
    let project = controller.board.create_project("recipe").unwrap().id;
    harness::git_projects::locate(&controller.board, &project, repo.root.to_str().unwrap())
        .unwrap();
    let f = Fixture {
        controller,
        project,
        repo,
    };
    f.write("example", RECIPE);
    let mut settings = f.controller.board.project_settings(&f.project).unwrap();
    settings.verification_command = Some("true".into());
    f.controller
        .board
        .set_project_settings(&f.project, &settings)
        .unwrap();
    let model = Server::http("127.0.0.1:0").unwrap();
    f.controller
        .providers
        .create_with_protocol(
            "fixture",
            ProviderKind::Local,
            "fixture",
            Some(&format!("http://{}", model.server_addr())),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    let card = f
        .controller
        .board
        .create_card(&f.project, "owns checkout", "", 0, &[])
        .unwrap();
    f.controller.board.ready(&card.id).unwrap();
    assert_eq!(
        f.call("POST", "/api/tick", json!({"project_id":f.project}))
            .1["reserved"],
        json!([card.id])
    );
    let request = model
        .recv_timeout(std::time::Duration::from_secs(60))
        .unwrap()
        .unwrap();
    let hash = f.reviewed_hash();
    let (status, schedule) = f.call(
        "POST",
        &f.recipes("/example/schedule"),
        json!({
            "parameters":{"item":"scheduled"}, "kind":{"type":"interval","seconds":60}, "hash":hash
        }),
    );
    assert_eq!(status, 201, "{schedule}");
    let schedule_id = schedule["id"].as_str().unwrap();
    let scheduled = f.controller.run_schedule(schedule_id).unwrap();
    assert!(
        scheduled.detail.starts_with("deferred:") && scheduled.detail.contains("shared checkout"),
        "{scheduled:?}"
    );
    assert!(f
        .controller
        .notifications
        .list(false)
        .unwrap()
        .iter()
        .any(|note| note.title == "Recipe schedule waiting"));
    let scheduled_card = f
        .controller
        .board
        .cards(&f.project)
        .unwrap()
        .into_iter()
        .find(|card| card.recipe.is_some())
        .unwrap();
    f.controller.board.cancel(&scheduled_card.id).unwrap();
    let (send, received) = std::sync::mpsc::channel();
    let recipe = std::thread::scope(|threads| {
        threads.spawn(|| {
            send.send(f.call(
                "POST",
                &f.recipes("/example/run"),
                json!({"parameters":{"item":"check"}}),
            ))
            .unwrap();
        });
        let result = received.recv_timeout(std::time::Duration::from_secs(5));
        if result.is_err() {
            if let Some(recipe) = model
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap()
            {
                recipe
                    .respond(Response::from_string(
                        r#"{"choices":[{"message":{"content":"done"}}]}"#,
                    ))
                    .unwrap();
            }
        }
        request
            .respond(Response::from_string(
                r#"{"choices":[{"message":{"content":"done"}}]}"#,
            ))
            .unwrap();
        let (status, body) =
            result.expect("recipe started inference while the other card owned the checkout");
        assert_eq!(status, 201, "{body}");
        assert_eq!(body["outcome"]["status"], "waiting_for_checkout", "{body}");
        assert_eq!(body["outcome"]["card_state"], "ready", "{body}");
        body["card"]["id"].as_str().unwrap().to_owned()
    });
    std::thread::scope(|threads| {
        threads.spawn(|| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
            loop {
                let outcomes = f.controller.auto_sweep().unwrap();
                if let Some(run) = outcomes
                    .iter()
                    .find(|run| run.card_id == recipe && run.status != "waiting_for_checkout")
                {
                    assert_eq!(run.status, "review", "{run:?}");
                    break;
                }
                assert!(std::time::Instant::now() < deadline, "recipe did not retry");
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
        });
        model
            .recv_timeout(std::time::Duration::from_secs(60))
            .unwrap()
            .unwrap()
            .respond(Response::from_string(
                r#"{"choices":[{"message":{"content":"done"}}]}"#,
            ))
            .unwrap();
    });
}

impl Fixture {
    fn new() -> Self {
        let controller =
            Arc::new(Controller::open_fixture(&Controller::scratch("m91"), 1).unwrap());
        let project = controller.board.create_project("m91").unwrap().id;
        let repo = DisposableRepo::new("m91-repo");
        harness::git_projects::locate(&controller.board, &project, repo.root.to_str().unwrap())
            .unwrap();
        Self {
            controller,
            project,
            repo,
        }
    }

    fn call(&self, method: &str, path: &str, payload: Value) -> (u16, Value) {
        self.auth(method, path, payload, None)
    }

    fn auth(&self, method: &str, path: &str, payload: Value, token: Option<&str>) -> (u16, Value) {
        let (status, body) = Api::new(self.controller.clone()).handle_with_auth(
            method,
            path,
            &payload.to_string(),
            token,
        );
        (status, serde_json::from_str(&body).unwrap())
    }

    fn recipes(&self, path: &str) -> String {
        format!("/api/projects/{}/recipes{path}", self.project)
    }

    /// The hash a client would display for the recipe as it is right now.
    fn reviewed_hash(&self) -> String {
        let (status, detail) = self.call("GET", &self.recipes("/example"), json!(null));
        assert_eq!(status, 200);
        detail["hash"].as_str().unwrap().to_owned()
    }

    fn write(&self, name: &str, source: &str) {
        let dir = self.repo.root.join(".entropy/recipes");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{name}.toml")), source).unwrap();
    }

    fn provider(&self) -> std::sync::mpsc::Receiver<String> {
        self.provider_answer(
            |_, prompt| json!({"content":format!("Output for {}", prompt.lines().next().unwrap())}),
        )
    }

    fn provider_answer(
        &self,
        respond: impl Fn(&Value, &str) -> Value + Send + 'static,
    ) -> std::sync::mpsc::Receiver<String> {
        use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
        let server = Server::http("127.0.0.1:0").unwrap();
        self.controller
            .providers
            .create_with_protocol(
                "fixture",
                ProviderKind::Local,
                "fixture",
                Some(&format!("http://{}", server.server_addr())),
                AuthSource::None,
                ProviderProtocol::OpenAI,
            )
            .unwrap();
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            while let Ok(mut req) = server.recv() {
                let body: Value = serde_json::from_reader(req.as_reader()).unwrap();
                let prompt = body["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|m| m["role"] == "user")
                    .unwrap()["content"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                if send.send(prompt.clone()).is_err() {
                    break;
                }
                let response = respond(&body, &prompt);
                req.respond(Response::from_string(
                    json!({"choices":[{"message":response}]}).to_string(),
                ))
                .unwrap();
            }
        });
        receive
    }

    fn allow_shell(&self) {
        use harness::tool_permissions::{PermissionSet, ToolPermission};
        self.controller
            .permissions
            .set("orchestrator", &PermissionSet::new(ToolPermission::Allow))
            .unwrap();
        let (status, body) = self.call(
            "PATCH",
            &format!("/api/projects/{}/settings", self.project),
            json!({"sandbox":{"mode":"off"}}),
        );
        assert_eq!(status, 200, "{body}");
    }
}

#[test]
fn validate_recipe_schema_and_reject_widening() {
    let f = Fixture::new();
    let path = f.recipes("/validate");
    let (status, body) = f.call("POST", &path, json!({"source":RECIPE}));
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["recipe"]["name"], "example");
    let bad = RECIPE.replace("type = \"string\"", "type = \"integer\"");
    assert_eq!(f.call("POST", &path, json!({"source":bad})).0, 400);
    let wider = RECIPE.replace(
        "[parameters.item]",
        "tools = ['managed_shell']\n[permissions]\nmanaged_shell = 'allow'\n[parameters.item]",
    );
    f.controller
        .permissions
        .set(
            "orchestrator",
            &harness::tool_permissions::PermissionSet::new(
                harness::tool_permissions::ToolPermission::Ask,
            ),
        )
        .unwrap();
    let (status, body) = f.call("POST", &path, json!({"source":wider}));
    assert_eq!(status, 400, "{body}");
    assert!(body.to_string().contains("widen"), "{body}");
}

#[test]
fn review_recipe_does_not_resend_after_offline() {
    use harness::provider_config::{AuthSource, ProviderKind};
    use std::time::Duration;
    let f = Fixture::new();
    f.write("example", RECIPE);
    let server = Server::http("127.0.0.1:0").unwrap();
    f.controller
        .providers
        .create(
            "hosted",
            ProviderKind::Hosted,
            "fixture",
            Some(&format!("http://{}", server.server_addr())),
            AuthSource::None,
        )
        .unwrap();
    std::thread::scope(|scope| {
        let run = scope.spawn(|| {
            f.call(
                "POST",
                &f.recipes("/example/run"),
                json!({"parameters":{"item":"test"}}),
            )
        });
        let mut first = server.recv_timeout(TEST_WAIT).unwrap().expect("first POST");
        std::io::copy(first.as_reader(), &mut std::io::sink()).unwrap();
        first
            .respond(
                Response::empty(503)
                    .with_header(tiny_http::Header::from_bytes("Retry-After", "2").unwrap()),
            )
            .unwrap();
        let mut settings = f.controller.board.project_settings(&f.project).unwrap();
        settings.offline = true;
        f.controller
            .board
            .set_project_settings(&f.project, &settings)
            .unwrap();
        let second = server.recv_timeout(Duration::from_secs(4)).unwrap();
        let sent = second.is_some();
        if let Some(second) = second {
            second
                .respond(Response::from_string(
                    r#"{"choices":[{"message":{"content":"unexpected"}}]}"#,
                ))
                .unwrap();
        }
        let (status, result) = run.join().unwrap();
        assert!(!sent, "recipe resent after Offline: {status} {result}");
        assert!(
            result.to_string().contains("policy changed"),
            "{status} {result}"
        );
    });
}

#[test]
fn sequence_and_parallel_branches_receive_outputs_and_join_before_the_next_step() {
    let f = Fixture::new();
    let requests = f.provider();
    let child = |name: &str| {
        RECIPE
            .replace("example", name)
            .replace("Inspect", &format!("Child {name}:"))
    };
    for name in ["first", "left", "right"] {
        f.write(name, &child(name));
    }
    let source = format!(
        r#"{RECIPE}
[[steps]]
id = "seq"
recipe = "first"
parameters = {{item = "{{{{item}}}}"}}

[[steps]]
id = "group"
parallel = [
  {{id = "one", recipe = "left", parameters = {{item = "{{{{item}}}}"}}}},
  {{id = "two", recipe = "right", parameters = {{item = "{{{{item}}}}"}}}},
]

[[steps]]
id = "join"
prompt = "Join {{{{item}}}}"
"#
    );
    f.write("example", &source);
    let (status, body) = f.call(
        "POST",
        &f.recipes("/example/run"),
        json!({"parameters":{"item":"test"}}),
    );
    assert_eq!(status, 201, "{body}");
    assert_eq!(body["outcome"]["status"], "review", "{body}");
    let turns: Vec<_> = requests.try_iter().collect();
    assert_eq!(turns.len(), 5, "{turns:?}");
    assert!(turns[1].contains("Output for Inspect test"));
    for parallel in &turns[2..=3] {
        assert!(parallel.contains("Output for Child first: test"));
        assert!(
            !parallel.contains("Output for Child left")
                && !parallel.contains("Output for Child right")
        );
    }
    assert!(turns[4].contains("Output for Child left: test"));
    assert!(turns[4].contains("Output for Child right: test"));
}

#[test]
fn gates_wait_for_current_operator_approval_and_checks_keep_exit_and_missing_evidence() {
    let f = Fixture::new();
    let requests = f.provider();
    f.allow_shell();
    f.write(
        "example",
        &(RECIPE.replace(
            "[parameters.item]",
            r#"
tools = ["managed_shell"]
[checks]
report = "printf 'fixture check\\n'"
missing = ""
[parameters.item]"#,
        ) + r#"
[[steps]]
id = "second"
prompt = "Continue with {{item}}"
approval = true
"#),
    );
    let (status, run) = f.call(
        "POST",
        &f.recipes("/example/run"),
        json!({"parameters":{"item":"test"}}),
    );
    assert_eq!(status, 201, "{run}");
    assert_eq!(run["card"]["status"], "plan_ready", "{run}");
    assert_eq!(requests.try_iter().count(), 1);
    let id = run["card"]["id"].as_str().unwrap();
    let path = format!("/api/cards/{id}/plan/approve");
    let revision = run["card"]["plan"]["revision"].as_u64().unwrap();
    assert_eq!(f.call("POST", &path, json!({"revision":revision+1})).0, 409);
    assert_eq!(requests.try_iter().count(), 0);
    let (status, run) = f.call("POST", &path, json!({"revision":revision}));
    assert_eq!(status, 200, "{run}");
    assert_eq!(run["status"], "review", "{run}");
    let turn = requests.try_recv().unwrap();
    assert!(turn.contains("Continue with test") && turn.contains("Output for Inspect test"));
    assert_eq!(requests.try_iter().count(), 0);
    assert_eq!(run["checks"]["check:report"]["state"], "passed");
    assert_eq!(run["checks"]["check:report"]["exit_code"], 0);
    assert_eq!(
        run["checks"]["check:report"]["output"]
            .as_str()
            .unwrap()
            .trim(),
        "fixture check"
    );
    assert_eq!(run["checks"]["check:missing"]["state"], "not_run");
}

#[test]
fn a_recipe_check_result_names_the_quarantine() {
    let f = Fixture::new();
    let _requests = f.provider();
    f.allow_shell();
    f.write(
        "example",
        &RECIPE.replace(
            "[parameters.item]",
            r#"
tools = ["managed_shell"]
[checks]
report = "printf made > leftover.txt"
[parameters.item]"#,
        ),
    );
    let (status, run) = f.call(
        "POST",
        &f.recipes("/example/run"),
        json!({"parameters":{"item":"test"}}),
    );
    assert_eq!(status, 201, "{run}");
    let output = run["outcome"]["checks"]["check:report"]["output"]
        .as_str()
        .unwrap_or_else(|| panic!("{run}"));
    assert!(output.contains("command-quarantine"), "{run}");
    assert!(output.contains("leftover.txt"), "{run}");
}

#[cfg(target_os = "linux")]
#[test]
fn a_recipe_check_reads_only_what_its_agent_may_read() {
    use harness::tool_permissions::{PermissionSet, ToolPermission};
    let f = Fixture::new();
    let _requests = f.provider();
    f.controller
        .permissions
        .set("orchestrator", &PermissionSet::new(ToolPermission::Allow))
        .unwrap();
    for (dir, file, text) in [
        ("deploy", "prod.env", "deploy-marker-value"),
        ("src", "lib.rs", "// source"),
    ] {
        std::fs::create_dir_all(f.repo.root.join(dir)).unwrap();
        std::fs::write(f.repo.root.join(dir).join(file), text).unwrap();
    }
    let (status, body) = f.call(
        "PATCH",
        &format!("/api/projects/{}/settings", f.project),
        json!({"sandbox":{"workspace":"managed","workspace_rules":{"agents":{
            "orchestrator":{"read":["src/**", ".entropy/**"]}}}}}),
    );
    assert_eq!(status, 200, "{body}");
    f.write(
        "example",
        &RECIPE.replace(
            "[parameters.item]",
            r#"
tools = ["managed_shell"]
[checks]
report = "cat deploy/prod.env"
[parameters.item]"#,
        ),
    );
    let (status, run) = f.call(
        "POST",
        &f.recipes("/example/run"),
        json!({"parameters":{"item":"test"}}),
    );
    assert_eq!(status, 201, "{run}");
    assert!(!run.to_string().contains("deploy-marker-value"), "{run}");
    let check = run
        .pointer("/outcome/checks/check:report")
        .or_else(|| run.pointer("/checks/check:report"))
        .unwrap_or_else(|| panic!("{run}"));
    assert_eq!(check["state"], "failed", "{run}");
}

#[cfg(target_os = "linux")]
#[test]
fn a_recipe_check_approval_is_decided_in_the_card_transcript() {
    use harness::tool_permissions::{PermissionSet, ToolPermission, ToolRule};
    let f = Fixture::new();
    let _requests = f.provider();
    f.allow_shell();
    f.controller
        .permissions
        .set(
            "orchestrator",
            &PermissionSet {
                default: ToolPermission::Allow,
                order: None,
                rules: vec![ToolRule::legacy("managed_shell", ToolPermission::Ask)],
            },
        )
        .unwrap();
    f.write(
        "example",
        &RECIPE.replace(
            "[parameters.item]",
            r#"
tools = ["managed_shell"]
[checks]
report = "printf 'fixture check\n'"
[parameters.item]"#,
        ),
    );
    let c = f.controller.clone();
    let approve = std::thread::spawn(move || {
        let limit = std::time::Instant::now() + TEST_WAIT;
        while std::time::Instant::now() < limit {
            if let Some(request) = c.permissions.pending(None).unwrap().into_iter().next() {
                c.permissions.approve(&request.id).unwrap();
                return request.id;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("No recipe check approval requested");
    });
    let (status, run) = f.call(
        "POST",
        &f.recipes("/example/run"),
        json!({"parameters":{"item":"test"}}),
    );
    assert_eq!(status, 201, "{run}");
    let id = approve.join().unwrap();
    let card = run["card"]["id"].as_str().unwrap();
    assert_eq!(
        run["outcome"]["checks"]["check:report"]["state"], "passed",
        "{run}"
    );
    let (status, transcript) = f.call("GET", &format!("/api/cards/{card}/transcript"), json!(null));
    assert_eq!(status, 200, "{transcript}");
    let rows = transcript["entries"].as_array().unwrap();
    let row = rows
        .iter()
        .find(|row| row["role"] == "tool_approval")
        .expect("recipe check approval entry");
    let info: Value = serde_json::from_str(row["text"].as_str().unwrap()).unwrap();
    assert_eq!(info["request_id"], id);
    assert_eq!(info["state"], "approved");
}

#[test]
fn chat_and_schedule_start_new_cards_and_edited_schedules_refuse_to_run() {
    let f = Fixture::new();
    let requests = f.provider();
    f.write("example", RECIPE);
    let response = f
        .controller
        .chat(
            &f.project,
            None,
            r#"/recipe example {"item":"chat"}"#,
            None,
            None,
        )
        .unwrap();
    assert!(response.error.is_none(), "{response:?}");
    assert!(response.text.contains("review"), "{response:?}");
    assert!(requests.try_recv().unwrap().contains("Inspect chat"));
    let hash = f.reviewed_hash();
    let (status, schedule) = f.call(
        "POST",
        &f.recipes("/example/schedule"),
        json!({
            "parameters":{"item":"schedule"}, "kind":{"type":"interval","seconds":1}, "hash":hash
        }),
    );
    assert_eq!(status, 201, "{schedule}");
    std::thread::sleep(std::time::Duration::from_secs(1));
    let reports = f.controller.run_due_schedules().unwrap();
    assert_eq!(reports.len(), 1);
    assert!(reports[0].ok, "{reports:?}");
    assert!(requests.try_recv().unwrap().contains("Inspect schedule"));
    assert_eq!(f.controller.board.cards(&f.project).unwrap().len(), 2);
    f.write("example", &RECIPE.replace("version = 1", "version = 2"));
    let id = schedule["id"].as_str().unwrap();
    let (status, report) = f.call(
        "POST",
        &f.recipes(&format!("/schedules/{id}/run")),
        json!({}),
    );
    assert_eq!(status, 200, "{report}");
    assert_eq!(report["ok"], false);
    assert!(report["detail"].as_str().unwrap().contains("changed"));
    assert_eq!(requests.try_iter().count(), 0);
}

#[test]
fn scheduling_requires_the_reviewed_hash_and_never_creates_a_schedule_without_it() {
    let f = Fixture::new();
    f.write("example", RECIPE);
    let (status, detail) = f.call("GET", &f.recipes("/example"), json!(null));
    assert_eq!(status, 200, "{detail}");
    let hash = detail["hash"].as_str().unwrap().to_owned();
    let schedule_path = f.recipes("/example/schedule");
    // A request without the reviewed hash is rejected and creates nothing.
    let (status, body) = f.call(
        "POST",
        &schedule_path,
        json!({"parameters":{"item":"scheduled"},"kind":{"type":"interval","seconds":60}}),
    );
    assert_eq!(status, 400, "{body}");
    assert_eq!(
        f.call("GET", &f.recipes("/schedules"), json!(null))
            .1
            .as_array()
            .unwrap()
            .len(),
        0
    );
    // A stale hash is rejected and creates nothing.
    f.write("example", &RECIPE.replace("version = 1", "version = 2"));
    let (status, body) = f.call(
        "POST",
        &schedule_path,
        json!({"parameters":{"item":"scheduled"},"kind":{"type":"interval","seconds":60},"hash":hash}),
    );
    assert_eq!(status, 409, "{body}");
    assert_eq!(
        f.call("GET", &f.recipes("/schedules"), json!(null))
            .1
            .as_array()
            .unwrap()
            .len(),
        0
    );
    // The hash the client currently displays creates the schedule.
    let (status, detail) = f.call("GET", &f.recipes("/example"), json!(null));
    assert_eq!(status, 200, "{detail}");
    let (status, schedule) = f.call(
        "POST",
        &schedule_path,
        json!({"parameters":{"item":"scheduled"},"kind":{"type":"interval","seconds":60},"hash":detail["hash"]}),
    );
    assert_eq!(status, 201, "{schedule}");
    assert_eq!(
        f.call("GET", &f.recipes("/schedules"), json!(null))
            .1
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn unlimited_recipe_card_can_continue_after_a_tool_turn() {
    let f = Fixture::new();
    f.controller
        .permissions
        .set(
            "orchestrator",
            &harness::tool_permissions::PermissionSet::new(
                harness::tool_permissions::ToolPermission::Allow,
            ),
        )
        .unwrap();
    let requests = f.provider_answer(|body, _| {
        if body["messages"].as_array().unwrap().iter().any(|message| message["role"] == "tool") {
            json!({"content":"Done"})
        } else {
            json!({"tool_calls":[{"id":"glob","type":"function","function":{"name":"glob","arguments":"{\"pattern\":\"*\"}"}}]})
        }
    });
    f.write(
        "example",
        &RECIPE.replace("[parameters.item]", "tools = ['glob']\n[parameters.item]"),
    );
    let settings = format!("/api/projects/{}/settings", f.project);
    assert_eq!(
        f.call(
            "PATCH",
            &settings,
            json!({"max_turns":1,"max_cost_usd":0.01})
        )
        .0,
        200
    );
    let (status, created) = f.call(
        "POST",
        &f.recipes("/example/run"),
        json!({"parameters":{"item":"test"},"start":false}),
    );
    assert_eq!(status, 201, "{created}");
    let card = created["card"]["id"].as_str().unwrap();
    assert_eq!(
        f.call(
            "PUT",
            &format!("/api/cards/{card}/execution"),
            json!({"unlimited_run_budget":true})
        )
        .0,
        200
    );
    let (status, result) = f.call("POST", &format!("/api/cards/{card}/auto-run"), json!({}));
    assert_eq!(status, 200, "{result}");
    assert_eq!(result["status"], "review", "{result}");
    assert_eq!(requests.try_iter().count(), 2);
}

#[test]
fn pinned_budget_pauses_without_a_model_call_or_resume_grant() {
    let f = Fixture::new();
    let requests = f.provider();
    let path = format!("/api/projects/{}/settings", f.project);
    assert_eq!(
        f.call("PATCH", &path, json!({"unlimited_run_budget":true}))
            .0,
        200
    );
    f.write("example", &format!("{RECIPE}\n[budget]\nlimit_usd = 0.0\n"));
    let (status, run) = f.call(
        "POST",
        &f.recipes("/example/run"),
        json!({"parameters":{"item":"test"}}),
    );
    assert_eq!(status, 201, "{run}");
    assert_eq!(run["card"]["status"], "blocked", "{run}");
    assert_eq!(run["outcome"]["status"], "spending_paused", "{run}");
    assert_eq!(requests.try_iter().count(), 0);
    let id = run["card"]["id"].as_str().unwrap();
    assert_eq!(
        f.call(
            "POST",
            &format!("/api/cards/{id}/spending/resume"),
            json!({})
        )
        .0,
        400
    );
}

#[test]
fn viewers_cannot_create_edit_schedule_or_run_a_recipe() {
    use harness::auth::Role;
    let f = Fixture::new();
    let auth = &f.controller.auth;
    auth.setup_owner("owner", "test owner password").unwrap();
    for (name, role) in [("viewer", Role::Viewer), ("operator", Role::Operator)] {
        auth.set_password(name, role, "test password").unwrap();
    }
    auth.set_required(true).unwrap();
    let viewer = auth
        .authenticate("viewer", "test password")
        .unwrap()
        .unwrap()
        .token;
    let operator = auth
        .authenticate("operator", "test password")
        .unwrap()
        .unwrap()
        .token;
    for (method, suffix) in [
        ("POST", ""),
        ("PUT", "/example"),
        ("POST", "/example/run"),
        ("POST", "/example/schedule"),
    ] {
        assert_eq!(
            f.auth(method, &f.recipes(suffix), json!({}), Some(&viewer))
                .0,
            403
        );
    }
    let (status, saved) = f.auth(
        "POST",
        &f.recipes(""),
        json!({"source":RECIPE}),
        Some(&operator),
    );
    assert_eq!(status, 201, "{saved}");
    assert_eq!(
        f.auth(
            "PUT",
            &f.recipes("/example"),
            json!({"source":RECIPE}),
            Some(&operator)
        )
        .0,
        400
    );
    let updated = RECIPE.replace("version = 1", "version = 2");
    assert_eq!(
        f.auth(
            "PUT",
            &f.recipes("/example"),
            json!({"source":updated}),
            Some(&operator)
        )
        .0,
        200
    );
    let (status, detail) = f.auth("GET", &f.recipes("/example"), json!({}), Some(&viewer));
    assert_eq!(status, 200);
    assert_eq!(detail["recipe"]["version"], 2);
    assert_ne!(saved["hash"], detail["hash"]);
    assert_eq!(
        f.auth("GET", &f.recipes("/references"), json!({}), Some(&viewer))
            .0,
        403
    );
}

#[test]
fn a_named_environment_overrides_the_project_default_for_steps_and_checks() {
    use std::process::Command;
    if !Command::new("docker")
        .args(["version", "--format", "{{.Server.Version}}"])
        .output()
        .is_ok_and(|out| out.status.success())
    {
        assert_ne!(std::env::var("ENTROPY_REQUIRE_DOCKER").as_deref(), Ok("1"));
        eprintln!("Skipped Docker integration: Docker is not reachable");
        return;
    }
    let f = Fixture::new();
    f.allow_shell();
    let owner: String = rusqlite::Connection::open(f.controller.dir.join("environments/state.db"))
        .unwrap()
        .query_row("SELECT id FROM owner", [], |r| r.get(0))
        .unwrap();
    struct RemoveImages(String);
    impl Drop for RemoveImages {
        fn drop(&mut self) {
            let filter = format!("label=org.entropy.environment-owner={}", self.0);
            if let Ok(images) = std::process::Command::new("docker")
                .args(["image", "ls", "-aq", "--filter", &filter])
                .output()
            {
                for image in String::from_utf8_lossy(&images.stdout).lines() {
                    let _ = std::process::Command::new("docker")
                        .args(["image", "rm", image])
                        .output();
                }
            }
        }
    }
    let _cleanup = RemoveImages(owner);
    let requests = f.provider_answer(|body, _| {
        if let Some(tool) = body["messages"].as_array().unwrap().iter().find(|m| m["role"] == "tool") {
            assert!(tool["content"].as_str().unwrap().contains("named-docker"), "{tool}");
            json!({"content":"The model step observed named-docker."})
        } else {
            json!({"tool_calls":[{"id":"docker-check","type":"function","function":{
                "name":"managed_shell",
                "arguments":json!({"command":"test -f /etc/alpine-release && printf '%s' \"$RECIPE_BACKEND\""}).to_string()
            }}]})
        }
    });
    let collection = format!("/api/projects/{}/environments", f.project);
    let create = |name, value| {
        let (status, env) = f.call(
            "POST",
            &collection,
            json!({"name":name,"image":docker_fixture::ALPINE,"variables":{"RECIPE_BACKEND":value}}),
        );
        assert_eq!(status, 201, "{env}");
        env
    };
    let default = create("Default environment", "wrong");
    create("Recipe environment", "named-docker");
    let (status, selected) = f.call(
        "PUT",
        &format!("/api/projects/{}/environment", f.project),
        json!({"environment_id":default["id"]}),
    );
    assert_eq!(status, 200, "{selected}");
    let source = RECIPE.replace("[parameters.item]", r#"
environment = "Recipe environment"
tools = ["managed_shell"]
[checks]
docker = '''test "$RECIPE_BACKEND" = named-docker && test -f /etc/alpine-release && printf '%s' "$RECIPE_BACKEND"'''
[parameters.item]"#);
    f.write("example", &source.replace("Recipe environment", "Unknown"));
    let (status, failed) = f.call(
        "POST",
        &f.recipes("/example/run"),
        json!({"parameters":{"item":"test"}}),
    );
    assert_eq!(status, 201, "{failed}");
    assert!(
        failed["outcome"]["error"]
            .as_str()
            .unwrap()
            .contains("Unknown"),
        "{failed}"
    );
    assert_eq!(requests.try_iter().count(), 0);
    f.write("example", &source);
    let (status, run) = f.call(
        "POST",
        &f.recipes("/example/run"),
        json!({"parameters":{"item":"test"}}),
    );
    assert_eq!(status, 201, "{run}");
    assert_eq!(run["outcome"]["status"], "review", "{run}");
    assert_eq!(
        run["outcome"]["steps_summary"][0]["evidence"]["output"],
        "The model step observed named-docker."
    );
    assert_eq!(
        run["outcome"]["checks"]["check:docker"]["output"]
            .as_str()
            .unwrap()
            .trim(),
        "named-docker"
    );
    assert_eq!(run["outcome"]["checks"]["check:docker"]["exit_code"], 0);
}
