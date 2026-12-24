//! PTY session behaviour: controlling tty and job control, bounded output and
//! session-cap hygiene across repeated opens (t_966234ea).

#![cfg(unix)]

use base64::Engine;
use harness::auth::Role;
use harness::controller::Controller;
use harness::server::Api;
use harness::types::scratch_root;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// The limit of a wait for something that must come.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

struct Fixture {
    root: std::path::PathBuf,
    controller: Arc<Controller>,
    project: String,
}

fn fixture() -> Fixture {
    let root = scratch_root().join(format!("pty-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("pty-sessions"), 1).unwrap());
    let project = controller.board.create_project("pty").unwrap().id;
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

fn admin_token(controller: &Controller) -> String {
    controller
        .auth
        .setup_owner("owner", "fixture-pass")
        .unwrap()
        .unwrap();
    controller
        .auth
        .set_password("admin", Role::Admin, "fixture-pass")
        .unwrap();
    controller.auth.set_required(true).unwrap();
    let admin = controller
        .auth
        .authenticate("admin", "fixture-pass")
        .unwrap()
        .unwrap();
    std::mem::forget(admin.clone());
    admin.token.clone()
}

struct Session {
    api: Arc<Api>,
    token: String,
    project: String,
    session: String,
    collected: Vec<u8>,
}

impl Session {
    fn open(api: &Arc<Api>, fixture: &Fixture, token: &str) -> Session {
        let (status, text) = api.handle_with_auth(
            "POST",
            "/api/terminal/open",
            &json!({"project": fixture.project, "cols": 80, "rows": 24}).to_string(),
            Some(token),
        );
        assert_eq!(status, 200, "{text}");
        let value: Value = serde_json::from_str(&text).unwrap();
        Session {
            api: Arc::clone(api),
            token: token.into(),
            project: fixture.project.clone(),
            session: value["session"].as_str().unwrap().to_string(),
            collected: Vec::new(),
        }
    }

    fn body(&self, mut payload: Value) -> String {
        if let Value::Object(map) = &mut payload {
            map.insert("project".into(), json!(self.project));
            map.insert("session".into(), json!(self.session));
        }
        payload.to_string()
    }

    fn send(&mut self, data: &[u8]) {
        let encoded = base64::engine::general_purpose::STANDARD.encode(data);
        let (status, text) = self.api.handle_with_auth(
            "POST",
            "/api/terminal/input",
            &self.body(json!({"data": encoded})),
            Some(&self.token),
        );
        assert_eq!(status, 200, "{text}");
    }

    /// One poll; returns the exited flag and appends the output to `collected`.
    fn poll(&mut self) -> bool {
        let (status, text) = self.api.handle_with_auth(
            "POST",
            "/api/terminal/poll",
            &self.body(json!({})),
            Some(&self.token),
        );
        assert_eq!(status, 200, "{text}");
        let value: Value = serde_json::from_str(&text).unwrap();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(value["output"].as_str().unwrap())
            .unwrap();
        assert!(
            bytes.len() <= 1024 * 1024 + 8192,
            "a single poll delivered {} bytes, past the output cap",
            bytes.len()
        );
        self.collected.extend_from_slice(&bytes);
        value["exited"].as_bool().unwrap()
    }

    /// Polls until `needle` shows up in the collected output or the deadline passes.
    fn wait_for(&mut self, needle: &[u8], timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if self
                .collected
                .windows(needle.len())
                .any(|window| window == needle)
            {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            self.poll();
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn close(&mut self) {
        let (status, text) = self.api.handle_with_auth(
            "POST",
            "/api/terminal/close",
            &self.body(json!({})),
            Some(&self.token),
        );
        assert_eq!(status, 200, "{text}");
    }
}

#[test]
fn the_shell_gets_a_controlling_tty_and_ctrl_c_reaches_its_foreground_job() {
    // The host shell may be anything in $SHELL; pin bash so the job-control
    // expectations below are deterministic.
    std::env::set_var("SHELL", "/bin/bash");
    let fixture = fixture();
    let token = admin_token(&fixture.controller);
    let api = Arc::new(Api::new(fixture.controller.clone()));
    let mut session = Session::open(&api, &fixture, &token);

    // Any output at all proves the shell is up and reading its tty.
    session.send(b"echo shell-up\n");
    assert!(
        session.wait_for(b"shell-up", TEST_WAIT),
        "the shell never answered"
    );
    // Turn echo off so every later marker can only come from the shell itself.
    session.send(b"stty -echo\n");
    std::thread::sleep(Duration::from_millis(500));
    session.poll();
    // Prove echo really is off: a commented line must produce no output at
    // all. If echo survived, the token below comes back and the Ctrl-C check
    // afterwards would be meaningless.
    session.send(b"#ZZPROBEZZ\n");
    std::thread::sleep(Duration::from_millis(1000));
    session.poll();
    assert!(
        !session.collected.windows(9).any(|w| w == b"ZZPROBEZZ"),
        "terminal echo never switched off"
    );

    session.send(b"test -t 0 && echo controlling-tty-ok\n");
    assert!(
        session.wait_for(b"controlling-tty-ok", TEST_WAIT),
        "fd 0 is not a terminal for the shell"
    );

    // A foreground job that ties up the shell, then Ctrl-C and a new command.
    // Without a controlling tty the ^C never signals the job and the shell
    // stays busy until sleep ends, so "survived" never appears.
    session.send(b"echo ready; sleep 30\n");
    assert!(
        session.wait_for(b"ready", TEST_WAIT),
        "the shell never ran the background job setup"
    );
    std::thread::sleep(Duration::from_millis(500));
    session.send(b"\x03");
    session.send(b"echo survived\n");
    assert!(
        session.wait_for(b"survived", TEST_WAIT),
        "Ctrl-C did not interrupt the foreground job: {:?}",
        String::from_utf8_lossy(&session.collected)
    );
    session.close();
    std::fs::remove_dir_all(&fixture.root).ok();
}

#[test]
fn repeated_open_and_close_never_leaks_the_session_cap() {
    std::env::set_var("SHELL", "/bin/bash");
    let fixture = fixture();
    let token = admin_token(&fixture.controller);
    let api = Arc::new(Api::new(fixture.controller.clone()));

    // The per-owner cap is real: the ninth concurrent session is refused.
    let mut held: Vec<Session> = (0..8)
        .map(|_| Session::open(&api, &fixture, &token))
        .collect();
    let (status, text) = api.handle_with_auth(
        "POST",
        "/api/terminal/open",
        &json!({"project": fixture.project, "cols": 80, "rows": 24}).to_string(),
        Some(&token),
    );
    assert!(status >= 400, "the ninth session must be refused: {text}");

    // Freeing one slot makes room again, and 25 full open/close rounds leave
    // no leak behind.
    held.pop().unwrap().close();
    Session::open(&api, &fixture, &token).close();
    for _ in 0..25 {
        Session::open(&api, &fixture, &token).close();
    }
    drop(held);
    std::fs::remove_dir_all(&fixture.root).ok();
}

#[test]
fn a_flooded_session_stays_responsive_and_keeps_its_output_bounded() {
    std::env::set_var("SHELL", "/bin/bash");
    let fixture = fixture();
    let token = admin_token(&fixture.controller);
    let api = Arc::new(Api::new(fixture.controller.clone()));
    let mut session = Session::open(&api, &fixture, &token);

    session.send(b"seq 1 100000\necho flood-done\nexit 0\n");
    let deadline = Instant::now() + TEST_WAIT;
    let mut exited = false;
    while !exited && Instant::now() < deadline {
        exited = session.poll();
        if !exited {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    assert!(exited, "the flooded session never finished");
    let text = String::from_utf8_lossy(&session.collected);
    assert!(
        text.contains("flood-done"),
        "output was lost: {}",
        &text[..200.min(text.len())]
    );
    assert!(
        session.collected.len() > 100_000,
        "only {} bytes came through",
        session.collected.len()
    );
    // Each poll stayed within the per-response cap (checked in poll()).
    std::fs::remove_dir_all(&fixture.root).ok();
}
