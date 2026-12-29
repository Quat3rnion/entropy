//! Loopback wire-contract guards for the SSH management surface (t_141c0e40).
//! A scripted tiny_http server records every request the client sends and
//! replies with canned controller JSON. Guards: session cookie auth, exact
//! catalog paths and query, request body shapes, no redirect following,
//! base-path preservation and the loopback construction rule.

use entropy_client::{Auth, Client, Error, NewSshProfile, SshLocation, SshLocationChange};
use std::sync::{Arc, Mutex};
use tiny_http::{Header, Response, Server};

struct Recorded {
    method: String,
    url: String,
    cookie: Option<String>,
    body: String,
}

type Script = Vec<(u16, Option<serde_json::Value>, Option<String>)>;

fn fixture(script: Script) -> (String, Arc<Mutex<Vec<Recorded>>>) {
    let server = Server::http("127.0.0.1:0").unwrap();
    let addr = format!("http://{}", server.server_addr());
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let rec = recorded.clone();
    let script = Mutex::new(script);
    std::thread::spawn(move || {
        for mut request in server.incoming_requests() {
            let mut body = String::new();
            request.as_reader().read_to_string(&mut body).unwrap();
            let cookie = request
                .headers()
                .iter()
                .find(|h| h.field.as_str().as_bytes() == b"cookie")
                .map(|h| h.value.as_str().to_string());
            rec.lock().unwrap().push(Recorded {
                method: request.method().as_str().to_string(),
                url: request.url().to_string(),
                cookie,
                body,
            });
            let (status, json, location) = script.lock().unwrap().remove(0);
            let mut builder =
                Response::from_string(json.map(|value| value.to_string()).unwrap_or_default())
                    .with_status_code(status);
            builder.add_header(Header::from_bytes("Content-Type", "application/json").unwrap());
            if let Some(location) = location {
                builder.add_header(Header::from_bytes("Location", location).unwrap());
            }
            request.respond(builder).unwrap();
        }
    });
    (addr, recorded)
}

fn profile_json() -> serde_json::Value {
    serde_json::json!({
        "id": "p1",
        "project_id": "prj-1",
        "name": "lab",
        "alias": "lab",
        "address": "203.0.113.7",
        "user": "ops",
        "port": 22,
        "key_refs": ["k1"],
        "agent_keys": [],
        "jump": null,
        "pin": null,
        "candidate": null,
    })
}

#[tokio::test]
async fn ssh_methods_send_the_session_cookie_and_exact_catalog_requests() {
    let (addr, recorded) = fixture(vec![
        (200, Some(serde_json::json!([profile_json()])), None),
        (201, Some(profile_json()), None),
        (200, Some(profile_json()), None),
        (200, Some(profile_json()), None),
        (
            201,
            Some(serde_json::json!({
                "key_ref": "k2",
                "public_key": "ssh-ed25519 AAAAC3k2 k2",
                "fingerprint": "SHA256:k2",
            })),
            None,
        ),
        (200, Some(serde_json::json!(["k1"])), None),
        (
            200,
            Some(serde_json::json!([
                {"key_ref": "SHA256:agent", "public_key": "ssh-ed25519 AAAAagent agent"}
            ])),
            None,
        ),
    ]);
    let client = Client::loopback(&addr, Auth::SessionCookie("tok")).unwrap();

    let profiles = client.ssh_profiles("prj-1").await.unwrap();
    assert_eq!(profiles[0].id, "p1");
    assert!(profiles[0].pin.is_none() && profiles[0].candidate.is_none());
    client
        .new_ssh_profile(&NewSshProfile {
            project_id: "prj-1",
            name: "lab",
            alias: "lab",
            address: "203.0.113.7",
            user: "ops",
            port: 22,
            key_refs: &["k1".to_string()],
            agent_keys: &[],
            jump: None,
        })
        .await
        .unwrap();
    client.scan_ssh_profile("prj-1", "p1").await.unwrap();
    client
        .confirm_ssh_profile("prj-1", "p1", "SHA256:cand")
        .await
        .unwrap();
    let generated = client.generate_ssh_key().await.unwrap();
    assert_eq!(generated.key_ref, "k2");
    let installed = client.installed_ssh_keys().await.unwrap();
    assert_eq!(installed, vec!["k1".to_string()]);
    let agents = client.ssh_agent_keys().await.unwrap();
    assert_eq!(agents[0].key_ref, "SHA256:agent");

    let seen = recorded.lock().unwrap();
    assert_eq!(seen.len(), 7);
    let expected = [
        ("GET", "/api/ssh/profiles?project=prj-1", None),
        (
            "POST",
            "/api/ssh/profiles",
            Some(serde_json::json!({
                "project_id": "prj-1", "name": "lab", "alias": "lab",
                "address": "203.0.113.7", "user": "ops", "port": 22,
                "key_refs": ["k1"],
            })),
        ),
        (
            "POST",
            "/api/ssh/profiles/p1/scan",
            Some(serde_json::json!({"project": "prj-1"})),
        ),
        (
            "POST",
            "/api/ssh/profiles/p1/confirm",
            Some(serde_json::json!({"project": "prj-1", "fingerprint": "SHA256:cand"})),
        ),
        ("POST", "/api/ssh/keys/generate", None),
        ("GET", "/api/ssh/keys", None),
        ("GET", "/api/ssh/agent-keys", None),
    ];
    for (entry, (method, url, body)) in seen.iter().zip(expected) {
        assert_eq!(entry.method, method, "wrong method for {url}");
        assert_eq!(entry.url, url, "wrong path");
        assert_eq!(
            entry.cookie.as_deref(),
            Some("entropy_session=tok"),
            "the session cookie must ride on {url}"
        );
        match body {
            Some(body) => {
                let sent: serde_json::Value =
                    serde_json::from_str(&entry.body).expect("a JSON body");
                assert_eq!(sent, body, "wrong request body for {url}");
            }
            None => assert!(entry.body.is_empty(), "unexpected body for {url}"),
        }
    }
}

#[tokio::test]
async fn ssh_requests_do_not_follow_redirects() {
    let (addr, recorded) = fixture(vec![(302, None, Some("/api/ssh/keys".to_string()))]);
    let client = Client::loopback(&addr, Auth::SessionCookie("tok")).unwrap();
    let err = client.installed_ssh_keys().await.unwrap_err();
    assert!(matches!(err, Error::Http(302)), "{err:?}");
    assert_eq!(recorded.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn construction_guards_survive_the_ssh_surface() {
    // loopback() refuses any host that is not 127.0.0.1
    assert!(matches!(
        Client::loopback("http://localhost:8080", Auth::None),
        Err(Error::Configuration)
    ));
    // a session cookie with delimiters is refused at construction
    assert!(matches!(
        Client::new("http://127.0.0.1:8080", Auth::SessionCookie("a;b")),
        Err(Error::Configuration)
    ));

    // A base path is preserved ahead of /api.
    let (addr, recorded) = fixture(vec![(200, Some(serde_json::json!([])), None)]);
    let client = Client::new(&format!("{addr}/basal"), Auth::SessionCookie("tok")).unwrap();
    client.installed_ssh_keys().await.unwrap();
    let entry = &recorded.lock().unwrap()[0];
    assert_eq!(entry.url, "/basal/api/ssh/keys");
    assert_eq!(entry.cookie.as_deref(), Some("entropy_session=tok"));
}

#[tokio::test]
async fn workspace_wire_contract_and_location_guards() {
    let installation = serde_json::json!({
        "project_id": "prj-1",
        "profile_id": "p1",
        "host_fingerprint": "SHA256:host",
        "arch": "x86_64",
        "digest": "ab12",
        "remote_path": "/opt/ssh-helpers/v1/helper",
        "installed_at": 1760000000u64,
    });
    let browse = serde_json::json!({
        "directory": "/home/ops",
        "entries": [
            {"name": "repo", "path": "repo", "kind": "directory", "size": 0, "modified": null}
        ],
        "checkout": false,
    });
    let project = serde_json::json!({
        "id": "prj-1",
        "name": "lab",
        "created_at": "2026-01-01T00:00:00Z",
        "directory": null,
        "ssh_location": {"profile_id": "p1", "directory": "/srv/x"},
    });
    let (addr, recorded) = fixture(vec![
        (200, Some(installation), None),
        (200, Some(browse), None),
        (200, Some(project), None),
    ]);
    let client = Client::loopback(&addr, Auth::SessionCookie("tok")).unwrap();

    let installed = client
        .provision_ssh_workspace("prj-1", "p1", true)
        .await
        .unwrap();
    assert_eq!(installed.profile_id, "p1");
    let browsed = client
        .browse_ssh_workspace("prj-1", "p1", "")
        .await
        .unwrap();
    assert_eq!(browsed.directory, "/home/ops");
    assert_eq!(browsed.entries[0].name, "repo");
    assert!(browsed.entries[0].modified.is_none());
    let attached = client
        .set_ssh_location(&SshLocationChange {
            project: "prj-1",
            profile_id: Some("p1"),
            directory: Some("/srv/x"),
            approved: true,
            expected_directory: None,
            expected_ssh_location: None,
        })
        .await
        .unwrap();
    assert_eq!(
        attached.ssh_location,
        Some(SshLocation {
            profile_id: "p1".into(),
            directory: "/srv/x".into(),
        })
    );

    let seen = recorded.lock().unwrap();
    assert_eq!(seen[0].url, "/api/ssh/provision");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&seen[0].body).unwrap(),
        serde_json::json!({"project": "prj-1", "profile_id": "p1", "approved": true})
    );
    assert_eq!(seen[1].url, "/api/ssh/browse");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&seen[1].body).unwrap(),
        serde_json::json!({"project": "prj-1", "profile_id": "p1", "directory": ""})
    );
    assert_eq!(seen[2].url, "/api/ssh/location");
    // Every required location field rides along, nulls included.
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&seen[2].body).unwrap(),
        serde_json::json!({
            "project": "prj-1",
            "profile_id": "p1",
            "directory": "/srv/x",
            "approved": true,
            "expected_directory": null,
            "expected_ssh_location": null,
        })
    );
    for entry in seen.iter() {
        assert_eq!(entry.cookie.as_deref(), Some("entropy_session=tok"));
    }
}
