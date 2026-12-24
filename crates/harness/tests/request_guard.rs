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

/// The limit of a wait for something that must come.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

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
    stream.set_read_timeout(Some(TEST_WAIT)).unwrap();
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

const OWNER: &str = r#"{"name":"support","role":"owner","password":"fixture-password"}"#;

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

/// The status and head of one request. The body write can fail when the
/// controller answers before it reads all of a large body.
fn exchange(
    address: SocketAddr,
    line: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, String) {
    let mut stream = TcpStream::connect(address).unwrap();
    stream.set_read_timeout(Some(TEST_WAIT)).unwrap();
    let mut request = format!(
        "{line} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    request.push_str(body);
    let _ = stream.write_all(request.as_bytes());
    let mut response = Vec::new();
    let _ = stream.read_to_end(&mut response);
    let response = String::from_utf8_lossy(&response);
    let head = response.split("\r\n\r\n").next().unwrap().to_string();
    (head[9..12].parse().unwrap(), head)
}

const JSON: (&str, &str) = ("Content-Type", "application/json");
const PASSWORD: &str = "fixture-password";

fn signed_in(name: &str) -> (Arc<Controller>, String) {
    let ctl = controller(name);
    let owner = ctl.auth.setup_owner("owner", PASSWORD).unwrap().unwrap();
    ctl.auth.set_required(true).unwrap();
    (ctl, owner.token)
}

fn login(address: SocketAddr, password: &str) -> (u16, String) {
    let body = json!({"name": "owner", "password": password}).to_string();
    exchange(address, "POST /api/auth/login", &[JSON], &body)
}

#[test]
fn wrong_passwords_slow_one_address_down_and_never_lock_it() {
    let (ctl, _) = signed_in("guard-throttle");
    let unit = Duration::from_millis(500);
    let address = serve(Api::new(ctl).with_sign_in_delay_unit(unit), "127.0.0.1:0");
    for _ in 0..5 {
        assert_eq!(login(address, "wrong").0, 401);
    }
    // Only a few tries wait at a time. The others are refused at once.
    let answers: Vec<_> = std::thread::scope(|scope| {
        let tries: Vec<_> = (0..12)
            .map(|_| scope.spawn(move || login(address, "wrong")))
            .collect();
        tries.into_iter().map(|run| run.join().unwrap()).collect()
    });
    let refused: Vec<_> = answers.iter().filter(|answer| answer.0 == 429).collect();
    assert!(!refused.is_empty(), "no try was refused");
    assert!(refused[0].1.contains("Retry-After"), "{}", refused[0].1);
    assert!(answers.iter().all(|answer| answer.0 != 200));

    // The correct password gets through, after the delay.
    let start = std::time::Instant::now();
    assert_eq!(login(address, PASSWORD).0, 200);
    assert!(start.elapsed() >= unit * 4, "{:?}", start.elapsed());
}

#[test]
fn a_bearer_token_wins_over_the_cookie() {
    let (ctl, owner) = signed_in("guard-bearer");
    ctl.auth
        .set_password("viewer", Role::Viewer, PASSWORD)
        .unwrap();
    let viewer = ctl
        .auth
        .authenticate("viewer", PASSWORD)
        .unwrap()
        .unwrap()
        .token;
    let address = serve(Api::new(ctl.clone()), "127.0.0.1:0");
    let status =
        |line: &str, headers: &[(&str, &str)], body: &str| exchange(address, line, headers, body).0;

    // An old cookie does not hide a good token.
    let token = format!("Bearer {owner}");
    let stale = [
        ("Cookie", "entropy_session=stale"),
        ("Authorization", token.as_str()),
    ];
    assert_eq!(status("GET /api/auth/users", &stale, ""), 200);

    // The request from another site uses the token that excused it.
    let token = format!("Bearer {viewer}");
    let cookie = format!("entropy_session={owner}");
    let mixed = [
        ("Cookie", cookie.as_str()),
        ("Authorization", token.as_str()),
        ("Sec-Fetch-Site", "cross-site"),
        JSON,
    ];
    assert_eq!(
        status("PUT /api/auth/settings", &mixed, r#"{"required":true}"#),
        403
    );
    // An empty token excuses nothing.
    let empty = [
        ("Cookie", cookie.as_str()),
        ("Authorization", "Bearer "),
        ("Sec-Fetch-Site", "cross-site"),
        JSON,
    ];
    assert_eq!(
        status("PUT /api/auth/settings", &empty, r#"{"required":true}"#),
        403
    );
}

#[test]
fn a_declared_https_proxy_sets_the_origin_scheme_and_a_secure_cookie() {
    let (ctl, owner) = signed_in("guard-https");
    let address = serve(Api::new(ctl), "127.0.0.1:0");
    let cookie = format!("entropy_session={owner}");
    let write = |scheme: &str, proto: Option<&str>| {
        let origin = format!("{scheme}://{address}");
        let mut headers = vec![("Cookie", cookie.as_str()), ("Origin", &origin), JSON];
        headers.extend(proto.map(|proto| ("X-Forwarded-Proto", proto)));
        exchange(
            address,
            "PUT /api/auth/settings",
            &headers,
            r#"{"required":true}"#,
        )
        .0
    };
    assert_eq!(write("http", Some("https")), 403);
    assert_eq!(write("https", Some("https")), 200);
    assert_eq!(write("http", None), 200);
    // A TLS proxy that states nothing stays usable.
    assert_eq!(write("https", None), 200);

    let body = json!({"name": "owner", "password": PASSWORD}).to_string();
    for (proto, secure) in [(Some("https"), true), (Some("http"), false), (None, false)] {
        let mut headers = vec![JSON];
        headers.extend(proto.map(|proto| ("X-Forwarded-Proto", proto)));
        let (status, head) = exchange(address, "POST /api/auth/login", &headers, &body);
        assert_eq!(status, 200);
        assert!(head.contains("entropy_session="), "{head}");
        assert_eq!(head.contains("; Secure"), secure, "{proto:?}: {head}");
    }
}

#[test]
fn an_ended_session_with_a_large_body_is_asked_to_sign_in() {
    let (ctl, _) = signed_in("guard-large");
    let address = serve(Api::new(ctl), "127.0.0.1:0");
    let body = format!("\"{}\"", "a".repeat(300 * 1024));
    let ended = [("Authorization", "Bearer ended"), JSON];
    assert_eq!(
        exchange(address, "POST /api/projects", &ended, &body).0,
        401
    );
}
