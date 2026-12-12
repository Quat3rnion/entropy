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
    for (platform, action, policy, lost, default_branch) in [
        ("github", "branch", "approval", false, "trunk"),
        ("gitlab", "draft_pr", "auto_merge", false, "trunk"),
        ("github", "draft_pr", "draft_pr", false, "release/1.0"),
        ("github", "draft_pr", "auto_merge", true, "trunk"),
        ("gitlab", "draft_pr", "auto_merge", true, "trunk"),
    ] {
        assert_ne!(
            controller
                .board
                .project(&project.id)
                .unwrap()
                .default_branch
                .as_deref(),
            Some(default_branch),
            "the enrolled checkout branch must differ from the secondary default"
        );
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
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        // If a main-thread assertion panics, the worker must still stop;
        // otherwise the scope join would wait forever.
        struct ReleaseOnDrop(Arc<std::sync::atomic::AtomicBool>);
        impl Drop for ReleaseOnDrop {
            fn drop(&mut self) {
                self.0.store(true, std::sync::atomic::Ordering::Release);
            }
        }
        let _release = ReleaseOnDrop(done.clone());
        let branch_slot: Arc<std::sync::Mutex<Option<String>>> =
            Arc::new(std::sync::Mutex::new(None));
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| {
                use std::sync::atomic::Ordering;
                let done = done.clone();
                let mut opened = 0;
                let mut base_lookups = 0;
                let github = platform == "github";
                let default_path = if github {
                    "/api/v3/repos/org/repo"
                } else {
                    "/api/v4/projects/org%2Frepo"
                };
                let draft_path = if github {
                    "/api/v3/repos/org/repo/pulls"
                } else {
                    "/api/v4/projects/org%2Frepo/merge_requests"
                };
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
                    let auth = || {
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
                        )
                    };
                    let (p, q) = path.split_once('?').unwrap_or((path.as_str(), ""));
                    if p == default_path {
                        // The secondary default branch is resolved and bound here.
                        assert_eq!(r.method().as_str(), "GET");
                        auth();
                        base_lookups += 1;
                        r.respond(Response::from_string(
                            json!({"default_branch": default_branch}).to_string(),
                        ))
                        .unwrap();
                    } else if p == draft_path && !q.is_empty() {
                        // Recovery lookup for an unconfirmed draft creation.
                        assert_eq!(r.method().as_str(), "GET");
                        auth();
                        let branch = branch_slot
                            .lock()
                            .unwrap()
                            .clone()
                            .expect("branch recorded before the sweep");
                        let found = if lost {
                            json!([if github {
                                json!({"number": 7, "state": "open", "draft": true,
                                       "head": {"ref": branch, "sha": sha,
                                                "repo": {"full_name": "org/repo"}},
                                       "base": {"ref": default_branch,
                                                "repo": {"full_name": "org/repo"}}})
                            } else {
                                json!({"iid": 7, "state": "opened", "draft": true,
                                       "source_branch": branch, "sha": sha,
                                       "target_branch": default_branch,
                                       "source_project_id": 42, "target_project_id": 42})
                            }])
                        } else {
                            json!([])
                        };
                        r.respond(Response::from_string(found.to_string())).unwrap();
                    } else if p.starts_with("/api/") {
                        assert_eq!(action, "draft_pr");
                        assert_eq!(p, draft_path);
                        assert!(q.is_empty());
                        auth();
                        let payload: Value = serde_json::from_reader(r.as_reader()).unwrap();
                        if github {
                            assert_eq!(payload["draft"], true);
                            assert_eq!(
                                payload["head"],
                                branch_slot.lock().unwrap().clone().expect("branch")
                            );
                            // The bound base is the secondary's own default branch,
                            // not the enrolled checkout branch.
                            assert_eq!(payload["base"], default_branch);
                        } else {
                            assert!(payload["title"].as_str().unwrap().starts_with("Draft: "));
                            assert_eq!(
                                payload["source_branch"],
                                branch_slot.lock().unwrap().clone().expect("branch")
                            );
                            assert_eq!(payload["target_branch"], default_branch);
                        }
                        opened += 1;
                        if lost {
                            // The draft exists downstream; the response is lost.
                            r.respond(Response::from_string("{}").with_status_code(500))
                                .unwrap();
                        } else {
                            r.respond(Response::from_string(
                                json!({"iid":7,"number":7,"sha":sha,"head":{"sha":sha}})
                                    .to_string(),
                            ))
                            .unwrap();
                        }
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
                (opened, base_lookups)
            });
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
            // An active publication still owns the card: the operator cannot move it.
            let blocked = controller
                .board
                .move_card_status(&card.id, crate::board::CardStatus::Blocked);
            assert!(
                blocked.is_err(),
                "an active publication blocks operator moves"
            );
            let state = call(
                "GET",
                &format!("/api/cards/{}/publish", card.id),
                Value::Null,
                200,
            );
            let branch = state["branch"].as_str().unwrap();
            *branch_slot.lock().unwrap() = Some(branch.to_string());
            if lost {
                // The draft POST reached the forge; the response was lost. Recovery
                // must reconcile by exact match, never replay.
                controller.sweep_publications(chrono::Utc::now()).unwrap();
                let state = call(
                    "GET",
                    &format!("/api/cards/{}/publish", card.id),
                    Value::Null,
                    200,
                );
                assert_eq!(state["state"], "failed", "{state}");
                call(
                    "POST",
                    &format!("/api/cards/{}/publish/retry", card.id),
                    json!({"confirm": true}),
                    200,
                );
            }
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
            let result = controller.sweep_publications(chrono::Utc::now());
            done.store(true, std::sync::atomic::Ordering::Release);
            let (opened, base_lookups) = worker.join().unwrap();
            assert_eq!(
                opened,
                usize::from(action == "draft_pr"),
                "{:?}",
                call(
                    "GET",
                    &format!("/api/cards/{}/publish", card.id),
                    Value::Null,
                    200
                )
            );
            if action == "branch" {
                assert_eq!(base_lookups, 0, "branch-only publication resolves no base");
            } else {
                assert!(base_lookups >= 1, "the draft base is resolved and bound");
            }
            result.unwrap();
        });
        let branch = branch_slot
            .lock()
            .unwrap()
            .clone()
            .expect("branch recorded during the sweep");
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
        // A successful publication resolved the old request: the operator can
        // reopen the card.
        let reopened = controller
            .board
            .move_card_status(&card.id, crate::board::CardStatus::Ready);
        assert_eq!(reopened.unwrap().status, crate::board::CardStatus::Ready);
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
