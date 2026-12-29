//! Opt-in real fixture integration regression for the SSH project transport
//! (`crate::ssh_projects`): a disposable OpenSSH fixture from
//! `scripts/test-ssh-projects-fixture.sh setup --jump` stands in for real
//! hosts, so the test never touches a real host or a real user key.
//!
//! Coverage against the live fixture:
//! - ProfileStore direct profile: enroll, scan records a candidate that
//!   matches the fixture's recorded fingerprint, a wrong fingerprint is
//!   refused, confirm pins the exact fingerprint, and a harmless `pwd` runs
//!   inside the sandbox.
//! - Pinned jump: the jump profile is pinned first, then a target profile
//!   behind it is scanned through the pinned jump and confirmed, and `pwd`
//!   runs over the ProxyJump route.
//! - A bidirectional channel: `open_channel` + `take_streams` carry a probe
//!   to a remote `cat` and echo it back, then the channel finishes cleanly.
//!
//! The fixture is set up by the test and torn down by the `Fixture` guard,
//! so teardown also runs when an assertion panics. Run through the wrapper
//! `scripts/test-ssh-transport-fixture.sh` (sets the gate and the timeout).
//! Without `ENTROPY_SSH_FIXTURE=1` the test reports not_run and passes.

use harness::ssh_projects::{NewProfile, ProfileStore};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const PROJECT: &str = "proj-fixture";
/// Wall-clock budget for one harness-driven SSH run.
const RUN_TIMEOUT: Duration = Duration::from_secs(30);
/// Wall-clock budget for finishing one channel.
const FINISH_TIMEOUT: Duration = Duration::from_secs(20);

fn opted_in() -> bool {
    std::env::var("ENTROPY_SSH_FIXTURE").as_deref() == Ok("1")
}

fn fixture_script() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../scripts/test-ssh-projects-fixture.sh")
}

/// The live fixture supervisor plus its root; Drop tears the fixture down so
/// no sshd or fixture directory can outlive the test, even on panic.
struct Fixture {
    root: PathBuf,
    pid: u32,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // One killpg removes the whole supervisor tree.
        let _ = Command::new("kill")
            .args(["-9", &format!("-{}", self.pid)])
            .status();
        let deadline = Instant::now() + Duration::from_secs(10);
        while Path::new(&format!("/proc/{}", self.pid)).exists() {
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Run the fixture setup script and parse its env file.
fn setup_fixture() -> (Fixture, BTreeMap<String, String>) {
    let output = Command::new("bash")
        .arg(fixture_script())
        .arg("setup")
        .arg("--jump")
        .output()
        .expect("start the fixture setup script");
    assert!(
        output.status.success(),
        "fixture setup failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let env_file = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    assert!(
        env_file.is_file(),
        "fixture setup printed no env file: {env_file:?}"
    );
    let text = std::fs::read_to_string(&env_file).expect("read the fixture env file");
    let mut env: BTreeMap<String, String> = BTreeMap::new();
    for line in text.lines() {
        let (key, value) = line.split_once('=').expect("env file line KEY=value");
        env.insert(key.to_string(), value.to_string());
    }
    for key in [
        "FIXTURE_ROOT",
        "SSH_USER",
        "SSH_HOST",
        "TARGET_PORT",
        "JUMP_PORT",
        "CLIENT_KEY",
        "FINGERPRINTS",
    ] {
        assert!(env.contains_key(key), "fixture env file lacks {key}");
    }
    let root = PathBuf::from(&env["FIXTURE_ROOT"]);
    let pid: u32 = std::fs::read_to_string(root.join("run/ns.pid"))
        .expect("read ns.pid")
        .trim()
        .parse()
        .expect("supervisor pid");
    (Fixture { root, pid }, env)
}

/// The verified host fingerprints the fixture recorded at setup time.
fn expected_fingerprints(env: &BTreeMap<String, String>) -> (String, String) {
    let text = std::fs::read_to_string(&env["FINGERPRINTS"]).expect("read fingerprints.txt");
    let mut target = None;
    let mut jump = None;
    for line in text.lines() {
        let mut parts = line.split_ascii_whitespace();
        match (parts.next(), parts.next()) {
            (Some("target"), Some(fp)) => target = Some(fp.to_string()),
            (Some("jump"), Some(fp)) => jump = Some(fp.to_string()),
            _ => {}
        }
    }
    (
        target.expect("target fingerprint recorded"),
        jump.expect("jump fingerprint recorded"),
    )
}

/// Install the fixture client private key as a controller-managed identity.
fn install_client_key(store_dir: &Path, env: &BTreeMap<String, String>) {
    let keys = store_dir.join("ssh-keys");
    std::fs::create_dir_all(&keys).expect("create ssh-keys");
    let target = keys.join("fixture-client");
    std::fs::copy(&env["CLIENT_KEY"], &target).expect("install the fixture client key");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600))
            .expect("chmod 600 the fixture client key");
    }
}

/// Enroll one profile against the fixture endpoint; returns its id.
fn enroll(
    store: &ProfileStore,
    env: &BTreeMap<String, String>,
    alias: &str,
    jump: Option<&str>,
) -> String {
    let profile = store
        .enroll(NewProfile {
            project_id: PROJECT.into(),
            name: format!("Fixture {alias}"),
            alias: alias.into(),
            address: env["SSH_HOST"].clone(),
            user: env["SSH_USER"].clone(),
            port: env["TARGET_PORT"].parse().expect("TARGET_PORT"),
            key_refs: vec!["fixture-client".into()],
            agent_keys: vec![],
            jump: jump.map(str::to_string),
        })
        .expect("enroll the profile");
    profile.id
}

/// Enroll a jump-only profile: it always points at the jump port.
fn enroll_jump(store: &ProfileStore, env: &BTreeMap<String, String>, alias: &str) -> String {
    let profile = store
        .enroll(NewProfile {
            project_id: PROJECT.into(),
            name: format!("Fixture {alias}"),
            alias: alias.into(),
            address: env["SSH_HOST"].clone(),
            user: env["SSH_USER"].clone(),
            port: env["JUMP_PORT"].parse().expect("JUMP_PORT"),
            key_refs: vec!["fixture-client".into()],
            agent_keys: vec![],
            jump: None,
        })
        .expect("enroll the jump profile");
    profile.id
}

/// Scan a profile and assert its candidate equals the recorded fingerprint.
fn scan_matches(store: &ProfileStore, id: &str, expected: &str) {
    let profile = store.scan(PROJECT, id).expect("scan records a candidate");
    let candidate = profile
        .candidate
        .as_ref()
        .expect("a candidate was recorded");
    assert_eq!(
        candidate.fingerprint, expected,
        "the scanned candidate must match the fixture fingerprint"
    );
}

/// Confirm over the transport and assert the harmless sandbox `pwd` works.
fn confirm_and_run_pwd(store: &ProfileStore, id: &str, fingerprint: &str) {
    assert!(
        store
            .confirm(PROJECT, id, "SHA256:WRONGFINGERPRINT")
            .is_err(),
        "a fingerprint that is not the scanned candidate must be refused"
    );
    let profile = store
        .confirm(PROJECT, id, fingerprint)
        .expect("confirm the exact scanned fingerprint");
    assert!(profile.pin.is_some(), "the confirmed pin is stored");
    assert!(profile.candidate.is_none(), "confirm clears the candidate");
    let output = store
        .run(PROJECT, id, &["pwd".to_string()], RUN_TIMEOUT)
        .expect("run the harmless pwd");
    assert!(
        output.success(),
        "pwd failed: code={:?} stderr={}",
        output.code,
        output.stderr
    );
    assert_eq!(
        output.stdout.trim(),
        "/fixture/home",
        "the session must see the sandbox home, got: {}",
        output.stdout
    );
}

#[test]
fn real_fixture_transport_direct_and_pinned_jump() {
    if !opted_in() {
        eprintln!(
            "not_run: set ENTROPY_SSH_FIXTURE=1 (wrapper: scripts/test-ssh-transport-fixture.sh)"
        );
        return;
    }
    // The guard tears the fixture down even when an assertion panics; the
    // store lives inside the fixture root so it goes with it.
    let (fixture, env) = setup_fixture();
    let (target_fp, jump_fp) = expected_fingerprints(&env);

    let store_dir = fixture.root.join("run/controller-state");
    std::fs::create_dir_all(&store_dir).expect("create the store dir");
    install_client_key(&store_dir, &env);
    let store = ProfileStore::open(&store_dir).expect("open the profile store");

    // 1. Direct profile: scan against the fixture fingerprint, confirm, run.
    let direct = enroll(&store, &env, "direct-target", None);
    scan_matches(&store, &direct, &target_fp);
    confirm_and_run_pwd(&store, &direct, &target_fp);

    // 2. Pinned jump: pin the jump first, then scan the target through it.
    let jump = enroll_jump(&store, &env, "fixture-jump");
    scan_matches(&store, &jump, &jump_fp);
    store
        .confirm(PROJECT, &jump, &jump_fp)
        .expect("confirm the jump pin");
    let via_jump = enroll(&store, &env, "via-jump", Some(&jump));
    scan_matches(&store, &via_jump, &target_fp);
    confirm_and_run_pwd(&store, &via_jump, &target_fp);

    // 3. Bidirectional channel over take_streams: a probe echoed by cat.
    let mut channel = store
        .open_channel(PROJECT, &direct, &["cat".to_string()])
        .expect("open the bidirectional channel");
    let (mut reader, mut writer) = channel.take_streams().expect("take the channel streams");
    writer
        .write_all(b"entropy-channel-probe\n")
        .expect("write the channel probe");
    writer.flush().expect("flush the channel probe");
    // Dropping the writer closes stdin, so the remote cat sees EOF and exits.
    drop(writer);
    let mut echoed = Vec::new();
    reader
        .read_to_end(&mut echoed)
        .expect("read the channel stdout");
    assert_eq!(
        echoed, b"entropy-channel-probe\n",
        "cat must echo the probe back exactly"
    );
    let completion = channel.finish(FINISH_TIMEOUT).expect("finish the channel");
    assert!(
        completion.success(),
        "the channel must exit cleanly: {completion:?}"
    );

    // Run the release artifact, not a mock protocol peer, when supplied.
    if let Some(bin) = std::env::var_os("ENTROPY_TEST_HELPER_BIN_DIR") {
        use harness::ssh_projects::provision::{connect, provision};
        let install = provision(&store, PROJECT, &via_jump, Path::new(&bin), RUN_TIMEOUT)
            .expect("install the verified helper through the pinned jump");
        let mut connection = connect(&store, PROJECT, &via_jump, &install).unwrap();
        let client = &mut connection.client;
        let folder = "/fixture/home/testrepo-clone";
        let root = client.select_root(folder).unwrap();
        assert!(root.checkout);
        let name = "transport-check.txt";
        let local = fixture.root.join("home/testrepo-clone").join(name);
        std::fs::write(&local, "before\n").unwrap();
        let source = client.read_file(&root.root, name).unwrap();
        assert_eq!(source.text, "before\n");
        client
            .save_file(&root.root, name, &source.version, "after\n")
            .unwrap();
        assert_eq!(std::fs::read_to_string(&local).unwrap(), "after\n");
        assert_eq!(
            client
                .save_file(&root.root, name, &source.version, "stale\n")
                .unwrap_err()
                .code,
            "conflict"
        );
        let terminal = client.open_terminal(&root.root, 80, 24).unwrap();
        client.input_terminal(&terminal, b"pwd; exit\n").unwrap();
        let deadline = Instant::now() + RUN_TIMEOUT;
        let mut bytes = Vec::new();
        loop {
            let poll = client.poll_terminal(&terminal).unwrap();
            bytes.extend(poll.output);
            if poll.exited {
                break;
            }
            assert!(Instant::now() < deadline, "SSH terminal did not exit");
            std::thread::sleep(Duration::from_millis(30));
        }
        assert!(String::from_utf8_lossy(&bytes).contains(folder));
        client.close_terminal(&terminal).unwrap();
    }
}

/// Exercise the public controller boundary separately from the transport.
/// Run with the helper tree installed next to the test executable.
#[test]
fn signed_in_remote_workspace() {
    if !opted_in() || std::env::var_os("ENTROPY_TEST_SSH_WORKSPACE").is_none() {
        eprintln!("not_run: requires the disposable SSH workspace fixture");
        return;
    }
    use base64::{engine::general_purpose::STANDARD, Engine};
    use harness::{controller::Controller, server::Api};
    use serde_json::{json, Value};
    use std::sync::Arc;
    let (fixture, env) = setup_fixture();
    let (target_fp, jump_fp) = expected_fingerprints(&env);
    let state = fixture.root.join("run/workspace-state");
    let controller = Arc::new(Controller::open_fixture(&state, 1).unwrap());
    install_client_key(&state, &env);
    let project = controller.board.create_project("remote").unwrap().id;
    let token = controller
        .auth
        .setup_owner("owner", "fixture-pass")
        .unwrap()
        .unwrap()
        .token;
    let api = Api::new(controller);
    let post = |route: &str, body: Value, expected: u16| {
        let (status, result) = api.handle_with_auth("POST", route, &body.to_string(), Some(&token));
        assert_eq!(status, expected, "{route}: {result}");
        serde_json::from_str::<Value>(&result).unwrap()
    };
    let pin = |name: &str, port: &str, fingerprint: &str, jump: Value| {
        let profile = post(
            "/api/ssh/profiles",
            json!({
                "project_id": project, "alias":name, "name":name, "user":env["SSH_USER"],
                "address":env["SSH_HOST"], "port":env[port].parse::<u16>().unwrap(),
                "key_refs":["fixture-client"], "jump":jump
            }),
            201,
        );
        let id = profile["id"].as_str().unwrap();
        let base = format!("/api/ssh/profiles/{id}");
        let scan = post(&format!("{base}/scan"), json!({"project":project}), 200);
        assert_eq!(scan["candidate"]["fingerprint"], fingerprint);
        post(
            &format!("{base}/confirm"),
            json!({"project":project,"fingerprint":fingerprint}),
            200,
        );
        id.to_owned()
    };
    let jump = pin("relay", "JUMP_PORT", &jump_fp, Value::Null);
    let profile = pin("checkout", "TARGET_PORT", &target_fp, json!(jump));
    let folder = "/fixture/home/testrepo-clone";
    let target = json!({"project":project,"profile_id":profile,"approved":true});
    assert_eq!(
        api.handle("POST", "/api/ssh/provision", &target.to_string())
            .0,
        401
    );
    post("/api/ssh/provision", target, 200);
    let browse = post(
        "/api/ssh/browse",
        json!({"project":project,"profile_id":profile,"directory":folder}),
        200,
    );
    assert_eq!(browse["checkout"], true);
    let updated = post(
        "/api/ssh/location",
        json!({"project":project,"profile_id":profile,
        "approved":true,"directory":folder,"expected_ssh_location":null,"expected_directory":null}),
        200,
    );
    assert!(updated["directory"].is_null());
    assert_eq!(updated["ssh_location"]["directory"], folder);
    let (status, overview) = api.handle_with_auth(
        "GET",
        &format!("/api/git/overview?project={project}"),
        "",
        Some(&token),
    );
    assert_eq!(status, 200, "remote Git overview: {overview}");
    let overview: Value = serde_json::from_str(&overview).unwrap();
    assert_eq!(overview["status"]["branch"], "main");
    let file = fixture.root.join("home/testrepo-clone/api.txt");
    std::fs::write(&file, "before\n").unwrap();
    let original = post(
        "/api/fs/edit",
        json!({"project":project,"path":"api.txt"}),
        200,
    );
    assert_eq!(original["text"], "before\n");
    let save =
        json!({"project":project,"path":"api.txt","version":original["version"],"text":"after\n"});
    post("/api/fs/save", save.clone(), 200);
    post("/api/fs/save", save, 409);
    assert_eq!(std::fs::read_to_string(file).unwrap(), "after\n");
    // Exited shells must not exhaust the eight-live-terminal limit.
    for _ in 0..10 {
        let session = post(
            "/api/terminal/open",
            json!({"project":project,"cols":80,"rows":24}),
            200,
        );
        let handle = json!({"project":project,"session":session["session"]});
        let mut input = handle.clone();
        input["data"] = json!(STANDARD.encode("pwd; exit\n"));
        post("/api/terminal/input", input, 200);
        let deadline = Instant::now() + RUN_TIMEOUT;
        let mut bytes = Vec::new();
        loop {
            let poll = post("/api/terminal/poll", handle.clone(), 200);
            bytes.extend(STANDARD.decode(poll["output"].as_str().unwrap()).unwrap());
            if poll["exited"] == true {
                break;
            }
            assert!(Instant::now() < deadline, "terminal never exited");
            std::thread::sleep(Duration::from_millis(30));
        }
        assert!(String::from_utf8_lossy(&bytes).contains(folder));
    }
    let created = post(
        "/api/ssh/checkout",
        json!({
            "project":project,"profile_id":profile,"approved":true,
            "directory":"/fixture/home","action":"init","name":"second"
        }),
        200,
    );
    assert_eq!(created["directory"], "/fixture/home/second");
    assert!(fixture.root.join("home/second/.git").is_dir());
    let mut relocate = json!({"project":project,"profile_id":profile,
        "approved":true,"directory":created["directory"],"expected_ssh_location":null,"expected_directory":null});
    post("/api/ssh/location", relocate.clone(), 409);
    relocate["expected_ssh_location"] = updated["ssh_location"].clone();
    let moved = post("/api/ssh/location", relocate, 200);
    assert_eq!(moved["ssh_location"]["directory"], created["directory"]);
    let detached = post(
        "/api/ssh/location",
        json!({
            "project":project,"approved":true,"expected_directory":null,
            "expected_ssh_location":moved["ssh_location"]
        }),
        200,
    );
    assert!(detached["ssh_location"].is_null() && detached["directory"].is_null());
}
