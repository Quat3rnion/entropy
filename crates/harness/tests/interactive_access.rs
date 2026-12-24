//! Guarded full-text file editing and owner-bound interactive host terminals
//! (t_c3bb6e5a). Sign-in off: the launch-scoped proof cookie is the only
//! loopback proof; a bare loopback call without it is refused.

use harness::auth::Role;
use harness::controller::Controller;
use harness::server::Api;
use harness::types::scratch_root;
use serde_json::{json, Value};
use std::sync::Arc;
use uuid::Uuid;

/// The limit of a wait for something that must come.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

struct Fixture {
    root: std::path::PathBuf,
    controller: Arc<Controller>,
    project: String,
}

fn fixture() -> Fixture {
    let root = scratch_root().join(format!("interactive-{}", Uuid::new_v4()));
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("README.md"), "hello\n").unwrap();
    std::fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    let outside = root
        .parent()
        .unwrap()
        .join(format!("interactive-out-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret.txt"), "outside").unwrap();
    // A symlink that escapes the root and one that stays inside.
    std::os::unix::fs::symlink(&outside, root.join("escape")).unwrap();
    std::os::unix::fs::symlink("README.md", root.join("link")).unwrap();
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("interactive-api"), 1).unwrap());
    let project = controller.board.create_project("interactive").unwrap().id;
    controller
        .board
        .set_project_location(&project, root.to_str().unwrap(), None, None)
        .unwrap();
    Fixture {
        root,
        controller,
        project,
    }
}

fn sign_in(controller: &Controller) -> (String, String) {
    controller
        .auth
        .setup_owner("owner", "fixture-pass")
        .unwrap()
        .unwrap();
    controller
        .auth
        .set_password("admin", Role::Admin, "fixture-pass")
        .unwrap();
    controller
        .auth
        .set_password("viewer", Role::Viewer, "fixture-pass")
        .unwrap();
    let owner = controller
        .auth
        .authenticate("owner", "fixture-pass")
        .unwrap()
        .unwrap();
    let admin = controller
        .auth
        .authenticate("admin", "fixture-pass")
        .unwrap()
        .unwrap();
    let viewer = controller
        .auth
        .authenticate("viewer", "fixture-pass")
        .unwrap()
        .unwrap();
    std::mem::forget(owner);
    (admin.token.clone(), viewer.token.clone())
}

fn body(fixture: &Fixture, extra: Value) -> String {
    json!(body_value(fixture, extra)).to_string()
}

fn body_value(fixture: &Fixture, extra: Value) -> Value {
    let mut object = match extra {
        Value::Object(map) => map,
        _ => serde_json::Map::new(),
    };
    object.insert("project".into(), json!(fixture.project));
    json!(object)
}

#[test]
fn guard_allows_signed_in_admin_or_the_launch_proof_and_refuses_the_rest() {
    let fixture = fixture();
    let api = Api::new(fixture.controller.clone());
    let proof = api.interactive_proof().to_string();
    let direct = Some(harness::server::Transport {
        loopback: true,
        direct_authority: true,
    });

    // Sign-in off: the proof cookie is the loopback proof. A bare call is
    // refused even though it comes from the same host.
    let (status, _) = api.handle(
        "POST",
        "/api/terminal/open",
        &body(&fixture, json!({"cols":80,"rows":24})),
    );
    assert_eq!(status, 403, "a bare loopback call must not pass the guard");
    let (status, _) = api.handle_with_proof(
        "POST",
        "/api/terminal/open",
        &body(&fixture, json!({"cols":80,"rows":24})),
        None,
        Some("wrong"),
        direct,
    );
    assert_eq!(status, 403, "a forged proof must not pass the guard");
    let (status, text) = api.handle_with_proof(
        "POST",
        "/api/terminal/open",
        &body(&fixture, json!({"cols":80,"rows":24})),
        None,
        Some(&proof),
        direct,
    );
    assert_eq!(status, 200, "{text}");
    // A valid proof over a non-loopback or non-exact-authority transport is
    // still refused: a cookie replayed through a stripping proxy must fail.
    for transport in [
        Some(harness::server::Transport {
            loopback: false,
            direct_authority: true,
        }),
        Some(harness::server::Transport {
            loopback: true,
            direct_authority: false,
        }),
        None,
    ] {
        let (status, _) = api.handle_with_proof(
            "POST",
            "/api/terminal/open",
            &body(&fixture, json!({"cols":80,"rows":24})),
            None,
            Some(&proof),
            transport,
        );
        assert_eq!(
            status, 403,
            "a replayed proof without a direct transport must fail"
        );
    }

    // The probe answers truthfully only over a direct loopback transport;
    // any other caller gets false and never learns the project exists.
    let (status, text) = api.handle_with_proof(
        "POST",
        "/api/fs/access",
        &body(&fixture, json!({})),
        None,
        None,
        direct,
    );
    assert_eq!(status, 200, "{text}");
    let probe: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(probe["edit"], json!(true));
    let (status, text) = api.handle("POST", "/api/fs/access", &body(&fixture, json!({})));
    assert_eq!(status, 200, "{text}");
    let probe: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        probe,
        json!({"edit": false, "terminal": false}),
        "an untrusted probe must not disclose project existence"
    );

    // Sign-in on: only a signed-in admin passes. The proof stops working.
    let (admin, viewer) = sign_in(&fixture.controller);
    fixture.controller.auth.set_required(true).unwrap();
    let (status, _) = api.handle("POST", "/api/fs/access", &body(&fixture, json!({})));
    assert_eq!(status, 401, "the probe requires sign-in once it is on");
    let (status, _) = api.handle_with_auth(
        "POST",
        "/api/fs/access",
        &body(&fixture, json!({})),
        Some(&viewer),
    );
    assert_eq!(status, 403, "the probe denies a non-admin signed-in caller");
    let (status, _) = api.handle(
        "POST",
        "/api/terminal/open",
        &body(&fixture, json!({"cols":80,"rows":24})),
    );
    assert_eq!(status, 401, "an anonymous call must be refused");
    let (status, _) = api.handle_with_proof(
        "POST",
        "/api/terminal/open",
        &body(&fixture, json!({"cols":80,"rows":24})),
        None,
        Some(&proof),
        direct,
    );
    assert!(
        matches!(status, 401 | 403),
        "the proof does not replace sign-in when it is on, got {status}"
    );
    let (status, _) = api.handle_with_auth(
        "POST",
        "/api/terminal/open",
        &body(&fixture, json!({"cols":80,"rows":24})),
        Some(&viewer),
    );
    assert_eq!(status, 403, "a viewer must be refused");
    let (status, text) = api.handle_with_auth(
        "POST",
        "/api/terminal/open",
        &body(&fixture, json!({"cols":80,"rows":24})),
        Some(&admin),
    );
    assert_eq!(status, 200, "{text}");
    std::fs::remove_dir_all(&fixture.root).ok();
}

#[test]
fn editing_reads_whole_files_and_saves_only_over_a_fresh_version() {
    let fixture = fixture();
    let (admin, _viewer) = sign_in(&fixture.controller);
    fixture.controller.auth.set_required(true).unwrap();
    let api = Api::new(fixture.controller.clone());
    let call = |path: &str, payload: Value| {
        api.handle_with_auth("POST", path, &json!(payload).to_string(), Some(&admin))
    };

    let (status, text) = call(
        "/api/fs/edit",
        json!({"project": fixture.project, "path": "README.md"}),
    );
    assert_eq!(status, 200, "{text}");
    let read: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(read["text"], json!("hello\n"));
    let version = read["version"].as_str().unwrap().to_string();

    // A stale version never overwrites a newer file.
    std::fs::write(fixture.root.join("README.md"), "changed by someone else\n").unwrap();
    let (status, text) = call(
        "/api/fs/save",
        json!({"project": fixture.project, "path": "README.md", "version": version, "text": "mine\n"}),
    );
    assert_eq!(status, 409, "{text}");
    assert_eq!(
        std::fs::read_to_string(fixture.root.join("README.md")).unwrap(),
        "changed by someone else\n"
    );

    // The fresh version saves, keeps the file mode, and returns a new version.
    let (status, text) = call(
        "/api/fs/edit",
        json!({"project": fixture.project, "path": "README.md"}),
    );
    assert_eq!(status, 200, "{text}");
    let read: Value = serde_json::from_str(&text).unwrap();
    let version = read["version"].as_str().unwrap().to_string();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            fixture.root.join("README.md"),
            std::fs::Permissions::from_mode(0o640),
        )
        .unwrap();
    }
    let (status, text) = call(
        "/api/fs/save",
        json!({"project": fixture.project, "path": "README.md", "version": version, "text": "mine\n"}),
    );
    assert_eq!(status, 200, "{text}");
    assert_eq!(
        std::fs::read_to_string(fixture.root.join("README.md")).unwrap(),
        "mine\n"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(fixture.root.join("README.md"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o640, "save must preserve the file mode");
    }

    // Traversal, symlinks, directories and missing files are refused.
    for path in [
        "../README.md",
        "src/../README.md",
        "escape/secret.txt",
        "link",
        "src",
        "missing.txt",
    ] {
        let (status, _) = call(
            "/api/fs/edit",
            json!({"project": fixture.project, "path": path}),
        );
        assert!(status >= 400, "path {path} must be refused, got {status}");
    }

    // Non-UTF-8 files are refused instead of mangled.
    std::fs::write(fixture.root.join("binary.bin"), [0x68, 0x69, 0xff]).unwrap();
    let (status, _) = call(
        "/api/fs/edit",
        json!({"project": fixture.project, "path": "binary.bin"}),
    );
    assert_eq!(status, 400);
    std::fs::remove_dir_all(&fixture.root).ok();
}

#[cfg(target_os = "linux")]
#[test]
fn terminal_runs_a_host_shell_with_a_clean_environment_and_an_owner_bound_handle() {
    let fixture = fixture();
    let (admin, _viewer) = sign_in(&fixture.controller);
    fixture.controller.auth.set_required(true).unwrap();
    std::env::set_var("ENTROPY_LEAK_TOKEN", "leak-me-please");
    let api = Api::new(fixture.controller.clone());
    let proof = api.interactive_proof().to_string();
    let direct = Some(harness::server::Transport {
        loopback: true,
        direct_authority: true,
    });
    fixture.controller.auth.set_required(false).unwrap();

    let open = api.handle_with_proof(
        "POST",
        "/api/terminal/open",
        &body(&fixture, json!({"cols":80,"rows":24})),
        None,
        Some(&proof),
        direct,
    );
    assert_eq!(open.0, 200, "{}", open.1);
    let session: Value = serde_json::from_str(&open.1).unwrap();
    let session = session["session"].as_str().unwrap().to_string();

    // The handle is owner-bound: another caller cannot drive it.
    let (status, _) = api.handle_with_auth(
        "POST",
        "/api/terminal/poll",
        &body(&fixture, json!({"session": session})),
        Some(&admin),
    );
    assert_eq!(status, 403, "a foreign caller must not read the session");

    let send = |data: &str| {
        use base64::Engine;
        api.handle_with_proof(
            "POST",
            "/api/terminal/input",
            &body(&fixture, json!({"session": session, "data": base64::engine::general_purpose::STANDARD.encode(data)})),
            None,
            Some(&proof),
            direct,
        )
    };
    let resize = api.handle_with_proof(
        "POST",
        "/api/terminal/resize",
        &body(
            &fixture,
            json!({"session": session, "cols": 100, "rows": 30}),
        ),
        None,
        Some(&proof),
        direct,
    );
    assert_eq!(resize.0, 200, "{}", resize.1);
    assert_eq!(
        send("printf 'entropy-pty-ok\\n'; env | grep -c ENTROPY_LEAK_TOKEN || true; exit 3\n").0,
        200
    );

    use base64::Engine;
    let mut collected = Vec::new();
    let mut exited = false;
    let deadline = std::time::Instant::now() + TEST_WAIT;
    while !exited && std::time::Instant::now() < deadline {
        let (status, text) = api.handle_with_proof(
            "POST",
            "/api/terminal/poll",
            &body(&fixture, json!({"session": session})),
            None,
            Some(&proof),
            direct,
        );
        assert_eq!(status, 200, "{text}");
        let chunk: Value = serde_json::from_str(&text).unwrap();
        if let Some(bytes) = chunk["output"].as_str() {
            collected.extend_from_slice(
                &base64::engine::general_purpose::STANDARD
                    .decode(bytes)
                    .unwrap(),
            );
        }
        exited = chunk["exited"].as_bool().unwrap();
        if !exited {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
    assert!(exited, "the shell never exited");
    let output = String::from_utf8_lossy(&collected);
    assert!(
        output.contains("entropy-pty-ok"),
        "terminal output: {output}"
    );
    assert!(
        !output.contains("leak-me-please"),
        "the server environment leaked into the shell: {output}"
    );

    assert_eq!(
        api.handle_with_proof(
            "POST",
            "/api/terminal/close",
            &body(&fixture, json!({"session": session})),
            None,
            Some(&proof),
            direct,
        )
        .0,
        200
    );
    let (status, _) = api.handle_with_proof(
        "POST",
        "/api/terminal/poll",
        &body(&fixture, json!({"session": session})),
        None,
        Some(&proof),
        direct,
    );
    assert_eq!(status, 404, "a closed session must be gone");
    std::env::remove_var("ENTROPY_LEAK_TOKEN");
    std::fs::remove_dir_all(&fixture.root).ok();
}

#[test]
fn the_panel_receives_the_proof_cookie_and_uses_it_for_terminals() {
    let fixture = fixture();
    let api = Arc::new(Api::new(fixture.controller.clone()));
    let socket = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", socket.server_addr());
    let served = api.clone();
    std::thread::spawn(move || served.serve_bound(socket).unwrap());
    let client = reqwest::blocking::Client::builder()
        .timeout(TEST_WAIT)
        .build()
        .unwrap();

    // Without the cookie even a loopback request is refused.
    let response = client
        .post(format!("{base}/api/terminal/open"))
        .json(&body_value(&fixture, json!({"cols":80,"rows":24})))
        .send()
        .unwrap();
    assert_eq!(response.status().as_u16(), 403);

    // The access probe issues the cookie to a direct loopback caller that
    // names the listener exactly.
    let response = client
        .post(format!("{base}/api/fs/access"))
        .header("Origin", &base)
        .json(&body_value(&fixture, json!({})))
        .send()
        .unwrap();
    assert_eq!(response.status().as_u16(), 200);
    let cookie = response
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find_map(|value| value.split(';').next())
        .expect("the access probe must set the proof cookie")
        .to_string();
    assert!(cookie.starts_with("entropy_interactive="), "{cookie}");
    assert_eq!(
        response
            .headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("no-store"),
        "unredacted text must never be cached"
    );

    // A stale cookie from an earlier launch is renewed, not trusted.
    let response = client
        .post(format!("{base}/api/fs/access"))
        .header("Origin", &base)
        .header("Cookie", "entropy_interactive=stale-from-an-older-launch")
        .json(&body_value(&fixture, json!({})))
        .send()
        .unwrap();
    assert!(
        response
            .headers()
            .get_all("set-cookie")
            .iter()
            .any(|value| value.to_str().unwrap_or("").contains(&cookie)),
        "a stale proof cookie must be renewed"
    );

    // Forwarded and off-loopback Host requests never receive the proof.
    let response = client
        .post(format!("{base}/api/fs/access"))
        .header("Origin", &base)
        .header("X-Forwarded-For", "203.0.113.7")
        .json(&body_value(&fixture, json!({})))
        .send()
        .unwrap();
    assert!(
        response.headers().get("set-cookie").is_none(),
        "a forwarded request must not receive the proof"
    );
    let response = client
        .post(format!("{base}/api/fs/access"))
        .header("Origin", &base)
        .header("Host", "elsewhere.example:8443")
        .json(&body_value(&fixture, json!({})))
        .send()
        .unwrap();
    assert!(
        response.headers().get("set-cookie").is_none(),
        "a rebinding Host must not receive the proof"
    );

    // A stripped Origin never receives the proof, and the probe answers
    // false instead of disclosing the project.
    let response = client
        .post(format!("{base}/api/fs/access"))
        .json(&body_value(&fixture, json!({})))
        .send()
        .unwrap();
    assert_eq!(response.status().as_u16(), 200);
    assert!(
        response.headers().get("set-cookie").is_none(),
        "a request without Origin must not receive the proof"
    );
    let probe: Value = response.json().unwrap();
    assert_eq!(
        probe,
        json!({"edit": false, "terminal": false}),
        "a stripped-Origin probe must not disclose project existence"
    );

    // With the cookie and an exact Origin the terminal opens over HTTP.
    let response = client
        .post(format!("{base}/api/terminal/open"))
        .header("Origin", &base)
        .header("Cookie", &cookie)
        .json(&body_value(&fixture, json!({"cols":80,"rows":24})))
        .send()
        .unwrap();
    let status = response.status().as_u16();
    assert_eq!(status, 200, "{}", response.text().unwrap());

    // The same cookie is worthless without the exact Origin, without any
    // Origin, or behind forwarding headers: a replay through a stripping
    // proxy must fail.
    for headers in [
        vec![("Host", "elsewhere.example:8443")],
        vec![],
        vec![("X-Forwarded-For", "203.0.113.7")],
    ] {
        let mut request = client.post(format!("{base}/api/terminal/open"));
        for (name, value) in headers {
            request = request.header(name, value);
        }
        let response = request
            .header("Cookie", &cookie)
            .json(&body_value(&fixture, json!({"cols":80,"rows":24})))
            .send()
            .unwrap();
        assert_eq!(
            response.status().as_u16(),
            403,
            "a replayed cookie must fail without an exact Origin"
        );
    }
    std::fs::remove_dir_all(&fixture.root).ok();
}

#[test]
fn signed_in_sessions_keep_their_csrf_posture() {
    let fixture = fixture();
    let (_admin, _viewer) = sign_in(&fixture.controller);
    fixture.controller.auth.set_required(true).unwrap();
    let api = Arc::new(Api::new(fixture.controller.clone()));
    let socket = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", socket.server_addr());
    let served = api.clone();
    std::thread::spawn(move || served.serve_bound(socket).unwrap());
    let client = reqwest::blocking::Client::builder()
        .timeout(TEST_WAIT)
        .build()
        .unwrap();

    // The session cookie is HttpOnly and SameSite=Strict: a cross-site
    // request never carries it, and page script never reads it.
    let response = client
        .post(format!("{base}/api/auth/login"))
        .json(&json!({"name":"admin","password":"fixture-pass"}))
        .send()
        .unwrap();
    assert_eq!(response.status().as_u16(), 200);
    let cookie = response
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find(|value| value.starts_with("entropy_session="))
        .expect("login must set the session cookie");
    assert!(cookie.contains("HttpOnly"), "{cookie}");
    assert!(cookie.contains("SameSite=Strict"), "{cookie}");

    // A simple cross-site form POST cannot present a JSON body, and the
    // route refuses anything that is not the expected JSON.
    let response = client
        .post(format!("{base}/api/terminal/open"))
        .header("Cookie", cookie.split(';').next().unwrap())
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body("project=x&cols=80&rows=24")
        .send()
        .unwrap();
    assert_eq!(
        response.status().as_u16(),
        400,
        "a form-encoded body must be refused"
    );
    std::fs::remove_dir_all(&fixture.root).ok();
}
