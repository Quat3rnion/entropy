use harness::{auth::Role, controller::Controller, server::Api};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;

#[test]
fn github_pat_status_is_private_to_the_project_and_its_enrolled_origin() {
    let dir = Controller::scratch("github-credential");
    let c = Arc::new(Controller::open_fixture(&dir, 1).unwrap());
    let project = c.board.create_project("GitHub").unwrap().id;
    let other = c.board.create_project("Other GitHub").unwrap().id;
    let enroll = |id: &str, url: &str| {
        c.board
            .set_project_location(id, dir.to_str().unwrap(), Some(url), Some("main"))
            .unwrap();
    };
    enroll(&project, "git@github.com:owner/repo.git");
    enroll(&other, "https://github.com/owner/repo.git");
    c.auth.setup_owner("owner", "fixture-pass").unwrap();
    c.auth
        .set_password("operator", Role::Operator, "fixture-pass")
        .unwrap();
    c.auth.set_required(true).unwrap();
    let api = Api::new(c.clone());
    let login = |name: &str| {
        let (status, body) = api.handle(
            "POST",
            "/api/auth/login",
            &json!({"name":name,"password":"fixture-pass"}).to_string(),
        );
        assert_eq!(status, 200);
        serde_json::from_str::<Value>(&body).unwrap()["token"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let owner = login("owner");
    let operator = login("operator");
    let route = |project| format!("/api/projects/{project}/forge/github/credential");
    let path = route(&project);
    let changed = format!("{path}/remove");
    let origin = "https://github.com";
    let request = json!({"origin":origin,"token":"github-fixture-only"}).to_string();
    let call = |method, path: &str, body: &str, auth: Option<&str>| {
        let (status, reply) = api.handle_with_auth(method, path, body, auth);
        assert!(!reply.contains("github-fixture-only"));
        (status, serde_json::from_str::<Value>(&reply).unwrap())
    };
    assert_eq!(call("GET", &path, "", None).0, 401);
    assert_eq!(call("PUT", &path, &request, Some(&operator)).0, 403);
    let absent = (200, json!({"origin":origin,"stored":false}));
    let present = (200, json!({"origin":origin,"stored":true}));
    assert_eq!(call("GET", &path, "", Some(&owner)), absent);
    assert_eq!(call("PUT", &path, &request, Some(&owner)), present);
    assert_eq!(call("GET", &route(&other), "", Some(&owner)), absent);
    enroll(&project, "https://github.example/owner/repo.git");
    assert_eq!(call("GET", &path, "", Some(&owner)).0, 400);
    assert_eq!(call("PUT", &path, &request, Some(&owner)).0, 400);
    enroll(&project, "https://github.com/owner/repo.git");
    assert_eq!(call("GET", &path, "", Some(&owner)), present);
    assert_eq!(
        call(
            "POST",
            &changed,
            &json!({"origin":origin}).to_string(),
            Some(&owner)
        ),
        absent
    );
}

#[test]
fn github_uses_host_cli_for_account_and_items_without_a_stored_token() {
    let dir = Controller::scratch("github-gh-panel");
    let c = Arc::new(Controller::open_fixture(&dir, 1).unwrap());
    let p = c.board.create_project("GitHub via gh").unwrap().id;
    c.board
        .set_project_location(
            &p,
            dir.to_str().unwrap(),
            Some("https://github.com/owner/repo.git"),
            Some("main"),
        )
        .unwrap();
    let bin = dir.join("bin");
    std::fs::create_dir(&bin).unwrap();
    let gh = bin.join("gh");
    std::fs::write(
        &gh,
        r#"#!/bin/sh
set -eu
test "$1" = api
test "$2" = --include
test "$3" = --hostname
test "$4" = github.com
case "$5" in
    user) reply='{"login":"gh-fixture"}' ;;
    repos/owner/repo/issues\?*) reply='[{"number":1,"title":"Fixture issue","state":"open","user":{"login":"gh-fixture"}}]' ;;
    *) exit 1 ;;
esac
printf 'HTTP/2.0 200 OK\r\n\r\n%s\n' "$reply"
"#,
    )
    .unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o700)).unwrap();
    let old = std::env::var_os("PATH").unwrap();
    std::env::set_var(
        "PATH",
        std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&old))).unwrap(),
    );
    let api = Api::new(c);
    let base = format!("/api/projects/{p}/forge/github");
    let account = api.handle("GET", &format!("{base}/whoami"), "");
    let items = api.handle("GET", &format!("{base}/issues"), "");
    std::env::set_var("PATH", old);
    let parse = |(status, reply): (u16, String)| {
        assert_eq!(status, 200, "{reply}");
        serde_json::from_str::<Value>(&reply).unwrap()
    };
    assert_eq!(parse(account)["username"], "gh-fixture");
    assert_eq!(parse(items)["items"][0]["iid"], 1);
}
