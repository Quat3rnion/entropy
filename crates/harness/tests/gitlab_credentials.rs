use harness::{auth::Role, controller::Controller, server::Api};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;

#[test]
fn gitlab_pat_is_write_only_and_bound_to_exact_project_and_origin() {
    let dir = Controller::scratch("gitlab-credential");
    let open = || Arc::new(Controller::open_fixture(&dir, 1).unwrap());
    let c = open();
    let project = c.board.create_project("GitLab").unwrap().id;
    let other = c.board.create_project("Other project").unwrap().id;
    let origin = "https://gitlab.example:8443";
    let enroll = |c: &Controller, id: &str, origin: &str| {
        c.board
            .set_project_location(
                id,
                dir.to_str().unwrap(),
                Some(&format!("{origin}/team/repo.git")),
                Some("main"),
            )
            .unwrap();
    };
    enroll(&c, &project, origin);
    enroll(&c, &other, origin);
    c.auth.setup_owner("owner", "fixture-pass").unwrap();
    c.auth
        .set_password("admin", Role::Admin, "fixture-pass")
        .unwrap();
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
    let admin = login("admin");
    let operator = login("operator");
    let route = |project| format!("/api/projects/{project}/forge/gitlab/credential");
    let path = route(&project);
    let remove = format!("{path}/remove");
    let put = json!({"origin":origin,"token":"fixture-only-gitlab-token"});
    let call = |api: &Api, method, path: &str, body: &str, auth: Option<&str>| {
        let (status, body) = api.handle_with_auth(method, path, body, auth);
        assert!(
            !body.contains("fixture-only-gitlab-token") && !body.contains("fixture-replacement")
        );
        (status, serde_json::from_str::<Value>(&body).unwrap())
    };
    assert_eq!(call(&api, "GET", &path, "", None).0, 401);
    assert_eq!(
        call(&api, "PUT", &path, &put.to_string(), Some(&operator)).0,
        403
    );
    let absent = (200, json!({"origin":origin,"stored":false}));
    let stored = (200, json!({"origin":origin,"stored":true}));
    assert_eq!(call(&api, "GET", &path, "", Some(&admin)), absent);
    assert_eq!(
        call(
            &api,
            "PUT",
            &path,
            &json!({"origin":"https://unrelated.example","token":"fixture-only-gitlab-token"})
                .to_string(),
            Some(&admin),
        )
        .0,
        400
    );
    assert_eq!(
        call(&api, "PUT", &path, &put.to_string(), Some(&admin)),
        stored
    );
    assert_eq!(call(&api, "GET", &route(&other), "", Some(&admin)), absent);
    assert_eq!(
        call(
            &api,
            "PUT",
            &path,
            &json!({"origin":origin,"token":"fixture-replacement"}).to_string(),
            Some(&admin)
        ),
        stored
    );
    let moved = "https://gitlab.example:9443";
    enroll(&c, &project, moved);
    assert_eq!(
        call(&api, "GET", &path, "", Some(&admin)),
        (200, json!({"origin":moved,"stored":false}))
    );
    assert_eq!(
        call(
            &api,
            "POST",
            &remove,
            &json!({"origin":origin}).to_string(),
            Some(&admin)
        )
        .0,
        400
    );
    enroll(&c, &project, origin);
    drop(api);
    drop(c);
    let api = Api::new(open());
    assert_eq!(call(&api, "GET", &path, "", Some(&admin)), stored);
    assert_eq!(
        call(
            &api,
            "POST",
            &remove,
            &json!({"origin":origin}).to_string(),
            Some(&admin)
        ),
        absent
    );
}

#[test]
fn gitlab_connection_and_issue_import_work_without_an_environment_token() {
    let dir = Controller::scratch("gitlab-glab-panel");
    let c = Arc::new(Controller::open_fixture(&dir, 1).unwrap());
    let project = c.board.create_project("GitLab via glab").unwrap().id;
    c.board
        .set_project_location(
            &project,
            dir.to_str().unwrap(),
            Some("git@gitlab.example:team/repo.git"),
            Some("main"),
        )
        .unwrap();
    let bin = dir.join("bin");
    std::fs::create_dir(&bin).unwrap();
    let stub = bin.join("glab");
    std::fs::write(
        &stub,
        r#"#!/bin/sh
set -eu
test "${1:-}" = api
test "${2:-}" = --hostname
test "${3:-}" = gitlab.example
test -z "${GITLAB_TOKEN+x}${GITLAB_ACCESS_TOKEN+x}${OAUTH_TOKEN+x}${CI_JOB_TOKEN+x}"
for last; do :; done
case "$last" in
  user) reply='{"username":"glab-fixture","name":"Fixture Account"}' ;;
  projects\?*) reply='[{"id":7,"path_with_namespace":"team/repo","name":"repo"}]' ;;
  projects/7/issues/1) reply='{"iid":1,"title":"Fixture issue","state":"opened","web_url":"https://gitlab.example/team/repo/-/issues/1"}' ;;
  *) exit 1 ;;
esac
printf 'HTTP/2.0 200 OK\r\n\r\n%s\n' "$reply"
"#,
    )
    .unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o700)).unwrap();
    // The other test in this binary uses a different enrolled origin and
    // never calls glab. Restore PATH before assertions can exit this test.
    let old = std::env::var_os("PATH").unwrap();
    std::env::set_var(
        "PATH",
        std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&old))).unwrap(),
    );
    let api = Api::new(c.clone());
    let connected = api.handle("GET", &format!("/api/forge/whoami?project={project}"), "");
    let projects = api.handle("GET", &format!("/api/forge/projects?project={project}"), "");
    let linked = api.handle(
        "POST",
        "/api/cards/none/forge/import",
        &json!({"project_id":project,"kind":"issue","gitlab_project":"7","iid":1}).to_string(),
    );
    std::env::set_var("PATH", &old);
    assert_eq!(connected.0, 200, "{}", connected.1);
    assert_eq!(
        serde_json::from_str::<Value>(&connected.1).unwrap()["username"],
        "glab-fixture"
    );
    assert_eq!(projects.0, 200, "{}", projects.1);
    assert_eq!(
        serde_json::from_str::<Value>(&projects.1).unwrap()["items"][0]["id"],
        7
    );
    assert_eq!(linked.0, 201, "{}", linked.1);
    let link = serde_json::from_str::<Value>(&linked.1).unwrap();
    assert_eq!(link["link"]["iid"], 1);
    // The same numeric ID on a different instance is not the linked issue.
    // The fake CLI will reject any operation for that other host.
    c.board
        .set_project_location(
            &project,
            dir.to_str().unwrap(),
            Some("git@other.example:team/repo.git"),
            Some("main"),
        )
        .unwrap();
    std::env::set_var(
        "PATH",
        std::env::join_paths(std::iter::once(dir.join("bin")).chain(std::env::split_paths(&old)))
            .unwrap(),
    );
    let synced = api.handle("POST", &format!("/api/projects/{project}/forge/sync"), "");
    let stale_import = api.handle(
        "POST",
        "/api/cards/none/forge/import",
        &json!({
            "project_id":project, "kind":"issue", "gitlab_project":"7", "iid":1,
            "gitlab_origin":"https://gitlab.example"
        })
        .to_string(),
    );
    std::env::set_var("PATH", old);
    assert_eq!(synced.0, 200, "{}", synced.1);
    assert_eq!(
        serde_json::from_str::<Value>(&synced.1).unwrap()[0]["suggest"],
        "Link not synced. It does not match the project's current GitLab origin."
    );
    assert_eq!(stale_import.0, 400);
    assert!(stale_import.1.contains("The GitLab origin changed"));
}

#[test]
fn an_ambient_token_is_not_used_without_configured_endpoints() {
    let dir = Controller::scratch("gitlab-no-endpoint");
    let c = Arc::new(Controller::open_fixture(&dir, 1).unwrap());
    let project = c.board.create_project("No remote").unwrap().id;
    assert!(std::env::var_os("ENTROPY_GITLAB_API").is_none());
    assert!(std::env::var_os("ENTROPY_GITLAB_WEB").is_none());
    std::env::set_var("GITLAB_TOKEN", "fixture-ambient-token");
    let owner = c
        .auth
        .setup_owner("owner", "fixture-pass")
        .unwrap()
        .unwrap();
    let api = Api::new(c);
    // The request must stop before a client exists, so no host is contacted.
    let (status, body) = api.handle_with_auth(
        "GET",
        &format!("/api/projects/{project}/forge/gitlab/legacy-token"),
        "",
        Some(&owner.token),
    );
    std::env::remove_var("GITLAB_TOKEN");
    assert_ne!(status, 200, "{body}");
    assert!(body.contains("ENTROPY_GITLAB_WEB"), "{body}");
}
