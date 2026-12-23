//! Browser-facing request rules of the controller API: the Host, Origin and
//! content type checks, session rules for user management, and provider
//! credential authority.

use harness::auth::Role;
use harness::controller::Controller;
use harness::server::{Api, Transport};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::Duration;

fn controller(name: &str) -> Arc<Controller> {
    Arc::new(Controller::open_fixture(&Controller::scratch(name), 1).unwrap())
}

fn serve(api: Api, listen: &str) -> SocketAddr {
    let server = tiny_http::Server::http(listen).unwrap();
    let port = server.server_addr().to_ip().unwrap().port();
    let api = Arc::new(api);
    std::thread::spawn(move || api.serve_bound(server).unwrap());
    SocketAddr::from(([127, 0, 0, 1], port))
}

/// One raw request, so the test controls every header.
fn send(address: SocketAddr, line: &str, headers: &[(&str, &str)], body: &str) -> u16 {
    let mut stream = TcpStream::connect(address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    let mut request = format!("{line} HTTP/1.1\r\nConnection: close\r\n");
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    if !body.is_empty() {
        request.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    request.push_str("\r\n");
    request.push_str(body);
    stream.write_all(request.as_bytes()).unwrap();
    let mut response = [0_u8; 12];
    stream.read_exact(&mut response).unwrap();
    std::str::from_utf8(&response[9..])
        .unwrap()
        .parse()
        .unwrap()
}

const OWNER: &str = r#"{"name":"support","role":"owner","password":"x"}"#;

#[test]
fn open_controller_refuses_foreign_hosts_and_cross_site_requests() {
    let ctl = controller("guard-open");
    let address = serve(Api::new(ctl.clone()), "127.0.0.1:0");
    let host = address.to_string();
    let port = address.port();
    let host = host.as_str();
    let get = |headers: &[(&str, &str)]| send(address, "GET /api/projects", headers, "");

    // A rebound name is refused on every method and lane.
    let rebound = format!("attacker.example:{port}");
    for line in [
        "GET /api/projects",
        "PUT /api/auth/settings",
        "DELETE /api/auth/users/a",
        "GET /api/screenshots/shot-00000000-0000-0000-0000-000000000000",
        "GET /api/attachments/a",
        "GET /api/cards/a/run-stream",
        "POST /api/chat/stream",
        "POST /api/messages",
    ] {
        assert_eq!(
            send(address, line, &[("Host", &rebound)], ""),
            403,
            "{line}"
        );
    }
    assert_eq!(get(&[]), 403, "a request without Host");

    // A simple cross-site write creates nothing.
    for headers in [
        vec![
            ("Origin", "http://evil.example"),
            ("Content-Type", "text/plain"),
        ],
        vec![
            ("Sec-Fetch-Site", "cross-site"),
            ("Content-Type", "application/json"),
        ],
        vec![
            ("Sec-Fetch-Site", "same-site"),
            ("Content-Type", "application/json"),
        ],
        vec![("Origin", "null"), ("Content-Type", "application/json")],
        vec![
            ("Origin", "http://localhost:1"),
            ("Content-Type", "application/json"),
        ],
    ] {
        let mut all = vec![("Host", host)];
        all.extend(headers);
        assert_eq!(
            send(address, "POST /api/auth/password", &all, OWNER),
            403,
            "{all:?}"
        );
    }
    let foreign = [("Host", host), ("Origin", "http://evil.example")];
    for line in [
        "POST /api/projects",
        "POST /api/chat/stream",
        "POST /api/messages",
    ] {
        assert_eq!(send(address, line, &foreign, ""), 403, "{line}");
    }

    // A body needs a JSON content type, or multipart on the upload route.
    for content_type in [
        None,
        Some("text/plain"),
        Some("multipart/form-data; boundary=x"),
    ] {
        let mut headers = vec![("Host", host)];
        headers.extend(content_type.map(|value| ("Content-Type", value)));
        assert_eq!(
            send(address, "POST /api/auth/password", &headers, OWNER),
            415,
            "{content_type:?}"
        );
    }
    assert_eq!(
        send(address, "POST /api/messages", &[("Host", host)], "{}"),
        415
    );
    assert!(
        !ctl.auth.has_users().unwrap(),
        "a refused write took effect"
    );

    // A proxy on this host passes on the requests of other hosts.
    for header in ["X-Forwarded-For", "X-Real-IP", "Forwarded", "Via"] {
        assert_eq!(
            get(&[("Host", host), (header, "203.0.113.9")]),
            403,
            "{header}"
        );
    }

    // Loopback spellings, the panel and a dev proxy still work.
    for name in [
        format!("localhost:{port}"),
        format!("[::1]:{port}"),
        "127.9.8.7".to_string(),
    ] {
        assert_eq!(get(&[("Host", &name)]), 200, "{name}");
    }
    let origin = format!("http://{host}");
    assert_eq!(get(&[("Host", host), ("Origin", &origin)]), 200);
    assert_eq!(get(&[("Host", host), ("Sec-Fetch-Site", "none")]), 200);
    // A proxy rewrites Host; the browser states that the page is same-origin.
    assert_eq!(
        send(
            address,
            "POST /api/projects",
            &[
                ("Host", host),
                ("Origin", "http://localhost:5173"),
                ("Sec-Fetch-Site", "same-origin"),
                ("Content-Type", "application/json; charset=utf-8"),
            ],
            r#"{"name":"proxied"}"#
        ),
        201
    );
    // The provider sign-in redirect arrives as a cross-site navigation.
    assert_ne!(
        send(
            address,
            "GET /api/providers/oauth/callback?state=none",
            &[("Host", host), ("Sec-Fetch-Site", "cross-site")],
            ""
        ),
        403
    );
}

#[test]
fn signed_in_controller_takes_public_names_but_no_cross_site_writes() {
    let ctl = controller("guard-signed");
    let session = ctl
        .auth
        .setup_owner("owner", "fixture-pass")
        .unwrap()
        .unwrap();
    ctl.auth.set_required(true).unwrap();
    let address = serve(Api::new(ctl.clone()), "127.0.0.1:0");
    let cookie = format!("entropy_session={}", session.token);
    let bearer = format!("Bearer {}", session.token);
    let create = |name: &str, headers: &[(&str, &str)]| {
        let mut all = vec![("Content-Type", "application/json")];
        all.extend_from_slice(headers);
        send(
            address,
            "POST /api/projects",
            &all,
            &json!({ "name": name }).to_string(),
        )
    };
    let public = ("Host", "entropy.example");
    for (name, site) in [("a", "cross-site"), ("b", "same-site")] {
        assert_eq!(
            create(
                name,
                &[public, ("Cookie", &cookie), ("Sec-Fetch-Site", site)]
            ),
            403,
            "{site}"
        );
    }
    let foreign = ("Origin", "https://evil.example");
    assert_eq!(create("c", &[public, ("Cookie", &cookie), foreign]), 403);
    assert_eq!(
        create(
            "d",
            &[
                public,
                ("Authorization", "Basic eDp5"),
                ("Cookie", &cookie),
                foreign
            ]
        ),
        403
    );
    // Reverse proxy, same-origin panel, and token clients keep working.
    assert_eq!(
        create(
            "e",
            &[
                public,
                ("Cookie", &cookie),
                ("Origin", "https://entropy.example:443")
            ]
        ),
        201
    );
    assert_eq!(
        create(
            "f",
            &[
                ("Host", "127.0.0.1:1"),
                ("X-Forwarded-Host", "entropy.example"),
                ("Cookie", &cookie),
                ("Origin", "http://entropy.example"),
            ]
        ),
        201
    );
    assert_eq!(create("g", &[public, ("Authorization", &bearer)]), 201);
    assert_eq!(
        send(
            address,
            "GET /api/projects",
            &[public, ("Cookie", &cookie)],
            ""
        ),
        200
    );
}

#[test]
fn sign_in_cannot_be_turned_off_on_a_network_listener() {
    let ctl = controller("guard-network");
    let session = ctl
        .auth
        .setup_owner("owner", "fixture-pass")
        .unwrap()
        .unwrap();
    ctl.auth.set_required(true).unwrap();
    let address = serve(Api::new(ctl.clone()), "0.0.0.0:0");
    let bearer = format!("Bearer {}", session.token);
    let host = address.to_string();
    assert_eq!(
        send(
            address,
            "PUT /api/auth/settings",
            &[
                ("Host", &host),
                ("Authorization", &bearer),
                ("Content-Type", "application/json"),
            ],
            r#"{"required":false}"#
        ),
        409
    );
    assert!(ctl.auth.required().unwrap());
}

#[test]
fn user_management_needs_a_session_once_an_owner_exists() {
    let ctl = controller("guard-users");
    let api = Api::new(ctl.clone());
    let status = |method: &str, path: &str, body: &str, token: Option<&str>| {
        api.handle_with_auth(method, path, body, token).0
    };
    let session = ctl
        .auth
        .setup_owner("owner", "fixture-pass")
        .unwrap()
        .unwrap();
    ctl.auth
        .set_password("viewer", Role::Viewer, "fixture-pass")
        .unwrap();
    let viewer = ctl
        .auth
        .authenticate("viewer", "fixture-pass")
        .unwrap()
        .unwrap();
    let off = r#"{"required":false}"#;
    for (method, path, body) in [
        ("POST", "/api/auth/password", OWNER),
        ("GET", "/api/auth/users", ""),
        ("DELETE", "/api/auth/users/viewer", ""),
        ("PUT", "/api/auth/settings", off),
    ] {
        assert_eq!(status(method, path, body, None), 401, "{method} {path}");
        assert_eq!(
            status(method, path, body, Some(&viewer.token)),
            403,
            "{method} {path}"
        );
    }
    assert_eq!(ctl.auth.principals().unwrap().len(), 2);
    let owner = Some(session.token.as_str());
    assert_eq!(status("POST", "/api/auth/password", OWNER, owner), 200);
    assert_eq!(status("GET", "/api/auth/users", "", owner), 200);
    assert_eq!(status("PUT", "/api/auth/settings", off, owner), 200);

    // With sign-in off, an admin session is not the loopback proof.
    let project = ctl.board.create_project("guard").unwrap().id;
    let open = json!({"project": project, "cols": 80, "rows": 24}).to_string();
    assert_eq!(status("POST", "/api/terminal/open", &open, owner), 403);
    let proof = api.interactive_proof().to_string();
    let direct = Transport {
        loopback: true,
        direct_authority: true,
    };
    assert_ne!(
        api.handle_with_proof(
            "POST",
            "/api/terminal/open",
            &open,
            None,
            Some(&proof),
            Some(direct)
        )
        .0,
        403
    );
}

#[test]
fn provider_credentials_stay_with_admin_and_off_the_wire() {
    let ctl = controller("guard-providers");
    ctl.auth.setup_owner("owner", "fixture-pass").unwrap();
    ctl.auth
        .set_password("operator", Role::Operator, "fixture-pass")
        .unwrap();
    ctl.auth.set_required(true).unwrap();
    let api = Api::new(ctl.clone());
    let token = |name: &str| {
        ctl.auth
            .authenticate(name, "fixture-pass")
            .unwrap()
            .unwrap()
            .token
    };
    let (owner, operator) = (token("owner"), token("operator"));
    let write = json!({
        "name": "x", "kind": "hosted", "model": "m", "enabled": true,
        "endpoint": "http://127.0.0.1:0/v1",
        "auth": {"type": "env", "var": "HOME"}
    })
    .to_string();
    for (method, path) in [
        ("PUT", "/api/providers/oauth"),
        ("DELETE", "/api/providers/oauth"),
        ("POST", "/api/providers/oauth/test"),
        ("POST", "/api/providers/oauth/models/refresh"),
    ] {
        let (status, text) = api.handle_with_auth(method, path, &write, Some(&operator));
        assert_eq!(status, 403, "{method} {path}: {text}");
    }
    assert!(ctl.providers.list().unwrap().is_empty());

    let (status, text) = api.handle_with_auth(
        "POST",
        "/api/providers",
        &json!({
            "name": "inline", "kind": "hosted", "model": "m",
            "endpoint": "http://127.0.0.1:0/v1",
            "auth": {"type": "inline", "value": "fixture-key"}
        })
        .to_string(),
        Some(&owner),
    );
    assert_eq!(status, 201, "{text}");
    assert!(!text.contains("ciphertext"), "{text}");
    let (_, listing) = api.handle_with_auth("GET", "/api/providers", "", Some(&operator));
    assert!(!listing.contains("ciphertext"), "{listing}");

    // A client hands the record back as read, or with the type only.
    let mut record: Value = serde_json::from_str::<Value>(&listing).unwrap()[0].clone();
    let path = format!("/api/providers/{}", record["id"].as_str().unwrap());
    for auth in [record["auth"].clone(), json!({"type": "inline"})] {
        record["auth"] = auth;
        record["enabled"] = json!(false);
        let (status, text) = api.handle_with_auth("PUT", &path, &record.to_string(), Some(&owner));
        assert_eq!(status, 200, "{text}");
        assert!(!text.contains("ciphertext"), "{text}");
        assert_eq!(
            ctl.providers
                .resolve_secret(record["id"].as_str().unwrap())
                .unwrap()
                .as_deref(),
            Some("fixture-key")
        );
    }
}
