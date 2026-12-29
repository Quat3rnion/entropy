//! Authenticated SSH profile commands against an isolated loopback mock
//! controller. No real hosts and no controller state: every test drives the
//! real `entropy-cli` binary at a tiny_http server and asserts the exact
//! wire contract, credentials handling and output. One focused test drives a
//! real fixture controller behind the same loopback surface.

use harness::controller::Controller;
use harness::server::Api;
use serde_json::{json, Value};
use std::process::Command;
use std::sync::mpsc;
use std::sync::Arc;
use tiny_http::{Header, Response, Server};

const TOKEN: &str = "test-token-abc";

struct Captured {
    method: String,
    url: String,
    authorization: Option<String>,
    cookie: Option<String>,
    body: String,
}

struct Mock {
    url: String,
    rx: mpsc::Receiver<Captured>,
}

impl Mock {
    /// Serve `responses` in order, one request each, capturing every request.
    fn scripted(responses: Vec<(u16, Value)>) -> Self {
        let server = Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.server_addr());
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for (status, body) in responses {
                let Some(mut request) = server.incoming_requests().next() else {
                    break;
                };
                let mut text = String::new();
                request.as_reader().read_to_string(&mut text).unwrap();
                let header = |name: &str| {
                    request
                        .headers()
                        .iter()
                        .find(|header| {
                            header.field.as_str().to_ascii_lowercase() == name.to_ascii_lowercase()
                        })
                        .map(|header| header.value.as_str().to_string())
                };
                let _ = tx.send(Captured {
                    method: request.method().as_str().to_string(),
                    url: request.url().to_string(),
                    authorization: header("Authorization"),
                    cookie: header("Cookie"),
                    body: text,
                });
                let content_type = Header::from_bytes("Content-Type", "application/json").unwrap();
                let reply = Response::from_string(serde_json::to_string(&body).unwrap())
                    .with_header(content_type)
                    .with_status_code(status);
                request.respond(reply).unwrap();
            }
        });
        Self { url, rx }
    }

    fn ok(body: Value) -> Self {
        Self::scripted(vec![(200, body)])
    }

    fn captured(&self) -> Captured {
        self.rx.recv().expect("CLI made the expected request")
    }
}

fn run(mock: &Mock, token: Option<&str>, args: &[&str]) -> (bool, String, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_entropy-cli"));
    command
        .args(args)
        .env("ENTROPY_URL", &mock.url)
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("no_proxy", "127.0.0.1,localhost");
    match token {
        Some(token) => {
            command.env("ENTROPY_TOKEN", token);
        }
        None => {
            command.env_remove("ENTROPY_TOKEN");
        }
    }
    let output = command.output().unwrap();
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn profile_json() -> Value {
    json!([{"id":"sshprof-1","project_id":"proj-1","name":"web host","alias":"web-1",
        "address":"10.0.0.5","user":"deploy","port":22,"key_refs":["key-a"],"agent_keys":[],
        "jump":null,"pin":null,"candidate":null}])
}

fn agent_keys_json() -> Value {
    json!([{"key_ref":"SHA256:aaaa","public_key":"ssh-ed25519 AAAA agent"}])
}

#[test]
fn list_profiles_sends_bearer_auth_and_project_query() {
    let mock = Mock::ok(profile_json());
    let (ok, stdout, stderr) = run(&mock, Some(TOKEN), &["ssh-profiles", "--project", "proj-1"]);
    assert!(ok, "stderr: {stderr}");
    let captured = mock.captured();
    assert_eq!(captured.method, "GET");
    assert_eq!(captured.url, "/api/ssh/profiles?project=proj-1");
    let expected = format!("Bearer {TOKEN}");
    assert_eq!(captured.authorization.as_deref(), Some(expected.as_str()));
    assert_eq!(captured.cookie, None);
    assert_eq!(
        serde_json::from_str::<Value>(&stdout).unwrap(),
        profile_json()
    );
}

#[test]
fn list_profiles_requires_the_project_filter() {
    // The controller requires the project query; the CLI must refuse locally
    // and never open a connection.
    let mock = Mock::ok(profile_json());
    let (ok, _stdout, _stderr) = run(&mock, Some(TOKEN), &["ssh-profiles"]);
    assert!(!ok, "ssh-profiles without --project must fail");
    assert!(mock.rx.try_recv().is_err(), "no request may be sent");
}

#[test]
fn sign_in_is_required_before_any_connection() {
    let mock = Mock::ok(profile_json());
    let (ok, _stdout, stderr) = run(&mock, None, &["ssh-profiles", "--project", "proj-1"]);
    assert!(!ok, "missing credentials must fail");
    assert!(stderr.contains("sign-in"), "stderr: {stderr}");
    assert!(mock.rx.try_recv().is_err(), "no connection may be opened");
}

#[test]
fn profile_new_posts_exactly_the_new_profile_fields() {
    let mock = Mock::scripted(vec![(201, json!({"id":"sshprof-1"}))]);
    let (ok, _stdout, stderr) = run(
        &mock,
        Some(TOKEN),
        &[
            "ssh-profile-new",
            "--project",
            "proj-1",
            "--name",
            "web host",
            "--alias",
            "web-1",
            "--address",
            "10.0.0.5",
            "--user",
            "deploy",
            "--port",
            "22",
            "--key-ref",
            "key-a,key-b",
        ],
    );
    assert!(ok, "stderr: {stderr}");
    let captured = mock.captured();
    assert_eq!(captured.method, "POST");
    assert_eq!(captured.url, "/api/ssh/profiles");
    assert_eq!(
        serde_json::from_str::<Value>(&captured.body).unwrap(),
        json!({"project_id":"proj-1","name":"web host","alias":"web-1",
            "address":"10.0.0.5","user":"deploy","port":22,
            "key_refs":["key-a","key-b"],"agent_keys":[]})
    );
}

#[test]
fn agent_identities_are_selected_by_fingerprint_not_key_material() {
    // The CLI resolves fingerprints against GET /api/ssh/agent-keys and then
    // posts the resolved public material; no key text is ever an argument.
    let mock = Mock::scripted(vec![
        (200, agent_keys_json()),
        (
            201,
            json!({"id":"sshprof-2","agent_keys":[{"key_ref":"SHA256:aaaa","public_key":"ssh-ed25519 AAAA agent"}]}),
        ),
    ]);
    let (ok, _stdout, stderr) = run(
        &mock,
        Some(TOKEN),
        &[
            "ssh-profile-new",
            "--project",
            "proj-1",
            "--name",
            "agent host",
            "--alias",
            "agent-1",
            "--address",
            "10.0.0.6",
            "--user",
            "deploy",
            "--port",
            "22",
            "--agent-key",
            "SHA256:aaaa",
        ],
    );
    assert!(ok, "stderr: {stderr}");
    let listing = mock.captured();
    assert_eq!(listing.method, "GET");
    assert_eq!(listing.url, "/api/ssh/agent-keys");
    let post = mock.captured();
    assert_eq!(post.method, "POST");
    assert_eq!(post.url, "/api/ssh/profiles");
    assert_eq!(
        serde_json::from_str::<Value>(&post.body).unwrap(),
        json!({"project_id":"proj-1","name":"agent host","alias":"agent-1",
            "address":"10.0.0.6","user":"deploy","port":22,"key_refs":[],
            "agent_keys":[{"key_ref":"SHA256:aaaa","public_key":"ssh-ed25519 AAAA agent"}]})
    );
}

#[test]
fn unknown_agent_fingerprint_is_refused_without_posting() {
    let mock = Mock::ok(agent_keys_json());
    let (ok, _stdout, stderr) = run(
        &mock,
        Some(TOKEN),
        &[
            "ssh-profile-new",
            "--project",
            "proj-1",
            "--name",
            "agent host",
            "--alias",
            "agent-1",
            "--address",
            "10.0.0.6",
            "--user",
            "deploy",
            "--port",
            "22",
            "--agent-key",
            "SHA256:missing",
        ],
    );
    assert!(!ok, "stderr: {stderr}");
    assert!(stderr.contains("SHA256:missing"), "stderr: {stderr}");
    let listing = mock.captured();
    assert_eq!(listing.url, "/api/ssh/agent-keys");
    assert!(mock.rx.try_recv().is_err(), "no profile post may be sent");
}

#[test]
fn profile_needs_at_least_one_identity_selection() {
    let mock = Mock::ok(json!({}));
    let (ok, _stdout, _stderr) = run(
        &mock,
        Some(TOKEN),
        &[
            "ssh-profile-new",
            "--project",
            "proj-1",
            "--name",
            "web host",
            "--alias",
            "web-1",
            "--address",
            "10.0.0.5",
            "--user",
            "deploy",
            "--port",
            "22",
        ],
    );
    assert!(!ok, "a profile without identities must fail");
    assert!(mock.rx.try_recv().is_err(), "no request may be sent");
}

#[test]
fn confirm_requires_an_explicit_sha256_fingerprint() {
    let mock = Mock::ok(json!({}));
    let (ok, _stdout, _stderr) = run(
        &mock,
        Some(TOKEN),
        &[
            "ssh-confirm",
            "--project",
            "proj-1",
            "--profile",
            "sshprof-1",
        ],
    );
    assert!(!ok, "confirm without --fingerprint must fail");
    let (ok, _stdout, stderr) = run(
        &mock,
        Some(TOKEN),
        &[
            "ssh-confirm",
            "--project",
            "proj-1",
            "--profile",
            "sshprof-1",
            "--fingerprint",
            "not-a-fingerprint",
        ],
    );
    assert!(!ok, "stderr: {stderr}");
    assert!(stderr.contains("SHA256"), "stderr: {stderr}");
    assert!(mock.rx.try_recv().is_err(), "no request may be sent");
}

#[test]
fn confirm_posts_project_and_fingerprint_binding() {
    let mock = Mock::ok(
        json!({"id":"sshprof-1","pin":{"key":"ssh-ed25519 AAA","fingerprint":"SHA256:x"}}),
    );
    let (ok, _stdout, stderr) = run(
        &mock,
        Some(TOKEN),
        &[
            "ssh-confirm",
            "--project",
            "proj-1",
            "--profile",
            "sshprof-1",
            "--fingerprint",
            "SHA256:abc",
        ],
    );
    assert!(ok, "stderr: {stderr}");
    let captured = mock.captured();
    assert_eq!(captured.method, "POST");
    assert_eq!(captured.url, "/api/ssh/profiles/sshprof-1/confirm");
    assert_eq!(
        serde_json::from_str::<Value>(&captured.body).unwrap(),
        json!({"project":"proj-1","fingerprint":"SHA256:abc"})
    );
}

#[test]
fn scan_and_key_commands_hit_their_endpoints() {
    let mock = Mock::ok(json!({"id":"sshprof-1","candidate":null}));
    let (ok, _stdout, stderr) = run(
        &mock,
        Some(TOKEN),
        &["ssh-scan", "--project", "proj-1", "--profile", "sshprof-1"],
    );
    assert!(ok, "stderr: {stderr}");
    let captured = mock.captured();
    assert_eq!(captured.method, "POST");
    assert_eq!(captured.url, "/api/ssh/profiles/sshprof-1/scan");
    assert_eq!(
        serde_json::from_str::<Value>(&captured.body).unwrap(),
        json!({"project":"proj-1"})
    );
}

#[test]
fn keygen_posts_with_an_empty_body() {
    let mock = Mock::scripted(vec![(
        201,
        json!({"key_ref":"key-a","public_key":"ssh-ed25519 AAA","fingerprint":"SHA256:x"}),
    )]);
    let (ok, stdout, stderr) = run(&mock, Some(TOKEN), &["ssh-keygen"]);
    assert!(ok, "stderr: {stderr}");
    let captured = mock.captured();
    assert_eq!(captured.method, "POST");
    assert_eq!(captured.url, "/api/ssh/keys/generate");
    assert!(captured.body.is_empty(), "the generate route takes no body");
    assert_eq!(
        serde_json::from_str::<Value>(&stdout).unwrap()["key_ref"],
        json!("key-a")
    );
}

#[test]
fn key_and_agent_key_listing_are_separate_reads() {
    let mock = Mock::ok(json!(["key-a"]));
    let (ok, _stdout, stderr) = run(&mock, Some(TOKEN), &["ssh-keys"]);
    assert!(ok, "stderr: {stderr}");
    let captured = mock.captured();
    assert_eq!(captured.method, "GET");
    assert_eq!(captured.url, "/api/ssh/keys");

    let mock = Mock::ok(agent_keys_json());
    let (ok, _stdout, stderr) = run(&mock, Some(TOKEN), &["ssh-agent-keys"]);
    assert!(ok, "stderr: {stderr}");
    let captured = mock.captured();
    assert_eq!(captured.method, "GET");
    assert_eq!(captured.url, "/api/ssh/agent-keys");
}

#[test]
fn failures_exit_nonzero_and_redact_reflected_credentials() {
    let reflected = json!({"error": format!("forbidden token {TOKEN}")});
    let mock = Mock::scripted(vec![(403, reflected)]);
    let (ok, stdout, stderr) = run(&mock, Some(TOKEN), &["ssh-keys"]);
    assert!(!ok, "a 403 must fail");
    assert!(
        stdout.trim().is_empty(),
        "stdout must stay empty on failure"
    );
    assert!(stderr.contains("403"), "stderr: {stderr}");
    assert!(!stderr.contains(TOKEN), "reflected token leaked: {stderr}");
    assert!(stderr.contains("[redacted]"), "stderr: {stderr}");
}

#[test]
fn provision_requires_explicit_approval() {
    let mock = Mock::ok(json!({"installed":true}));
    let (ok, _stdout, _stderr) = run(
        &mock,
        Some(TOKEN),
        &[
            "ssh-provision",
            "--project",
            "proj-1",
            "--profile",
            "sshprof-1",
        ],
    );
    assert!(!ok, "provision without --approved must fail");
    assert!(mock.rx.try_recv().is_err(), "no silent approval request");
}

#[test]
fn provision_posts_the_approved_binding() {
    let mock = Mock::ok(json!({"profile_id":"sshprof-1","installed":true}));
    let (ok, _stdout, stderr) = run(
        &mock,
        Some(TOKEN),
        &[
            "ssh-provision",
            "--project",
            "proj-1",
            "--profile",
            "sshprof-1",
            "--approved",
        ],
    );
    assert!(ok, "stderr: {stderr}");
    let captured = mock.captured();
    assert_eq!(captured.method, "POST");
    assert_eq!(captured.url, "/api/ssh/provision");
    assert_eq!(
        serde_json::from_str::<Value>(&captured.body).unwrap(),
        json!({"project":"proj-1","profile_id":"sshprof-1","approved":true})
    );
}

#[test]
fn browse_defaults_to_home_and_passes_an_explicit_directory() {
    let mock = Mock::ok(json!({"entries":[]}));
    let (ok, _stdout, stderr) = run(
        &mock,
        Some(TOKEN),
        &[
            "ssh-browse",
            "--project",
            "proj-1",
            "--profile",
            "sshprof-1",
        ],
    );
    assert!(ok, "stderr: {stderr}");
    let captured = mock.captured();
    assert_eq!(captured.method, "POST");
    assert_eq!(captured.url, "/api/ssh/browse");
    assert_eq!(
        serde_json::from_str::<Value>(&captured.body).unwrap(),
        json!({"project":"proj-1","profile_id":"sshprof-1","directory":""})
    );

    let mock = Mock::ok(json!({"entries":[]}));
    let (ok, _stdout, stderr) = run(
        &mock,
        Some(TOKEN),
        &[
            "ssh-browse",
            "--project",
            "proj-1",
            "--profile",
            "sshprof-1",
            "--directory",
            "/srv/app",
        ],
    );
    assert!(ok, "stderr: {stderr}");
    let captured = mock.captured();
    assert_eq!(
        serde_json::from_str::<Value>(&captured.body).unwrap(),
        json!({"project":"proj-1","profile_id":"sshprof-1","directory":"/srv/app"})
    );
}

#[test]
fn location_posts_the_guarded_relocation_body() {
    let mock = Mock::ok(json!({"id":"proj-1"}));
    let (ok, _stdout, stderr) = run(
        &mock,
        Some(TOKEN),
        &[
            "ssh-location",
            "--project",
            "proj-1",
            "--profile",
            "sshprof-1",
            "--directory",
            "/srv/new",
            "--expected-directory",
            "/srv/old",
            "--expected-ssh-location",
            r#"{"profile_id":"sshprof-1","directory":"/srv/old"}"#,
            "--approved",
        ],
    );
    assert!(ok, "stderr: {stderr}");
    let captured = mock.captured();
    assert_eq!(captured.method, "POST");
    assert_eq!(captured.url, "/api/ssh/location");
    assert_eq!(
        serde_json::from_str::<Value>(&captured.body).unwrap(),
        json!({"project":"proj-1","profile_id":"sshprof-1","directory":"/srv/new",
            "approved":true,"expected_directory":"/srv/old",
            "expected_ssh_location":{"profile_id":"sshprof-1","directory":"/srv/old"}})
    );
}

#[test]
fn location_requires_approval_and_valid_expected_json() {
    let mock = Mock::ok(json!({}));
    let (ok, _stdout, _stderr) = run(
        &mock,
        Some(TOKEN),
        &[
            "ssh-location",
            "--project",
            "proj-1",
            "--profile",
            "sshprof-1",
            "--directory",
            "/srv/new",
        ],
    );
    assert!(!ok, "location without --approved must fail");
    assert!(mock.rx.try_recv().is_err(), "no silent approval request");

    let (ok, _stdout, stderr) = run(
        &mock,
        Some(TOKEN),
        &[
            "ssh-location",
            "--project",
            "proj-1",
            "--profile",
            "sshprof-1",
            "--directory",
            "/srv/new",
            "--expected-ssh-location",
            "not json",
            "--approved",
        ],
    );
    assert!(!ok, "invalid expected JSON must fail");
    assert!(stderr.contains("expected-ssh-location"), "stderr: {stderr}");
    assert!(mock.rx.try_recv().is_err(), "no request may be sent");
}

#[test]
fn location_allows_a_null_expected_ssh_location() {
    let mock = Mock::ok(json!({"id":"proj-1"}));
    let (ok, _stdout, stderr) = run(
        &mock,
        Some(TOKEN),
        &[
            "ssh-location",
            "--project",
            "proj-1",
            "--profile",
            "sshprof-1",
            "--directory",
            "/srv/new",
            "--expected-ssh-location",
            "null",
            "--approved",
        ],
    );
    assert!(ok, "stderr: {stderr}");
    let captured = mock.captured();
    assert_eq!(
        serde_json::from_str::<Value>(&captured.body).unwrap(),
        json!({"project":"proj-1","profile_id":"sshprof-1","directory":"/srv/new",
            "approved":true,"expected_directory":null,"expected_ssh_location":null})
    );
}

/// One focused round trip against a real fixture controller served on the
/// loopback interface: key generation, key listing, profile enrollment with
/// the generated reference, and the project-scoped listing.
#[test]
fn real_controller_round_trip() {
    if !std::path::Path::new("/usr/bin/ssh-keygen").exists() {
        return;
    }
    let dir = Controller::scratch("ssh-cli-real");
    let controller = Arc::new(Controller::open_fixture(&dir, 1).unwrap());
    let project = controller.board.create_project("ssh-cli").unwrap().id;
    let api = Arc::new(Api::new(controller.clone()));
    let (code, body) = api.handle(
        "POST",
        "/api/auth/setup",
        r#"{"name":"ssh-cli-op","password":"ssh-cli-fixture"}"#,
    );
    assert_eq!(code, 200, "auth setup failed: {body}");
    let token = serde_json::from_str::<Value>(&body).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let server = Server::http("127.0.0.1:0").unwrap();
    let url = format!("http://{}", server.server_addr());
    std::thread::spawn(move || api.serve_bound(server).unwrap());

    let run = |args: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_entropy-cli"));
        command
            .args(args)
            .env("ENTROPY_URL", &url)
            .env("ENTROPY_TOKEN", &token)
            .env("NO_PROXY", "127.0.0.1,localhost")
            .env("no_proxy", "127.0.0.1,localhost");
        command.output().unwrap()
    };
    let ssh_keys = run(&["ssh-keys"]);
    assert!(
        ssh_keys.status.success(),
        "ssh-keys failed: {}",
        String::from_utf8_lossy(&ssh_keys.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&ssh_keys.stdout).unwrap(),
        json!([]),
        "a fresh controller lists no keys"
    );

    let generated = run(&["ssh-keygen"]);
    assert!(
        generated.status.success(),
        "ssh-keygen failed: {}",
        String::from_utf8_lossy(&generated.stderr)
    );
    let key_ref = serde_json::from_slice::<Value>(&generated.stdout).unwrap()["key_ref"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(key_ref.starts_with("key-"), "{key_ref}");

    let listed = run(&["ssh-keys"]);
    assert!(listed.status.success());
    assert!(
        serde_json::from_slice::<Value>(&listed.stdout)
            .unwrap()
            .as_array()
            .unwrap()
            .contains(&json!(key_ref)),
        "the generated key must be listed"
    );

    let enrolled = run(&[
        "ssh-profile-new",
        "--project",
        &project,
        "--name",
        "real host",
        "--alias",
        "real-1",
        "--address",
        "10.0.0.9",
        "--user",
        "deploy",
        "--port",
        "22",
        "--key-ref",
        &key_ref,
    ]);
    assert!(
        enrolled.status.success(),
        "enrollment failed: {}",
        String::from_utf8_lossy(&enrolled.stderr)
    );

    let profiles = run(&["ssh-profiles", "--project", &project]);
    assert!(profiles.status.success());
    let profiles = serde_json::from_slice::<Value>(&profiles.stdout).unwrap();
    assert_eq!(profiles.as_array().unwrap().len(), 1);

    let wrong_project = run(&["ssh-profiles", "--project", "proj-missing"]);
    assert!(!wrong_project.status.success(), "unknown project must fail");
    assert!(
        !String::from_utf8_lossy(&wrong_project.stderr).contains(&token),
        "token leaked: {}",
        String::from_utf8_lossy(&wrong_project.stderr)
    );
}
