//! Forge upstreams, slice 1: operator-managed secondary upstreams per project.
//! The primary stays the derived enrolled-origin path; secondaries are stored
//! records that /forge/source adds as `secondaries` without touching the old
//! `{github, connected}` keys.
use harness::{auth::Role, controller::Controller, server::Api};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::sync::Arc;

fn upstream_path(project: &str) -> String {
    format!("/api/projects/{project}/forge/upstreams")
}

fn source_path(project: &str) -> String {
    format!("/api/projects/{project}/forge/source")
}

#[test]
fn secondary_credential_requires_admin_and_exact_project_identity() {
    let c = Controller::open_fixture(&Controller::scratch("secondary-credential"), 1).unwrap();
    let p = c.board.create_project("One").unwrap();
    let q = c.board.create_project("Two").unwrap();
    let admin = c
        .auth
        .setup_owner("owner", "fixture-pass")
        .unwrap()
        .unwrap();
    let api = Api::new(Arc::new(c));
    let row = |p: &str| {
        call_with(
            &api,
            "POST",
            &upstream_path(p),
            add("github", "github.com", "org/repo", json!(["mirror"])),
            Some(&admin.token),
        )
        .1
    };
    let a = row(&p.id);
    let b = row(&q.id);
    let base = format!("{}/{}", upstream_path(&p.id), a["id"].as_str().unwrap());
    let path = format!("{base}/credential");
    let request =
        |method, path: &str, body| call_with(&api, method, path, body, Some(&admin.token));
    let write = json!({"repository_key":a["repository_key"], "token":"offline-fixture-pat"});
    assert_eq!(request("PUT", &path, write.clone()).0, 200);
    assert_eq!(request("DELETE", &base, Value::Null).0, 409);
    assert_eq!(
        request("GET", &path, Value::Null).1["credential_stored"],
        true
    );
    assert!(!request("GET", &path, Value::Null)
        .1
        .to_string()
        .contains("offline-fixture"));
    assert_ne!(call(&api, "PUT", &path, write.clone()).0, 200);
    assert_eq!(
        request(
            "PUT",
            &format!(
                "{}/{}/credential",
                upstream_path(&q.id),
                a["id"].as_str().unwrap()
            ),
            write
        )
        .0,
        404
    );
    assert_eq!(
        request(
            "GET",
            &format!(
                "{}/{}/credential",
                upstream_path(&q.id),
                b["id"].as_str().unwrap()
            ),
            Value::Null
        )
        .1["credential_stored"],
        false
    );
    assert_eq!(
        request(
            "POST",
            &format!("{path}/remove"),
            json!({"repository_key":"wrong"})
        )
        .0,
        400
    );
    assert_eq!(
        request(
            "POST",
            &format!("{path}/remove"),
            json!({"repository_key":a["repository_key"]})
        )
        .1["credential_stored"],
        false
    );
    assert_eq!(
        request("GET", &format!("{base}/issues"), Value::Null).0,
        400
    );
}

/// Call the API without a session token and parse the JSON reply.
fn call(api: &Api, method: &str, path: &str, body: Value) -> (u16, Value) {
    call_with(api, method, path, body, None)
}

fn call_with(
    api: &Api,
    method: &str,
    path: &str,
    body: Value,
    token: Option<&str>,
) -> (u16, Value) {
    let body = if body.is_null() {
        String::new()
    } else {
        body.to_string()
    };
    let (status, text) = match token {
        Some(token) => api.handle_with_auth(method, path, &body, Some(token)),
        None => api.handle(method, path, &body),
    };
    let value = serde_json::from_str(&text)
        .unwrap_or_else(|err| panic!("non-JSON {status} reply: {text} ({err})"));
    (status, value)
}

fn add(platform: &str, host: &str, repository: &str, roles: Value) -> Value {
    json!({"platform": platform, "host": host, "repository": repository, "roles": roles})
}

#[test]
fn identity_is_canonicalised_before_storage() {
    let controller =
        Controller::open_fixture(&Controller::scratch("forge-upstreams-normalise"), 1).unwrap();
    let project = controller.board.create_project("Upstreams").unwrap();
    let api = Api::new(Arc::new(controller));
    // Case, scheme, default port, leading slash, mixed case and a .git suffix
    // all normalise to one canonical identity.
    let (status, added) = call(
        &api,
        "POST",
        &upstream_path(&project.id),
        add(
            "github",
            "HTTPS://GitHub.COM:443/",
            "/Org/Repo.GIT/",
            json!(["mirror"]),
        ),
    );
    assert_eq!(status, 201);
    assert_eq!(added["platform"], json!("github"));
    assert_eq!(added["host"], json!("github.com"));
    assert_eq!(added["repository"], json!("org/repo"));
    // GitLab also lowercases repository paths, and keeps nested groups.
    let (status, added) = call(
        &api,
        "POST",
        &upstream_path(&project.id),
        add(
            "gitlab",
            "Git.Lab.Example.COM",
            "Group/Sub-group/Project.GIT",
            json!(["publish_target"]),
        ),
    );
    assert_eq!(status, 201);
    assert_eq!(added["platform"], json!("gitlab"));
    assert_eq!(added["host"], json!("git.lab.example.com"));
    assert_eq!(added["repository"], json!("group/sub-group/project"));
    // An scp-style user prefix is not a host.
    let (status, added) = call(
        &api,
        "POST",
        &upstream_path(&project.id),
        add(
            "gitlab",
            "git@gitlab.example.com",
            "group/other",
            json!(["mirror"]),
        ),
    );
    assert_eq!(status, 201);
    assert_eq!(added["host"], json!("gitlab.example.com"));
    // A non-default port stays part of the identity.
    let (status, added) = call(
        &api,
        "POST",
        &upstream_path(&project.id),
        add(
            "gitlab",
            "https://gitlab.example.com:8443/",
            "group/ported",
            json!(["mirror"]),
        ),
    );
    assert_eq!(status, 201);
    assert_eq!(added["host"], json!("gitlab.example.com:8443"));
}

#[test]
fn duplicate_and_primary_identities_are_refused() {
    let controller =
        Controller::open_fixture(&Controller::scratch("forge-upstreams-duplicate"), 1).unwrap();
    let project = controller.board.create_project("Upstreams").unwrap();
    let api = Api::new(Arc::new(controller));
    let (status, _) = call(
        &api,
        "POST",
        &upstream_path(&project.id),
        add("github", "github.com", "org/repo", json!(["mirror"])),
    );
    assert_eq!(status, 201);
    // The same canonical identity, however it is written, is a duplicate.
    let (status, body) = call(
        &api,
        "POST",
        &upstream_path(&project.id),
        add(
            "github",
            "github.com:443",
            "Org/Repo.GIT/",
            json!(["publish_target"]),
        ),
    );
    assert_eq!(status, 409, "{body}");
    // A project enrolled on a GitLab origin refuses its own primary identity.
    let enrolled = api.controller.board.create_project("Enrolled").unwrap();
    api.controller
        .board
        .set_project_location(
            &enrolled.id,
            "/arboretum/unused",
            Some("https://gitlab.example.com/Group/Project.git"),
            None,
        )
        .unwrap();
    let (status, body) = call(
        &api,
        "POST",
        &upstream_path(&enrolled.id),
        add(
            "gitlab",
            "GitLab.Example.COM",
            "GROUP/Project.GIT",
            json!(["mirror"]),
        ),
    );
    assert_eq!(status, 409, "{body}");
    // A different repository on the same host is fine.
    let (status, body) = call(
        &api,
        "POST",
        &upstream_path(&enrolled.id),
        add(
            "gitlab",
            "gitlab.example.com",
            "group/other",
            json!(["mirror"]),
        ),
    );
    assert_eq!(status, 201, "{body}");
    // A GitHub-enrolled project refuses its own GitHub primary.
    let github = api.controller.board.create_project("GitHub").unwrap();
    api.controller
        .board
        .set_project_location(
            &github.id,
            "/arboretum/unused",
            Some("https://github.com/Org/Repo.git"),
            None,
        )
        .unwrap();
    let (status, body) = call(
        &api,
        "POST",
        &upstream_path(&github.id),
        add("github", "github.com", "org/repo.git", json!(["mirror"])),
    );
    assert_eq!(status, 409, "{body}");
}

#[test]
fn slice_one_platforms_are_github_and_gitlab_only() {
    let controller =
        Controller::open_fixture(&Controller::scratch("forge-upstreams-platform"), 1).unwrap();
    let project = controller.board.create_project("Upstreams").unwrap();
    let api = Api::new(Arc::new(controller));
    for platform in ["bitbucket", "forgejo", "gitea", "codeberg", ""] {
        let (status, body) = call(
            &api,
            "POST",
            &upstream_path(&project.id),
            add(platform, "example.com", "org/repo", json!(["mirror"])),
        );
        assert_eq!(status, 400, "{platform}: {body}");
        let message = body["error"].as_str().unwrap_or_default();
        assert!(
            message.contains("github") && message.contains("gitlab"),
            "{message}"
        );
    }
    // A missing field is refused too.
    let (status, _) = call(
        &api,
        "POST",
        &upstream_path(&project.id),
        json!({"host": "github.com", "repository": "org/repo", "roles": ["mirror"]}),
    );
    assert_eq!(status, 400);
}

#[test]
fn invalid_host_repository_and_roles_are_refused() {
    let controller =
        Controller::open_fixture(&Controller::scratch("forge-upstreams-invalid"), 1).unwrap();
    let project = controller.board.create_project("Upstreams").unwrap();
    let api = Api::new(Arc::new(controller));
    let path = upstream_path(&project.id);
    for body in [
        add("github", "", "org/repo", json!(["mirror"])),
        add("github", "github com", "org/repo", json!(["mirror"])),
        add(
            "github",
            "git@github.com:org/repo",
            "org/repo",
            json!(["mirror"]),
        ),
        add("github", "github.com:abc", "org/repo", json!(["mirror"])),
        add("github", "github..com", "org/repo", json!(["mirror"])),
        add("github", "github.com", "onename", json!(["mirror"])),
        add("github", "github.com", "", json!(["mirror"])),
        add("github", "github.com", "org//repo", json!(["mirror"])),
        add("github", "github.com", "org/repo/extra", json!(["mirror"])),
        add("github", "github.com", "org/re po", json!(["mirror"])),
        add("github", "github.com", "org/repo", json!([])),
        add("github", "github.com", "org/repo", json!(["admin"])),
        add("github", "github.com", "org/repo", json!("mirror")),
        json!({"platform": "github", "host": "github.com", "repository": "org/repo"}),
        json!({"platform": "github", "host": "github.com", "repository": "org/repo", "roles": ["mirror"], "role": "mirror"}),
    ] {
        let (status, reply) = call(&api, "POST", &path, body.clone());
        assert_eq!(status, 400, "{body}: {reply}");
    }
    // Malformed JSON is refused.
    let (status, _) = api.handle("POST", &path, "{not json");
    assert_eq!(status, 400);
}

#[test]
fn writes_need_the_operator_role() {
    let controller =
        Controller::open_fixture(&Controller::scratch("forge-upstreams-roles"), 1).unwrap();
    controller
        .auth
        .setup_owner("upstreams-owner", "fixture-pass")
        .unwrap()
        .unwrap();
    controller.auth.set_required(true).unwrap();
    controller
        .auth
        .set_password("upstreams-viewer", Role::Viewer, "fixture-pass")
        .unwrap();
    controller
        .auth
        .set_password("upstreams-operator", Role::Operator, "fixture-pass")
        .unwrap();
    let viewer = controller
        .auth
        .authenticate("upstreams-viewer", "fixture-pass")
        .unwrap()
        .unwrap();
    let operator = controller
        .auth
        .authenticate("upstreams-operator", "fixture-pass")
        .unwrap()
        .unwrap();
    let project = controller.board.create_project("Upstreams").unwrap();
    let api = Api::new(Arc::new(controller));
    let path = upstream_path(&project.id);
    let body = add("github", "github.com", "org/repo", json!(["mirror"]));
    // Anonymous callers are refused when sign-in is required.
    let (status, _) = api.handle("POST", &path, &body.to_string());
    assert_eq!(status, 401);
    // A viewer may list but not write.
    let (status, listed) = call_with(&api, "GET", &path, Value::Null, Some(viewer.token.as_str()));
    assert_eq!(status, 200);
    assert_eq!(listed, json!([]));
    let (status, reply) = call_with(
        &api,
        "POST",
        &path,
        body.clone(),
        Some(viewer.token.as_str()),
    );
    assert_eq!(status, 403, "{reply}");
    assert_eq!(reply["required"], json!("operator"));
    let (status, _) = call_with(
        &api,
        "DELETE",
        &format!("{path}/fupd-unknown"),
        Value::Null,
        Some(viewer.token.as_str()),
    );
    assert_eq!(status, 403);
    // An operator may write.
    let (status, added) = call_with(&api, "POST", &path, body, Some(operator.token.as_str()));
    assert_eq!(status, 201);
    let id = added["id"].as_str().unwrap().to_string();
    let credential_path = format!("{path}/{id}/credential");
    for token in [&operator.token, &viewer.token] {
        assert_eq!(
            call_with(
                &api,
                "PUT",
                &credential_path,
                json!({"repository_key":added["repository_key"],"token":"fixture-secret"}),
                Some(token)
            )
            .0,
            403
        );
    }
    let (status, _) = call_with(
        &api,
        "DELETE",
        &format!("{path}/{id}"),
        Value::Null,
        Some(operator.token.as_str()),
    );
    assert_eq!(status, 200);
}

#[test]
fn delete_removes_an_upstream_and_refuses_unknown_ids() {
    let controller =
        Controller::open_fixture(&Controller::scratch("forge-upstreams-delete"), 1).unwrap();
    let project = controller.board.create_project("Upstreams").unwrap();
    let other = controller.board.create_project("Other").unwrap();
    let api = Api::new(Arc::new(controller));
    let path = upstream_path(&project.id);
    let (status, added) = call(
        &api,
        "POST",
        &path,
        add("github", "github.com", "org/repo", json!(["mirror"])),
    );
    assert_eq!(status, 201);
    let id = added["id"].as_str().unwrap().to_string();
    // Another project cannot delete this upstream.
    let (status, _) = call(
        &api,
        "DELETE",
        &format!("/api/projects/{}/forge/upstreams/{id}", other.id),
        Value::Null,
    );
    assert_eq!(status, 404);
    let (status, removed) = call(&api, "DELETE", &format!("{path}/{id}"), Value::Null);
    assert_eq!(status, 200);
    assert_eq!(removed, json!({"id": id, "deleted": true}));
    let (status, listed) = call(&api, "GET", &path, Value::Null);
    assert_eq!(status, 200);
    assert_eq!(listed, json!([]));
    // Deleting twice is refused.
    let (status, _) = call(&api, "DELETE", &format!("{path}/{id}"), Value::Null);
    assert_eq!(status, 404);
    let (status, _) = call(&api, "DELETE", &format!("{path}/fupd-unknown"), Value::Null);
    assert_eq!(status, 404);
}

#[test]
fn upstreams_persist_across_a_reopened_controller() {
    let dir = Controller::scratch("forge-upstreams-persist");
    let project_id;
    let upstream_id;
    {
        let controller = Controller::open_fixture(&dir, 1).unwrap();
        let project = controller.board.create_project("Upstreams").unwrap();
        project_id = project.id;
        let api = Api::new(Arc::new(controller));
        let (status, added) = call(
            &api,
            "POST",
            &upstream_path(&project_id),
            add(
                "github",
                "github.com",
                "quat3rnion/entropy",
                json!(["mirror", "publish_target"]),
            ),
        );
        assert_eq!(status, 201);
        upstream_id = added["id"].as_str().unwrap().to_string();
    }
    let controller = Controller::open_fixture(&dir, 1).unwrap();
    let api = Api::new(Arc::new(controller));
    let (status, listed) = call(&api, "GET", &upstream_path(&project_id), Value::Null);
    assert_eq!(status, 200);
    let rows = listed.as_array().unwrap();
    assert_eq!(rows.len(), 1, "{listed}");
    assert_eq!(rows[0]["id"], json!(upstream_id));
    assert_eq!(rows[0]["repository"], json!("quat3rnion/entropy"));
    assert_eq!(rows[0]["roles"], json!(["mirror", "publish_target"]));
    assert_eq!(rows[0]["credential_stored"], json!(false));
    // The source view keeps listing it as a secondary.
    let (status, source) = call(&api, "GET", &source_path(&project_id), Value::Null);
    assert_eq!(status, 200);
    assert_eq!(source["secondaries"], listed);
}

#[test]
fn source_keeps_its_old_keys_and_adds_secondaries() {
    let controller =
        Controller::open_fixture(&Controller::scratch("forge-upstreams-source"), 1).unwrap();
    let project = controller.board.create_project("Upstreams").unwrap();
    let api = Api::new(Arc::new(controller));
    let path = source_path(&project.id);
    // Without an origin and without secondaries the old keys keep their values.
    let (status, source) = call(&api, "GET", &path, Value::Null);
    assert_eq!(status, 200);
    assert_eq!(source["github"], Value::Null);
    assert_eq!(source["connected"], Value::Null);
    assert_eq!(source["secondaries"], json!([]));
    // Add a secondary: the old keys stay byte-identical and secondaries gains one entry.
    let (status, added) = call(
        &api,
        "POST",
        &upstream_path(&project.id),
        add(
            "github",
            "github.com",
            "quat3rnion/entropy",
            json!(["mirror", "publish_target"]),
        ),
    );
    assert_eq!(status, 201);
    let (status, source) = call(&api, "GET", &path, Value::Null);
    assert_eq!(status, 200);
    assert_eq!(source["github"], Value::Null);
    assert_eq!(source["connected"], Value::Null);
    let secondaries = source["secondaries"].as_array().unwrap();
    assert_eq!(secondaries.len(), 1);
    // The list route and the source view agree entry for entry.
    let (status, listed) = call(&api, "GET", &upstream_path(&project.id), Value::Null);
    assert_eq!(status, 200);
    assert_eq!(secondaries[0], listed[0]);
    assert_eq!(secondaries[0], added);
    // The entry shape is exactly the additive contract.
    let keys: BTreeSet<&str> = secondaries[0]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        BTreeSet::from([
            "id",
            "platform",
            "host",
            "repository",
            "repository_key",
            "roles",
            "credential_stored",
        ])
    );
    assert_eq!(secondaries[0]["credential_stored"], json!(false));
    assert_eq!(secondaries[0]["roles"], json!(["mirror", "publish_target"]));
    assert_eq!(
        secondaries[0]["repository_key"],
        json!("upstream:github:github.com/quat3rnion/entropy")
    );
    // After a delete the source view is back to the empty additive list.
    let id = added["id"].as_str().unwrap().to_string();
    let (status, _) = call(
        &api,
        "DELETE",
        &format!("/api/projects/{}/forge/upstreams/{id}", project.id),
        Value::Null,
    );
    assert_eq!(status, 200);
    let (status, source) = call(&api, "GET", &path, Value::Null);
    assert_eq!(status, 200);
    assert_eq!(source["github"], Value::Null);
    assert_eq!(source["connected"], Value::Null);
    assert_eq!(source["secondaries"], json!([]));
}
