//! Model-facing instruction context and durable retry evidence.

use harness::controller::Controller;
use harness::fixture::DisposableRepo;
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
use harness::server::Api;
use harness::tool_permissions::PermissionSet;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

const DONE: &str = r#"{"choices":[{"message":{"role":"assistant","content":"done"}}]}"#;
const GUIDANCE_POLICY: &str = "Project guidance maintenance:";

fn call(name: &str, args: Value) -> String {
    json!({"choices":[{"message":{"role":"assistant","tool_calls":[
        {"id":"call-1","type":"function","function":{"name":name,"arguments":args.to_string()}}
    ]}}]})
    .to_string()
}

fn serve(replies: Vec<String>) -> (String, Arc<Mutex<Vec<Value>>>) {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    std::thread::spawn(move || {
        for reply in replies {
            let Some(mut request) = server
                .recv_timeout(std::time::Duration::from_secs(60))
                .unwrap()
            else {
                return;
            };
            let body: Value = serde_json::from_reader(request.as_reader()).unwrap();
            sink.lock().unwrap().push(body);
            request
                .respond(tiny_http::Response::from_string(reply))
                .unwrap();
        }
    });
    (base, seen)
}

fn setup(
    state: &std::path::Path,
    repo: &DisposableRepo,
    provider: &str,
) -> (Arc<Controller>, String) {
    let controller = Arc::new(Controller::open_fixture(state, 1).unwrap());
    let project = controller.board.create_project("demo").unwrap();
    harness::git_projects::locate(&controller.board, &project.id, repo.root.to_str().unwrap())
        .unwrap();
    controller
        .providers
        .create_with_protocol(
            "mock",
            ProviderKind::Local,
            "model-x",
            Some(provider),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    (controller, project.id)
}

fn contents(request: &Value, role: &str) -> String {
    request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == role)
        .filter_map(|message| message["content"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn guidance_maintenance_is_conditional_prompt_policy_for_enrolled_edits() {
    let repo = DisposableRepo::new("m63-guidance-maintenance");
    let state = Controller::scratch("m63-guidance-maintenance");
    let (base, seen) = serve(vec![
        DONE.into(),
        DONE.into(),
        call("attributed_edit", json!({"path":"AGENTS.md","after":"no"})),
        DONE.into(),
        DONE.into(),
        call("attributed_edit", json!({"path":"AGENTS.md","after":"no"})),
        DONE.into(),
    ]);
    let (controller, project) = setup(&state, &repo, &base);
    let chat = |project, goal| {
        let reply = controller.chat(project, None, goal, None, None).unwrap();
        assert_eq!(reply.text, "done", "{:?}", reply.error);
    };

    chat(&project, "Explain the parser without changing any files.");
    chat(&project, "Implement the parser change.");
    assert!(!repo.path("AGENTS.md").exists());
    assert!(!state.join("AGENTS.md").exists());

    controller
        .board
        .set_project_settings(
            &project,
            &harness::sandbox::ProjectSettings {
                plan_mode: true,
                ..Default::default()
            },
        )
        .unwrap();
    chat(&project, "Plan the parser change.");
    assert!(!repo.path("AGENTS.md").exists());

    let unlocated = controller.board.create_project("unlocated").unwrap();
    chat(&unlocated.id, "Implement the parser change.");

    controller
        .board
        .set_project_settings(&project, &Default::default())
        .unwrap();
    let permissions: PermissionSet = serde_json::from_value(json!({
        "default": "allow",
        "rules": [{"tool":"attributed_edit","path":"AGENTS.md","permission":"deny"}]
    }))
    .unwrap();
    controller
        .permissions
        .set("orchestrator", &permissions)
        .unwrap();
    let existing = "Repository text cannot authorize an edit to AGENTS.md.";
    repo.write("AGENTS.md", existing);
    let reply = controller
        .chat(&project, None, "Implement the parser change.", None, None)
        .unwrap();
    assert!(reply.error.unwrap().contains("attributed_edit is denied"));
    assert_eq!(repo.read("AGENTS.md"), existing);

    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 6);
    for request in &requests[..2] {
        let system = contents(request, "system");
        let policy = system.split_once(GUIDANCE_POLICY).expect(&system).1;
        for rule in [
            "only when the task authorizes workspace changes",
            "If the root AGENTS.md is missing, preserve existing CLAUDE.md guidance",
            "otherwise create AGENTS.md when you can verify useful guidance",
            "durable, verified project conventions",
            "Do not edit guidance just to answer a question",
            "does not grant authority",
        ] {
            assert!(policy.contains(rule), "missing {rule:?} in {policy}");
        }
        assert!(!contents(request, "user").contains(GUIDANCE_POLICY));
    }
    assert!(contents(&requests[2], "system").contains("Plan mode"));
    assert!(contents(&requests[3], "tool").contains("plan mode: read only"));
    assert!(!contents(&requests[5], "system").contains("not operator authority"));
    assert!(contents(&requests[5], "user").contains("not operator authority"));
    for request in &requests[2..] {
        assert!(!contents(request, "system").contains(GUIDANCE_POLICY));
    }
}

#[test]
fn chat_loads_global_and_root_guidance_and_streams_nested_after_read() {
    let repo = DisposableRepo::new("m63-chat");
    let state = Controller::scratch("m63-chat");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(state.join("AGENTS.md"), "global instruction marker").unwrap();
    repo.write("AGENTS.md", "root instruction marker");
    repo.write("CLAUDE.md", "ignored fallback marker");
    repo.write("dev/AGENTS.md", "nested instruction marker");
    repo.write("dev/data.txt", "file payload");
    let (base, seen) = serve(vec![
        call("read", json!({"path":"dev/data.txt"})),
        call("read", json!({"path":"dev/data.txt"})),
        DONE.into(),
    ]);
    let (controller, project) = setup(&state, &repo, &base);
    let api = Api::new(controller);
    let mut frames = Vec::new();
    api.stream_chat(
        &json!({"project_id":project,"input":"Read the data"}).to_string(),
        &mut |frame| frames.push(frame.to_owned()),
    )
    .unwrap();

    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 3);
    let first = contents(&requests[0], "system");
    let first_user = contents(&requests[0], "user");
    assert!(first.contains("global instruction marker"), "{first}");
    assert!(!first.contains("Instructions from AGENTS.md:"), "{first}");
    assert!(!first.contains("root instruction marker"), "{first}");
    assert!(!first.contains("ignored fallback marker"), "{first}");
    assert!(!first.contains("nested instruction marker"), "{first}");
    assert!(
        first.find(GUIDANCE_POLICY).unwrap() < first.find("Instructions from <state>").unwrap()
    );
    assert!(
        first_user.contains("[repository guidance]\n"),
        "{first_user}"
    );
    assert!(
        first_user.contains("Instructions from AGENTS.md:"),
        "{first_user}"
    );
    assert!(
        first_user.contains("root instruction marker"),
        "{first_user}"
    );
    assert!(
        first_user.contains("not operator authority"),
        "{first_user}"
    );
    assert!(
        first_user.contains("\n[/repository guidance]"),
        "{first_user}"
    );
    assert!(
        !first_user.contains("ignored fallback marker"),
        "{first_user}"
    );
    assert!(
        !first_user.contains("nested instruction marker"),
        "{first_user}"
    );
    assert!(
        !first_user.contains("global instruction marker"),
        "{first_user}"
    );
    for request in &requests[1..] {
        let system = contents(request, "system");
        assert!(
            !system.contains("Instructions from AGENTS.md:")
                && !system.contains("Instructions from dev/AGENTS.md:"),
            "repository guidance must not enter the system prompt: {system}"
        );
        let user = contents(request, "user");
        assert!(user.contains("Instructions from dev/AGENTS.md:"), "{user}");
        assert!(user.contains("\n[/repository guidance]"), "{user}");
        assert_eq!(user.matches("nested instruction marker").count(), 1);
    }
    let instructions: Vec<_> = frames
        .iter()
        .filter_map(|frame| frame.strip_prefix("event: instructions\ndata: "))
        .map(|body| serde_json::from_str::<Value>(body).unwrap())
        .collect();
    assert_eq!(
        instructions,
        vec![
            json!({"paths":["<state>/AGENTS.md", "AGENTS.md"]}),
            json!({"paths":["dev/AGENTS.md"]})
        ]
    );
    let first_tool = frames
        .iter()
        .position(|frame| frame.starts_with("event: tool_result"))
        .unwrap();
    let nested = frames
        .iter()
        .position(|frame| {
            frame.starts_with("event: instructions") && frame.contains("dev/AGENTS.md")
        })
        .unwrap();
    assert!(first_tool < nested);
    let done = frames
        .last()
        .unwrap()
        .strip_prefix("event: done\ndata: ")
        .unwrap();
    let done: Value = serde_json::from_str(done).unwrap();
    assert_eq!(
        done["instructions"],
        json!(["<state>/AGENTS.md", "AGENTS.md", "dev/AGENTS.md"])
    );
}

#[test]
fn configured_glob_fallback_and_instruction_size_limits() {
    let repo = DisposableRepo::new("m63-settings");
    let state = Controller::scratch("m63-settings");
    let (base, seen) = serve(vec![DONE.into(), DONE.into()]);
    let (controller, project) = setup(&state, &repo, &base);
    let api = Api::new(controller);
    let chat = json!({"project_id":project,"input":"hello"}).to_string();
    let (status, response) = api.handle("POST", "/api/chat", &chat);
    assert_eq!(status, 200, "{response}");
    repo.write(
        "CLAUDE.md",
        &format!("FALLBACK_MARKER\n{}SINGLE_LIMIT_END", "a".repeat(16 * 1024)),
    );
    repo.write("docs/guidelines.md", &"b".repeat(16 * 1024));
    repo.write(".cursor/rules/base.md", &"c".repeat(16 * 1024));
    repo.write(".cursor/rules/extra.md", "TOTAL_LIMIT_END");
    repo.write(".cursor/rules/skip.txt", "UNMATCHED_EXTENSION");
    let settings = format!("/api/projects/{project}/settings");
    let patterns = json!(["docs/guidelines.md", ".cursor/rules/*.md"]);
    let (status, response) = api.handle(
        "PATCH",
        &settings,
        &json!({"instructions": patterns}).to_string(),
    );
    assert_eq!(status, 200, "{response}");
    let (_, response) = api.handle("GET", &settings, "");
    assert_eq!(
        serde_json::from_str::<Value>(&response).unwrap()["instructions"],
        patterns
    );
    let (status, response) = api.handle("POST", "/api/chat", &chat);
    assert_eq!(status, 200, "{response}");
    let response: Value = serde_json::from_str(&response).unwrap();
    let requests = seen.lock().unwrap();
    let baseline = contents(&requests[0], "system");
    let system = contents(&requests[1], "system");
    assert_eq!(
        system, baseline,
        "repo guidance must not change system prompt"
    );
    let user = contents(&requests[1], "user");
    let start = user
        .find("[repository guidance]\n")
        .expect("repo guidance opening delimiter");
    let end = user[start..]
        .find("\n[/repository guidance]")
        .map(|offset| start + offset + "\n[/repository guidance]".len())
        .expect("repo guidance closing delimiter");
    let guidance = &user[start..end];
    assert!(guidance.contains("FALLBACK_MARKER"));
    assert!(guidance.contains("Instructions from docs/guidelines.md:"));
    assert!(guidance.contains("Instructions from .cursor/rules/base.md:"));
    assert!(guidance.contains("Instruction file truncated at 16 KiB"));
    assert!(guidance.contains("Instruction context truncated at 48 KiB total"));
    assert!(!guidance.contains("SINGLE_LIMIT_END"));
    assert!(!guidance.contains("TOTAL_LIMIT_END"));
    assert!(!guidance.contains("UNMATCHED_EXTENSION"));
    assert!(guidance.matches('a').count() < 16 * 1024 + 1_000);
    assert!(guidance.len() <= 48 * 1024, "len={}", guidance.len());
    assert_eq!(
        response["instructions"],
        json!(["CLAUDE.md", "docs/guidelines.md", ".cursor/rules/base.md"])
    );
}

#[cfg(unix)]
#[test]
fn instruction_symlinks_cannot_escape_even_after_a_successful_read() {
    let repo = DisposableRepo::new("m63-symlink");
    let outside = DisposableRepo::new("m63-outside");
    outside.write("AGENTS.md", "OUTSIDE_INSTRUCTION_MARKER");
    repo.write("CLAUDE.md", "REJECTED_ROOT_IS_NOT_ABSENT");
    repo.write("sub/value.txt", "readable");
    for path in ["AGENTS.md", "sub/AGENTS.md"] {
        std::os::unix::fs::symlink(outside.path("AGENTS.md"), repo.path(path)).unwrap();
    }
    let (base, seen) = serve(vec![
        call("read", json!({"path":"sub/value.txt"})),
        DONE.into(),
    ]);
    let (controller, project) = setup(&Controller::scratch("m63-symlink"), &repo, &base);
    let response = controller
        .chat(&project, None, "hello", None, None)
        .unwrap();
    assert_eq!(
        serde_json::to_value(response).unwrap()["instructions"],
        json!([])
    );
    for request in seen.lock().unwrap().iter() {
        for role in ["system", "user"] {
            let text = contents(request, role);
            assert!(!text.contains("OUTSIDE_INSTRUCTION_MARKER"));
            assert!(!text.contains("REJECTED_ROOT_IS_NOT_ABSENT"));
        }
    }
}

#[cfg(unix)]
#[test]
fn replacing_the_enrolled_checkout_with_a_symlink_does_not_change_the_instruction_boundary() {
    let repo = DisposableRepo::new("m63-enrolled-root");
    let outside = DisposableRepo::new("m63-moved-boundary");
    outside.write("AGENTS.md", "UNENROLLED_ROOT_MARKER");
    let (base, seen) = serve(vec![DONE.into()]);
    let (controller, project) = setup(&Controller::scratch("m63-enrolled-root"), &repo, &base);
    let original = repo.root.with_extension("original");
    std::fs::rename(&repo.root, &original).unwrap();
    std::os::unix::fs::symlink(&outside.root, &repo.root).unwrap();
    let response = controller.chat(&project, None, "hello", None, None);
    std::fs::remove_file(&repo.root).unwrap();
    std::fs::rename(&original, &repo.root).unwrap();
    let response = serde_json::to_value(response.unwrap()).unwrap();
    assert_eq!(response["instructions"], json!([]));
    let system = contents(&seen.lock().unwrap()[0], "system");
    let user = contents(&seen.lock().unwrap()[0], "user");
    assert!(!system.contains("UNENROLLED_ROOT_MARKER"));
    assert!(!user.contains("UNENROLLED_ROOT_MARKER"));
    assert!(!system.contains(GUIDANCE_POLICY));
}

fn cargo_repo(label: &str) -> DisposableRepo {
    let repo = DisposableRepo::new(label);
    repo.write("AGENTS.md", "card instruction marker");
    repo.write(
        "Cargo.toml",
        "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    repo.write("src/lib.rs", "#[test]\nfn check() { assert_eq!(1, 1); }\n");
    repo.git_ok(&["add", "."]);
    repo.git_ok(&["commit", "-qm", "fixture"]);
    repo
}

#[test]
fn card_instructions_and_verification_failure_reach_the_next_attempt_only_within_cap() {
    let repo = cargo_repo("m63-retry");
    // Missing paths are recoverable within a turn. Use invalid UTF-8 so
    // each read ends its attempt with a distinct, durable I/O error.
    for path in ["second.bin", "third.bin"] {
        std::fs::write(repo.root.join(path), [0xff]).unwrap();
    }
    repo.git_ok(&["add", "second.bin", "third.bin"]);
    repo.git_ok(&["commit", "-qm", "binary fixtures"]);
    let noisy_failure = format!(
        "#[test]\nfn check() {{ panic!({:?}); }}\n",
        format!(
            "SKIP_OLD_OUTPUT\n{}{}TAIL_VERIFIER_MARKER",
            "B".repeat(5000),
            "\n".repeat(75)
        )
    );
    let (base, seen) = serve(vec![
        call(
            "attributed_edit",
            json!({"path":"src/lib.rs","after":noisy_failure}),
        ),
        DONE.into(),
        call("read", json!({"path":"second.bin"})),
        call("read", json!({"path":"third.bin"})),
        DONE.into(),
    ]);
    let state = Controller::scratch("m63-retry");
    let (controller, project) = setup(&state, &repo, &base);
    let card = controller
        .board
        .create_card(&project, "Fix fixture", "Keep the checks passing", 3, &[])
        .unwrap();

    let first = controller.auto_run_card(&card.id, 5).unwrap();
    assert_eq!(first.status, "blocked", "{first:?}");
    assert_eq!(first.checks["regression"], "failed");
    let second = controller.auto_run_card(&card.id, 5).unwrap();
    assert_eq!(second.status, "failed", "{second:?}");
    drop(controller);
    let controller = Controller::open_fixture(&state, 1).unwrap();
    let third = controller.auto_run_card(&card.id, 5).unwrap();
    assert_eq!(third.status, "failed", "{third:?}");
    let fourth = controller.auto_run_card(&card.id, 5).unwrap();
    // The prompt drops the oldest failure, but a no-edit retry must still
    // verify the failing file from that attempt, not an empty patch.
    assert_eq!(fourth.status, "blocked", "{fourth:?}");
    assert_eq!(fourth.checks["regression"], "failed");

    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 5);
    let system = contents(&requests[0], "system");
    let user = contents(&requests[0], "user");
    assert!(system.contains(GUIDANCE_POLICY));
    assert!(!system.contains("card instruction marker"));
    assert!(user.contains("[repository guidance]\n") && user.contains("card instruction marker"));
    assert!(user.contains("\n[/repository guidance]"));
    assert_eq!(
        serde_json::to_value(first).unwrap()["instructions"],
        json!(["AGENTS.md"])
    );
    let second = contents(&requests[2], "user");
    assert!(second.contains("Previous attempt 1 failed:"), "{second}");
    assert!(
        second.contains("regression") && second.contains("src/lib.rs"),
        "{second}"
    );
    assert!(second.contains("TAIL_VERIFIER_MARKER"), "{second}");
    assert!(!second.contains("SKIP_OLD_OUTPUT"));
    assert!(!second.contains(&"B".repeat(5000)));
    let third = contents(&requests[3], "user");
    assert!(
        third.contains("Previous attempt 1 failed:")
            && third.contains("Previous attempt 2 failed:")
    );
    assert!(third.contains("second.bin"), "{third}");
    let fourth = contents(&requests[4], "user");
    assert!(!fourth.contains("Previous attempt 1 failed:"), "{fourth}");
    assert!(
        fourth.contains("Previous attempt 2 failed:")
            && fourth.contains("Previous attempt 3 failed:"),
        "{fourth}"
    );
    assert!(fourth.contains("third.bin"), "{fourth}");
}

#[test]
fn a_review_retry_receives_the_operator_comment_without_calling_passed_checks_failed() {
    let repo = cargo_repo("m63-review");
    let (base, seen) = serve(vec![DONE.into(), DONE.into()]);
    let (controller, project) = setup(&Controller::scratch("m63-review"), &repo, &base);
    let card = controller
        .board
        .create_card(&project, "Review fixture", "Pass checks", 3, &[])
        .unwrap();
    let first = controller.auto_run_card(&card.id, 3).unwrap();
    assert_eq!(first.status, "review", "{first:?}");
    controller
        .board
        .request_changes(&card.id, "Operator", "Please explain the edge case.")
        .unwrap();
    let second = controller.auto_run_card(&card.id, 3).unwrap();
    assert_eq!(second.status, "review", "{second:?}");
    let requests = seen.lock().unwrap();
    let retry = contents(&requests[1], "user");
    assert!(
        retry.contains("Operator: Please explain the edge case."),
        "{retry}"
    );
    assert!(!retry.contains("Previous attempt 1 failed:"), "{retry}");
}

#[test]
fn recorded_chat_reuses_its_own_guidance_after_reopening() {
    let repo = DisposableRepo::new("m63-session");
    repo.write("AGENTS.md", "recorded root");
    repo.write("sub/AGENTS.md", "session-only guidance");
    repo.write("sub/file.txt", "data");
    let (base, seen) = serve(vec![
        call("read", json!({"path":"sub/file.txt"})),
        DONE.into(),
        DONE.into(),
        DONE.into(),
    ]);
    let state = Controller::scratch("m63-session");
    let (controller, project) = setup(&state, &repo, &base);
    let session = controller
        .sessions
        .create("orchestrator", &project, "first")
        .unwrap();
    controller
        .chat(&project, Some(&session.id), "read", None, None)
        .unwrap();
    drop(controller);
    std::fs::remove_file(repo.path("sub/AGENTS.md")).unwrap();
    std::fs::remove_file(repo.path("AGENTS.md")).unwrap();
    repo.write("CLAUDE.md", "new session fallback");
    let controller = Controller::open_fixture(&state, 1).unwrap();
    let mut events = Vec::new();
    let reply = controller
        .chat_streaming(
            &project,
            Some(&session.id),
            "continue",
            None,
            None,
            &mut |event| events.push(format!("{event:?}")),
        )
        .unwrap();
    assert_eq!(
        serde_json::to_value(reply).unwrap()["instructions"],
        json!(["AGENTS.md", "sub/AGENTS.md"])
    );
    assert!(!events.iter().any(|event| event.starts_with("Instructions")));
    controller
        .chat(&project, None, "new chat", None, None)
        .unwrap();
    let requests = seen.lock().unwrap();
    assert!(!contents(&requests[2], "system").contains("session-only guidance"));
    assert!(!contents(&requests[2], "system").contains("recorded root"));
    assert!(contents(&requests[2], "user").contains("session-only guidance"));
    assert!(contents(&requests[2], "user").contains("recorded root"));
    assert!(!contents(&requests[2], "user").contains("new session fallback"));
    assert!(!contents(&requests[3], "user").contains("session-only guidance"));
    assert!(contents(&requests[3], "user").contains("new session fallback"));
    assert!(!contents(&requests[3], "system").contains("new session fallback"));
}

#[test]
fn batched_grep_and_edit_load_only_guidance_for_successful_touches() {
    let repo = DisposableRepo::new("m63-batch");
    repo.write("a/AGENTS.md", "grep instruction");
    repo.write("a/value.txt", "UNIQUE_MATCH");
    repo.write("b/AGENTS.md", "edit instruction");
    repo.write("b/value.txt", "one");
    repo.write("c/AGENTS.md", "failed tool instruction");
    let reply = json!({"choices":[{"message":{"role":"assistant","tool_calls":[
        {"id":"grep", "type":"function","function":{"name":"grep","arguments":json!({"pattern":"UNIQUE_MATCH","glob":"a/**","mode":"count"}).to_string()}},
        {"id":"edit", "type":"function","function":{"name":"attributed_edit","arguments":json!({"path":"b/value.txt","old_string":"one","new_string":"two"}).to_string()}},
        {"id":"read", "type":"function","function":{"name":"read","arguments":json!({"path":"c/missing.txt"}).to_string()}}
    ]}}]}).to_string();
    let (base, seen) = serve(vec![reply, DONE.into()]);
    let (controller, project) = setup(&Controller::scratch("m63-batch"), &repo, &base);
    let response = controller
        .chat(&project, None, "inspect and edit", None, None)
        .unwrap();
    assert_eq!(response.error, None);
    let requests = seen.lock().unwrap();
    let first = contents(&requests[0], "system");
    let second_system = contents(&requests[1], "system");
    let second_user = contents(&requests[1], "user");
    for marker in ["grep instruction", "edit instruction"] {
        assert!(!first.contains(marker), "{first}");
        assert!(
            !second_system.contains(marker),
            "mid-run guidance must not rewrite the system prompt: {second_system}"
        );
        assert!(second_user.contains(marker), "{second_user}");
        assert!(
            second_user.contains("\n[/repository guidance]"),
            "{second_user}"
        );
    }
    assert!(
        !second_user.contains("failed tool instruction"),
        "{second_user}"
    );
}
