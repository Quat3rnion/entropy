use super::*;
use crate::server::Api;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::Arc;

#[test]
fn targeted_pages_and_links_read_only_the_selected_repo_with_its_token() {
    let controller = Controller::open_fixture(&Controller::scratch("targeted-forge"), 1).unwrap();
    let project = controller.board.create_project("primary").unwrap();
    let other = controller.board.create_project("other").unwrap();
    let other_card = controller
        .board
        .create_card(&other.id, "other", "", 0, &[])
        .unwrap();
    let card = controller
        .board
        .create_card(&project.id, "test", "", 0, &[])
        .unwrap();
    let admin = controller
        .auth
        .setup_owner("owner", "fixture-password")
        .unwrap()
        .unwrap();
    let api = Api::new(Arc::new(controller));
    let call = |method, path: &str, body: Value, status| {
        let data = if body.is_null() {
            String::new()
        } else {
            body.to_string()
        };
        let (s, v) = api.handle_with_auth(method, path, &data, Some(&admin.token));
        assert_eq!(s, status, "{method} {path}: {v}");
        serde_json::from_str::<Value>(&v).unwrap()
    };
    let base = format!("/api/projects/{}/forge/upstreams", project.id);
    let link_path = format!("/api/cards/{}/forge/link", card.id);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let host = listener.local_addr().unwrap().to_string();
    for (platform, repo, kind, collection, endpoint, header, secret) in [
        (
            "gitlab",
            "group/sub/repo",
            "merge_request",
            "pulls",
            "/api/v4/projects/group%2Fsub%2Frepo/merge_requests",
            "private-token: ",
            "gitlab-fixture-token",
        ),
        (
            "github",
            "owner/enterprise",
            "issue",
            "issues",
            "/api/v3/repos/owner/enterprise/issues",
            "authorization: bearer ",
            "enterprise-fixture-token",
        ),
        (
            "github",
            "owner/other",
            "issue",
            "issues",
            "/api/v3/repos/owner/other/issues",
            "authorization: bearer ",
            "other-fixture-token",
        ),
    ] {
        let marker = if platform == "github" {
            "issues"
        } else {
            "-/merge_requests"
        };
        let url = format!("https://{host}/{repo}/{marker}/9");
        let row = json!({"number":9,"iid":9,"title":repo,"state":"closed","web_url":url});
        let upstream = call(
            "POST",
            &base,
            json!({"platform":platform,"repository":repo,"host":host,"roles":["mirror"]}),
            201,
        );
        let path = format!("{base}/{}", upstream["id"].as_str().unwrap());
        let key = &upstream["repository_key"];
        call(
            "PUT",
            &format!("{path}/credential"),
            json!({"repository_key":key,"token":secret}),
            200,
        );
        let link = json!({"upstream_id":upstream["id"],"repository_key":key,"kind":kind,"iid":9});
        call(
            "POST",
            &format!("/api/cards/{}/forge/link", other_card.id),
            link.clone(),
            400,
        );
        let mut wrong = link.clone();
        wrong["repository_key"] = json!("other");
        call("POST", &link_path, wrong, 400);
        std::thread::scope(|scope| {
            let server = scope.spawn(|| {
                for body in [json!([row]), row.clone(), row.clone()] {
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                    let (mut socket, _) = loop {
                        match listener.accept() {
                            Ok(pair) => break pair,
                            Err(e)
                                if e.kind() == std::io::ErrorKind::WouldBlock
                                    && std::time::Instant::now() < deadline =>
                            {
                                std::thread::sleep(std::time::Duration::from_millis(5))
                            }
                            Err(e) => panic!("missing fixture request: {e}"),
                        }
                    };
                    socket
                        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                        .unwrap();
                    let mut req = String::new();
                    for line in BufReader::new(&socket).lines() {
                        let line = line.unwrap();
                        if line.is_empty() {
                            break;
                        }
                        req.push_str(&line);
                        req.push('\n');
                    }
                    let expected = if body.is_array() {
                        format!("GET {endpoint}?")
                    } else {
                        format!("GET {endpoint}/9 HTTP/")
                    };
                    assert!(req.starts_with(&expected), "{req}");
                    assert!(req
                        .to_ascii_lowercase()
                        .contains(&format!("\n{header}{secret}\n")));
                    let data = body.to_string();
                    write!(
                        socket,
                        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{data}",
                        data.len()
                    )
                    .unwrap();
                }
            });
            let page = call(
                "GET",
                &format!("{path}/{collection}?page=1"),
                Value::Null,
                200,
            );
            assert_eq!(page["items"][0]["web_url"], url);
            let first = call("POST", &link_path, link.clone(), 201);
            assert_eq!(first["gitlab_project"], *key);
            assert_eq!(first["web_url"], url);
            let second = call("POST", &link_path, link.clone(), 201);
            assert_eq!(first["id"], second["id"]);
            server.join().unwrap();
        });
    }
    assert_eq!(
        call(
            "GET",
            &format!("/api/cards/{}/forge", card.id),
            Value::Null,
            200
        )
        .as_array()
        .unwrap()
        .len(),
        3
    );
}

/// A lookup recovers a lost draft POST only for one exact, open, same-repository
/// draft. Forks, missing identity, non-open or non-draft items, ambiguous lists
/// and truncated lists are all rejected, and nothing is replayed.
#[test]
fn draft_lookup_requires_one_exact_open_same_repo_draft() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("draft-lookup"), 1).unwrap());
    let project = controller.board.create_project("primary").unwrap();
    let admin = controller
        .auth
        .setup_owner("owner", "fixture-password")
        .unwrap()
        .unwrap();
    let api = Api::new(controller.clone());
    let call = |method: &str, path: &str, body: Value, status| {
        let data = if body.is_null() {
            String::new()
        } else {
            body.to_string()
        };
        let (s, v) = api.handle_with_auth(method, path, &data, Some(&admin.token));
        assert_eq!(s, status, "{method} {path}: {v}");
        serde_json::from_str::<Value>(&v).unwrap()
    };
    let branch = "entropy/x1-slug";
    let sha = "a".repeat(40);
    let base = "trunk";
    let repo = json!({"full_name": "org/repo"});
    let fork = json!({"full_name": "fork/repo"});
    let pr = |n: u64, head_repo: Value, base_repo: Value, state: &str, draft: bool| {
        json!({"number": n, "state": state, "draft": draft,
               "head": {"ref": branch, "sha": sha, "repo": head_repo},
               "base": {"ref": base, "repo": base_repo}})
    };
    let exact_pr = pr(7, repo.clone(), repo.clone(), "open", true);
    let mr = |iid: u64, source: Option<u64>, target: Option<u64>, state: &str, draft: bool| {
        let mut row = json!({"iid": iid, "state": state, "draft": draft,
                             "source_branch": branch, "sha": sha, "target_branch": base});
        if let Some(s) = source {
            row["source_project_id"] = json!(s);
        }
        if let Some(t) = target {
            row["target_project_id"] = json!(t);
        }
        row
    };
    let exact_mr = mr(7, Some(42), Some(42), "opened", true);
    let github_cases: Vec<(Value, Vec<(String, String)>, Option<u64>)> = vec![
        (json!([exact_pr.clone()]), vec![], Some(7)),
        // Head lives in a fork.
        (
            json!([pr(7, fork.clone(), repo.clone(), "open", true)]),
            vec![],
            None,
        ),
        // Base lives in a fork.
        (
            json!([pr(7, repo.clone(), fork.clone(), "open", true)]),
            vec![],
            None,
        ),
        // Missing head repository identity.
        (
            json!([pr(7, Value::Null, repo.clone(), "open", true)]),
            vec![],
            None,
        ),
        // Missing base repository identity.
        (
            json!([pr(7, repo.clone(), Value::Null, "open", true)]),
            vec![],
            None,
        ),
        // Not an open draft.
        (
            json!([pr(7, repo.clone(), repo.clone(), "closed", true)]),
            vec![],
            None,
        ),
        (
            json!([pr(7, repo.clone(), repo.clone(), "open", false)]),
            vec![],
            None,
        ),
        // Ambiguous: two exact matches.
        (
            json!([
                exact_pr.clone(),
                pr(8, repo.clone(), repo.clone(), "open", true)
            ]),
            vec![],
            None,
        ),
        // Truncated list: one match plus a next page.
        (
            json!([exact_pr.clone()]),
            vec![(
                "Link".to_string(),
                "<https://example.invalid/api/v3/repos/org/repo/pulls?head=x&page=2>; rel=\"next\""
                    .to_string(),
            )],
            None,
        ),
    ];
    let gitlab_cases: Vec<(Value, Vec<(String, String)>, Option<u64>)> = vec![
        (json!([exact_mr.clone()]), vec![], Some(7)),
        // Source lives in a fork.
        (
            json!([mr(7, Some(43), Some(42), "opened", true)]),
            vec![],
            None,
        ),
        // Missing source project identity.
        (json!([mr(7, None, Some(42), "opened", true)]), vec![], None),
        // Missing target project identity.
        (json!([mr(7, Some(42), None, "opened", true)]), vec![], None),
        // Not an opened draft.
        (
            json!([mr(7, Some(42), Some(42), "closed", true)]),
            vec![],
            None,
        ),
        (
            json!([mr(7, Some(42), Some(42), "opened", false)]),
            vec![],
            None,
        ),
        // Ambiguous: two exact matches.
        (
            json!([exact_mr.clone(), mr(8, Some(42), Some(42), "opened", true)]),
            vec![],
            None,
        ),
        // Truncated list: one match plus a next page.
        (
            json!([exact_mr.clone()]),
            vec![("X-Next-Page".to_string(), "2".to_string())],
            None,
        ),
    ];
    for (platform, secret, prefix, auth_header, cases) in [
        (
            "github",
            "gh-fixture-token",
            "GET /api/v3/repos/org/repo/pulls?head=org%3Aentropy%2Fx1-slug&state=open&per_page=100 HTTP/".to_string(),
            "authorization: bearer gh-fixture-token",
            github_cases,
        ),
        (
            "gitlab",
            "gl-fixture-token",
            "GET /api/v4/projects/org%2Frepo/merge_requests?source_branch=entropy%2Fx1-slug&state=opened&per_page=100&page=1 HTTP/".to_string(),
            "private-token: gl-fixture-token",
            gitlab_cases,
        ),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let host = listener.local_addr().unwrap().to_string();
        let upstream_path = format!("/api/projects/{}/forge/upstreams", project.id);
        let upstream = call(
            "POST",
            &upstream_path,
            json!({"platform":platform,"host":host,"repository":"org/repo","roles":["publish_target"]}),
            201,
        );
        let item = format!("{upstream_path}/{}", upstream["id"].as_str().unwrap());
        call(
            "PUT",
            &format!("{item}/credential"),
            json!({"repository_key":upstream["repository_key"],"token":secret}),
            200,
        );
        let row = controller
            .secondary(&project.id, upstream["id"].as_str().unwrap())
            .unwrap();
        let responses: Vec<(Value, Vec<(String, String)>)> =
            cases.iter().map(|(body, headers, _)| (body.clone(), headers.clone())).collect();
        let expected: Vec<Option<u64>> = cases.iter().map(|(_, _, want)| *want).collect();
        std::thread::scope(|scope| {
            let server = scope.spawn(|| {
                for (body, headers) in responses {
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                    let (mut socket, _) = loop {
                        match listener.accept() {
                            Ok(pair) => break pair,
                            Err(e)
                                if e.kind() == std::io::ErrorKind::WouldBlock
                                    && std::time::Instant::now() < deadline =>
                            {
                                std::thread::sleep(std::time::Duration::from_millis(5));
                            }
                            Err(e) => panic!("missing fixture request: {e}"),
                        }
                    };
                    socket
                        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                        .unwrap();
                    let mut req = String::new();
                    for line in BufReader::new(&socket).lines() {
                        let line = line.unwrap();
                        if line.is_empty() {
                            break;
                        }
                        req.push_str(&line);
                        req.push('\n');
                    }
                    assert!(req.starts_with(&prefix), "{req}");
                    assert!(req
                        .to_ascii_lowercase()
                        .contains(&format!("\n{auth_header}\n")));
                    let data = body.to_string();
                    let mut head = format!(
                        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n",
                        data.len()
                    );
                    for (k, v) in &headers {
                        head.push_str(&format!("{k}: {v}\r\n"));
                    }
                    head.push_str("\r\n");
                    write!(socket, "{head}{data}").unwrap();
                }
            });
            for (index, want) in expected.iter().enumerate() {
                let found = controller
                    .secondary_find_draft(&row, branch, base, &sha)
                    .unwrap();
                assert_eq!(&found, want, "scenario {index} for {platform}");
            }
            server.join().unwrap();
        });
    }
}

/// A slash-separated default branch is accepted; an empty one is not. Ref syntax
/// itself is validated by the caller with Git check-ref-format.
#[test]
fn secondary_default_branch_accepts_nested_names_and_rejects_empty() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("default-branch"), 1).unwrap());
    let project = controller.board.create_project("primary").unwrap();
    let admin = controller
        .auth
        .setup_owner("owner", "fixture-password")
        .unwrap()
        .unwrap();
    let api = Api::new(controller.clone());
    let call = |method: &str, path: &str, body: Value, status| {
        let data = if body.is_null() {
            String::new()
        } else {
            body.to_string()
        };
        let (s, v) = api.handle_with_auth(method, path, &data, Some(&admin.token));
        assert_eq!(s, status, "{method} {path}: {v}");
        serde_json::from_str::<Value>(&v).unwrap()
    };
    for (platform, secret, prefix, auth_header) in [
        (
            "github",
            "gh-fixture-token",
            "GET /api/v3/repos/org/repo HTTP/",
            "authorization: bearer gh-fixture-token",
        ),
        (
            "gitlab",
            "gl-fixture-token",
            "GET /api/v4/projects/org%2Frepo HTTP/",
            "private-token: gl-fixture-token",
        ),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let host = listener.local_addr().unwrap().to_string();
        let upstream_path = format!("/api/projects/{}/forge/upstreams", project.id);
        let upstream = call(
            "POST",
            &upstream_path,
            json!({"platform":platform,"host":host,"repository":"org/repo","roles":["publish_target"]}),
            201,
        );
        let item = format!("{upstream_path}/{}", upstream["id"].as_str().unwrap());
        call(
            "PUT",
            &format!("{item}/credential"),
            json!({"repository_key":upstream["repository_key"],"token":secret}),
            200,
        );
        let row = controller
            .secondary(&project.id, upstream["id"].as_str().unwrap())
            .unwrap();
        std::thread::scope(|scope| {
            let server = scope.spawn(|| {
                for body in [
                    json!({"default_branch": "release/1.0"}),
                    json!({"default_branch": ""}),
                ] {
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                    let (mut socket, _) = loop {
                        match listener.accept() {
                            Ok(pair) => break pair,
                            Err(e)
                                if e.kind() == std::io::ErrorKind::WouldBlock
                                    && std::time::Instant::now() < deadline =>
                            {
                                std::thread::sleep(std::time::Duration::from_millis(5));
                            }
                            Err(e) => panic!("missing fixture request: {e}"),
                        }
                    };
                    socket
                        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                        .unwrap();
                    let mut req = String::new();
                    for line in BufReader::new(&socket).lines() {
                        let line = line.unwrap();
                        if line.is_empty() {
                            break;
                        }
                        req.push_str(&line);
                        req.push('\n');
                    }
                    assert!(req.starts_with(prefix), "{req}");
                    assert!(req
                        .to_ascii_lowercase()
                        .contains(&format!("\n{auth_header}\n")));
                    let data = body.to_string();
                    write!(
                        socket,
                        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{data}",
                        data.len()
                    )
                    .unwrap();
                }
            });
            assert_eq!(
                controller.secondary_default_branch(&row).unwrap(),
                "release/1.0"
            );
            assert!(controller.secondary_default_branch(&row).is_err());
            server.join().unwrap();
        });
    }
}
