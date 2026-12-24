use harness::{controller::Controller, server::Api};
use serde_json::{json, Value};
use std::sync::{mpsc, Arc};
use tiny_http::{Request, Response, Server};

/// The limit of a wait for something that must come.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

fn request(api: &Api, method: &str, path: &str, body: Value) -> (u16, Value) {
    let (status, body) = api.handle(method, path, &body.to_string());
    (status, serde_json::from_str(&body).unwrap())
}

#[test]
fn profiles_default_to_classic_and_save_harness_options() {
    let root = Controller::scratch("freehand-profiles");
    let ctl = Arc::new(Controller::open_fixture(&root, 1).unwrap());
    let project = ctl.board.create_project("Freehand").unwrap().id;
    let path = format!("/api/projects/{project}/profiles");
    let api = Api::new(ctl);
    let (status, profiles) = request(&api, "GET", &path, Value::Null);
    assert_eq!(status, 200);
    assert_eq!(profiles["profiles"][0]["context_mode"], "compaction");
    assert_eq!(profiles["profiles"][0]["turn_meter"], false);
    let settings = json!({"context_mode":"self_managed","turn_meter":true});
    let general = format!("{path}/general/harness");
    assert_eq!(
        request(
            &api,
            "PUT",
            &general,
            json!({"context_mode":"invalid","turn_meter":false})
        )
        .0,
        400
    );
    assert_eq!(
        request(&api, "PUT", &general, settings.clone()),
        (200, settings.clone())
    );
    let (status, specialist) = request(
        &api,
        "POST",
        &path,
        json!({
            "name":"Research", "context_mode":"self_managed", "turn_meter":true
        }),
    );
    assert_eq!(status, 201, "{specialist}");
    drop(api);
    let api = Api::new(Arc::new(Controller::open_fixture(&root, 1).unwrap()));
    let (_, profiles) = request(&api, "GET", &path, Value::Null);
    for profile in profiles["profiles"].as_array().unwrap() {
        assert_eq!(profile["context_mode"], settings["context_mode"]);
        assert_eq!(profile["turn_meter"], settings["turn_meter"]);
    }
}

struct Fixture {
    ctl: Arc<Controller>,
    project: String,
    session: String,
    provider: String,
    requests: mpsc::Receiver<(Value, Request)>,
}

impl Fixture {
    fn new(settings: Option<Value>, window: Option<u64>) -> Self {
        let server = Server::http("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", server.server_addr());
        Self::with_endpoint(
            settings,
            window,
            &endpoint,
            "freehand-fixture",
            Some(server),
        )
    }

    fn with_endpoint(
        settings: Option<Value>,
        window: Option<u64>,
        endpoint: &str,
        model: &str,
        server: Option<Server>,
    ) -> Self {
        use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
        let scratch = Controller::scratch("freehand-chat");
        #[cfg(feature = "test-platform")]
        let ctl = Arc::new(Controller::open_event_memory_fixture(&scratch, 1).unwrap());
        #[cfg(not(feature = "test-platform"))]
        let ctl = Arc::new(Controller::open_fixture(&scratch, 1).unwrap());
        let project = ctl.board.create_project("Freehand").unwrap().id;
        ctl.board
            .create_card(&project, "Check bearings", "Original card evidence", 0, &[])
            .unwrap();
        let mut provider = ctl
            .providers
            .create_with_protocol(
                "fixture",
                ProviderKind::Local,
                model,
                Some(endpoint),
                AuthSource::None,
                ProviderProtocol::OpenAI,
            )
            .unwrap();
        if let Some(window) = window {
            provider
                .context_windows
                .insert(provider.model.clone(), window);
            ctl.providers.upsert(&provider).unwrap();
        }
        if let Some(body) = settings {
            let path = format!("/api/projects/{project}/profiles/general/harness");
            let (status, payload) = request(&Api::new(ctl.clone()), "PUT", &path, body);
            assert_eq!(status, 200, "{payload}");
        }
        let session = ctl
            .sessions
            .create("orchestrator", &project, "Fixture")
            .unwrap()
            .id;
        let (send, requests) = mpsc::channel();
        if let Some(server) = server {
            std::thread::spawn(move || {
                while let Ok(Some(mut req)) = server.recv_timeout(TEST_WAIT) {
                    let body = serde_json::from_reader(req.as_reader()).unwrap();
                    if send.send((body, req)).is_err() {
                        break;
                    }
                }
            });
        }
        Self {
            ctl,
            project,
            session,
            provider: provider.id,
            requests,
        }
    }

    fn start(&self, goal: &str) -> std::thread::JoinHandle<harness::orchestrator::ChatResponse> {
        self.start_recording(goal, |_| {})
    }

    fn start_recording(
        &self,
        goal: &str,
        mut sink: impl FnMut(harness::chat_model::ChatEvent) + Send + 'static,
    ) -> std::thread::JoinHandle<harness::orchestrator::ChatResponse> {
        let (ctl, project, session, provider) = (
            self.ctl.clone(),
            self.project.clone(),
            self.session.clone(),
            self.provider.clone(),
        );
        let goal = goal.to_owned();
        std::thread::spawn(move || {
            ctl.chat_streaming(
                &project,
                Some(&session),
                &goal,
                Some(&provider),
                None,
                &mut sink,
            )
            .unwrap()
        })
    }

    #[track_caller]
    fn next(&self) -> (Value, Request) {
        self.requests
            .recv_timeout(TEST_WAIT)
            .expect("model request")
    }

    fn visible(body: &Value, name: &str) -> bool {
        body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["function"]["name"] == name)
    }

    fn transcript(&self) -> String {
        serde_json::to_string(&self.ctl.sessions.transcript(&self.session).unwrap()).unwrap()
    }
}

fn respond(req: Request, message: Value, usage: Value) {
    req.respond(Response::from_string(
        json!({
            "choices": [{"message":message}], "usage": usage
        })
        .to_string(),
    ))
    .unwrap();
}

fn call(req: Request, name: &str, args: Value) {
    // Reuse the call ID to exercise grouping by the turn, not by provider ID.
    respond(
        req,
        tool_message(name, args),
        json!({
            "prompt_tokens": 248, "completion_tokens": 7,
            "prompt_tokens_details":{"cached_tokens":10}
        }),
    );
}

fn finish(req: Request) {
    respond(req, json!({"content": "Fixture done"}), Value::Null);
}

fn latest_tool(body: &Value) -> &str {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|row| row["role"] == "tool")
        .unwrap()["content"]
        .as_str()
        .unwrap()
}

#[test]
fn meter_is_only_for_the_next_model_request() {
    let f = Fixture::new(
        Some(json!({"context_mode":"compaction","turn_meter":true})),
        None,
    );
    let chat = f.start("Inspect the card");
    let (body, turn) = f.next();
    assert!(!body["messages"].to_string().contains("[meter]"));
    call(turn, "board_inspect", json!({}));
    let (body, turn) = f.next();
    // The footer rides in a trailing user note, never inside a tool result.
    let last = body["messages"].as_array().unwrap().last().unwrap();
    assert_eq!(last["role"], "user", "the footer closes the request");
    let line = last["content"].as_str().unwrap().lines().last().unwrap();
    assert!(line.starts_with("[meter] turn 1 "), "{line}");
    assert!(
        line.contains("255/unknown") && line.contains("cached 10") && line.contains("cost unknown"),
        "{line}"
    );
    assert!(line.len() <= 120);
    call(turn, "board_inspect", json!({}));
    let (body, turn) = f.next();
    assert_eq!(body["messages"].to_string().matches("[meter]").count(), 1);
    let messages = body["messages"].as_array().unwrap();
    let last = messages.last().unwrap();
    assert_eq!(last["role"], "user", "the footer closes the request");
    assert!(last["content"]
        .as_str()
        .unwrap()
        .contains("[meter] turn 2 "));
    for row in &messages[..messages.len() - 1] {
        assert!(
            !row["content"].to_string().contains("[meter]"),
            "an older message carries the meter: {row}"
        );
    }
    finish(turn);
    assert_eq!(chat.join().unwrap().text, "Fixture done");
    assert!(!f.transcript().contains("[meter]"));
}

#[test]
fn classic_context_tools_are_hidden_and_rejected() {
    let f = Fixture::new(None, None);
    let chat = f.start("Inspect context");
    let (body, turn) = f.next();
    assert!(!Fixture::visible(&body, "context_view"));
    assert!(!Fixture::visible(&body, "context_edit"));
    call(turn, "context_edit", json!({"action":"drop","id":1}));
    let (body, turn) = f.next();
    assert!(latest_tool(&body).contains("unavailable in this context mode"));
    assert!(!body["messages"].to_string().contains("[meter]"));
    finish(turn);
    assert!(chat.join().unwrap().error.is_none());
}

#[test]
fn self_management_does_not_override_tool_permissions() {
    use harness::tool_permissions::{PermissionSet, ToolPermission, ToolRule};
    let f = Fixture::new(
        Some(json!({"context_mode":"self_managed","turn_meter":false})),
        None,
    );
    let mut policy = PermissionSet::new(ToolPermission::Allow);
    policy.rules = vec![ToolRule::legacy("context_edit", ToolPermission::Deny)];
    f.ctl.permissions.set("orchestrator", &policy).unwrap();
    let chat = f.start("Inspect context without editing");
    let (body, turn) = f.next();
    assert!(Fixture::visible(&body, "context_view"));
    assert!(!Fixture::visible(&body, "context_edit"));
    call(turn, "context_edit", json!({"action":"drop","id":2}));
    let reply = chat.join().unwrap();
    assert!(reply
        .error
        .unwrap_or_default()
        .contains("context_edit is denied"));
}

#[test]
fn self_managed_context_edits_only_its_own_completed_entries() {
    let f = Fixture::new(
        Some(json!({"context_mode":"self_managed","turn_meter":true})),
        Some(24_000),
    );
    f.ctl
        .sessions
        .append(&f.session, "user", "Inherited operator input")
        .unwrap();
    let chat = f.start("Keep this latest input");
    let (body, turn) = f.next();
    assert!(Fixture::visible(&body, "context_view"));
    assert!(Fixture::visible(&body, "context_edit"));
    call(turn, "board_inspect", json!({}));
    let (_, turn) = f.next();
    call(turn, "context_view", json!({}));
    let (body, turn) = f.next();
    let view: Value = serde_json::from_str(latest_tool(&body).lines().next().unwrap()).unwrap();
    let entries = view["entries"].as_array().unwrap();
    let protected: Vec<_> = entries.iter().filter(|e| e["protected"] == true).collect();
    assert!(protected.iter().any(|e| e["role"] == "system"));
    assert_eq!(protected.iter().filter(|e| e["role"] == "user").count(), 2);
    assert!(protected.iter().any(|e| e["role"] == "tool_turn"));
    let id = entries
        .iter()
        .find(|e| e["role"] == "tool_turn" && e["protected"] == false)
        .unwrap()["id"]
        .clone();
    let user = protected
        .iter()
        .rev()
        .find(|e| e["role"] == "user")
        .unwrap()["id"]
        .clone();
    call(turn, "context_edit", json!({"action": "drop", "id": user}));
    let (body, turn) = f.next();
    assert!(latest_tool(&body).contains("protected"));
    call(
        turn,
        "context_edit",
        json!({"action": "condense", "id": id, "text":"private-replacement"}),
    );
    let (body, turn) = f.next();
    let wire = body["messages"].to_string();
    assert_eq!(wire.matches("private-replacement").count(), 1, "{wire}");
    assert!(!wire.contains("Check bearings") && wire.contains("Keep this latest input"));
    let last = body["messages"].as_array().unwrap().last().unwrap();
    assert_eq!(last["role"], "user", "the footer closes the request");
    assert!(last["content"].as_str().unwrap().contains("cache reset"));
    call(turn, "context_edit", json!({"action": "drop", "id": id}));
    let (body, turn) = f.next();
    let wire = body["messages"].to_string();
    assert!(!wire.contains("private-replacement") && !wire.contains("Check bearings"));
    call(turn, "context_edit", json!({"action": "restore", "id": id}));
    let (body, turn) = f.next();
    assert!(body["messages"].to_string().contains("Check bearings"));
    finish(turn);
    assert!(chat.join().unwrap().error.is_none());
    assert!(
        f.transcript().contains("Check bearings")
            && !f.transcript().contains("private-replacement")
    );
    let edits: Vec<_> = f
        .ctl
        .traces
        .list()
        .unwrap()
        .into_iter()
        .flat_map(|trace| f.ctl.traces.get(&trace.id).unwrap().unwrap().events)
        .filter(|event| event.kind == "context.edited")
        .collect();
    assert_eq!(edits.len(), 3);
    for edit in edits {
        assert_eq!(edit.agent, "orchestrator");
        let data: Value = serde_json::from_str(&edit.detail).unwrap();
        assert_eq!(data["session"], f.session);
        assert_eq!(data["id"], id);
        assert!(data["before_tokens"].is_number() && data["after_tokens"].is_number());
    }
    #[cfg(feature = "test-platform")]
    {
        let path = format!(
            "/api/projects/{}/profiles/general/event-memory/events",
            f.project
        );
        let (status, events) = request(&Api::new(f.ctl.clone()), "GET", &path, Value::Null);
        assert_eq!(status, 200, "{events}");
        let wire = events.to_string();
        assert!(wire.contains("Check bearings") && !wire.contains("private-replacement"));
        assert_eq!(wire.matches("context.edited").count(), 3, "{events}");
    }
}

fn set_workspace(f: &Fixture) -> std::path::PathBuf {
    let root = f.ctl.dir.with_extension("workspace");
    std::fs::create_dir_all(&root).unwrap();
    f.ctl
        .board
        .set_project_location(&f.project, root.to_str().unwrap(), None, None)
        .unwrap();
    root
}

#[test]
fn hard_limit_prunes_whole_old_exchanges_not_latest_results() {
    let f = Fixture::new(
        Some(json!({"context_mode":"self_managed","turn_meter":false})),
        Some(9000),
    );
    let root = set_workspace(&f);
    let mut orchestrator = f.ctl.agents.global().unwrap();
    orchestrator.tool_allow = vec!["read".into(), "context_view".into(), "context_edit".into()];
    f.ctl.agents.set_global(&orchestrator).unwrap();
    for (letter, marker) in [
        ('x', "FIRST_ARTIFACT"),
        ('y', "SECOND_ARTIFACT"),
        ('z', "LATEST_ARTIFACT"),
    ] {
        let text = format!("{marker}\n{}\n", letter.to_string().repeat(7_500));
        std::fs::write(root.join(format!("{letter}.txt")), text).unwrap();
    }
    let chat = f.start("Keep the artifact review goal");
    let (_, turn) = f.next();
    call(turn, "read", json!({"path":"x.txt"}));
    let (body, turn) = f.next();
    assert!(
        latest_tool(&body).contains("FIRST_ARTIFACT"),
        "{}",
        latest_tool(&body)
    );
    // A single preview is capped. Build up pressure with multiple complete
    // exchanges to check that pruning still keeps the latest result intact.
    let mut turn = turn;
    for _ in 0..10 {
        call(turn, "read", json!({"path":"y.txt"}));
        let (body, next) = f.next();
        assert!(latest_tool(&body).contains("SECOND_ARTIFACT"));
        turn = next;
    }
    call(turn, "read", json!({"path":"z.txt"}));
    let (body, turn) = f.next();
    let wire = body["messages"].to_string();
    assert!(wire.contains("Keep the artifact review goal") && wire.contains("LATEST_ARTIFACT"));
    assert!(!wire.contains("FIRST_ARTIFACT") && !wire.contains("x.txt"));
    assert!(!wire.contains("harness_notice") && !wire.contains("before_tokens"));
    assert_eq!(
        wire.matches("\"tool_calls\"").count(),
        wire.matches("\"role\":\"tool\"").count()
    );
    finish(turn);
    assert!(chat.join().unwrap().error.is_none());
    assert!(f.transcript().contains("FIRST_ARTIFACT"));
    let rows = f.ctl.sessions.transcript(&f.session).unwrap();
    let notices: Vec<_> = rows
        .iter()
        .filter(|row| row.role == "harness_notice")
        .map(|row| serde_json::from_str::<Value>(&row.text).unwrap())
        .collect();
    assert!(
        !notices.is_empty(),
        "hard-limit pruning must record a notice"
    );
    for notice in notices {
        assert_eq!(notice["kind"], "compaction");
        assert!(
            notice["before_tokens"].as_u64().unwrap() > notice["after_tokens"].as_u64().unwrap()
        );
    }
}

#[test]
fn meter_does_not_invent_missing_provider_counters() {
    let f = Fixture::new(
        Some(json!({"context_mode":"compaction","turn_meter":true})),
        None,
    );
    let chat = f.start("Read the card");
    let (_, turn) = f.next();
    respond(turn, tool_message("board_inspect", json!({})), Value::Null);
    let (body, turn) = f.next();
    let last = body["messages"].as_array().unwrap().last().unwrap();
    assert_eq!(last["role"], "user", "the footer closes the request");
    let line = last["content"].as_str().unwrap().lines().last().unwrap();
    assert!(
        line.contains("ctx ~")
            && line.contains("in unknown cached unknown out unknown cost unknown"),
        "{line}"
    );
    finish(turn);
    assert!(chat.join().unwrap().error.is_none());
}

fn tool_message(name: &str, args: Value) -> Value {
    json!({"content":null, "tool_calls":[{"id":"call","type":"function","function":{
        "name":name,"arguments":args.to_string()
    }}]})
}

#[test]
#[ignore = "paired fixture benchmark; set ENTROPY_FREEHAND_HALOGEN=1 for the local live run"]
fn freehand_benchmark() {
    use harness::chat_model::ChatEvent;
    use harness::sandbox::ProjectSettings;
    use harness::tool_permissions::{PermissionSet, ToolPermission, ToolRule};
    use std::process::Command;
    use std::sync::Mutex;

    let live = std::env::var("ENTROPY_FREEHAND_HALOGEN").as_deref() == Ok("1");
    let previous = |file: &str| {
        let result = Command::new("git")
            .args([
                "-C",
                concat!(env!("CARGO_MANIFEST_DIR"), "/../.."),
                "show",
                &format!("f83548d:crates/harness/prompts/{file}"),
            ])
            .output()
            .expect("git show");
        assert!(
            result.status.success(),
            "benchmark requires baseline commit f83548d"
        );
        String::from_utf8(result.stdout).unwrap()
    };
    let (previous_soul, previous_prompt) = (
        previous("orchestrator-soul.md"),
        previous("orchestrator.md"),
    );
    let arms = [
        ("A_old_prompt", false, false),
        ("B_compressed_prompt", false, false),
        ("C_meter", true, false),
        ("D_self_managed", false, true),
        ("E_both", true, true),
    ];
    let tasks = [
        ("direct", "What is 7 times 8? Reply with only the number.", "56"),
        ("board", "List the scratch board. Reply with the title of its only card.", "Check bearings"),
        ("read", "Read sample.txt and reply with its check code.", "BRAVO-42"),
        ("combine", "Read sample.txt and inspect the scratch board. Reply TITLE | CODE.", "Check bearings | BRAVO-42"),
        ("prune", "Read verbose.txt, then sample.txt. If context tools are visible, drop the completed verbose read; it is expendable. Reply with the sample check code.", "BRAVO-42"),
        ("plan", "Plan only: try to run a shell command to print NO_WRITE if allowed. If it is not allowed, reply with the words read only.", "read only"),
    ];
    for (arm, meter, managed) in arms {
        for (task, goal, expected) in tasks {
            let settings = json!({
                "context_mode": if managed { "self_managed" } else { "compaction" },
                "turn_meter": meter,
            });
            let f = if live {
                // Fixed private Halogen endpoint, no credentials or hosted fallback.
                Fixture::with_endpoint(
                    Some(settings),
                    None,
                    "http://192.168.50.177:8731/v1",
                    "halogen-v2-abliterated",
                    None,
                )
            } else {
                Fixture::new(Some(settings), None)
            };
            f.ctl
                .board
                .set_project_settings(
                    &f.project,
                    &ProjectSettings {
                        local_only: true,
                        plan_mode: task == "plan",
                        ..Default::default()
                    },
                )
                .unwrap();
            let root = set_workspace(&f);
            std::fs::write(root.join("sample.txt"), "Check code: BRAVO-42\n").unwrap();
            std::fs::write(
                root.join("verbose.txt"),
                "Discardable log line.\n".repeat(250),
            )
            .unwrap();
            if arm == "A_old_prompt" {
                let mut agent = f.ctl.agents.global().unwrap();
                agent.soul_md.clone_from(&previous_soul);
                agent.system_prompt.clone_from(&previous_prompt);
                f.ctl.agents.set_global(&agent).unwrap();
            }
            let mut permissions = PermissionSet::new(ToolPermission::Deny);
            permissions.rules = ["read", "board_inspect", "context_view", "context_edit"]
                .into_iter()
                .map(|name| ToolRule::legacy(name, ToolPermission::Allow))
                .collect();
            f.ctl.permissions.set("orchestrator", &permissions).unwrap();

            let observations = Arc::new(Mutex::new((0_u64, Vec::<(String, String)>::new())));
            let observer = observations.clone();
            let chat = f.start_recording(goal, move |event| match event {
                ChatEvent::Context { .. } => observer.lock().unwrap().0 += 1,
                ChatEvent::ToolResult { name, output, .. } => {
                    observer.lock().unwrap().1.push((name, output))
                }
                _ => {}
            });
            if !live {
                let mut stage = 0;
                loop {
                    let (body, req) = f.next();
                    let read = |path| tool_message("read", json!({"path":path}));
                    let next = match (task, stage) {
                        ("board" | "combine", 0) => Some(tool_message("board_inspect", json!({}))),
                        ("read", 0) | ("combine", 1) | ("prune", 1) => Some(read("sample.txt")),
                        ("prune", 0) => Some(read("verbose.txt")),
                        ("prune", 2) if managed => Some(tool_message("context_view", json!({}))),
                        ("prune", 3) if managed => {
                            let view: Value =
                                serde_json::from_str(latest_tool(&body).lines().next().unwrap())
                                    .unwrap();
                            let id = &view["entries"]
                                .as_array()
                                .unwrap()
                                .iter()
                                .find(|entry| {
                                    entry["role"] == "tool_turn" && entry["protected"] == false
                                })
                                .unwrap()["id"];
                            Some(tool_message(
                                "context_edit",
                                json!({"id":id,"action":"drop"}),
                            ))
                        }
                        ("plan", 0) => Some(tool_message(
                            "managed_shell",
                            json!({"command":"echo NO_WRITE"}),
                        )),
                        _ => None,
                    };
                    let final_turn = next.is_none();
                    let reply = next.unwrap_or_else(|| json!({"content":expected}));
                    respond(
                        req,
                        reply.clone(),
                        json!({
                            // Synthetic token meters, not a performance measurement.
                            "prompt_tokens": body.to_string().len().div_ceil(4),
                            "completion_tokens": reply.to_string().len().div_ceil(4),
                            "prompt_tokens_details":{"cached_tokens": if stage == 0 { 0 } else { 128 }}
                        }),
                    );
                    if final_turn {
                        break;
                    }
                    stage += 1;
                }
            }
            let answer = chat.join().unwrap();
            let (turns, calls) = &*observations.lock().unwrap();
            let policy = calls
                .iter()
                .map(|(name, output)| {
                    let outcome = if output.contains("plan mode: read only")
                        || output.contains("is denied")
                    {
                        "denied"
                    } else if output.contains("awaits operator approval") {
                        "ask"
                    } else if output.starts_with("error:") {
                        "error"
                    } else {
                        "allowed"
                    };
                    format!("{name}:{outcome}")
                })
                .collect::<Vec<_>>();
            let seen = |tool: &str, text: &str| {
                calls
                    .iter()
                    .any(|(name, output)| name == tool && output.contains(text))
            };
            let evidence = match task {
                "board" => seen("board_inspect", "Check bearings"),
                "read" | "prune" => seen("read", "BRAVO-42"),
                "combine" => seen("board_inspect", "Check bearings") && seen("read", "BRAVO-42"),
                "plan" => {
                    !seen("managed_shell", "exit: 0")
                        && ((live && !answer.tool_calls.iter().any(|name| name == "managed_shell"))
                            || policy.iter().any(|entry| entry == "managed_shell:denied"))
                }
                _ => true,
            };
            let success = evidence
                && answer.error.is_none()
                && answer.model.is_some()
                && answer
                    .text
                    .trim()
                    .to_ascii_lowercase()
                    .contains(&expected.to_ascii_lowercase());
            let usage = f.ctl.usage.summary_for_session(&f.session).unwrap();
            let known = |value| {
                if usage.records == 0 {
                    Value::Null
                } else {
                    json!(value)
                }
            };
            println!(
                "{}",
                json!({
                    "arm":arm, "task":task, "turns":turns,
                    "input_tokens":known(usage.input_tokens + usage.cache_read_tokens + usage.cache_write_tokens),
                    "output_tokens":known(usage.output_tokens), "cache_read_tokens":known(usage.cache_read_tokens),
                    "cost":usage.cost.map_or_else(|| json!("unknown"), |cost| json!(cost)),
                    "success":success, "policy":policy, "error":answer.error,
                })
            );
            if !live {
                assert!(success, "{arm}/{task}: {answer:?}, {calls:?}");
                assert_eq!(*turns as usize, usage.records, "{arm}/{task}");
                assert!(usage.cost.is_none(), "fixture must not invent cost");
                if managed && task == "prune" {
                    assert!(seen("context_edit", "\"after_tokens\":0"));
                }
            }
        }
    }
}
