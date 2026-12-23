use harness::controller::Controller;
use harness::fixture::DisposableRepo;
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
use harness::server::Api;
use serde_json::{json, Value};
use std::{
    fs,
    sync::{Arc, Mutex},
};
use tiny_http::{Header, Response, Server};

fn fixture(label: &str) -> (Api, DisposableRepo, String, String) {
    let repo = DisposableRepo::new(label);
    fs::write(repo.root.join("notes.txt"), "original\n").unwrap();
    repo.git_ok(&["add", "."]);
    repo.git_ok(&["commit", "-qm", "notes"]);
    let controller = Arc::new(Controller::open_fixture(&Controller::scratch(label), 1).unwrap());
    let project = controller.board.create_project("checkpoints").unwrap();
    harness::git_projects::locate(&controller.board, &project.id, repo.root.to_str().unwrap())
        .unwrap();
    let session = controller
        .sessions
        .create("orchestrator", &project.id, "checkpoint test")
        .unwrap();
    (Api::new(controller), repo, project.id, session.id)
}

fn provider(api: &Api, replies: Vec<Value>) -> Arc<Mutex<Vec<Value>>> {
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let captured = seen.clone();
    std::thread::spawn(move || {
        for reply in replies {
            let Some(mut request) = server
                .recv_timeout(std::time::Duration::from_secs(150))
                .unwrap()
            else {
                return;
            };
            let mut body = String::new();
            request.as_reader().read_to_string(&mut body).unwrap();
            captured
                .lock()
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
    api.controller
        .providers
        .create_with_protocol(
            "mock",
            ProviderKind::Local,
            "model-x",
            Some(&base),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    seen
}

fn edit(path: &str, after: &str) -> Value {
    json!({"choices":[{"message":{"role":"assistant","tool_calls":[{
        "id":"edit","type":"function","function":{"name":"attributed_edit",
        "arguments":json!({"path":path,"after":after}).to_string()}
    }]}}]})
}

fn answer() -> Value {
    json!({"choices":[{"message":{"role":"assistant","content":"Done."}}]})
}

fn request(api: &Api, method: &str, path: &str, body: &str) -> Value {
    let (status, body) = api.handle(method, path, body);
    assert_eq!(status, 200, "{method} {path}: {body}");
    serde_json::from_str(&body).unwrap()
}

fn chat(api: &Api, project: &str, session: &str, input: &str) {
    let result = api
        .controller
        .chat(project, Some(session), input, None, None)
        .unwrap();
    assert!(result.error.is_none(), "{result:?}");
}

#[test]
fn undo_redo_restores_files_and_marks_the_turn() {
    let (api, repo, project, session) = fixture("m66-undo");
    let command_dir = repo.path(".entropy/commands");
    fs::create_dir_all(&command_dir).unwrap();
    for name in ["undo", "redo"] {
        fs::write(
            command_dir.join(format!("{name}.md")),
            "This must not replace the builtin.",
        )
        .unwrap();
    }
    let catalog = request(&api, "GET", &format!("/api/commands?project={project}"), "");
    for name in ["/undo", "/redo"] {
        let rows = catalog
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["name"] == name)
            .collect::<Vec<_>>();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["source"], "builtin");
        assert!(rows[0]["conflict"]
            .as_str()
            .unwrap()
            .contains("cannot override"));
    }
    let log = repo.git(&["log", "--oneline"]).stdout;
    let refs = repo.git(&["for-each-ref"]).stdout;
    provider(&api, vec![edit("notes.txt", "edited\n"), answer()]);
    chat(&api, &project, &session, "make an edit");
    assert_eq!(
        fs::read_to_string(repo.root.join("notes.txt")).unwrap(),
        "edited\n",
        "{:?}",
        api.controller.sessions.transcript(&session).unwrap()
    );
    let list = request(
        &api,
        "GET",
        &format!("/api/checkpoints?session={session}"),
        "",
    );
    let id = list[0]["id"].as_str().unwrap();
    assert_eq!(list[0]["tool"], "attributed_edit");
    let preview = request(&api, "GET", &format!("/api/checkpoints/{id}/diff"), "");
    assert!(preview["diff"].as_str().unwrap().contains("-edited"));
    let url = format!("/api/sessions/{session}");
    chat(&api, &project, &session, "/undo");
    assert_eq!(
        fs::read_to_string(repo.root.join("notes.txt")).unwrap(),
        "original\n"
    );
    let entries = request(&api, "GET", &format!("{url}/transcript"), "");
    assert!(entries
        .as_array()
        .unwrap()
        .iter()
        .all(|e| e["reverted"] == true));
    chat(&api, &project, &session, "/redo");
    assert_eq!(
        fs::read_to_string(repo.root.join("notes.txt")).unwrap(),
        "edited\n"
    );
    let entries = request(&api, "GET", &format!("{url}/transcript"), "");
    assert!(entries
        .as_array()
        .unwrap()
        .iter()
        .all(|e| e["reverted"] == false));
    assert_eq!(repo.git(&["log", "--oneline"]).stdout, log);
    assert_eq!(repo.git(&["for-each-ref"]).stdout, refs);
}

#[test]
fn external_edits_are_kept_unless_forced() {
    let (api, repo, project, session) = fixture("m66-conflict");
    provider(&api, vec![edit("notes.txt", "edited\n"), answer()]);
    chat(&api, &project, &session, "make an edit");
    fs::write(repo.root.join("notes.txt"), "human\n").unwrap();
    let file = || fs::read_to_string(repo.root.join("notes.txt")).unwrap();
    let list = request(
        &api,
        "GET",
        &format!("/api/checkpoints?session={session}"),
        "",
    );
    let id = list[0]["id"].as_str().unwrap();
    let url = format!("/api/checkpoints/{id}");
    let preview = request(&api, "GET", &format!("{url}/diff"), "");
    assert_eq!(preview["conflicts"], json!(["notes.txt"]));
    let restore = request(&api, "POST", &format!("{url}/restore"), "{}");
    assert_eq!(restore["kept"], json!(["notes.txt"]));
    assert_eq!(restore["conflicts"], json!(["notes.txt"]));
    assert_eq!(file(), "human\n");
    let restore = request(&api, "POST", &format!("{url}/restore"), r#"{"force":true}"#);
    assert_eq!(restore["restored"], json!(["notes.txt"]));
    assert_eq!(file(), "original\n");
}

#[test]
fn a_new_turn_after_undo_does_not_send_reverted_history_to_the_model() {
    let (api, repo, project, session) = fixture("m66-new-turn");
    let seen = provider(
        &api,
        vec![answer(), edit("notes.txt", "edited\n"), answer(), answer()],
    );
    chat(&api, &project, &session, "Keep this first turn");
    chat(&api, &project, &session, "Remove this second turn");
    chat(&api, &project, &session, "/undo");
    chat(&api, &project, &session, "This is a new branch");

    let messages = seen.lock().unwrap()[3]["messages"]
        .as_array()
        .unwrap()
        .clone();
    let prompts = messages
        .iter()
        .filter(|message| message["role"] == "user")
        .map(|message| message["content"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert!(prompts
        .iter()
        .any(|text| text.contains("Keep this first turn")));
    assert!(!prompts
        .iter()
        .any(|text| text.contains("Remove this second turn")));
    assert_eq!(repo.read("notes.txt"), "original\n");
    assert_eq!(
        api.handle("POST", &format!("/api/sessions/{session}/redo"), "{}")
            .0,
        400
    );
}

#[test]
fn an_external_edit_between_agent_turns_stays_when_rewinding_both() {
    let (api, repo, project, session) = fixture("m66-between");
    provider(
        &api,
        vec![
            edit("notes.txt", "first\n"),
            answer(),
            edit("notes.txt", "second\n"),
            answer(),
        ],
    );
    chat(&api, &project, &session, "first edit");
    let list = format!("/api/checkpoints?session={session}");
    let checkpoint = request(&api, "GET", &list, "")[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    repo.write("notes.txt", "human\n");
    chat(&api, &project, &session, "second edit");
    let restore = request(
        &api,
        "POST",
        &format!("/api/checkpoints/{checkpoint}/restore"),
        "{}",
    );
    assert_eq!(restore["restored"], json!(["notes.txt"]));
    assert_eq!(restore["conflicts"], json!(["notes.txt"]));
    assert_eq!(repo.read("notes.txt"), "human\n");
}

#[test]
fn ignores_large_and_ignored_paths_without_running_project_callbacks() {
    let (api, repo, project, session) = fixture("m66-isolation");
    repo.write(".gitignore", "ignore.txt\n");
    repo.write("ignore.txt", "keep");
    repo.write("large.txt", &"x".repeat(3 * 1024 * 1024));
    repo.write(".gitattributes", "*.txt filter=marker text eol=crlf\n");
    repo.write("notes.txt", "original\r\n");
    let mark = repo.path("callback-ran");
    let hooks = repo.path(".git/hooks");
    let command = format!("touch '{}'; cat", mark.display());
    repo.git_ok(&["config", "filter.marker.clean", &command]);
    repo.git_ok(&["config", "filter.marker.smudge", &command]);
    for name in [
        "pre-commit",
        "post-checkout",
        "post-index-change",
        "reference-transaction",
    ] {
        use std::os::unix::fs::PermissionsExt;
        let path = hooks.join(name);
        fs::write(&path, format!("#!/bin/sh\ntouch '{}'\n", mark.display())).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    provider(
        &api,
        vec![
            edit("ignore.txt", "ignored edit"),
            edit("large.txt", "x"),
            edit("notes.txt", "edited\n"),
            answer(),
        ],
    );
    chat(&api, &project, &session, "edit files");
    let report = request(&api, "POST", &format!("/api/sessions/{session}/undo"), "{}");
    assert_eq!(report["restored"], json!(["notes.txt"]));
    assert_eq!(repo.read("ignore.txt"), "ignored edit");
    assert_eq!(repo.read("large.txt"), "x");
    assert_eq!(repo.read("notes.txt"), "original\r\n");
    assert!(!mark.exists());
}

#[test]
fn card_worktree_restore_does_not_write_to_the_enrolled_checkout() {
    use harness::agent::{InferenceRouter, ModelResponse, ScriptedModel, ToolCall};
    use harness::card_run::{run_card, CardRunPolicy};
    let (api, repo, project, _) = fixture("m66-card");
    repo.git_ok(&["checkout", "--", "config.rs"]);
    let card = api
        .controller
        .board
        .create_card(&project, "Edit notes", "", 1, &[])
        .unwrap();
    let (_, body) = api.handle(
        "PUT",
        &format!("/api/cards/{}/execution", card.id),
        r#"{"worktree":true}"#,
    );
    let response: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(response["worktree"], true, "{response}");
    let policy = CardRunPolicy {
        router_builder: Some(Box::new(|| {
            InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
                ModelResponse::ToolCalls(vec![ToolCall {
                    id: "edit".into(),
                    name: "attributed_edit".into(),
                    arguments: json!({"path":"notes.txt","after":"card\n"}),
                }]),
                ModelResponse::Text("Done".into()),
            ]))])
        })),
        ..CardRunPolicy::default()
    };
    let outcome = run_card(&api.controller, &card.id, &policy).unwrap();
    let worktree = api.controller.card_worktree(&card.id).unwrap();
    let path = std::path::Path::new(worktree["path"].as_str().unwrap()).join("notes.txt");
    assert_eq!(fs::read_to_string(&path).unwrap(), "card\n", "{outcome:?}");
    let rows = request(
        &api,
        "GET",
        &format!("/api/checkpoints?card={}", card.id),
        "",
    );
    assert!(rows[0]["attempt_id"].is_string());
    let id = rows[0]["id"].as_str().unwrap();
    let restore = request(
        &api,
        "POST",
        &format!("/api/checkpoints/{id}/restore"),
        "{}",
    );
    assert_eq!(restore["restored"], json!(["notes.txt"]));
    assert_eq!(fs::read_to_string(path).unwrap(), "original\n");
    assert_eq!(repo.read("notes.txt"), "original\n");
    let run_session = rows[0]["session_id"].as_str().unwrap();
    let redo = request(
        &api,
        "POST",
        &format!("/api/sessions/{run_session}/redo"),
        "{}",
    );
    assert_eq!(redo["restored"], json!(["notes.txt"]));
    assert_eq!(
        fs::read_to_string(
            std::path::Path::new(worktree["path"].as_str().unwrap()).join("notes.txt")
        )
        .unwrap(),
        "card\n"
    );
}

#[test]
fn checkpoint_reads_and_writes_require_operator() {
    use harness::auth::Role;
    let (api, _, _, session) = fixture("m66-auth");
    let auth = &api.controller.auth;
    auth.set_password("owner", Role::Owner, "fixture-password")
        .unwrap();
    auth.set_password("viewer", Role::Viewer, "fixture-password")
        .unwrap();
    auth.set_password("operator", Role::Operator, "fixture-password")
        .unwrap();
    auth.set_required(true).unwrap();
    let viewer = auth
        .authenticate("viewer", "fixture-password")
        .unwrap()
        .unwrap()
        .token;
    let operator = auth
        .authenticate("operator", "fixture-password")
        .unwrap()
        .unwrap()
        .token;
    let stats = "/api/checkpoints/stats";
    for (method, path) in [
        ("GET", stats.to_string()),
        ("GET", format!("/api/checkpoints?session={session}")),
        ("GET", "/api/checkpoints/test/diff".into()),
        ("POST", "/api/checkpoints/test/restore".into()),
        ("POST", format!("/api/sessions/{session}/undo")),
        ("POST", format!("/api/sessions/{session}/redo")),
    ] {
        assert_eq!(
            api.handle_with_auth(method, &path, "{}", Some(&viewer)).0,
            403,
            "{path}"
        );
    }
    assert_eq!(api.handle_with_auth("GET", stats, "", None).0, 401);
    assert_eq!(
        api.handle_with_auth("GET", stats, "", Some(&operator)).0,
        200
    );
}

#[test]
fn sweep_expires_old_checkpoints_and_limits_each_scope_to_200() {
    let (api, repo, project, session) = fixture("m66-sweep");
    let edits = (0..202).map(|step| json!({
        "id":format!("edit-{step}"), "type":"function",
        "function":{"name":"attributed_edit",
            "arguments":json!({"path":"notes.txt","after":format!("edit {step}\n")}).to_string()}
    })).collect::<Vec<_>>();
    provider(
        &api,
        vec![
            json!({"choices":[{"message":{"role":"assistant","tool_calls":edits}}]}),
            answer(),
        ],
    );
    chat(&api, &project, &session, "make 202 edits");
    assert_eq!(repo.read("notes.txt"), "edit 201\n");
    let url = format!("/api/checkpoints?session={session}");
    let stats_url = "/api/checkpoints/stats";
    let before = request(&api, "GET", stats_url, "");
    let old = request(&api, "GET", &url, "")[201]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(before["checkpoints"], 202);
    assert_eq!(before["workspaces"], 1);
    assert!(before["bytes"].as_u64().unwrap() > 0);

    let now = chrono::Utc::now();
    assert_eq!(api.controller.checkpoints.prune(now).unwrap(), 2);
    let kept = request(&api, "GET", &url, "");
    assert_eq!(kept.as_array().unwrap().len(), 200);
    assert_eq!(kept[0]["step"], 201);
    assert_eq!(kept[199]["step"], 2);
    assert_eq!(
        api.handle("GET", &format!("/api/checkpoints/{old}/diff"), "")
            .0,
        404
    );

    assert_eq!(
        api.controller
            .checkpoints
            .prune(now + chrono::Duration::days(8))
            .unwrap(),
        200
    );
    assert_eq!(request(&api, "GET", &url, ""), json!([]));
    assert_eq!(request(&api, "GET", stats_url, "")["checkpoints"], 0);
    assert_eq!(repo.read("notes.txt"), "edit 201\n");
}
