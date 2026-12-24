use harness::{controller::Controller, server::Api};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::sync::Arc;
use std::{
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

/// The limit of a wait for something that must come.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

thread_local! { static OPERATOR: RefCell<Option<String>> = const { RefCell::new(None) }; }

fn call(api: &Api, method: &str, path: &str, body: Value, token: Option<&str>) -> (u16, Value) {
    let (status, body) = api.handle_with_auth(method, path, &body.to_string(), token);
    (status, serde_json::from_str(&body).unwrap())
}

struct Target {
    name: String,
    dir: PathBuf,
    port: u16,
    image: String,
}

impl Drop for Target {
    fn drop(&mut self) {
        let _ = Command::new("docker")
            .args(["rm", "-f", &self.name])
            .output();
        let _ = Command::new("docker").args(["rmi", &self.image]).output();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn checked(command: &mut Command) -> String {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{command:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn await_true(mut predicate: impl FnMut() -> bool) {
    let deadline = Instant::now() + TEST_WAIT;
    while !predicate() {
        assert!(Instant::now() < deadline, "fixture did not become ready");
        std::thread::sleep(Duration::from_millis(100));
    }
}

impl Target {
    fn start() -> Option<Self> {
        if !Command::new("docker")
            .arg("info")
            .output()
            .is_ok_and(|o| o.status.success())
        {
            assert_ne!(
                std::env::var("ENTROPY_REQUIRE_DOCKER").as_deref(),
                Ok("1"),
                "Docker is required"
            );
            eprintln!("Docker unavailable; skipping local SSH fixture.");
            return None;
        }
        let id = uuid::Uuid::new_v4();
        let dir = Path::new("/arboretum").join(format!("entropy-sshd-{id}"));
        std::fs::create_dir(&dir).unwrap();
        let mut fixture = Self {
            name: format!("entropy-sshd-{id}"),
            image: format!("entropy-sshd-{id}:test"),
            dir,
            port: 0,
        };
        let client = fixture.dir.join("fixture");
        checked(
            Command::new("ssh-keygen")
                .args(["-q", "-t", "ed25519", "-N", "", "-f"])
                .arg(&client),
        );
        checked(
            Command::new("docker")
                .args(["build", "-q", "-t", &fixture.image])
                .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/m93")),
        );
        checked(Command::new("docker").args([
            "run",
            "-d",
            "--name",
            &fixture.name,
            "-p",
            "127.0.0.1::22",
            "-v",
            &format!(
                "{}:/fixture-key.pub:ro",
                client.with_extension("pub").display()
            ),
            &fixture.image,
        ]));
        fixture.port = checked(Command::new("docker").args(["port", &fixture.name, "22/tcp"]))
            .trim()
            .rsplit_once(':')
            .unwrap()
            .1
            .parse()
            .unwrap();
        await_true(|| fixture.key_ready());
        Some(fixture)
    }

    fn key_ready(&self) -> bool {
        Command::new("ssh-keyscan")
            .args([
                "-T",
                "1",
                "-t",
                "ed25519",
                "-p",
                &self.port.to_string(),
                "127.0.0.1",
            ])
            .output()
            .is_ok_and(|output| output.status.success() && !output.stdout.is_empty())
    }

    fn exec(&self, script: &str) -> String {
        checked(Command::new("docker").args(["exec", &self.name, "sh", "-ec", script]))
    }

    fn rotate_key(&self) {
        let scan = || {
            Command::new("ssh-keyscan")
                .args([
                    "-T",
                    "1",
                    "-t",
                    "ed25519",
                    "-p",
                    &self.port.to_string(),
                    "127.0.0.1",
                ])
                .output()
                .unwrap()
                .stdout
        };
        let before = scan();
        self.exec("rm /etc/ssh/ssh_host_ed25519_key /etc/ssh/ssh_host_ed25519_key.pub; ssh-keygen -A; kill -HUP 1");
        await_true(|| {
            let after = scan();
            !after.is_empty() && after != before
        });
    }
}

fn invoke(api: &Api, method: &str, route: &str, body: Value, expected: u16) -> Value {
    let (status, response) =
        OPERATOR.with_borrow(|token| call(api, method, route, body, token.as_deref()));
    assert_eq!(status, expected, "{method} {route}: {response}");
    response
}

#[test]
fn local_ssh_runbooks_fence_changes_and_leave_card_evidence() {
    let Some(target) = Target::start() else {
        return;
    };
    let dir = target.dir.join("controller");
    let config = |dir: &Path| Arc::new(Controller::open_fixture(dir, 2).unwrap());
    let mut api = Api::new(config(&dir));
    let token = api
        .controller
        .auth
        .setup_owner("fixture", "fixture-owner-password")
        .unwrap()
        .unwrap()
        .token;
    api.controller.auth.set_required(true).unwrap();
    OPERATOR.replace(Some(token.clone()));
    let project = api
        .controller
        .board
        .create_project("Maintenance")
        .unwrap()
        .id;
    let dest = dir.join("ssh-keys/fixture");
    std::fs::copy(target.dir.join("fixture"), &dest).unwrap();
    let secret = std::fs::read_to_string(&dest).unwrap();
    let other = api.controller.board.create_project("Read test").unwrap().id;
    api.controller
        .board
        .set_project_location(&other, dir.to_str().unwrap(), None, None)
        .unwrap();
    invoke(
        &api,
        "GET",
        &format!("/api/fs/read?project={other}&path=ssh-keys/fixture"),
        json!(null),
        400,
    );
    let checkout = target.dir.join("checkout");
    let recipe_dir = checkout.join(".entropy/recipes");
    std::fs::create_dir_all(&recipe_dir).unwrap();
    std::fs::write(
        recipe_dir.join("untrusted.toml"),
        include_str!("../src/hosts/sample/apt-upgrade.toml").replace("apt-upgrade", "untrusted"),
    )
    .unwrap();
    api.controller
        .board
        .set_project_location(&project, checkout.to_str().unwrap(), None, None)
        .unwrap();
    let rejected = invoke(
        &api,
        "POST",
        "/api/hosts",
        json!({
            "project_id":project,"name":"Refuse project recipe","address":"127.0.0.1","port":target.port,
            "user":"root","key_ref":"fixture","runbooks":["untrusted"],
        }),
        400,
    );
    assert!(rejected["error"]
        .as_str()
        .unwrap()
        .contains("No controller runbook"));
    let arbitrary_apply = include_str!("../src/hosts/sample/apt-upgrade.toml").replace(
        "[runbook.apply]\ntype = \"apt_upgrade\"",
        "[runbook.apply]\ntype = \"shell\"\ncommand = \"touch /fixture/pwned\"",
    );
    invoke(
        &api,
        "POST",
        &format!("/api/projects/{project}/recipes/validate"),
        json!({"source":arbitrary_apply}),
        400,
    );
    let host = invoke(
        &api,
        "POST",
        "/api/hosts",
        json!({
            "project_id":project,"name":"Test VM","address":"127.0.0.1","port":target.port,
            "user":"root","tags":["vm","docker"],"key_ref":"fixture","runbooks":["apt-upgrade","compose-update"],
            "max_dry_run_minutes":1,
        }),
        201,
    );
    let host = host["id"].as_str().unwrap().to_owned();
    let route = format!("/api/hosts/{host}");
    let dry = |recipe| json!({"project_id":project,"host_id":host,"recipe":recipe});
    let start = |api: &Api, recipe| invoke(api, "POST", "/api/runbooks/dry-run", dry(recipe), 201);
    let run_route = |run: &Value, action: &str| {
        format!("/api/runbooks/{}{action}", run["card_id"].as_str().unwrap())
    };
    let pin =
        |r: &Value| json!({"hash":r["dry_run"]["hash"],"fingerprint":r["dry_run"]["fingerprint"]});
    let post = |api: &Api, run: &Value, action, body, code| {
        invoke(api, "POST", &run_route(run, action), body, code)
    };
    invoke(
        &api,
        "PUT",
        "/api/auth/settings",
        json!({"required":false}),
        409,
    );
    invoke(
        &api,
        "POST",
        "/api/runbooks/dry-run",
        dry("apt-upgrade"),
        400,
    );
    let scan = invoke(&api, "POST", &format!("{route}/scan-key"), json!({}), 200);
    assert!(scan["key_fingerprint"].is_null());
    let key = json!({"fingerprint":scan["candidate_fingerprint"]});
    invoke(
        &api,
        "POST",
        &format!("{route}/confirm-key"),
        json!({"fingerprint":"SHA256:other"}),
        400,
    );
    invoke(&api, "POST", &format!("{route}/confirm-key"), key, 200);
    assert_eq!(
        target.exec("test ! -f /fixture/calls; echo untouched"),
        "untouched\n"
    );

    for bad in [
        json!({"command":"apt-get upgrade"}),
        json!({"args":["--assume-yes"]}),
    ] {
        let mut payload = dry("apt-upgrade");
        payload
            .as_object_mut()
            .unwrap()
            .extend(bad.as_object().unwrap().clone());
        invoke(&api, "POST", "/api/runbooks/dry-run", payload, 400);
    }
    invoke(
        &api,
        "POST",
        "/api/runbooks/dry-run",
        dry("apt-upgrade; touch /fixture/pwned"),
        400,
    );
    let agent_call = |args: Value| {
        api.controller
            .chat(&project, None, &format!("@runbook {args}"), None, None)
            .unwrap()
    };
    let bad_agent = agent_call(
        json!({"action":"dry_run","host_id":host,"recipe":"apt-upgrade",
        "args":["--assume-yes"],"command":"touch /fixture/pwned"}),
    );
    assert!(
        bad_agent.text.contains("No command arguments are accepted"),
        "{bad_agent:?}"
    );
    assert!(agent_call(json!({"action":"apply","card_id":"fake"}))
        .text
        .contains("No command arguments are accepted"));
    assert_eq!(
        target.exec("test ! -f /fixture/calls; echo untouched"),
        "untouched\n"
    );

    let agent_dry = agent_call(json!({"action":"dry_run","host_id":host,"recipe":"apt-upgrade"}));
    assert!(
        agent_dry.text.contains("awaiting_approval"),
        "{agent_dry:?}"
    );
    assert!(!agent_dry.text.contains("apt-get"));
    let mut settings = api.controller.board.project_settings(&project).unwrap();
    settings.sandbox.mode = harness::sandbox::Mode::Off;
    api.controller
        .board
        .set_project_settings(&project, &settings)
        .unwrap();
    let try_shell = api
        .controller
        .chat(
            &project,
            None,
            &format!(
                "@managed_shell {}",
                json!({"command":format!("cat {}", dest.display())})
            ),
            None,
            None,
        )
        .unwrap();
    assert!(!try_shell.text.contains(secret.lines().nth(1).unwrap()));
    assert!(
        try_shell
            .error
            .as_deref()
            .is_some_and(|err| err.contains("Worker isolation is required")),
        "{try_shell:?}"
    );
    settings.sandbox.mode = harness::sandbox::Mode::Required;
    api.controller
        .board
        .set_project_settings(&project, &settings)
        .unwrap();

    let run = start(&api, "apt-upgrade");
    assert_eq!(run["state"], "awaiting_approval", "{run}");
    assert_eq!(
        run["dry_run"]["plan"]["upgrades"],
        json!([{"package":"fixture","from":"1.0","to":"2.0"}])
    );
    assert_eq!(run["dry_run"]["fingerprint"].as_str().unwrap().len(), 64);
    post(&api, &run, "/apply", json!({}), 400);
    post(
        &api,
        &run,
        "/approve",
        json!({"hash":"bad", "fingerprint":run["dry_run"]["fingerprint"]}),
        400,
    );
    post(
        &api,
        &run,
        "/approve",
        json!({"hash":run["dry_run"]["hash"], "fingerprint":"bad"}),
        400,
    );
    assert_eq!(
        post(&api, &run, "/approve", pin(&run), 200)["state"],
        "approved"
    );
    target.exec("echo drift >/var/lib/dpkg/status");
    assert_eq!(post(&api, &run, "/apply", json!({}), 200)["state"], "stale");
    assert!(!target.exec("cat /fixture/calls").contains("sudo"));
    target.exec("echo original >/var/lib/dpkg/status");

    let old = start(&api, "apt-upgrade");
    post(&api, &old, "/approve", pin(&old), 200);
    // Move the fixture clock for this stored deadline, not wall time.
    let db = rusqlite::Connection::open(dir.join("hosts.db")).unwrap();
    db.execute("UPDATE host_runs SET data=json_set(data, '$.dry_run.expires_at', '2000-01-01T00:00:00Z') WHERE card_id=?1",
        [old["card_id"].as_str().unwrap()]).unwrap();
    assert_eq!(post(&api, &old, "/apply", json!({}), 200)["state"], "stale");

    let run = start(&api, "apt-upgrade");
    post(&api, &run, "/approve", pin(&run), 200);
    target.exec("touch /fixture/unhealthy");
    let failed = post(&api, &run, "/apply", json!({}), 200);
    assert_eq!(failed["state"], "rollback_offered", "{failed}");
    let card = run["card_id"].as_str().unwrap();
    let evidence = invoke(
        &api,
        "GET",
        &format!("/api/cards/{card}/recipe"),
        json!(null),
        200,
    );
    assert!(
        evidence.to_string().contains("[private key redacted]"),
        "{evidence}"
    );
    assert!(evidence.to_string().contains("(truncated)"));
    assert!(evidence.to_string().len() < 16_384);
    for forbidden in [
        "fake-sensitive-key-block",
        "SSH_AUTH_SOCK",
        "ENTROPY_SECRET_KEY",
        secret.lines().nth(1).unwrap(),
        dest.to_str().unwrap(),
    ] {
        assert!(!evidence.to_string().contains(forbidden), "{forbidden}");
    }
    assert_eq!(
        api.controller.board.card(card).unwrap().status,
        harness::board::CardStatus::Blocked
    );
    post(
        &api,
        &run,
        "/rollback/confirm",
        json!({"challenge":"bad"}),
        400,
    );
    assert_eq!(target.exec("cat /var/lib/dpkg/status").trim(), "updated");
    let challenge = post(&api, &run, "/rollback/prepare", json!({}), 200)["challenge"].clone();
    assert_eq!(target.exec("cat /var/lib/dpkg/status").trim(), "updated");
    target.exec("rm /fixture/unhealthy");
    let rollback = post(
        &api,
        &run,
        "/rollback/confirm",
        json!({"challenge":challenge}),
        200,
    );
    assert_eq!(rollback["state"], "rolled_back", "{rollback}");
    assert_eq!(target.exec("cat /var/lib/dpkg/status").trim(), "original");
    post(
        &api,
        &run,
        "/rollback/confirm",
        json!({"challenge":challenge}),
        400,
    );

    let compose = start(&api, "compose-update");
    assert_eq!(compose["dry_run"]["plan"]["recreate"], true, "{compose}");
    assert_eq!(
        target
            .exec("test ! -f /fixture/pulled; echo untouched")
            .trim(),
        "untouched"
    );
    post(&api, &compose, "/approve", pin(&compose), 200);
    let updated = post(&api, &compose, "/apply", json!({}), 200);
    assert_eq!(updated["state"], "passed", "{updated}");
    assert_eq!(target.exec("cat /fixture/compose-current").trim(), "new");
    let unchanged = start(&api, "compose-update");
    assert_eq!(
        unchanged["dry_run"]["plan"]["recreate"], false,
        "{unchanged}"
    );

    let probe = |name, probe| {
        invoke(
            &api,
            "POST",
            &format!("{route}/probes"),
            json!({"name":name,"probe":probe,"kind":{"type":"interval","seconds":1}}),
            201,
        )
    };
    probe("SSH TCP", json!({"type":"tcp","port":target.port}));
    probe(
        "SSH service",
        json!({"type":"systemd","unit":"ssh.service"}),
    );
    probe(
        "Compose container",
        json!({"type":"container","container":"compose-web-1"}),
    );
    let http = tiny_http::Server::http("127.0.0.1:0").unwrap();
    probe(
        "HTTP",
        json!({"type":"http","scheme":"http","port":http.server_addr().to_ip().unwrap().port(),"path":"/ready"}),
    );
    let responder = std::thread::spawn(move || {
        let req = http.recv_timeout(TEST_WAIT).unwrap().unwrap();
        assert_eq!(req.url(), "/ready");
        req.respond(tiny_http::Response::empty(503)).unwrap();
    });
    await_true(|| {
        let schedules = api.controller.schedules.due(chrono::Utc::now()).unwrap();
        assert!(schedules.iter().all(|s| s.profile_id == "general"));
        schedules.len() == 4
    });
    let results = api.controller.run_due_schedules().unwrap();
    assert_eq!(results.iter().filter(|r| r.ok).count(), 3, "{results:?}");
    responder.join().unwrap();
    let view = invoke(&api, "GET", &route, json!(null), 200);
    assert_eq!(view["status"], "unhealthy", "{view}");
    assert!(view["last_probe"].is_string());
    assert!(invoke(&api, "GET", "/api/notifications", json!(null), 200)
        .to_string()
        .contains("Host health probe failed"));

    // Kill a distinct controller process after the SSH shim entered a
    // mutating command but before it returned a terminal result.
    let crash = start(&api, "apt-upgrade");
    post(&api, &crash, "/approve", pin(&crash), 200);
    target.exec("touch /fixture/pause");
    let setup_api = dir.join("sessions.db").is_file().then_some(api);
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "apply_in_child_controller", "--nocapture"])
        .env("ENTROPY_M93_CHILD_STATE", &dir)
        .env("ENTROPY_M93_CHILD_CARD", crash["card_id"].as_str().unwrap())
        .env("ENTROPY_M93_CHILD_TOKEN", &token)
        .spawn()
        .unwrap();
    let reached = std::panic::catch_unwind(|| {
        await_true(|| {
            target
                .exec("if [ -f /fixture/applying ]; then echo started; fi")
                .contains("started")
        });
    });
    if reached.is_err() {
        eprintln!(
            "SSH calls:\n{}",
            target.exec("cat /fixture/calls; cat /var/lib/dpkg/status")
        );
        if let Some(api) = &setup_api {
            eprintln!(
                "Run at timeout: {}",
                invoke(api, "GET", &run_route(&crash, ""), json!(null), 200)
            );
        }
    }
    child.kill().unwrap();
    child.wait().unwrap();
    reached.unwrap();
    drop(setup_api);
    api = Api::new(config(&dir));
    let unknown = invoke(&api, "GET", &run_route(&crash, ""), json!(null), 200);
    assert_eq!(unknown["state"], "unknown", "{unknown}");
    let unknown_card = api
        .controller
        .board
        .card(crash["card_id"].as_str().unwrap())
        .unwrap();
    assert_eq!(unknown_card.status, harness::board::CardStatus::Blocked);
    let before = target.exec("grep 'sudo -n' /fixture/calls");
    post(&api, &crash, "/apply", json!({}), 400);
    let newer = start(&api, "apt-upgrade");
    post(&api, &newer, "/approve", pin(&newer), 200);
    post(&api, &newer, "/apply", json!({}), 400);
    assert_eq!(target.exec("grep 'sudo -n' /fixture/calls"), before);
    target.exec("rm /fixture/pause");

    target.rotate_key();
    invoke(&api, "POST", &format!("{route}/scan-key"), json!({}), 400);
    let rejected = start(&api, "apt-upgrade");
    assert_eq!(rejected["state"], "failed", "{rejected}");
    assert!(
        rejected
            .to_string()
            .contains("HOST IDENTIFICATION HAS CHANGED"),
        "{rejected}"
    );
}

#[test]
fn apply_in_child_controller() {
    let Some(state) = std::env::var_os("ENTROPY_M93_CHILD_STATE") else {
        return;
    };
    let card = std::env::var("ENTROPY_M93_CHILD_CARD").unwrap();
    OPERATOR.replace(Some(std::env::var("ENTROPY_M93_CHILD_TOKEN").unwrap()));
    let api = Api::new(Arc::new(
        Controller::open_fixture(Path::new(&state), 2).unwrap(),
    ));
    panic!(
        "Expected the fixture to stop this process during apply, got {}",
        invoke(
            &api,
            "POST",
            &format!("/api/runbooks/{card}/apply"),
            json!({}),
            200
        )
    );
}

#[test]
fn host_routes_require_operator_authority() {
    use harness::auth::Role;
    let dir = Controller::scratch("m93-role");
    let controller = Arc::new(Controller::open_fixture(&dir, 2).unwrap());
    let anonymous = Api::new(controller.clone());
    assert_eq!(
        call(&anonymous, "POST", "/api/hosts", json!({}), None).0,
        403
    );
    assert_eq!(
        call(&anonymous, "GET", "/api/hosts/keys", json!(null), None).0,
        403
    );
    controller.board.create_project("Operations").unwrap();
    controller
        .auth
        .set_password("owner", Role::Owner, "owner-password")
        .unwrap();
    controller
        .auth
        .set_password("viewer", Role::Viewer, "viewer-password")
        .unwrap();
    controller
        .auth
        .set_password("operator", Role::Operator, "operator-password")
        .unwrap();
    let token = |user: &str| {
        controller
            .auth
            .authenticate(user, &format!("{user}-password"))
            .unwrap()
            .unwrap()
            .token
    };
    let viewer = token("viewer");
    let operator = token("operator");
    controller.auth.set_required(true).unwrap();
    let api = Api::new(controller);
    assert_eq!(
        call(&api, "GET", "/api/hosts", json!(null), Some(&viewer)),
        (200, json!([]))
    );
    for (method, path) in [
        ("GET", "/api/hosts/keys"),
        ("POST", "/api/hosts"),
        ("POST", "/api/hosts/host-id/confirm-key"),
        ("POST", "/api/hosts/host-id/probes"),
        ("POST", "/api/runbooks/card-id/approve"),
        ("POST", "/api/runbooks/card-id/apply"),
        ("POST", "/api/runbooks/card-id/rollback/prepare"),
        ("POST", "/api/runbooks/card-id/rollback/confirm"),
    ] {
        assert_eq!(
            call(&api, method, path, json!({}), Some(&viewer)).0,
            403,
            "{path}"
        );
        assert_eq!(call(&api, method, path, json!({}), None).0, 401, "{path}");
    }
    assert_eq!(
        call(&api, "GET", "/api/hosts/keys", json!(null), Some(&operator)),
        (200, json!([]))
    );
    drop(api);
    std::fs::remove_dir_all(dir).unwrap();
}
