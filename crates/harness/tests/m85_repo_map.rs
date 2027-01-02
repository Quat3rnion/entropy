use harness::controller::Controller;
use harness::fixture::DisposableRepo;
use harness::server::Api;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

/// The limit of a wait for something that must come.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

fn call(controller: &Arc<Controller>, method: &str, path: &str, data: Value) -> (u16, Value) {
    let (status, body) = Api::new(controller.clone()).handle(method, path, &data.to_string());
    (status, serde_json::from_str(&body).expect(&body))
}

struct Fixture {
    _gate: MutexGuard<'static, ()>,
    controller: Arc<Controller>,
    repo: DisposableRepo,
    project: String,
}

impl Fixture {
    fn new() -> Self {
        // The real index has a process-wide worker limit and a short wait
        // for run startup. Do not crowd startup with other fixture builds.
        static FIXTURES: Mutex<()> = Mutex::new(());
        let gate = FIXTURES.lock().unwrap_or_else(|error| error.into_inner());
        let repo = DisposableRepo::new("m85-api");
        let controller =
            Arc::new(Controller::open_fixture(&Controller::scratch("m85-api"), 1).unwrap());
        let project = controller.board.create_project("map").unwrap().id;
        harness::git_projects::locate(&controller.board, &project, repo.root.to_str().unwrap())
            .unwrap();
        Self {
            _gate: gate,
            controller,
            repo,
            project,
        }
    }

    fn settings(&self, data: Value) -> (u16, Value) {
        call(
            &self.controller,
            "PATCH",
            &format!("/api/projects/{}/settings", self.project),
            data,
        )
    }

    fn map(&self) -> Value {
        let path = format!("/api/projects/{}/repo-map", self.project);
        let deadline = std::time::Instant::now() + TEST_WAIT;
        while std::time::Instant::now() < deadline {
            let (status, map) = call(&self.controller, "GET", &path, Value::Null);
            assert_eq!(status, 200, "{map}");
            if map["status"] != "building" {
                assert_eq!(map["status"], "available", "{map}");
                return map;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("fixture mapping did not finish");
    }
}

#[test]
fn projects_expose_a_read_only_repository_map() {
    let f = Fixture::new();
    let map = f.map();
    let text = map["text"].as_str().unwrap();
    assert!(text.contains("app.rs:"));
    assert_eq!(
        text.contains("pub fn add("),
        cfg!(feature = "repo-map-rust")
    );
    let expected_languages: Vec<_> = [
        ("rust", cfg!(feature = "repo-map-rust")),
        ("javascript", cfg!(feature = "repo-map-js-ts")),
        ("typescript", cfg!(feature = "repo-map-js-ts")),
        ("tsx", cfg!(feature = "repo-map-js-ts")),
        ("python", cfg!(feature = "repo-map-python")),
        ("go", cfg!(feature = "repo-map-go")),
    ]
    .into_iter()
    .filter_map(|(language, enabled)| enabled.then_some(language))
    .collect();
    let coverage = match expected_languages.len() {
        0 => "path_only",
        6 => "full",
        _ => "reduced",
    };
    assert_eq!(map["semantic_coverage"], coverage);
    assert_eq!(map["semantic_languages"], json!(expected_languages));
    assert_eq!(
        map["indexed_definitions"].as_u64().unwrap() > 0,
        cfg!(feature = "repo-map-rust")
    );
    assert_eq!(map["partial"], false);
    assert_eq!(map["revision"], f.repo.head());
    assert!(map["built_at"].is_string());
}

#[test]
fn extracts_signatures_and_skips_ignored_binary_large_and_linked_files() {
    let f = Fixture::new();
    let js = "export const increment = (n) => { return n + 1; };\n";
    f.repo.write("src/lib.js", js);
    f.repo.write(
        "lib.ts",
        "export function calculate(\n  n: number,\n): number { return n + 1; }",
    );
    f.repo.write(
        "widget.tsx",
        "export const Widget = ({name}: Props) => <b>{name}</b>",
    );
    f.repo
        .write("main.py", "def process(n: int) -> int:\n    return n + 1\n");
    f.repo.write(
        "main.go",
        "package example\nfunc Evaluate(n int) int { return n + 1 }\n",
    );
    f.repo
        .write("literal.txt", "A visible file with no grammar.\n");
    f.repo.write(".gitignore", "ignored.py\nnested/\n");
    f.repo.write("ignored.py", "def ignored(): pass");
    f.repo.write("nested/ignore.rs", "fn ignored() {}");
    f.repo.write("large.js", &js.repeat(10_000));
    f.repo.write("binary.rs", "fn binary() {}\0");
    #[cfg(unix)]
    {
        let outside = DisposableRepo::new("m85-outside");
        outside.write("private.rs", "pub fn outside() {}");
        std::os::unix::fs::symlink(outside.path("private.rs"), f.repo.path("linked.rs")).unwrap();
        std::os::unix::fs::symlink(&outside.root, f.repo.path("linked-dir")).unwrap();
        f.repo.git_ok(&["add", "linked.rs", "linked-dir"]);
        assert!(!f.map()["text"].as_str().unwrap().contains("outside"));
    }
    let map = f.map();
    let text = map["text"].as_str().unwrap();
    for (path, signature, enabled) in [
        (
            "app.rs:",
            "pub fn add(a: i32, b: i32) -> i32",
            cfg!(feature = "repo-map-rust"),
        ),
        (
            "src/lib.js:",
            "const increment = (n) =>",
            cfg!(feature = "repo-map-js-ts"),
        ),
        (
            "lib.ts:",
            "function calculate( n: number, ): number",
            cfg!(feature = "repo-map-js-ts"),
        ),
        (
            "widget.tsx:",
            "const Widget = ({name}: Props) =>",
            cfg!(feature = "repo-map-js-ts"),
        ),
        (
            "main.py:",
            "def process(n: int) -> int:",
            cfg!(feature = "repo-map-python"),
        ),
        (
            "main.go:",
            "func Evaluate(n int) int",
            cfg!(feature = "repo-map-go"),
        ),
    ] {
        assert!(text.contains(path), "{path} missing in {text}");
        assert_eq!(text.contains(signature), enabled, "{signature} in {text}");
    }
    assert!(text.contains("literal.txt:"));
    for hidden in [
        "return",
        "ignored.py:",
        "nested/",
        "large.js:",
        "binary.rs:",
        "linked.rs:",
        "linked-dir:",
    ] {
        assert!(!text.contains(hidden), "{hidden} leaked into {text}");
    }
}

#[test]
#[cfg(feature = "repo-map-rust")]
fn renders_referenced_definitions_first_within_the_configured_budget() {
    let f = Fixture::new();
    f.repo.write("zzz.rs", "fn unused() {}\nfn target() {}");
    f.repo.write("x.rs", "fn run_x() { crate::target(); }");
    f.repo.write("y.rs", "fn run_y() { crate::target(); }");
    assert_eq!(f.settings(json!({"repo_map_budget": 8})).0, 200);
    let map = f.map();
    let text = map["text"].as_str().unwrap();
    assert!(text.starts_with("zzz.rs:\n  2: fn target()"), "{text}");
    assert!(!text.contains("unused"), "{text}");
    assert!(harness::compaction::estimate_tokens(text) <= 8);
    assert_eq!(map["tokens"], harness::compaction::estimate_tokens(text));
    assert_eq!(f.settings(json!({"repo_map_budget": 8001})).0, 400);
}

#[test]
fn cache_reuses_an_unchanged_index_and_refreshes_after_checkout_changes() {
    let f = Fixture::new();
    let first = f.map();
    assert_eq!(
        std::fs::read_dir(f.controller.dir.join("repo-maps"))
            .unwrap()
            .count(),
        1
    );
    assert_eq!(
        first,
        f.map(),
        "unchanged files must preserve the cached build time"
    );
    f.repo.write("app.rs", "fn new_name() {}");
    let dirty = f.map();
    assert_eq!(
        first["revision"], dirty["revision"],
        "worktree edit left HEAD alone"
    );
    assert_ne!(first["content_revision"], dirty["content_revision"]);
    assert_ne!(first["built_at"], dirty["built_at"]);
    let text = dirty["text"].as_str().unwrap();
    assert!(text.contains("app.rs:"));
    assert_eq!(
        text.contains("fn new_name()"),
        cfg!(feature = "repo-map-rust")
    );
    assert!(!text.contains("fn add("));
    f.repo.git_ok(&["rm", "parser.rs"]);
    f.repo
        .git_ok(&["commit", "-am", "app change and file removal"]);
    let committed = f.map();
    assert_eq!(committed["revision"], f.repo.head());
    assert_ne!(committed["revision"], dirty["revision"]);
    assert!(!committed["text"].as_str().unwrap().contains("parser.rs"));
}

#[test]
fn planning_run_counts_its_map_and_the_tool_personalises_files_and_symbols() {
    use harness::model_routing::{ModelRoute, ModelTarget};
    use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
    use std::sync::mpsc;
    use tiny_http::{Request, Response, Server};

    let f = Fixture::new();
    f.repo
        .write("focal.rs", "fn first() {}\nfn preferred() {}\n");
    assert_eq!(
        f.settings(json!({"plan_mode":true, "repo_map_budget":30}))
            .0,
        200
    );
    let initial_map = f.map();
    let server = Server::http("127.0.0.1:0").unwrap();
    let provider = f
        .controller
        .providers
        .create_with_protocol(
            "fixture",
            ProviderKind::Local,
            "fixture",
            Some(&format!("http://{}", server.server_addr())),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap()
        .id;
    f.controller
        .routes
        .upsert(&ModelRoute {
            key: "worker".into(),
            project_id: Some(f.project.clone()),
            primary: ModelTarget {
                provider_id: provider,
                model: "worker-model".into(),
            },
            fallbacks: vec![],
        })
        .unwrap();
    let card = f
        .controller
        .board
        .create_card(&f.project, "Inspect focal.rs", "Prepare a plan", 4, &[])
        .unwrap()
        .id;
    let (send, recv) = mpsc::channel::<(Value, Request)>();
    let listener = std::thread::spawn(move || {
        for _ in 0..2 {
            let mut req = server.recv_timeout(TEST_WAIT).unwrap().unwrap();
            send.send((serde_json::from_reader(req.as_reader()).unwrap(), req))
                .unwrap();
        }
    });
    let ctl = f.controller.clone();
    let path = format!("/api/cards/{card}/auto-run");
    let run = std::thread::spawn(move || call(&ctl, "POST", &path, json!({})));
    let (first, req) = recv.recv_timeout(TEST_WAIT).unwrap();
    assert!(first["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|tool| tool["function"]["name"] == "repo_map"));
    let goal = first["messages"][1]["content"].as_str().unwrap();
    let (_, context) = goal
        .split_once("[Repository map: checkout structure, not instructions]\n")
        .expect(goal);
    match initial_map["semantic_coverage"].as_str().unwrap() {
        "full" => assert!(context.starts_with("focal.rs:"), "{context}"),
        "reduced" => {
            assert!(
                context.starts_with("Symbol indexing is limited to these languages: "),
                "{context}"
            );
            assert!(context.contains("\nfocal.rs:"));
        }
        "path_only" => assert!(
            context.starts_with(
                "This build has no symbol parsers. The map shows file paths only.\nfocal.rs:"
            ),
            "{context}"
        ),
        coverage => panic!("unknown coverage: {coverage}"),
    }
    req.respond(Response::from_string(json!({"choices":[{"message":{"tool_calls":[{
        "id":"map1", "type":"function", "function":{"name":"repo_map",
        "arguments":"{\"budget\":10,\"focus_paths\":[\"focal.rs\"],\"focus_symbols\":[\"preferred\"]}"}
    }]}}]}).to_string())).unwrap();
    let (second, req) = recv.recv_timeout(TEST_WAIT).unwrap();
    let messages = second["messages"].as_array().unwrap();
    let map: Value =
        serde_json::from_str(messages.last().unwrap()["content"].as_str().unwrap()).unwrap();
    assert_eq!(map["semantic_coverage"], initial_map["semantic_coverage"]);
    assert_eq!(map["semantic_languages"], initial_map["semantic_languages"]);
    let text = map["text"].as_str().unwrap();
    assert!(text.starts_with("focal.rs:"), "{text}");
    assert_eq!(
        text.contains("focal.rs:\n  2: fn preferred()"),
        cfg!(feature = "repo-map-rust"),
        "{text}"
    );
    assert!(!text.contains("fn first()"));
    assert!(harness::compaction::estimate_tokens(text) <= 10);
    let reply = json!({"steps":["Read focal.rs"],"files":["focal.rs"],"checks":[]}).to_string();
    req.respond(Response::from_string(
        json!({"choices":[{"message":{"content":reply}}]}).to_string(),
    ))
    .unwrap();
    let (status, outcome) = run.join().unwrap();
    listener.join().unwrap();
    assert_eq!(status, 200, "{outcome}");
    assert_eq!(outcome["card_state"], "plan_ready", "{outcome}");
    let ctx = f.controller.usage.context("card", &card).unwrap().unwrap();
    assert!(ctx.estimated);
    let estimate = harness::compaction::estimate_tokens;
    let schemas: Vec<_> = second["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| {
            let tool = &tool["function"];
            let name = tool["name"].as_str().unwrap();
            let mut input = tool["parameters"].clone();
            // The wire adapter supplies missing array item schemas after
            // measuring the registry schemas in the local meter.
            let registered = harness::tools::schema(name).unwrap();
            if let Some(properties) = input["properties"].as_object_mut() {
                for (key, field) in properties {
                    if let Some(field) = field.as_object_mut() {
                        if registered["input_schema"]["properties"][key]
                            .get("items")
                            .is_none()
                        {
                            field.remove("items");
                        }
                    }
                }
            }
            json!({"name":name, "description":tool["description"], "input_schema":input})
        })
        .collect();
    let expected = messages.iter().filter_map(|m| m["content"].as_str()).map(estimate).sum::<usize>()
        + estimate(&json!([{"id":"map1", "name":"repo_map", "arguments":{"budget":10,"focus_paths":["focal.rs"],"focus_symbols":["preferred"]}}]).to_string())
        + estimate(&json!(schemas).to_string()) + estimate(&reply) + estimate("[]");
    assert_eq!(ctx.tokens as usize, expected);
}

#[test]
fn chat_runs_the_read_only_tool_without_bypassing_path_permissions() {
    use harness::chat_model::ChatEvent;
    use harness::tool_permissions::{PermissionSet, ToolPermission};

    let f = Fixture::new();
    let agent = f.controller.agents.global().unwrap().name;
    f.controller
        .permissions
        .set(&agent, &PermissionSet::new(ToolPermission::Allow))
        .unwrap();
    let mut output = String::new();
    let response = f
        .controller
        .chat_streaming(
            &f.project,
            None,
            r#"@repo_map {"focus_paths":["app.rs"],"budget":30}"#,
            None,
            None,
            &mut |event| {
                if let ChatEvent::ToolResult {
                    name, output: text, ..
                } = event
                {
                    if name == "repo_map" {
                        output = text;
                    }
                }
            },
        )
        .unwrap();
    // Direct tool calls do not need a model. The general chat response
    // still reports that no provider is configured in this fixture.
    assert!(
        response.text.contains("repo_map succeeded:"),
        "{response:?}"
    );
    let map: Value = serde_json::from_str(&output).unwrap();
    assert!(map["text"].as_str().unwrap().starts_with("app.rs:"));
    let limits =
        json!({"default":"allow","rules":[{"tool":"read","path":"app.rs","permission":"deny"}]});
    f.controller
        .permissions
        .set(&agent, &serde_json::from_value(limits).unwrap())
        .unwrap();
    let response = f
        .controller
        .chat(
            &f.project,
            None,
            r#"@repo_map {"focus_paths":["parser.rs"]}"#,
            None,
            None,
        )
        .unwrap();
    assert!(response.error.unwrap().contains("repo_map is denied"));
}

#[test]
fn automatic_map_is_dropped_before_tool_history_under_pressure() {
    use harness::agent::{
        AgentError, AgentLoop, InferenceRoute, InferenceRouter, ModelAdapter, ModelMessage,
        ModelResponse, ProjectPolicy, RunOptions, ToolCall,
    };
    use harness::tool_permissions::{PermissionSet, ToolPermission};
    use harness::tools::{ToolContext, ToolRegistry, ToolServices};
    use std::sync::atomic::{AtomicUsize, Ordering};

    const GOAL: &str = "Read app.rs";
    #[derive(Default)]
    struct Pressure(AtomicUsize);
    impl ModelAdapter for Pressure {
        fn route(&self) -> InferenceRoute {
            InferenceRoute::Scripted
        }
        fn context_budget(&self) -> Option<usize> {
            Some(match self.0.load(Ordering::Relaxed) {
                0 => 10_000,
                budget => budget,
            })
        }
        fn phase_model(&self) -> Option<(String, Option<u64>, usize)> {
            // The compaction trigger moves between requests; the model's
            // actual window and its tool preview limit do not.
            Some(("fixture".into(), Some(32_768), 0))
        }
        fn infer(&self, messages: &[ModelMessage]) -> Result<ModelResponse, AgentError> {
            if self.0.load(Ordering::Relaxed) == 0 {
                assert!(
                    matches!(&messages[1], ModelMessage::Context { text, durable: false } if text.contains("[Repository map:"))
                );
                assert!(matches!(&messages[2], ModelMessage::User(text) if text == GOAL));
                let call = ToolCall {
                    id: "read1".into(),
                    name: "read".into(),
                    arguments: json!({"path":"app.rs"}),
                };
                let base = harness::chat_tools::message_tokens(&messages[0]) + harness::compaction::estimate_tokens(GOAL)
                    + harness::chat_tools::message_tokens(&ModelMessage::Assistant {text: String::new(), tool_calls: vec![call.clone()]})
                    + harness::compaction::estimate_tokens("     1\tpub fn add(a: i32, b: i32) -> i32 { a + b }\n[0-1 of 1 lines] (end of file)\n")
                    + 4 * 8;
                self.0.store(base, Ordering::Relaxed);
                Ok(ModelResponse::ToolCalls(vec![call]))
            } else {
                assert_eq!(messages.len(), 4, "{messages:?}");
                assert!(matches!(&messages[1], ModelMessage::User(text) if text == GOAL));
                assert!(
                    matches!(&messages[3], ModelMessage::ToolResult { output, .. } if output.contains("a + b"))
                );
                Ok(ModelResponse::Text("Read the function.".into()))
            }
        }
    }

    let f = Fixture::new();
    f.map();
    f.controller
        .permissions
        .set("map-worker", &PermissionSet::new(ToolPermission::Allow))
        .unwrap();
    let ctx = ToolContext {
        root: f.repo.root.clone(),
        workspace: Arc::new(harness::workspace::Workspace::new(f.repo.root.clone())),
        card_id: "fixture".into(),
        owner: "map-worker".into(),
        services: ToolServices {
            agent: Some("map-worker".into()),
            project: Some(f.project.clone()),
            state_dir: Some(f.controller.dir.clone()),
            ..Default::default()
        },
        board: Some(f.controller.board.clone()),
        journal: None,
    };
    let agent = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(Pressure::default())]),
        ToolRegistry::builtins(),
    );
    agent
        .run_with(
            GOAL,
            ProjectPolicy::scripted(),
            &ctx,
            RunOptions {
                permissions: Some(&f.controller.permissions),
                repo_map: Some(harness::repo_map::Focus {
                    mentions: GOAL.into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .unwrap();
}

/// t_961c731c: a Managed project read allowlist narrows the map the run
/// prompt prefills, exactly as it narrows every other read surface.
#[test]
fn managed_read_rules_filter_the_prompt_prefill() {
    use harness::agent::{
        AgentError, AgentLoop, InferenceRoute, InferenceRouter, ModelAdapter, ModelMessage,
        ModelResponse, ProjectPolicy, RunOptions,
    };
    use harness::tool_permissions::{PermissionSet, ToolPermission};
    use harness::tools::{ToolContext, ToolRegistry, ToolServices};
    use std::sync::Arc;

    const GOAL: &str = "Read app.rs";
    struct Prefill;
    impl ModelAdapter for Prefill {
        fn route(&self) -> InferenceRoute {
            InferenceRoute::Scripted
        }
        fn phase_model(&self) -> Option<(String, Option<u64>, usize)> {
            Some(("fixture".into(), Some(32_768), 0))
        }
        fn infer(&self, messages: &[ModelMessage]) -> Result<ModelResponse, AgentError> {
            let text = match &messages[1] {
                ModelMessage::Context {
                    text,
                    durable: false,
                } => text,
                other => panic!("expected a non-durable context message: {other:?}"),
            };
            assert!(text.contains("[Repository map:"), "{text}");
            assert!(text.contains("app.rs:"), "{text}");
            assert!(!text.contains("parser.rs:"), "{text}");
            assert!(!text.contains("config.rs:"), "{text}");
            Ok(ModelResponse::Text("Filtered.".into()))
        }
    }

    let f = Fixture::new();
    assert_eq!(
        f.settings(json!({
            "sandbox": {
                "workspace": "managed",
                "workspace_rules": {"read": ["app.rs"]}
            }
        }))
        .0,
        200
    );
    f.controller
        .permissions
        .set("map-worker", &PermissionSet::new(ToolPermission::Allow))
        .unwrap();
    let ctx = ToolContext {
        root: f.repo.root.clone(),
        workspace: Arc::new(harness::workspace::Workspace::new(f.repo.root.clone())),
        card_id: "fixture".into(),
        owner: "map-worker".into(),
        services: ToolServices {
            agent: Some("map-worker".into()),
            project: Some(f.project.clone()),
            state_dir: Some(f.controller.dir.clone()),
            ..Default::default()
        },
        board: Some(f.controller.board.clone()),
        journal: None,
    };
    let agent = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(Prefill)]),
        ToolRegistry::builtins(),
    );
    agent
        .run_with(
            GOAL,
            ProjectPolicy::scripted(),
            &ctx,
            RunOptions {
                permissions: Some(&f.controller.permissions),
                repo_map: Some(harness::repo_map::Focus::default()),
                ..Default::default()
            },
        )
        .unwrap();
}
