use super::*;
use crate::auth::Role;
use crate::fixture::DisposableRepo;
use crate::forge_instances::ForgeInstances;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// The limit of a wait for something that must come.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

mod credentials;

const TOKEN: &str = "fixture-auth-credential-93";
const ROTATED_TOKEN: &str = "fixture-auth-rotated-54";

fn instance(listener: &TcpListener) -> String {
    format!("http://{}/prefix", listener.local_addr().unwrap())
}

// The fixture verifies exact request targets, including the path prefix and
// query, and needs no network or credentials outside numeric loopback.
fn serve(
    listener: TcpListener,
    replies: Vec<(&'static str, u16, &'static str, Value)>,
    before_reply: impl Fn(&str) + Send + 'static,
) -> JoinHandle<()> {
    serve_with_token(listener, replies, Some(TOKEN), before_reply)
}

fn serve_with_token(
    listener: TcpListener,
    replies: Vec<(&'static str, u16, &'static str, Value)>,
    token: Option<&'static str>,
    before_reply: impl Fn(&str) + Send + 'static,
) -> JoinHandle<()> {
    listener.set_nonblocking(true).unwrap();
    thread::spawn(move || {
        for (target, status, headers, reply) in replies {
            let deadline = Instant::now() + TEST_WAIT;
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "missing request {target}");
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(err) => panic!("{err}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream.set_read_timeout(Some(TEST_WAIT)).unwrap();
            let request: Vec<_> = BufReader::new(&stream)
                .lines()
                .map(Result::unwrap)
                .take_while(|line| !line.is_empty())
                .collect();
            assert_eq!(request[0], format!("GET {target} HTTP/1.1"));
            let auth = request.iter().find_map(|line| {
                let (name, value) = line.split_once(": ")?;
                name.eq_ignore_ascii_case("authorization").then_some(value)
            });
            let expected = token.map(|token| format!("token {token}"));
            assert_eq!(auth, expected.as_deref());
            before_reply(target);
            let body = reply.to_string();
            write!(
                stream,
                "HTTP/1.1 {status} fixture\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    })
}

fn configure(api: &mut Api, instances: &[&str]) {
    let config: Vec<_> = instances
        .iter()
        .map(|base| json!({"kind":"forgejo", "base_url":base}))
        .collect();
    api.connected_forge_fixture = Some(Ok(ForgeInstances::parse_fixture(
        &json!(config).to_string(),
    )
    .unwrap()));
}

fn request(
    api: &Api,
    method: &str,
    path: &str,
    body: Value,
    token: Option<&str>,
    status: u16,
) -> Value {
    let body = if body.is_null() {
        String::new()
    } else {
        body.to_string()
    };
    let (code, reply) = match token {
        Some(token) => api.handle_with_auth(method, path, &body, Some(token)),
        None => api.handle(method, path, &body),
    };
    assert_eq!(code, status, "{method} {path}: {reply}");
    for forbidden in [
        TOKEN,
        ROTATED_TOKEN,
        "redirect.invalid",
        "UPSTREAM_ERROR_DETAIL",
        "private-field@example.org",
    ] {
        assert!(!reply.contains(forbidden), "{reply}");
    }
    serde_json::from_str(&reply).unwrap()
}

#[test]
fn connected_reads_and_card_writes_use_only_the_exact_enrolled_forge() {
    let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
    let alternate = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = instance(&upstream);
    let other = instance(&alternate);
    let controller = Controller::open_fixture(&Controller::scratch("connected-http"), 1).unwrap();
    let project = controller.board.create_project("Connected").unwrap();
    let card = controller
        .board
        .create_card(&project.id, "Existing", "", 5, &[])
        .unwrap();
    let foreign = controller.board.create_project("Other project").unwrap();
    let repo = DisposableRepo::new("connected-forge-origin");
    let dir = repo.root.to_str().unwrap();
    repo.git_ok(&["remote", "add", "origin", &format!("{base}/Team/Repo.git")]);
    crate::git_projects::locate(&controller.board, &project.id, dir).unwrap();
    let mut api = Api::new(Arc::new(controller));
    configure(&mut api, &[&base, &other]);
    api.require_auth = true;
    let session = |name, role| {
        let password = "fixture-password-39";
        api.controller
            .auth
            .set_password(name, role, password)
            .unwrap();
        api.controller
            .auth
            .authenticate(name, password)
            .unwrap()
            .unwrap()
            .token
    };
    let viewer = session("Viewer", Role::Viewer);
    let operator = session("Operator", Role::Operator);
    let admin = session("Admin", Role::Admin);
    let v = Some(viewer.as_str());
    let o = Some(operator.as_str());
    let project_path = format!("/api/projects/{}/forge", project.id);
    let connected = format!("{project_path}/connected");
    let whoami = format!("{connected}/whoami");
    let links_path = format!("/api/cards/{}/forge", card.id);
    let link = format!("{links_path}/link");
    let issue = json!({
        "number": 4, "title": "Inspect the queue", "state": "open",
        "body": "First line.\r\nSecond line.",
        "html_url": "https://redirect.invalid/elsewhere",
        "user": {"login": "reviewer", "email": "private-field@example.org"},
        "labels": [{"name": "high", "url": "https://redirect.invalid/label"}]
    });
    let pull = json!({
        "number": 9, "title": "Repair the queue", "state": "closed", "merged": true,
        "body": "Pull description", "html_url": "https://redirect.invalid/elsewhere"
    });
    let during_request = api.controller.clone();
    let race_project = project.id.clone();
    let moved_repo = DisposableRepo::new("connected-forge-moved");
    moved_repo.git_ok(&[
        "remote",
        "add",
        "origin",
        &format!("{base}/Team/Changed.git"),
    ]);
    let race_dir = moved_repo.root.clone();
    let race_operator = operator.clone();
    let fixture = serve(
        upstream,
        vec![
            (
                "/prefix/api/v1/user",
                200,
                "",
                json!({"login": "fixture-account", "email": "private-field@example.org"}),
            ),
            (
                "/prefix/api/v1/repos/Team/Repo/issues?type=issues&state=all&page=1&limit=50",
                200,
                "Link: <http://redirect.invalid/do-not-follow>; rel=\"next\"\r\n",
                json!([
                    issue,
                    {"number":9,"title":"Pull in issues","pull_request":{}},
                    {"number":9_007_199_254_740_993u64,"title":"Unrepresentable item number"}
                ]),
            ),
            (
                "/prefix/api/v1/repos/Team/Repo/issues?type=issues&state=all&page=2&limit=50",
                200,
                "",
                json!([]),
            ),
            (
                "/prefix/api/v1/repos/Team/Repo/pulls?state=all&page=1&limit=50",
                200,
                "",
                json!([pull]),
            ),
            (
                "/prefix/api/v1/repos/Team/Repo/issues/4",
                200,
                "",
                issue.clone(),
            ),
            (
                "/prefix/api/v1/repos/Team/Repo/issues/4",
                200,
                "",
                issue.clone(),
            ),
            (
                "/prefix/api/v1/repos/Team/Repo/pulls/9",
                200,
                "",
                pull.clone(),
            ),
            (
                "/prefix/api/v1/repos/Team/Repo/issues/7",
                200,
                "",
                json!({"number":8,"title":"Wrong item"}),
            ),
            (
                "/prefix/api/v1/repos/Team/Repo/issues/9",
                200,
                "",
                json!({"number":9,"pull_request":{}}),
            ),
            (
                "/prefix/api/v1/user",
                401,
                "",
                json!({"message":"UPSTREAM_ERROR_DETAIL","token":TOKEN}),
            ),
            ("/prefix/api/v1/user", 200, "", json!({"login":TOKEN})),
            (
                "/prefix/api/v1/repos/Team/Repo/issues/6",
                200,
                "",
                json!({"number":6,"title":"Changed while fetching"}),
            ),
        ],
        move |target| {
            if target.ends_with("/issues/6") {
                // Relocate through the real no-guidance route while the
                // connected request is still waiting for its upstream item.
                let mut api = Api::new(during_request.clone());
                api.require_auth = true;
                request(
                    &api,
                    "POST",
                    &format!("/api/projects/{race_project}/location"),
                    json!({"directory":race_dir}),
                    Some(&race_operator),
                    200,
                );
            }
        },
    );
    let alternate_fixture = serve(
        alternate,
        vec![
            (
                "/prefix/api/v1/user",
                200,
                "",
                json!({"login":"alternate-account"}),
            ),
            ("/prefix/api/v1/repos/Team/Repo/issues/4", 200, "", issue),
        ],
        |_| {},
    );
    let key = format!("connected:forgejo:{base}/Team/Repo");
    let link_request = json!({"forge":"forgejo","repository_key":key,"kind":"issue","iid":4});
    let import = json!({
        "forge":"forgejo","repository_key":key,"kind":"merge_request","iid":9,"project_id":project.id
    });
    request(&api, "GET", &whoami, Value::Null, None, 401);
    request(&api, "POST", &link, link_request.clone(), v, 403);
    request(
        &api,
        "POST",
        "/api/cards/new/forge/import",
        import.clone(),
        v,
        403,
    );
    let source = request(
        &api,
        "GET",
        &format!("{project_path}/source"),
        Value::Null,
        v,
        200,
    );
    assert_eq!(source["github"], Value::Null);
    assert_eq!(
        source["connected"],
        json!({
            "forge":"forgejo", "instance":base, "repository":"Team/Repo",
            "repository_key":key
        })
    );
    request(
        &api,
        "PUT",
        &format!("{connected}/credential"),
        json!({"repository_key":key,"token":TOKEN}),
        Some(&admin),
        200,
    );
    assert_eq!(
        request(&api, "GET", &whoami, Value::Null, v, 200),
        json!({"username":"fixture-account","repository_key":key})
    );
    for query in [
        "?page=0",
        "?page=not-a-number",
        "?page=1&page=2",
        "?remote=other",
    ] {
        request(
            &api,
            "GET",
            &format!("{connected}/issues{query}"),
            Value::Null,
            v,
            400,
        );
    }
    assert_eq!(
        request(
            &api,
            "GET",
            &format!("{connected}/issues"),
            Value::Null,
            v,
            200
        ),
        json!({"items":[{
            "iid":4, "title":"Inspect the queue", "state":"opened",
            "web_url":format!("{base}/Team/Repo/issues/4"), "author":"reviewer",
            "labels":["high"]
        }],"next":2,"repository_key":key})
    );
    assert_eq!(
        request(
            &api,
            "GET",
            &format!("{connected}/issues?page=2"),
            Value::Null,
            v,
            200
        ),
        json!({"items":[],"next":null,"repository_key":key})
    );
    let pulls = request(
        &api,
        "GET",
        &format!("{connected}/pulls"),
        Value::Null,
        v,
        200,
    );
    assert_eq!(
        pulls["items"][0]["web_url"],
        format!("{base}/Team/Repo/pulls/9")
    );
    assert_eq!(pulls["items"][0]["state"], "merged");
    assert_eq!(pulls["next"], Value::Null);
    assert_eq!(pulls["repository_key"], key);

    request(
        &api,
        "POST",
        &link,
        json!({"forge":"forgejo","kind":"issue","iid":4}),
        o,
        400,
    );
    let mut wrong = link_request.clone();
    wrong["forge"] = json!("gitea");
    request(&api, "POST", &link, wrong, o, 400);
    let mut alternate_remote = link_request.clone();
    alternate_remote["remote"] = json!("https://redirect.invalid/");
    request(&api, "POST", &link, alternate_remote, o, 400);
    let mut legacy_reserved = link_request.clone();
    legacy_reserved["forge"] = json!("gitlab");
    legacy_reserved["gitlab_project"] = source["connected"]["repository_key"].clone();
    assert!(
        request(&api, "POST", &link, legacy_reserved, o, 400)["error"]
            .as_str()
            .unwrap()
            .contains("reserved")
    );
    let mut foreign_import = import.clone();
    foreign_import["project_id"] = json!(foreign.id);
    request(
        &api,
        "POST",
        &format!("{links_path}/import"),
        foreign_import,
        o,
        400,
    );
    let linked = request(&api, "POST", &link, link_request.clone(), o, 201);
    assert_eq!(linked["forge"], "forgejo");
    assert_eq!(
        linked["gitlab_project"],
        source["connected"]["repository_key"]
    );
    assert_eq!(linked["web_url"], format!("{base}/Team/Repo/issues/4"));
    let relinked = request(&api, "POST", &link, link_request.clone(), o, 201);
    assert_eq!(linked["id"], relinked["id"]);

    let imported = request(&api, "POST", "/api/cards/new/forge/import", import, o, 201);
    assert_ne!(imported["card"]["id"], card.id);
    assert_eq!(imported["card"]["project_id"], project.id);
    assert_eq!(imported["link"]["card_id"], imported["card"]["id"]);
    assert_eq!(imported["link"]["forge"], "forgejo");
    assert_eq!(
        imported["link"]["web_url"],
        format!("{base}/Team/Repo/pulls/9")
    );
    let body = imported["card"]["body"].as_str().unwrap();
    assert!(
        body.contains(&format!("Source: {base}/Team/Repo/pulls/9")),
        "{body}"
    );
    assert!(body.contains("> Pull description"), "{body}");

    for iid in [7, 9] {
        let invalid = json!({
            "forge":"forgejo","repository_key":key,"kind":"issue","iid":iid,"project_id":project.id
        });
        request(&api, "POST", "/api/cards/new/forge/import", invalid, o, 400);
    }
    request(&api, "GET", &whoami, Value::Null, v, 400);
    request(&api, "GET", &whoami, Value::Null, v, 400);
    let raced = json!({
        "forge":"forgejo","repository_key":key,"kind":"issue","iid":6,"project_id":project.id
    });
    assert!(
        request(&api, "POST", "/api/cards/new/forge/import", raced, o, 400)["error"]
            .as_str()
            .unwrap()
            .contains("repository has changed")
    );
    assert!(
        request(&api, "POST", &link, link_request.clone(), o, 400)["error"]
            .as_str()
            .unwrap()
            .contains("repository has changed")
    );
    assert_eq!(
        request(
            &api,
            "POST",
            &format!("{project_path}/sync"),
            Value::Null,
            o,
            200
        ),
        json!([])
    );
    assert_eq!(
        request(
            &api,
            "GET",
            &project_path.replace("/forge", "/cards"),
            Value::Null,
            v,
            200
        )
        .as_array()
        .unwrap()
        .len(),
        2
    );

    // A second exact instance is a different link, even with the same owner,
    // repository, kind and item number. The first link keeps its URL and ID.
    api.controller
        .board
        .set_project_location(
            &project.id,
            dir,
            Some(&format!("{other}/Team/Repo.git")),
            None,
        )
        .unwrap();
    let other_key = format!("connected:forgejo:{other}/Team/Repo");
    request(
        &api,
        "PUT",
        &format!("{connected}/credential"),
        json!({"repository_key":other_key,"token":TOKEN}),
        Some(&admin),
        200,
    );
    assert_eq!(
        request(&api, "GET", &whoami, Value::Null, v, 200),
        json!({"username":"alternate-account","repository_key":other_key})
    );
    let mut other_selection = link_request;
    other_selection["repository_key"] = json!(other_key);
    let other_link = request(&api, "POST", &link, other_selection, o, 201);
    assert_ne!(other_link["id"], linked["id"]);
    assert_eq!(other_link["web_url"], format!("{other}/Team/Repo/issues/4"));
    let persisted = request(&api, "GET", &links_path, Value::Null, v, 200);
    assert_eq!(persisted.as_array().unwrap().len(), 2);
    assert_eq!(persisted[0]["id"], linked["id"]);
    assert_eq!(persisted[0]["forge"], "forgejo");
    assert_eq!(persisted[1]["id"], other_link["id"]);
    fixture.join().unwrap();
    alternate_fixture.join().unwrap();
}

#[test]
fn connected_discovery_rejects_duplicate_missing_or_ancestor_origins() {
    let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
    upstream.set_nonblocking(true).unwrap();
    let base = instance(&upstream);
    let repo = DisposableRepo::new("connected-origin-check");
    let dir = repo.root.to_str().unwrap();
    let controller =
        Controller::open_fixture(&Controller::scratch("connected-mismatch"), 1).unwrap();
    let project = controller.board.create_project("Checkout").unwrap();
    let mut api = Api::new(Arc::new(controller));
    api.require_auth = false;
    configure(&mut api, &[&base]);
    repo.git_ok(&[
        "config",
        "--local",
        "remote.origin.url",
        &format!("{base}/Team/Repo.git"),
    ]);
    let paths = [
        repo.root.join("nested"), // Git discovery must not use an ancestor.
        repo.root.join("."),      // The stored directory must be canonical.
        repo.root.clone(),
    ];
    std::fs::create_dir(paths.first().unwrap()).unwrap();
    let path = format!("/api/projects/{}/forge", project.id);
    for location in &paths[..2] {
        api.controller
            .board
            .set_project_location(&project.id, location.to_str().unwrap(), None, None)
            .unwrap();
        request(
            &api,
            "GET",
            &format!("{path}/connected/whoami"),
            Value::Null,
            None,
            400,
        );
    }
    api.controller
        .board
        .set_project_location(&project.id, dir, None, None)
        .unwrap();
    assert_eq!(
        request(
            &api,
            "GET",
            &format!("{path}/source"),
            Value::Null,
            None,
            200
        )["connected"]["forge"],
        "forgejo"
    );
    repo.git_ok(&[
        "config",
        "--local",
        "--add",
        "remote.origin.url",
        "https://redirect.invalid/Team/Repo.git",
    ]);
    for endpoint in ["source", "connected/whoami"] {
        request(
            &api,
            "GET",
            &format!("{path}/{endpoint}"),
            Value::Null,
            None,
            400,
        );
    }
    repo.git_ok(&["config", "--local", "--unset-all", "remote.origin.url"]);
    request(
        &api,
        "GET",
        &format!("{path}/connected/whoami"),
        Value::Null,
        None,
        400,
    );
    assert_eq!(
        request(
            &api,
            "GET",
            &format!("{path}/source"),
            Value::Null,
            None,
            200
        )["connected"],
        Value::Null
    );
    assert_eq!(
        upstream.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn source_refuses_a_known_forge_with_an_invalid_origin_but_preserves_legacy_aliases() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = instance(&listener);
    let repo = DisposableRepo::new("forge-source-classification");
    let nested = repo.root.join("nested");
    std::fs::create_dir(&nested).unwrap();
    let controller = Controller::open_fixture(&Controller::scratch("forge-source"), 1).unwrap();
    let project = controller.board.create_project("Enrolled").unwrap();
    let mut api = Api::new(Arc::new(controller));
    api.require_auth = false;
    configure(&mut api, &[&base]);
    let path = format!("/api/projects/{}/forge/source", project.id);
    repo.git_ok(&[
        "remote",
        "add",
        "origin",
        &format!("{base}/wrong/Team/Repo.git?token=UPSTREAM_ERROR_DETAIL"),
    ]);
    for location in [&repo.root, &nested] {
        crate::git_projects::locate(
            &api.controller.board,
            &project.id,
            location.to_str().unwrap(),
        )
        .unwrap();
        assert!(request(&api, "GET", &path, Value::Null, None, 400)["error"]
            .as_str()
            .unwrap()
            .contains("configured forge"));
    }
    // A recognized SSH authority without a registered SSH base must
    // refuse the source instead of offering legacy GitLab settings.
    let authority = listener.local_addr().unwrap();
    repo.git_ok(&[
        "remote",
        "set-url",
        "origin",
        &format!("ssh://other@{authority}/Team/Repo.git"),
    ]);
    request(&api, "GET", &path, Value::Null, None, 400);

    repo.git_ok(&["config", "url.https://github.com/.insteadOf", "legacy:"]);
    repo.git_ok(&["remote", "set-url", "origin", "legacy:Team/Legacy.git"]);
    assert_eq!(
        request(&api, "GET", &path, Value::Null, None, 200),
        json!({"github":"Team/Legacy","connected":null,"secondaries":[]})
    );
    repo.git_ok(&["config", "url.https://gitlab.example/.insteadOf", "lab:"]);
    repo.git_ok(&["remote", "set-url", "origin", "lab:Team/Legacy.git"]);
    assert_eq!(
        request(&api, "GET", &path, Value::Null, None, 200),
        json!({"github":null,"connected":null,"secondaries":[]})
    );
    api.connected_forge_fixture = Some(ForgeInstances::parse_fixture(
        r#"{"invalid":"UPSTREAM_ERROR_DETAIL"}"#,
    ));
    assert!(request(&api, "GET", &path, Value::Null, None, 400)["error"]
        .as_str()
        .unwrap()
        .contains("Invalid ENTROPY_FORGE_INSTANCES configuration"));
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn project_location_http_write_waits_for_the_connected_persistence_gate() {
    let repo = DisposableRepo::new("connected-forge-location");
    let controller = Arc::new(
        Controller::open_fixture(&Controller::scratch("connected-location-gate"), 1).unwrap(),
    );
    let project = controller.board.create_project("Enrolled").unwrap();
    let current = controller.board.lock_project_locations().unwrap();
    let board_controller = controller.clone();
    let path = format!("/api/projects/{}/location", project.id);
    let payload = json!({"directory":repo.root}).to_string();
    let (started_tx, started) = std::sync::mpsc::channel();
    let (result_tx, result) = std::sync::mpsc::channel();
    let writer = thread::spawn(move || {
        let mut api = Api::new(board_controller);
        api.require_auth = false;
        started_tx.send(()).unwrap();
        result_tx.send(api.handle("POST", &path, &payload)).unwrap();
    });
    started.recv_timeout(TEST_WAIT).unwrap();
    assert_eq!(
        result.recv_timeout(Duration::from_millis(250)),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout)
    );
    assert!(controller
        .board
        .project(&project.id)
        .unwrap()
        .directory
        .is_none());
    drop(current);
    let (status, body) = result.recv_timeout(TEST_WAIT).unwrap();
    assert_eq!(status, 200, "{body}");
    writer.join().unwrap();
}
