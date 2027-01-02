use harness::agents::{AgentDefinition, AgentScope};
use harness::controller::Controller;
use harness::model_routing::{ModelRoute, ModelTarget};
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
use harness::server::Api;
use harness::tool_permissions::{PermissionSet, ToolPermission};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tiny_http::{Response, Server};

#[cfg(target_os = "linux")]
#[path = "support/syncs.rs"]
mod syncs;

fn answer(text: &str) -> Value {
    json!({"choices":[{"message":{"content":text}}],"usage":{"prompt_tokens":7,"completion_tokens":2}})
}

fn tasks(prompts: &[&str]) -> Value {
    let calls = prompts.iter().enumerate().map(|(i,prompt)| json!({
        "id": format!("task-{i}"), "type":"function", "function":{"name":"task",
        "arguments": json!({"agent":"reader","prompt":prompt,"description":"Read the fixture"}).to_string()}
    })).collect::<Vec<_>>();
    json!({"choices":[{"message":{"tool_calls":calls}}],"usage":{"prompt_tokens":5,"completion_tokens":2}})
}

fn tool(name: &str, arguments: Value) -> Value {
    json!({"choices":[{"message":{"tool_calls":[{
        "id":"child-call","type":"function","function":{"name":name,"arguments":arguments.to_string()}
    }]}}],"usage":{"prompt_tokens":7,"completion_tokens":2}})
}

fn frame(data: &str) -> (&str, Value) {
    let (kind, payload) = data.split_once("\ndata: ").unwrap();
    (
        kind.strip_prefix("event: ").unwrap(),
        serde_json::from_str(payload.trim()).unwrap(),
    )
}

fn last(body: &Value) -> &Value {
    body["messages"].as_array().unwrap().last().unwrap()
}

struct Fixture {
    controller: Arc<Controller>,
    api: Api,
    project: String,
    session: String,
    provider_id: String,
    close: Arc<AtomicBool>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.close.store(true, Ordering::Release);
    }
}

impl Fixture {
    fn new(reply: impl Fn(Value) -> Value + Send + Sync + 'static) -> Self {
        let server = Server::http("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", server.server_addr());
        let controller =
            Arc::new(Controller::open_fixture(&Controller::scratch("m73"), 1).unwrap());
        let project = controller.board.create_project("m73").unwrap().id;
        let session = controller
            .sessions
            .create("orchestrator", &project, "m73")
            .unwrap()
            .id;
        let provider_id = controller
            .providers
            .create_with_protocol(
                "fixture",
                ProviderKind::Local,
                "parent",
                Some(&endpoint),
                AuthSource::None,
                ProviderProtocol::OpenAI,
            )
            .unwrap()
            .id;
        for (key, model) in [("orchestrator", "parent"), ("reader-route", "child")] {
            controller
                .routes
                .upsert(&ModelRoute {
                    key: key.into(),
                    project_id: Some(project.clone()),
                    primary: ModelTarget {
                        provider_id: provider_id.clone(),
                        model: model.into(),
                    },
                    fallbacks: vec![],
                })
                .unwrap();
        }
        controller
            .agents
            .upsert(&AgentDefinition {
                name: "reader".into(),
                soul_md: "reader instructions".into(),
                system_prompt: "Answer only the fixture".into(),
                model: "reader-route".into(),
                planner_model: None,
                editor_model: None,
                tool_allow: vec![],
                scope: AgentScope::Project(project.clone()),
            })
            .unwrap();
        controller
            .permissions
            .set("reader", &PermissionSet::new(ToolPermission::Allow))
            .unwrap();
        let reply = Arc::new(reply);
        let close = Arc::new(AtomicBool::new(false));
        let shutdown = close.clone();
        std::thread::spawn(move || {
            while !shutdown.load(Ordering::Acquire) {
                let Ok(Some(mut request)) = server.recv_timeout(Duration::from_millis(100)) else {
                    continue;
                };
                let reply = reply.clone();
                std::thread::spawn(move || {
                    let body = serde_json::from_reader(request.as_reader()).unwrap();
                    let _ = request.respond(Response::from_string(reply(body).to_string()));
                });
            }
        });
        Self {
            api: Api::new(controller.clone()),
            controller,
            project,
            session,
            provider_id,
            close,
        }
    }

    fn chat(&self, input: &str, sink: &mut dyn FnMut(&str)) {
        self.api
            .stream_chat(
                &json!({
                    "project_id": self.project, "session_id": self.session, "input": input,
                })
                .to_string(),
                sink,
            )
            .unwrap();
    }

    fn collect(&self, input: &str) -> Vec<(String, Value)> {
        let mut frames = Vec::new();
        self.chat(input, &mut |raw| {
            let (kind, data) = frame(raw);
            frames.push((kind.into(), data));
        });
        frames
    }

    fn set_parent_rule(&self, name: &str, permission: ToolPermission) {
        assert_eq!(
            self.api
                .handle(
                    "PUT",
                    "/api/permissions/orchestrator",
                    &json!({
                        "default":"allow","rules":[{"pattern":name,"permission":permission}]
                    })
                    .to_string()
                )
                .0,
            200
        );
    }
}

#[test]
fn task_runs_fresh_child_and_returns_a_linked_result() {
    let f = Fixture::new(|body| {
        let messages = body["messages"].as_array().unwrap();
        let last = messages.last().unwrap();
        if body["model"] == "child" {
            let expected_len = if cfg!(target_os = "linux") { 3 } else { 2 };
            assert!(
                messages.len() == expected_len
                    || (messages.len() == 2 && cfg!(target_os = "linux")),
                "{messages:?}"
            );
            assert!(messages[0]["content"]
                .as_str()
                .unwrap()
                .contains("reader instructions"));
            if messages.len() == 3 {
                assert!(
                    messages[1]["content"]
                        .as_str()
                        .unwrap()
                        .contains("[terminal brief]"),
                    "unexpected middle message in child prompt: {messages:?}"
                );
            }
            assert_eq!(last["content"], "child-only goal");
            answer("child answer")
        } else if last["role"] == "tool" {
            let result = last["content"].as_str().unwrap();
            assert!(
                result.contains("child answer") && result.contains("full transcript: session ses-"),
                "{body}"
            );
            answer("parent answer")
        } else {
            assert!(
                body["tools"].as_array().unwrap().iter().any(|tool| {
                    tool["function"]["name"] == "task"
                        && tool["function"]["description"]
                            .as_str()
                            .unwrap()
                            .contains("reader")
                }),
                "missing task schema generated from the registry"
            );
            tasks(&["child-only goal"])
        }
    });
    f.controller
        .gate
        .set_limit(&f.provider_id, Some(1))
        .unwrap();
    let mut sse = String::new();
    f.chat("parent-only goal", &mut |frame| sse.push_str(frame));
    assert!(sse.contains("parent answer"), "{sse}");
    assert!(sse.contains("event: subagent_finished"), "{sse}");
    let (_, body) = f
        .api
        .handle("GET", &format!("/api/sessions?project={}", f.project), "");
    let sessions: Value = serde_json::from_str(&body).unwrap();
    let child = sessions
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["agent"] == "reader")
        .unwrap();
    assert_eq!(child["parent_id"], f.session);
    assert_eq!(child["status"], "completed");
    let rows = f.controller.sessions.transcript(&f.session).unwrap();
    let entry: Value =
        serde_json::from_str(&rows.iter().find(|row| row.role == "subagent").unwrap().text)
            .unwrap();
    assert_eq!(entry["session_id"], child["id"]);
    assert_eq!(entry["result_excerpt"], "child answer");
    let ordered: Vec<_> = sse
        .split("\n\n")
        .filter(|line| !line.is_empty())
        .map(frame)
        .collect();
    let started = ordered
        .iter()
        .position(|(kind, _)| *kind == "subagent_started")
        .unwrap();
    let delta = ordered
        .iter()
        .position(|(kind, data)| *kind == "subagent_event" && data["event"]["type"] == "delta")
        .unwrap();
    let finished = ordered
        .iter()
        .position(|(kind, _)| *kind == "subagent_finished")
        .unwrap();
    let result = ordered
        .iter()
        .position(|(kind, _)| *kind == "tool_result")
        .unwrap();
    assert!(started < delta && delta < finished && finished < result);
    assert_eq!(ordered[started].1["id"], "task-0");
    assert_eq!(ordered[delta].1["id"], "task-0");
    assert_eq!(ordered[finished].1["usage"]["tokens"], 9);
    assert_eq!(ordered[finished].1["usage"]["cost"], Value::Null);
    let (_, body) = f.api.handle("GET", "/api/usage/export", "");
    let body: Value = serde_json::from_str(&body).unwrap();
    let usage = body["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["session_id"] == child["id"])
        .unwrap();
    assert_eq!(usage["kind"], "subagent");
    assert_eq!(usage["parent_session_id"], f.session);
    let (_, summary) = f
        .api
        .handle("GET", &format!("/api/usage?session={}", f.session), "");
    let summary: Value = serde_json::from_str(&summary).unwrap();
    assert_eq!(summary["input_tokens"], 19);
    assert_eq!(summary["output_tokens"], 6);
    assert_eq!(summary["records"], 3); // Two parent requests and one child request.
}

#[test]
fn independent_tasks_overlap_but_at_most_four_can_run() {
    let running = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let f = Fixture::new({
        let (running, peak) = (running.clone(), peak.clone());
        move |body| {
            if body["model"] == "child" {
                let current = running.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(current, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(80));
                running.fetch_sub(1, Ordering::SeqCst);
                return answer("child");
            }
            let last_msg = last(&body);
            if last_msg["role"] == "user" && last_msg["content"] == "serial batch fixture" {
                tasks(&["one", "two", "three", "four", "five"])
            } else if last_msg["role"] == "user" && last_msg["content"] == "cap fixture" {
                tasks(&["sixth"])
            } else {
                answer("done")
            }
        }
    });
    f.controller
        .gate
        .set_limit(&f.provider_id, Some(4))
        .unwrap();
    let frames = f.collect("serial batch fixture");
    assert_eq!(
        frames
            .iter()
            .filter(|(type_, _)| type_ == "subagent_started")
            .count(),
        5,
        "{frames:?}"
    );
    assert_eq!(peak.load(Ordering::SeqCst), 1);

    // Seed four active child sessions for the parent and verify the next task
    // call still hits MAX_RUNNING = 4 enforcement in sessions.create_child.
    let db_path = f.controller.dir.join("sessions.db");
    assert!(
        db_path.is_file(),
        "expected sessions.db at {}",
        db_path.display()
    );
    let conn = rusqlite::Connection::open(db_path).unwrap();
    let now = chrono::Utc::now().to_rfc3339();
    for i in 0..4 {
        conn.execute(
            "INSERT INTO sessions (id, agent, project, goal, status, created_at, updated_at, parent_id, profile_id)
             VALUES (?1, 'reader', ?2, 'active child', 'running', ?3, ?3, ?4, 'general')",
            rusqlite::params![format!("ses-cap-{i}"), f.project, now, f.session],
        )
        .unwrap();
    }
    let capped = f.collect("cap fixture");
    assert!(
        capped.iter().any(|(type_, data)| type_ == "tool_result"
            && data["output"]
                .as_str()
                .unwrap()
                .contains("at most 4 subagents can run per parent")),
        "{capped:?}"
    );
}

#[test]
fn depth_limit_rejects_the_fourth_generation() {
    let f = Fixture::new(|body| {
        if last(&body)["role"] == "tool" {
            answer("done")
        } else {
            tasks(&["delegate again"])
        }
    });
    f.controller
        .gate
        .set_limit(&f.provider_id, Some(1))
        .unwrap();
    let frames = f.collect("depth fixture");
    let deepest = frames
        .iter()
        .flat_map(|(_, data)| data["event"].as_object());
    assert_eq!(
        f.controller.sessions.list(Some(&f.project)).unwrap().len(),
        4
    );
    assert!(
        deepest.into_iter().any(|event| event["data"]
            .to_string()
            .contains("subagent depth limit is 3")),
        "{frames:?}"
    );
}

#[test]
fn a_parent_deny_cannot_be_bypassed_by_a_child_tool_call() {
    let child_requests = Arc::new(AtomicUsize::new(0));
    let count = child_requests.clone();
    let f = Fixture::new(move |body| {
        if body["model"] == "child" {
            count.fetch_add(1, Ordering::SeqCst);
            assert!(!body["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["function"]["name"] == "glob"));
            tool("glob", json!({"pattern":"*"}))
        } else if last(&body)["role"] == "tool" {
            assert!(last(&body)["content"]
                .as_str()
                .unwrap()
                .contains("glob is denied"));
            answer("parent handled tool error")
        } else {
            tasks(&["attempt denied glob"])
        }
    });
    f.set_parent_rule("glob", ToolPermission::Deny);
    let frames = f.collect("intersection fixture");
    assert!(
        frames
            .iter()
            .any(|(kind, data)| kind == "subagent_finished" && data["status"] == "error"),
        "{frames:?}"
    );
    assert_eq!(child_requests.load(Ordering::SeqCst), 1);
}

#[test]
#[cfg(target_os = "linux")]
fn child_install_request_pauses_for_the_parent_operator_and_resumes_on_denial() {
    let resumed = Arc::new(AtomicBool::new(false));
    let observed = resumed.clone();
    let f = Fixture::new(move |body| {
        if last(&body)["role"] == "tool" {
            if body["model"] == "child" {
                observed.store(
                    last(&body)["content"]
                        .as_str()
                        .unwrap()
                        .contains("denied by the operator"),
                    Ordering::Release,
                );
            }
            answer("done")
        } else if body["model"] == "child" {
            assert!(body["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["function"]["name"] == "request_install"));
            tool(
                "request_install",
                json!({"source":"npm","name":"fixture-tool","version":"1.0.0","reason":"Read fixture data"}),
            )
        } else {
            tasks(&["ask for the fixture tool"])
        }
    });
    let grant = serde_json::from_value(json!({
        "default":"allow", "order":"last_match",
        "rules":[{"tool":"request_install","project":f.project,"permission":"allow"}]
    }))
    .unwrap();
    f.controller.permissions.set("reader", &grant).unwrap();
    let owner = f
        .controller
        .auth
        .setup_owner("operator", "fixture-password")
        .unwrap()
        .unwrap();
    let mut requests = 0;
    f.chat("install fixture", &mut |raw| {
        let (kind, data) = frame(raw);
        if kind == "subagent_event" && data["event"]["type"] == "approval" {
            let request = &data["event"]["data"];
            let id = request["request_id"].as_str().unwrap();
            let pending = f.controller.permissions.pending(Some("reader")).unwrap();
            assert_eq!(pending.len(), 1);
            assert_eq!(pending[0].session.as_deref(), Some(f.session.as_str()));
            let preview = pending[0].proposal.as_ref().unwrap();
            assert_eq!(preview["workstation"], "reader");
            assert_eq!(preview["agent"], "reader");
            assert_eq!(request["remember_options"], json!(["once"]));
            let path = format!("/api/permissions/approvals/{id}/deny");
            assert_eq!(
                f.api
                    .handle_with_auth("POST", &path, "", Some(&owner.token))
                    .0,
                200
            );
            requests += 1;
        }
    });
    assert_eq!(requests, 1);
    assert!(resumed.load(Ordering::Acquire));
}

#[test]
fn a_child_ask_is_a_scoped_parent_approval_and_stop_cancels_it() {
    for stop in [false, true] {
        let f = Fixture::new(|body| {
            if last(&body)["role"] == "tool" {
                answer("done")
            } else if body["model"] == "child" {
                tool("glob", json!({"pattern":"*"}))
            } else {
                tasks(&["needs approval"])
            }
        });
        f.set_parent_rule("glob", ToolPermission::Ask);
        let mut frames = Vec::new();
        let mut decision_latency = None;
        f.chat("approval fixture", &mut |raw| {
            let (type_, data) = frame(raw);
            if type_ == "subagent_event" && data["event"]["type"] == "approval" {
                let at = Instant::now();
                let request = &data["event"]["data"];
                let id = request["request_id"].as_str().unwrap();
                let pending = f.controller.permissions.pending(Some("reader")).unwrap();
                assert_eq!(pending[0].session.as_deref(), Some(f.session.as_str()));
                assert_eq!(request["remember_options"], json!(["once"]));
                if stop {
                    let route = format!("/api/sessions/{}/stop", f.session);
                    assert_eq!(
                        f.api.handle("POST", &route, r#"{"project_id":"other"}"#).0,
                        404
                    );
                    assert_eq!(
                        f.api
                            .handle("POST", &route, &json!({"project_id":f.project}).to_string())
                            .0,
                        200
                    );
                } else {
                    assert_eq!(
                        f.api
                            .handle(
                                "POST",
                                &format!("/api/permissions/approvals/{id}/approve"),
                                ""
                            )
                            .0,
                        200
                    );
                }
                decision_latency = Some(at.elapsed());
            }
            frames.push((type_.to_string(), data));
        });
        assert!(
            frames.iter().any(|(kind, data)| kind == "subagent_finished"
                && data["status"] == if stop { "stopped" } else { "done" }),
            "{frames:?}"
        );
        assert!(f
            .controller
            .permissions
            .pending(Some("reader"))
            .unwrap()
            .is_empty());
        assert!(
            decision_latency.is_some_and(|elapsed| elapsed < Duration::from_secs(30)),
            "handling the approval decision took {decision_latency:?}"
        );
        if !stop {
            assert!(
                frames.iter().any(|(kind, data)| kind == "subagent_event"
                    && data["event"]["type"] == "tool_result"
                    && data["event"]["data"]["name"] == "glob"
                    && data["event"]["data"]["output"]
                        .as_str()
                        .is_some_and(|out| !out.starts_with("error:"))),
                "the approved tool did not run: {frames:?}"
            );
        }
    }
}

#[test]
fn leading_mention_routes_directly_and_keeps_utf8_result_under_eight_kib() {
    let f = Fixture::new(|body| {
        assert_eq!(
            body["model"], "child",
            "mention must not ask the parent model"
        );
        assert_eq!(last(&body)["content"], "read the selected fixture");
        answer(&"é".repeat(6000))
    });
    let frames = f.collect("@reader read the selected fixture");
    let result = frames.iter().find(|(kind, _)| kind == "done").unwrap().1["text"]
        .as_str()
        .unwrap();
    assert!(
        result.len() <= 8192 && result.contains("full transcript: session ses-"),
        "{frames:?}"
    );
    let entry = frames
        .iter()
        .find(|(kind, _)| kind == "subagent_started")
        .unwrap();
    let child = entry.1["session_id"].as_str().unwrap();
    let rows = f.controller.sessions.transcript(child).unwrap();
    assert_eq!(
        rows.iter()
            .find(|row| row.role == "assistant")
            .unwrap()
            .text
            .len(),
        12000
    );
    assert_ne!(f.api.handle("POST", "/api/chat", &json!({
        "project_id":f.project,"session_id":child,"input":"resume with broader permissions"
    }).to_string()).0, 200);
}

#[test]
fn stop_interrupts_a_child_waiting_for_the_provider() {
    let (started, entered) = std::sync::mpsc::channel();
    let (release, held) = std::sync::mpsc::channel();
    let held = std::sync::Mutex::new(held);
    let replied = Arc::new(AtomicBool::new(false));
    let response_started = replied.clone();
    let f = Fixture::new(move |body| {
        if body["model"] == "child" {
            started.send(()).unwrap();
            // Keep the provider response pending until after the client exits.
            // A deadline only prevents a failed test from lingering.
            let _ = held.lock().unwrap().recv_timeout(Duration::from_secs(30));
            response_started.store(true, Ordering::Release);
            return answer("late answer");
        }
        if last(&body)["role"] == "tool" {
            answer("parent done")
        } else {
            tasks(&["wait for the provider"])
        }
    });
    std::thread::scope(|scope| {
        let handle = scope.spawn(|| f.collect("stop fixture"));
        entered.recv_timeout(Duration::from_secs(60)).unwrap();
        #[cfg(target_os = "linux")]
        let sqlite = f.controller.dir.join("sessions.db").is_file();
        #[cfg(target_os = "linux")]
        if sqlite {
            syncs::watch(&f.controller.dir);
        }
        let stopped_at = Instant::now();
        assert_eq!(
            f.api
                .handle(
                    "POST",
                    &format!("/api/sessions/{}/stop", f.session),
                    &json!({"project_id":f.project}).to_string()
                )
                .0,
            200
        );
        let frames = handle.join().unwrap();
        let stop_to_join = stopped_at.elapsed();
        assert!(
            !replied.load(Ordering::Acquire),
            "Stop waited for the provider reply"
        );
        release.send(()).unwrap();
        #[cfg(target_os = "linux")]
        if sqlite {
            let syncs::Counts {
                terminals,
                traces,
                sessions,
                usage,
            } = syncs::counts();
            eprintln!("Stop-to-join syncs: terminals={terminals}, traces={traces}, sessions={sessions}, usage={usage}");
            assert_eq!(terminals, 0, "the child did not open a terminal");
            assert!(
                traces > 0 && traces <= 3,
                "trace finalisation wrote {traces} times"
            );
            assert!(
                sessions > 0 && sessions <= 5,
                "session finalisation wrote {sessions} times"
            );
            assert!(usage > 0, "cancelled provider usage must be durable");
        }
        assert!(
            stop_to_join < Duration::from_secs(15),
            "Stop-to-join took {stop_to_join:?}"
        );
        let finish = frames
            .iter()
            .find(|(kind, _)| kind == "subagent_finished")
            .unwrap();
        assert_eq!(finish.1["status"], "stopped", "{frames:?}");
        assert!(finish.1["usage"]["tokens"].as_u64().unwrap() > 0);
        assert_eq!(finish.1["usage"]["estimated"], true);
        let (_, export) = f.api.handle("GET", "/api/usage/export", "");
        let exported: Value = serde_json::from_str(&export).unwrap();
        assert!(
            exported["records"].as_array().unwrap().iter().any(|row| {
                row["kind"] == "subagent"
                    && row["estimated"] == true
                    && row["sample"]["output_tokens"] == 0
            }),
            "{export}"
        );
        assert!(
            !frames
                .iter()
                .any(|(_, data)| data.to_string().contains("late answer")),
            "{frames:?}"
        );
    });
}

#[test]
fn card_run_shows_nested_child_without_replacing_the_main_transcript() {
    use harness::card_run::{run_card, CardRunPolicy};
    use harness::fixture::DisposableRepo;
    let f = Fixture::new(|body| {
        if body["model"] == "child" {
            answer("card child answer")
        } else if last(&body)["role"] == "tool" {
            assert!(last(&body)["content"]
                .as_str()
                .unwrap()
                .contains("card child answer"));
            answer("parent card answer")
        } else {
            tasks(&["card child goal"])
        }
    });
    let repo = DisposableRepo::new("m73-card");
    repo.write(
        "Cargo.toml",
        "[package]\nname = \"m73_card\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    std::fs::create_dir_all(repo.root.join("src")).unwrap();
    repo.write("src/lib.rs", "#[test]\nfn card_fixture() {}\n");
    repo.git_ok(&["add", "."]);
    repo.git_ok(&["commit", "-qm", "fixture"]);
    harness::git_projects::locate(&f.controller.board, &f.project, repo.root.to_str().unwrap())
        .unwrap();
    let card = f
        .controller
        .board
        .create_card(&f.project, "Run task", "", 3, &[])
        .unwrap();
    let outcome = run_card(&f.controller, &card.id, &CardRunPolicy::default()).unwrap();
    assert_eq!(outcome.error, None, "{outcome:?}");
    let (_, body) = f
        .api
        .handle("GET", &format!("/api/cards/{}/transcript", card.id), "");
    let report: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(report["runs"].as_array().unwrap().len(), 1);
    let entry: Value = serde_json::from_str(
        report["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["role"] == "subagent")
            .unwrap()["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(entry["result_excerpt"], "card child answer");
    let child = f
        .controller
        .sessions
        .get(entry["session_id"].as_str().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(child.parent_id.as_deref(), report["session"]["id"].as_str());
    assert_eq!(child.card_id.as_deref(), Some(card.id.as_str()));
    assert!(f.controller.sessions.is_card_run(&child.id).unwrap());
}

#[test]
fn card_subagents_share_the_turn_budget_of_their_parent_run() {
    card_subagent_budget(false);
}

#[test]
fn unlimited_card_subagents_continue_past_the_saved_turn_limit() {
    card_subagent_budget(true);
}

fn card_subagent_budget(unlimited: bool) {
    use harness::card_run::{run_card, CardRunPolicy};
    use harness::fixture::DisposableRepo;
    let parent_requests = Arc::new(AtomicUsize::new(0));
    let counter = parent_requests.clone();
    let f = Fixture::new(move |body| {
        if body["model"] == "child" {
            answer("child answer")
        } else if counter.fetch_add(1, Ordering::SeqCst) < 2 {
            tasks(&["first child goal"])
        } else {
            answer("parent answer")
        }
    });
    let repo = DisposableRepo::new("m73-budget");
    repo.write(
        "Cargo.toml",
        "[package]\nname = \"m73_budget\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    std::fs::create_dir_all(repo.root.join("src")).unwrap();
    repo.write("src/lib.rs", "#[test]\nfn card_fixture() {}\n");
    repo.git_ok(&["add", "."]);
    repo.git_ok(&["commit", "-qm", "fixture"]);
    harness::git_projects::locate(&f.controller.board, &f.project, repo.root.to_str().unwrap())
        .unwrap();
    let (status, body) = f.api.handle(
        "PATCH",
        &format!("/api/projects/{}/settings", f.project),
        &json!({"max_turns": 3, "unlimited_run_budget":unlimited}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let card = f
        .controller
        .board
        .create_card(&f.project, "Run tasks", "", 3, &[])
        .unwrap();
    let outcome = run_card(&f.controller, &card.id, &CardRunPolicy::default()).unwrap();
    if unlimited {
        assert_eq!(outcome.error, None, "{outcome:?}");
        assert_eq!(parent_requests.load(Ordering::SeqCst), 3);
        return;
    }
    // Parent turn 1 and 2 plus the first child's turn use the 3 turns of the
    // run. The second child and the parent's third turn are over the limit.
    assert!(
        outcome
            .error
            .as_deref()
            .is_some_and(|error| error.contains("stopped after 3 model turns (project limit)")),
        "{outcome:?}"
    );
}

#[test]
fn steer_propagates_to_active_child_subagent() {
    let (started, entered) = std::sync::mpsc::channel();
    let (release, held) = std::sync::mpsc::channel();
    let held = std::sync::Mutex::new(held);
    let replied = Arc::new(AtomicBool::new(false));
    let response_started = replied.clone();
    let f = Fixture::new(move |body| {
        if body["model"] == "child" {
            started.send(()).unwrap();
            let _ = held.lock().unwrap().recv_timeout(Duration::from_secs(30));
            response_started.store(true, Ordering::Release);
            return answer("late child answer");
        }
        if last(&body)["content"] == "redirect" || last(&body)["role"] == "tool" {
            answer("steered parent done")
        } else {
            tasks(&["wait for the provider"])
        }
    });
    let frames = std::thread::scope(|scope| {
        let handle = scope.spawn(|| f.collect("steer fixture"));
        entered.recv_timeout(Duration::from_secs(60)).unwrap();
        let (status, body) = f.api.handle(
            "POST",
            &format!("/api/sessions/{}/inject", f.session),
            &json!({"kind": "steer", "text": "redirect"}).to_string(),
        );
        assert_eq!(status, 201, "{body}");
        let frames = handle.join().unwrap();
        assert!(
            !replied.load(Ordering::Acquire),
            "steer did not interrupt the active child subagent"
        );
        let _ = release.send(());
        frames
    });
    assert!(
        frames.iter().any(|(kind, _)| kind == "done"),
        "expected done frame: {frames:?}"
    );
}

#[test]
fn subagent_interaction_pending_propagates_to_parent() {
    use harness::card_run::{run_card, CardRunPolicy};
    use harness::fixture::DisposableRepo;
    use harness::sessions::SessionStatus;
    let controller = Arc::new(
        Controller::open_fixture(&Controller::scratch("m73-wait"), 1)
            .unwrap()
            .with_interaction_wait(Duration::from_millis(150)),
    );
    let server = Server::http("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", server.server_addr());
    let close = Arc::new(AtomicBool::new(false));
    let shutdown = close.clone();
    std::thread::spawn(move || {
        while !shutdown.load(Ordering::Acquire) {
            let Ok(Some(mut request)) = server.recv_timeout(Duration::from_millis(100)) else {
                continue;
            };
            let body: Value = serde_json::from_reader(request.as_reader()).unwrap();
            let reply = if body["model"] == "child" {
                tool(
                    "ask_operator",
                    json!({"prompt": "Which value should I use?"}),
                )
            } else if last(&body)["role"] == "tool" {
                answer("parent should have waited instead of continuing")
            } else {
                tasks(&["ask the operator for input"])
            };
            let _ = request.respond(Response::from_string(reply.to_string()));
        }
    });
    let project = controller.board.create_project("m73-wait").unwrap().id;
    let provider_id = controller
        .providers
        .create_with_protocol(
            "fixture",
            ProviderKind::Local,
            "parent",
            Some(&endpoint),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap()
        .id;
    for (key, model) in [("orchestrator", "parent"), ("reader-route", "child")] {
        controller
            .routes
            .upsert(&ModelRoute {
                key: key.into(),
                project_id: Some(project.clone()),
                primary: ModelTarget {
                    provider_id: provider_id.clone(),
                    model: model.into(),
                },
                fallbacks: vec![],
            })
            .unwrap();
    }
    controller
        .agents
        .upsert(&AgentDefinition {
            name: "reader".into(),
            soul_md: "reader instructions".into(),
            system_prompt: "Answer only the fixture".into(),
            model: "reader-route".into(),
            planner_model: None,
            editor_model: None,
            tool_allow: vec![],
            scope: AgentScope::Project(project.clone()),
        })
        .unwrap();
    controller
        .permissions
        .set("reader", &PermissionSet::new(ToolPermission::Allow))
        .unwrap();
    let repo = DisposableRepo::new("m73-wait-repo");
    repo.write("README.md", "fixture\n");
    repo.git_ok(&["add", "."]);
    repo.git_ok(&["commit", "-qm", "fixture"]);
    harness::git_projects::locate(&controller.board, &project, repo.root.to_str().unwrap())
        .unwrap();
    let card = controller
        .board
        .create_card(&project, "Ask task", "", 3, &[])
        .unwrap();
    let outcome = run_card(&controller, &card.id, &CardRunPolicy::default()).unwrap();
    close.store(true, Ordering::Release);
    assert_eq!(
        outcome.status, "waiting_for_operator",
        "child InteractionPending should propagate to parent: {outcome:?}"
    );
    let sessions = controller.sessions.card_sessions(&card.id).unwrap();
    let child = sessions
        .iter()
        .filter_map(|id| controller.sessions.get(id).ok().flatten())
        .chain(
            controller
                .sessions
                .list(Some(&project))
                .unwrap()
                .into_iter(),
        )
        .find(|s| s.parent_id.is_some())
        .expect("child session must exist");
    assert_eq!(
        child.status,
        SessionStatus::Waiting,
        "child session should be marked waiting, got {:?}",
        child.status
    );
}
