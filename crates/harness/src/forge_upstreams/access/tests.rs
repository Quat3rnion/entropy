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
