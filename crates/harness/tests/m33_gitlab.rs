//! GitLab integration: API client against a mock forge, card links, import
//! and sync. Real network calls are made only to the mock server; git runs
//! only in disposable local repositories.

use chrono::Utc;
use harness::auth::Role;
use harness::controller::Controller;
use harness::fixture::DisposableRepo;
use harness::forge_store::{ForgeLinkKind, ForgeSettings, ForgeStore};
use harness::gitlab::{self, ForgeItem, GitLabEndpoints};
use harness::server::Api;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tiny_http::{Header, Response, Server, StatusCode};

fn parsed(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

struct MockForge {
    seen: Arc<Mutex<Vec<String>>>,
    base: String,
}

fn issue(iid: u64, title: &str, state: &str) -> Value {
    json!({
        "iid": iid, "title": title, "state": state,
        "description": "Fix the login timeout on the settings page.",
        "labels": ["bug", "high"], "author": {"username": "quat"},
        "assignees": [], "web_url": format!("https://git.example.test/g/p/-/issues/{iid}"),
        "created_at": "2026-11-30T00:00:00Z", "updated_at": "2026-11-30T00:00:00Z"
    })
}

fn merge_request(iid: u64, title: &str, state: &str, conflicts: bool) -> Value {
    json!({
        "iid": iid, "title": title, "state": state,
        "description": "Adds a retry with backoff.",
        "source_branch": "fix/timeout", "target_branch": "main", "draft": false,
        "labels": [], "author": {"username": "quat"},
        "web_url": format!("https://git.example.test/g/p/-/merge_requests/{iid}"),
        "created_at": "2026-11-30T00:00:00Z", "updated_at": "2026-11-30T00:00:00Z",
        "merge_status": "can_be_merged", "has_conflicts": conflicts,
        "head_pipeline": {"status": "passed"}
    })
}

fn note(id: u64, body: &str) -> Value {
    json!({
        "id": id, "body": body, "system": false,
        "author": {"username": "quat"}, "created_at": "2026-11-30T00:00:00Z"
    })
}

fn serve_mock() -> MockForge {
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    std::thread::spawn(move || {
        while let Ok(mut request) = server.recv() {
            let url = request.url().to_string();
            let mut body = String::new();
            let _ = request.as_reader().read_to_string(&mut body);
            let method = request.method().as_str().to_string();
            sink.lock().unwrap().push(format!("{} {}", method, url));
            let path = url.split('?').next().unwrap_or("").to_string();
            let names: Vec<String> = request
                .headers()
                .iter()
                .map(|header| format!("{}={}", header.field.as_str(), header.value.as_str()))
                .collect();
            let token_ok = names.iter().any(|pair| {
                pair.to_ascii_uppercase().starts_with("PRIVATE-TOKEN=")
                    && pair.ends_with("correct-token")
            });
            let reply = if !token_ok {
                Response::from_string("unauthorized").with_status_code(StatusCode(401))
            } else {
                let payload = match path.as_str() {
                    "/api/v4/user" => json!({"username": "entropy-bot", "name": "Entropy Bot"}),
                    "/api/v4/projects" => {
                        json!([{"id": 7, "path_with_namespace": "g/p", "name": "p"}])
                    }
                    "/api/v4/projects/g%2Fp/issues" => json!([
                        issue(1, "Login timeout", "opened"),
                        issue(2, "Dark mode", "closed")
                    ]),
                    p if p == "/api/v4/projects/g%2Fp/issues/2"
                        && request.method().as_str() == "PUT" =>
                    {
                        let mut item = issue(2, "Dark mode", "closed");
                        item["labels"] = json!(["bug", "entropy-done"]);
                        item
                    }
                    p if p == "/api/v4/projects/g%2Fp/issues/2"
                        && request.method().as_str() == "GET" =>
                    {
                        issue(2, "Dark mode", "closed")
                    }
                    p if p == "/api/v4/projects/g%2Fp/issues/1"
                        && request.method().as_str() == "GET" =>
                    {
                        issue(1, "Login timeout", "opened")
                    }
                    "/api/v4/projects/g%2Fp/merge_requests" => {
                        json!([merge_request(9, "Retry with backoff", "opened", false)])
                    }
                    "/api/v4/projects/g%2Fp/merge_requests/9" => {
                        merge_request(9, "Retry with backoff", "opened", false)
                    }
                    "/api/v4/projects/g%2Fp/merge_requests/9/merge" => {
                        merge_request(9, "Retry with backoff", "merged", false)
                    }
                    "/api/v4/projects/g%2Fp/repository/branches" => json!([
                        {"name": "main", "default": true, "merged": false, "protected": true, "commit": {"id": "abc123"}},
                        {"name": "fix/timeout", "default": false, "merged": false, "protected": false, "commit": {"id": "def456"}}
                    ]),
                    p if p.ends_with("/notes") && request.method().as_str() == "POST" => {
                        let sent: Value = serde_json::from_str(&body).unwrap_or(json!({}));
                        json!({
                            "id": 77,
                            "body": sent["body"].as_str().unwrap_or(""),
                            "author": {"username": "entropy-bot"},
                            "created_at": "2026-11-30T00:00:00Z"
                        })
                    }
                    p if p.ends_with("/notes") => json!([
                        note(50, "first note"),
                        note(51, "second note"),
                        json!({"id": 52, "body": "closed via", "system": true, "author": {"username": "bot"}})
                    ]),
                    _ => json!({"error": "no route"}),
                };
                Response::from_string(payload.to_string())
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
            };
            if request.respond(reply).is_err() {
                break;
            }
        }
    });
    MockForge { seen, base }
}

fn client(base: &str, token: &str) -> Result<gitlab::GitLab, gitlab::ForgeApiError> {
    gitlab::GitLab::from_env_with(
        token,
        GitLabEndpoints {
            api: format!("{base}/api/v4"),
            web: base.to_string(),
        },
    )
}

/// The GitLab endpoints are process-wide: one controller test at a time.
fn endpoint_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|err| err.into_inner())
}

fn set_env(name: &str, value: &str) {
    std::env::set_var(name, value);
}

#[test]
fn whoami_projects_issues_and_merge_requests_round_trip() {
    let mock = serve_mock();
    set_env("ENTROPY_M33_GITLAB_TOKEN", "correct-token");
    let forge = client(&mock.base, "correct-token").unwrap();

    let identity = forge.whoami().unwrap();
    assert_eq!(identity.username, "entropy-bot");

    let (projects, next) = forge.projects(Some("p"), 1).unwrap();
    assert!(next.is_none());
    assert_eq!(projects[0]["path_with_namespace"], "g/p");

    let (issues, next) = forge.issues("g%2Fp", "all", Some("bug"), 1).unwrap();
    assert!(next.is_none());
    assert_eq!(issues.len(), 2);
    assert_eq!(issues[0].labels, vec!["bug", "high"]);
    assert_eq!(issues[0].milestone, None);
    assert!(issues[1].state == "closed");

    let (requests, _) = forge.merge_requests("g%2Fp", "opened", 1).unwrap();
    assert_eq!(requests[0].source_branch, "fix/timeout");
    assert!(!requests[0].has_conflicts);
    assert_eq!(requests[0].pipeline_status.as_deref(), Some("passed"));

    let branches = forge.branches("g%2Fp", 1).unwrap();
    assert_eq!(branches.0.len(), 2);
    assert!(branches.0.iter().any(|b| b.default && b.protected));

    let (comments, _) = forge.comments("g%2Fp", ForgeItem::Issue, 1, 1).unwrap();
    assert_eq!(comments.len(), 2, "system notes are filtered");
    assert_eq!(comments[0].body, "first note");

    let refused = client(&mock.base, "wrong-token").unwrap().whoami();
    assert!(matches!(refused, Err(gitlab::ForgeApiError::Unauthorized)));
}

#[test]
fn url_parsing_and_worktree_status_read_local_state() {
    let (host, path, ssh) =
        gitlab::parse_gitlab_url("https://git.example.test/group/project.git").unwrap();
    assert_eq!(
        (host.as_str(), path.as_str()),
        ("git.example.test", "group/project")
    );
    assert!(ssh.starts_with("git@git.example.test:group/project.git"));
    assert!(gitlab::parse_gitlab_url("git@git.lumina.software:quaternion/Entropy.git").is_ok());
    assert!(gitlab::parse_gitlab_url("https://host/only-group").is_err());
    assert!(gitlab::parse_gitlab_url("https://host/g/p;rm -rf").is_err());

    let repo = DisposableRepo::new("m33-worktree");
    std::process::Command::new("git")
        .args([
            "commit",
            "--allow-empty",
            "-m",
            "init",
            "--author=Entropy <e@x>",
        ])
        .current_dir(&repo.root)
        .output()
        .unwrap();
    let status = gitlab::worktree_status(&repo.root).unwrap();
    assert!(!status.head.is_empty());
    // The fixture deliberately ships one uncommitted maintainer edit.
    assert_eq!(status.dirty_files, 1, "baseline fixture has one dirty file");

    std::fs::write(repo.root.join("note.txt"), "dirty").unwrap();
    let dirty = gitlab::worktree_status(&repo.root).unwrap();
    assert_eq!(dirty.dirty_files, 2);

    let commits = gitlab::recent_commits(&repo.root, 5).unwrap();
    // Baseline commit plus the one this test made.
    assert_eq!(commits.len(), 2);
    assert_eq!(commits[0].subject, "init");
}

#[test]
fn forge_store_persists_links_and_settings_without_secrets() {
    let store = ForgeStore::open_in_memory().unwrap();
    let saved = store
        .save_settings(&ForgeSettings {
            project_id: "p".to_string(),
            gitlab_project: Some("g%2Fp".to_string()),
            token_var: Some("ENTROPY_M33_GITLAB_TOKEN".to_string()),
            account: Some("entropy-bot".to_string()),
            default_branch: Some("main".to_string()),
            updated_at: Utc::now(),
        })
        .unwrap();
    assert_eq!(saved.token_var.as_deref(), Some("ENTROPY_M33_GITLAB_TOKEN"));
    assert!(store
        .save_settings(&ForgeSettings {
            project_id: "p".to_string(),
            gitlab_project: None,
            token_var: Some("bad name with spaces".to_string()),
            account: None,
            default_branch: None,
            updated_at: Utc::now(),
        })
        .is_err());

    let link = store
        .link(&harness::forge_store::link_payload(
            "card-1",
            "p",
            ForgeLinkKind::Issue,
            "g%2Fp",
            &issue(1, "Login timeout", "opened"),
        ))
        .unwrap();
    assert!(link.id.starts_with("flnk-"));
    // Relinking the same item updates instead of duplicating.
    let again = store
        .link(&harness::forge_store::link_payload(
            "card-1",
            "p",
            ForgeLinkKind::Issue,
            "g%2Fp",
            &issue(1, "Login timeout", "closed"),
        ))
        .unwrap();
    assert_eq!(again.state, "closed");
    assert_eq!(store.links_for_card("card-1").unwrap().len(), 1);
    store.unlink(&link.id).unwrap();
    assert!(store.links_for_card("card-1").unwrap().is_empty());
}

#[test]
fn forge_api_endpoints_link_import_and_sync() {
    let _endpoints = endpoint_lock();
    let mock = serve_mock();
    set_env("ENTROPY_M33_GITLAB_TOKEN", "correct-token");
    set_env("ENTROPY_GITLAB_API", &format!("{}/api/v4", mock.base));
    set_env("ENTROPY_GITLAB_WEB", &mock.base);
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m33-api"), 1).unwrap());
    let api = Api::new(controller.clone());
    let project = controller.board.create_project("demo").unwrap();

    let (status, body) = api.handle(
        "PUT",
        &format!("/api/projects/{}/forge", project.id),
        &json!({"gitlab_project":"g%2Fp","token_var":"ENTROPY_M33_GITLAB_TOKEN","default_branch":"main"})
            .to_string(),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        parsed(&body)["account"],
        "entropy-bot",
        "whoami confirms the token"
    );
    assert!(!serde_json::to_string(&parsed(&body))
        .unwrap()
        .contains("correct-token"));

    let (status, body) = api.handle(
        "POST",
        "/api/cards/none/forge/import",
        &json!({"project_id": project.id, "kind":"issue","gitlab_project":"g%2Fp","iid":1})
            .to_string(),
    );
    assert_eq!(status, 201, "{body}");
    let value = parsed(&body);
    let card = value["card"].clone();
    let link = value["link"].clone();
    assert!(card["id"].as_str().unwrap().starts_with("card-"));
    assert_eq!(link["state"], "opened");
    assert_eq!(parsed(&body)["link"]["iid"], 1);
    let body_text = card["body"].as_str().unwrap();
    assert!(
        body_text.contains("Imported from GitLab issue"),
        "{body_text}"
    );
    assert!(body_text.contains("Fix the login timeout"));

    // The link appears on the card and for the project.
    let (_, body) = api.handle(
        "GET",
        &format!("/api/cards/{}/forge", card["id"].as_str().unwrap()),
        "",
    );
    assert_eq!(parsed(&body).as_array().unwrap().len(), 1);
    let (_, body) = api.handle(
        "GET",
        &format!("/api/projects/{}/forge/links", project.id),
        "",
    );
    assert_eq!(parsed(&body).as_array().unwrap().len(), 1);

    // Sync sees the card is not done, so no comment is posted; a closed
    // remote suggests the card should close too.
    let (status, body) = api.handle(
        "POST",
        &format!("/api/projects/{}/forge/sync", project.id),
        "",
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body).as_array().unwrap().len(), 1);

    // Link a merge request to a second card, then list merge requests.
    let second = controller
        .board
        .create_card(&project.id, "Second", "b", 5, &[])
        .unwrap();
    let (status, body) = api.handle(
        "POST",
        &format!("/api/cards/{}/forge/link", second.id),
        &json!({"kind":"merge_request","gitlab_project":"g%2Fp","iid":9}).to_string(),
    );
    assert_eq!(status, 201, "{body}");
    assert_eq!(parsed(&body)["kind"], "merge_request");

    let (status, body) = api.handle(
        "GET",
        &format!(
            "/api/forge/merge_requests?project={}&gitlab_project=g%2Fp",
            project.id
        ),
        "",
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body)["items"].as_array().unwrap().len(), 1);
    let (status, _) = api.handle(
        "GET",
        &format!(
            "/api/forge/branches?project={}&gitlab_project=g%2Fp",
            project.id
        ),
        "",
    );
    assert_eq!(status, 200);

    // Unlink and verify deletion.
    let link_id = parsed(&body)["items"][0].is_null().then_some(()).is_some();
    let _ = link_id;
    let (_, links_body) = api.handle("GET", &format!("/api/cards/{}/forge", second.id), "");
    let id = parsed(&links_body)[0]["id"].as_str().unwrap().to_string();
    let (status, _) = api.handle("DELETE", &format!("/api/forge/links/{id}"), "");
    assert_eq!(status, 200);

    // A missing token is an honest error, not a crash.
    std::env::remove_var("ENTROPY_M33_GITLAB_TOKEN");
    let (status, body) = api.handle(
        "GET",
        &format!(
            "/api/forge/issues?project={}&gitlab_project=g%2Fp",
            project.id
        ),
        "",
    );
    assert_eq!(status, 400, "{body}");
    assert!(parsed(&body)["error"]
        .as_str()
        .unwrap()
        .contains("no token"));
}

#[test]
fn comments_post_and_issue_state_updates() {
    let mock = serve_mock();
    set_env("ENTROPY_M33_GITLAB_TOKEN", "correct-token");
    let forge = client(&mock.base, "correct-token").unwrap();
    let posted = forge
        .comment(
            "g%2Fp",
            ForgeItem::Issue,
            2,
            "Entropy card `card-1` completed.",
        )
        .unwrap();
    assert_eq!(posted.body, "Entropy card `card-1` completed.");
    assert!(forge.comment("g%2Fp", ForgeItem::Issue, 2, "   ").is_err());
    let updated = forge
        .update_issue("g%2Fp", 2, None, Some("entropy-done"), None)
        .unwrap();
    assert!(updated.labels.contains(&"entropy-done".to_string()));
}

#[test]
fn viewers_read_the_saved_gitlab_project_only() {
    let _endpoints = endpoint_lock();
    let mock = serve_mock();
    set_env("ENTROPY_M33_VIEW_GITLAB_TOKEN", "correct-token");
    set_env("ENTROPY_GITLAB_API", &format!("{}/api/v4", mock.base));
    set_env("ENTROPY_GITLAB_WEB", &mock.base);
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m33-view"), 1).unwrap());
    let api = Api::new(controller.clone());
    let project = controller.board.create_project("demo").unwrap().id;
    let settings = format!("/api/projects/{project}/forge");
    let saved = json!({"gitlab_project":"g%2Fp","token_var":"ENTROPY_M33_VIEW_GITLAB_TOKEN"});
    let (status, body) = api.handle("PUT", &settings, &saved.to_string());
    assert_eq!(status, 200, "{body}");
    let token = |name: &str, role| {
        let password = "m33-test-password-not-shared";
        controller.auth.set_password(name, role, password).unwrap();
        controller
            .auth
            .authenticate(name, password)
            .unwrap()
            .unwrap()
            .token
    };
    token("owner", Role::Owner);
    let viewer = token("viewer", Role::Viewer);
    let operator = token("operator", Role::Operator);
    controller.auth.set_required(true).unwrap();
    let get = |path: &str, token: &str| api.handle_with_auth("GET", path, "", Some(token));
    let items = |kind: &str, gitlab: &str| {
        format!("/api/forge/{kind}?project={project}&gitlab_project={gitlab}&iid=1")
    };
    for kind in ["issues", "merge_requests", "comments"] {
        let (status, body) = get(&items(kind, "g%2Fp"), &viewer);
        assert_eq!(status, 200, "{kind}: {body}");
        let (status, body) = get(&items(kind, "other%2Fprivate"), &viewer);
        assert_eq!(status, 403, "{kind}: {body}");
        assert_eq!(get(&items(kind, "other%2Fprivate"), &operator).0, 403);
    }
    assert!(
        !mock
            .seen
            .lock()
            .unwrap()
            .iter()
            .any(|line| line.contains("other%2Fprivate")),
        "the controller asked for an unsaved project"
    );
    for path in [
        format!("/api/forge/whoami?project={project}"),
        format!("/api/forge/projects?project={project}"),
        format!("/api/forge/branches?project={project}&gitlab_project=g%2Fp"),
    ] {
        assert_eq!(get(&path, &viewer).0, 403, "{path}");
        assert_eq!(get(&path, &operator).0, 200, "{path}");
    }
    let shown = parsed(&get(&settings, &viewer).1);
    assert_eq!(shown["gitlab_project"], "g%2Fp");
    assert!(shown["token_var"].is_null(), "{shown}");
    assert_eq!(
        parsed(&get(&settings, &operator).1)["token_var"],
        "ENTROPY_M33_VIEW_GITLAB_TOKEN"
    );
}

#[test]
fn a_token_variable_must_be_a_gitlab_token_name() {
    let store = ForgeStore::open_in_memory().unwrap();
    let save = |name: &str| {
        store.save_settings(&ForgeSettings {
            project_id: "p".into(),
            gitlab_project: None,
            token_var: Some(name.into()),
            account: None,
            default_branch: None,
            updated_at: Utc::now(),
        })
    };
    for name in ["GITLAB_TOKEN", "ACME_GITLAB_TOKEN", "GITLAB_PAT"] {
        assert!(save(name).is_ok(), "{name}");
    }
    for name in [
        "GITHUB_TOKEN",
        "OPENAI_API_KEY",
        "HOME",
        "ENTROPY_TOKEN",
        "GITLAB_HOST",
    ] {
        assert!(save(name).is_err(), "{name}");
    }
}
