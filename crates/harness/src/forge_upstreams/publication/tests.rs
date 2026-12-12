//! Exercise review -> durable handoff -> real Git smart HTTP against a bare
//! repository. No production endpoint or host CLI credentials are involved.
use super::*;
use crate::agent::{InferenceRouter, ModelResponse, ScriptedModel, ToolCall};
use crate::card_run::{run_card, CardRunPolicy};
use crate::fixture::DisposableRepo;
use crate::server::Api;
use std::{
    io::Write,
    process::{Command, Stdio},
    sync::Arc,
};
use tiny_http::{Header, Response, Server};

#[test]
fn selected_commit_reaches_only_the_secondary_branch_or_draft() {
    let controller = Arc::new(
        Controller::open_fixture(&Controller::scratch("secondary-publication"), 1).unwrap(),
    );
    let project = controller.board.create_project("secondary").unwrap();
    let repo = DisposableRepo::new("secondary-candidate");
    let upstreams = DisposableRepo::new("secondary-bare");
    let server = Server::http("127.0.0.1:0").unwrap();
    let host = server.server_addr().to_string();
    let base = upstreams.path("org/repo.git");
    std::fs::create_dir_all(&base).unwrap();
    upstreams.git_ok(&["init", "--bare", base.to_str().unwrap()]);
    upstreams.git_ok(&[
        "-C",
        base.to_str().unwrap(),
        "config",
        "http.receivepack",
        "true",
    ]);
    repo.git_ok(&[
        "remote",
        "add",
        "origin",
        "https://github.com/primary/repo.git",
    ]);
    repo.git_ok(&[
        "remote",
        "add",
        "secondary",
        &format!("https://{host}/org/repo.git"),
    ]);
    crate::git_projects::locate(&controller.board, &project.id, repo.root.to_str().unwrap())
        .unwrap();
    let admin = controller
        .auth
        .setup_owner("owner", "fixture-password")
        .unwrap()
        .unwrap();
    let api = Api::new(controller.clone());
    let call = |method: &str, path: &str, v: Value, status| {
        let (s, body) = api.handle_with_auth(method, path, &v.to_string(), Some(&admin.token));
        assert_eq!(s, status, "{method} {path}: {body}");
        serde_json::from_str::<Value>(&body).unwrap()
    };
    for (platform, action, policy) in [
        ("github", "branch", "approval"),
        ("gitlab", "draft_pr", "auto_merge"),
        ("github", "draft_pr", "draft_pr"),
    ] {
        let upstream_path = format!("/api/projects/{}/forge/upstreams", project.id);
        let upstream = call(
            "POST",
            &upstream_path,
            json!({"platform":platform,"host":host,"repository":"org/repo","roles":["publish_target"]}),
            201,
        );
        let item = format!("{upstream_path}/{}", upstream["id"].as_str().unwrap());
        let token = format!("fixture-{platform}-{action}");
        call(
            "PUT",
            &format!("{item}/credential"),
            json!({"repository_key":upstream["repository_key"],"token":token}),
            200,
        );
        call(
            "PATCH",
            &format!("/api/projects/{}/settings", project.id),
            json!({"publish_policy":policy,"verification_command":"test -s app.rs"}),
            200,
        );
        let card = controller
            .board
            .create_card(&project.id, "Edit fixture", "", 1, &[])
            .unwrap();
        let result=run_card(&controller,&card.id,&CardRunPolicy {router_builder:Some(Box::new(||InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
            ModelResponse::ToolCalls(vec![ToolCall{id:"edit".into(),name:"attributed_edit".into(),arguments:json!({"path":"app.rs","old_string":"a + b","new_string":"a + b + 1"})}]),
            ModelResponse::Text("Edited fixture.".into())]))]))),..Default::default()}).unwrap();
        assert_eq!(result.status, "review", "{result:?}");
        let sha = result.checks["candidate_revision"].as_str().unwrap();
        let path = format!("/api/cards/{}/review", card.id);
        let review = call("GET", &format!("{path}/comments"), Value::Null, 200);
        let mut decision = json!({"attempt_id":review["attempt_id"],"publish_policy":policy,"secondary_publication":{"action":action,"upstream_id":upstream["id"],"repository_key":upstream["repository_key"],"candidate_revision":"0".repeat(40)}});
        call("POST", &format!("{path}/approve"), decision.clone(), 409);
        decision["secondary_publication"]["candidate_revision"] = json!(sha);
        let mut stale = decision.clone();
        stale["attempt_id"] = json!("different-attempt");
        call("POST", &format!("{path}/approve"), stale, 409);
        if action == "branch" {
            let settings = format!("/api/projects/{}/settings", project.id);
            call(
                "PATCH",
                &settings,
                json!({"publish_policy":"patch_only"}),
                200,
            );
            let mut restricted = decision.clone();
            restricted["publish_policy"] = json!("patch_only");
            call("POST", &format!("{path}/approve"), restricted, 409);
            call("PATCH", &settings, json!({"publish_policy":policy}), 200);
        }
        call("POST", &format!("{path}/approve"), decision, 200);
        if action == "branch" {
            call(
                "POST",
                &format!("{item}/credential/remove"),
                json!({"repository_key":upstream["repository_key"]}),
                200,
            );
            controller.sweep_publications(chrono::Utc::now()).unwrap();
            let state = call(
                "GET",
                &format!("/api/cards/{}/publish", card.id),
                Value::Null,
                200,
            );
            assert_eq!(state["state"], "failed");
            assert!(state["reason"].as_str().unwrap().contains("Store a token"));
            call(
                "PUT",
                &format!("{item}/credential"),
                json!({"repository_key":upstream["repository_key"],"token":token}),
                200,
            );
            call(
                "POST",
                &format!("/api/cards/{}/publish/retry", card.id),
                json!({"confirm":true}),
                200,
            );
        }
        let state = call(
            "GET",
            &format!("/api/cards/{}/publish", card.id),
            Value::Null,
            200,
        );
        let branch = state["branch"].as_str().unwrap();
        let done = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| {
                use std::sync::atomic::Ordering;
                let mut opened = 0;
                while !done.load(Ordering::Acquire) {
                    let Some(mut r) = server
                        .recv_timeout(std::time::Duration::from_millis(100))
                        .unwrap()
                    else {
                        continue;
                    };
                    let path = r.url().to_owned();
                    let header = |name: &str| {
                        r.headers()
                            .iter()
                            .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name))
                            .map(|h| h.value.to_string())
                            .unwrap_or_default()
                    };
                    if path.starts_with("/api/") {
                        assert_eq!(action, "draft_pr");
                        let github = platform == "github";
                        assert_eq!(
                            path,
                            if github {
                                "/api/v3/repos/org/repo/pulls"
                            } else {
                                "/api/v4/projects/org%2Frepo/merge_requests"
                            }
                        );
                        assert_eq!(
                            header(if github {
                                "Authorization"
                            } else {
                                "Private-Token"
                            }),
                            if github {
                                format!("Bearer {token}")
                            } else {
                                token.clone()
                            }
                        );
                        let payload: Value = serde_json::from_reader(r.as_reader()).unwrap();
                        if github {
                            assert_eq!(payload["draft"], true);
                            assert_eq!(payload["head"], branch);
                        } else {
                            assert!(payload["title"].as_str().unwrap().starts_with("Draft: "));
                            assert_eq!(payload["source_branch"], branch);
                        }
                        opened += 1;
                        r.respond(Response::from_string(
                            json!({"iid":7,"number":7,"sha":sha,"head":{"sha":sha}}).to_string(),
                        ))
                        .unwrap();
                    } else {
                        use base64::Engine;
                        let user = if platform == "github" {
                            "x-access-token"
                        } else {
                            "oauth2"
                        };
                        assert_eq!(
                            header("Authorization"),
                            format!(
                                "Basic {}",
                                base64::engine::general_purpose::STANDARD
                                    .encode(format!("{user}:{token}"))
                            )
                        );
                        let (p, q) = path.split_once('?').unwrap_or((&path, ""));
                        assert!(p.starts_with("/org/repo.git/"));
                        let mut child = Command::new("git")
                            .arg("http-backend")
                            .env("GIT_PROJECT_ROOT", &upstreams.root)
                            .env("GIT_HTTP_EXPORT_ALL", "1")
                            .env("PATH_INFO", p)
                            .env("QUERY_STRING", q)
                            .env("REQUEST_METHOD", r.method().as_str())
                            .env("CONTENT_TYPE", header("Content-Type"))
                            .env("REMOTE_USER", "fixture")
                            .stdin(Stdio::piped())
                            .stdout(Stdio::piped())
                            .spawn()
                            .unwrap();
                        let mut stdin = child.stdin.take().unwrap();
                        std::io::copy(r.as_reader(), &mut stdin).unwrap();
                        stdin.flush().unwrap();
                        drop(stdin);
                        let out = child.wait_with_output().unwrap();
                        assert!(out.status.success());
                        let split = out
                            .stdout
                            .windows(4)
                            .position(|w| w == b"\r\n\r\n")
                            .unwrap();
                        let mut resp = Response::from_data(out.stdout[split + 4..].to_vec());
                        for line in std::str::from_utf8(&out.stdout[..split]).unwrap().lines() {
                            let (k, v) = line.split_once(':').unwrap();
                            if k == "Content-Type" {
                                resp.add_header(Header::from_bytes(k, v.trim()).unwrap());
                            }
                        }
                        r.respond(resp).unwrap();
                    }
                }
                opened
            });
            let result = controller.sweep_publications(chrono::Utc::now());
            done.store(true, std::sync::atomic::Ordering::Release);
            assert_eq!(
                worker.join().unwrap(),
                usize::from(action == "draft_pr"),
                "{:?}",
                call(
                    "GET",
                    &format!("/api/cards/{}/publish", card.id),
                    Value::Null,
                    200
                )
            );
            result.unwrap();
        });
        let s = call(
            "GET",
            &format!("/api/cards/{}/publish", card.id),
            Value::Null,
            200,
        );
        assert_eq!(s["state"], "secondary_published", "{s}");
        assert_eq!(s["merge_commit"], Value::Null);
        if action == "draft_pr" {
            let links = call(
                "GET",
                &format!("/api/cards/{}/forge", card.id),
                Value::Null,
                200,
            );
            assert_eq!(links[0]["gitlab_project"], upstream["repository_key"]);
        }
        assert_eq!(
            String::from_utf8(
                upstreams
                    .git(&[
                        "-C",
                        base.to_str().unwrap(),
                        "rev-parse",
                        &format!("refs/heads/{branch}")
                    ])
                    .stdout
            )
            .unwrap()
            .trim(),
            sha
        );
        call(
            "POST",
            &format!("{item}/credential/remove"),
            json!({"repository_key":upstream["repository_key"]}),
            200,
        );
        call("DELETE", &item, Value::Null, 200);
        // Restore only this fixture's edit before dispatching a different card.
        repo.git_ok(&["restore", "--source=HEAD", "--", "app.rs"]);
    }
}
