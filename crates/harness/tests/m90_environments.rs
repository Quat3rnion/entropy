#[path = "support/docker.rs"]
mod docker_fixture;
use docker_fixture::ALPINE;

use harness::agent::{
    AgentLoop, InferenceRouter, ModelResponse, ProjectPolicy, RunOptions, ScriptedModel, ToolCall,
};
use harness::auth::Role;
use harness::card_run::{run_card, CardRunPolicy};
use harness::controller::Controller;
use harness::fixture::DisposableRepo;
use harness::server::Api;
use harness::tools::{InteractionContext, ToolContext, ToolRegistry, ToolServices};
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::{Duration, Instant},
};

/// The limit of a wait for something that must come.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

struct Fixture {
    api: Option<Api>,
    state: PathBuf,
    repo: DisposableRepo,
    project: String,
    owner: String,
}

fn docker(args: &[&str]) -> String {
    let output = Command::new("docker").args(args).output().unwrap();
    assert!(
        output.status.success(),
        "docker {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

impl Fixture {
    fn new() -> Self {
        let repo = DisposableRepo::new("m90-repo");
        repo.write("answer.txt", "before\n");
        repo.git_ok(&["add", "answer.txt"]);
        repo.git_ok(&["commit", "-qm", "fixture"]);
        let controller = Controller::open_fixture(&Controller::scratch("m90"), 1).unwrap();
        let project = controller.board.create_project("demo").unwrap().id;
        harness::git_projects::locate(&controller.board, &project, repo.root.to_str().unwrap())
            .unwrap();
        let db = rusqlite::Connection::open(controller.dir.join("environments/state.db")).unwrap();
        let owner = db
            .query_row("SELECT id FROM owner", [], |row| row.get(0))
            .unwrap();
        Self {
            state: controller.dir.clone(),
            api: Some(Api::new(Arc::new(controller))),
            repo,
            project,
            owner,
        }
    }

    fn api(&self) -> &Api {
        self.api.as_ref().expect("fixture controller is closed")
    }

    fn collection(&self) -> String {
        format!("/api/projects/{}/environments", self.project)
    }

    fn request(&self, method: &str, path: &str, value: Value, expected: u16) -> Value {
        let (status, body) = self.api().handle(method, path, &value.to_string());
        assert_eq!(status, expected, "{method} {path}: {body}");
        serde_json::from_str(&body).unwrap()
    }

    fn objects(&self, command: &[&str]) -> Vec<String> {
        let mut args = command.to_vec();
        let filter = format!("label=org.entropy.environment-owner={}", self.owner);
        args.extend(["--filter", &filter]);
        docker(&args).lines().map(str::to_owned).collect()
    }

    fn running(&self) -> Vec<String> {
        self.objects(&["container", "ls", "--format", "{{.Names}}"])
    }

    fn setup(&self, input: Value, settings: Value) -> (String, String) {
        let row = self.request("POST", &self.collection(), input, 201);
        let id = row["id"].as_str().unwrap().to_owned();
        self.request(
            "PUT",
            &format!("/api/projects/{}/environment", self.project),
            json!({"environment_id":id}),
            200,
        );
        self.request(
            "PATCH",
            &format!("/api/projects/{}/settings", self.project),
            settings,
            200,
        );
        (id.clone(), format!("{}/{id}", self.collection()))
    }

    fn card(&self) -> String {
        self.api()
            .controller
            .board
            .create_card(&self.project, "change", "edit", 3, &[])
            .unwrap()
            .id
    }

    fn build(&self) -> Value {
        self.request("GET", &self.collection(), Value::Null, 200)[0]["build"].clone()
    }

    fn secret(&self, value: &str) {
        let ctx = ToolContext {
            root: self.repo.root.clone(),
            workspace: Arc::new(harness::workspace::Workspace::new(self.repo.root.clone())),
            card_id: "none".into(),
            owner: "worker".into(),
            services: ToolServices {
                project: Some(self.project.clone()),
                ..Default::default()
            },
            board: Some(self.api().controller.board.clone()),
            journal: None,
        };
        let model = ScriptedModel::new(vec![
            ModelResponse::ToolCalls(vec![ToolCall {
                id: "secret".into(),
                name: "secret_request".into(),
                arguments: json!({"label":"Synthetic credential","reason":"Verify environment","env":"TEST_SECRET","save_as":"m90-token"}),
            }]),
            ModelResponse::Text("Done".into()),
        ]);
        AgentLoop::new(
            InferenceRouter::new(vec![Box::new(model)]),
            ToolRegistry::builtins(),
        )
        .run_with(
            "Request a synthetic secret.",
            ProjectPolicy::scripted(),
            &ctx,
            RunOptions {
                interactions: Some(InteractionContext {
                    controller: &self.api().controller,
                    card_id: None,
                    session_id: None,
                }),
                interaction_wait: Some(Duration::ZERO),
                ..Default::default()
            },
        )
        .unwrap();
        let interaction = self
            .api()
            .controller
            .interactions
            .list(harness::interactions::Filter {
                project: Some(&self.project),
                ..Default::default()
            })
            .unwrap()
            .pop()
            .unwrap();
        self.request(
            "POST",
            &format!("/api/interactions/{}/secret", interaction.id),
            json!({"value":value}),
            200,
        );
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // Fixture-specific names only. Never prune shared Docker state.
        if Command::new("docker")
            .args(["version", "--format", "{{.Server.Version}}"])
            .output()
            .is_ok_and(|out| out.status.success())
        {
            for name in self.objects(&["container", "ls", "-a", "--format", "{{.Names}}"]) {
                if name.starts_with(&format!("entropy-env-{}-", self.owner)) {
                    let _ = Command::new("docker")
                        .args(["container", "rm", "-f", &name])
                        .output();
                }
            }
            let prefix = format!("entropy-env-{}-*", self.owner);
            let filter = format!("reference={prefix}");
            for tag in docker(&[
                "image",
                "ls",
                "--filter",
                &filter,
                "--format",
                "{{.Repository}}:{{.Tag}}",
            ])
            .lines()
            {
                let _ = Command::new("docker")
                    .args(["image", "rm", "--no-prune", tag])
                    .output();
            }
            // Parent layers can remain as untagged images after rmi. Match
            // this fixture's exact label, not the daemon's dangling list.
            // Docker can still be releasing a layer. Fail on leaks, but do
            // not abort the test process with a second panic during cleanup.
            let layers_deadline = Instant::now() + TEST_WAIT;
            loop {
                let layers =
                    self.objects(&["image", "ls", "-a", "--no-trunc", "--format", "{{.ID}}"]);
                if layers.is_empty() {
                    break;
                }
                let removed = layers.iter().fold(false, |done, id| {
                    Command::new("docker")
                        .args(["image", "rm", "--no-prune", id])
                        .output()
                        .is_ok_and(|out| out.status.success())
                        || done
                });
                if !removed && Instant::now() >= layers_deadline {
                    if !std::thread::panicking() {
                        panic!("could not remove fixture image layers: {layers:?}");
                    }
                    eprintln!("could not remove fixture image layers: {layers:?}");
                    break;
                }
                if !removed {
                    std::thread::sleep(Duration::from_millis(250));
                }
            }
            for name in docker(&["volume", "ls", "--format", "{{.Name}}"])
                .lines()
                .filter(|name| name.starts_with(prefix.trim_end_matches('*')))
            {
                let _ = Command::new("docker").args(["volume", "rm", name]).output();
            }
        }
        drop(self.api.take());
        let _ = std::fs::remove_dir_all(&self.state);
    }
}

#[test]
fn environment_management_requires_operator_and_is_project_scoped() {
    let f = Fixture::new();
    let auth = &f.api().controller.auth;
    auth.setup_owner("owner", "fixture-password").unwrap();
    let login = |name, role| {
        auth.set_password(name, role, "fixture-password").unwrap();
        auth.authenticate(name, "fixture-password")
            .unwrap()
            .unwrap()
            .token
    };
    let viewer = login("viewer", Role::Viewer);
    let operator = login("operator", Role::Operator);
    auth.set_required(true).unwrap();
    let collection = f.collection();
    let input = r#"{"name":"Test","image":"alpine:3.23"}"#;
    assert_eq!(
        f.api()
            .handle_with_auth("POST", &collection, input, Some(&viewer))
            .0,
        403
    );
    let (status, body) = f
        .api()
        .handle_with_auth("POST", &collection, input, Some(&operator));
    assert_eq!(status, 201, "{body}");
    let row: Value = serde_json::from_str(&body).unwrap();
    let other = f.api().controller.board.create_project("other").unwrap().id;
    let path = format!("/api/projects/{other}/environment");
    let selection = json!({"environment_id":row["id"]}).to_string();
    assert_eq!(
        f.api()
            .handle_with_auth("PUT", &path, &selection, Some(&operator))
            .0,
        400
    );
    assert_eq!(
        f.api()
            .handle_with_auth("GET", &collection, "", Some(&viewer))
            .0,
        200
    );
}

fn docker_ready() -> bool {
    if Command::new("docker")
        .args(["version", "--format", "{{.Server.Version}}"])
        .output()
        .is_ok_and(|out| out.status.success())
    {
        true
    } else {
        assert_ne!(
            std::env::var("ENTROPY_REQUIRE_DOCKER").as_deref(),
            Ok("1"),
            "ENTROPY_REQUIRE_DOCKER=1 but Docker is not reachable"
        );
        eprintln!("Skipped Docker integration: Docker is not reachable");
        false
    }
}

#[test]
fn offline_rebuild_names_the_missing_base_image() {
    if !docker_ready() {
        return;
    }
    let f = Fixture::new();
    let image = format!("entropy-fixture-missing:{}", uuid::Uuid::new_v4());
    let (_, path) = f.setup(
        json!({"name":"Missing image", "image":image}),
        json!({"offline":true}),
    );
    let failure = f.request("POST", &format!("{path}/rebuild"), json!({}), 400);
    let error = failure["error"].as_str().unwrap();
    assert!(
        error.contains(&image) && error.contains("does not allow pulls"),
        "{error}"
    );
}

fn policy(command: &str, edit: bool) -> CardRunPolicy {
    let command = command.to_owned();
    CardRunPolicy {
        router_builder: Some(Box::new(move || {
            let mut steps = vec![ModelResponse::ToolCalls(vec![ToolCall {
                id: "inside".into(),
                name: "managed_shell".into(),
                arguments: json!({"command":command}),
            }])];
            if edit {
                steps.push(ModelResponse::ToolCalls(vec![ToolCall {
                    id: "edit".into(),
                    name: "attributed_edit".into(),
                    arguments: json!({"path":"answer.txt","old_string":"before","new_string":"after"}),
                }]));
            }
            steps.push(ModelResponse::Text("Done.".into()));
            InferenceRouter::new(vec![Box::new(ScriptedModel::new(steps))])
        })),
        ..CardRunPolicy::default()
    }
}

fn transcript(controller: &Controller, card: &str) -> String {
    let sessions = controller.sessions.card_sessions(card).unwrap();
    serde_json::to_string(&controller.sessions.transcript(&sessions[0]).unwrap()).unwrap()
}

#[test]
fn resource_guard_docker_verifier_gets_fresh_slot_after_manual_hold() {
    if !docker_ready() {
        return;
    }
    let f = Fixture::new();
    f.setup(
        json!({"name":"Guard fixture","image":ALPINE}),
        json!({
            "offline":true,"verification_command":"grep -qx after answer.txt"
        }),
    );
    let owner = f
        .api()
        .controller
        .auth
        .setup_owner("guard-owner", "fixture-password")
        .unwrap()
        .unwrap();
    let setup = |path, body: Value| {
        let (status, text) =
            f.api()
                .handle_with_auth("PUT", path, &body.to_string(), Some(&owner.token));
        assert_eq!(status, 200, "{text}");
        serde_json::from_str::<Value>(&text).unwrap()
    };
    let capacity = setup("/api/resources/build", json!({"capacity":1}));
    let mut settings = capacity["settings"].clone();
    settings["build_commands"] = json!(["grep"]);
    setup("/api/resources/settings", settings);
    let policy = CardRunPolicy {
        router_builder: Some(Box::new(|| {
            InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
                ModelResponse::ToolCalls(vec![ToolCall {
                    id: "hold".into(),
                    name: "resource_acquire".into(),
                    arguments: json!({"resource":"build","exclusive":true}),
                }]),
                ModelResponse::ToolCalls(vec![ToolCall {
                    id: "edit".into(),
                    name: "attributed_edit".into(),
                    arguments: json!({"path":"answer.txt","old_string":"before","new_string":"after"}),
                }]),
                ModelResponse::Text("Done.".into()),
            ]))])
        })),
        ..Default::default()
    };
    let result = run_card(&f.api().controller, &f.card(), &policy).unwrap();
    assert_eq!(result.checks["regression"], "passed", "{result:?}");
    assert!(result.checks["environment"]["id"].is_string(), "{result:?}");
    let resources = f.request("GET", "/api/resources", Value::Null, 200);
    let rows = resources["resources"][0]["history"].as_array().unwrap();
    assert!(
        rows.iter().any(|t| t["tool_call_id"] == "hold"
            && t["exclusive"] == true
            && t["reason"] == "The model handed off to verification."),
        "{rows:?}"
    );
}

#[test]
fn setup_image_runs_the_shell_and_verifier() {
    if !docker_ready() {
        return;
    }
    let f = Fixture::new();
    let (id, path) = f.setup(
        json!({"name":"Test", "image":ALPINE, "caches":["npm","pip","cargo"],
            "variables":{"M90_VALUE":"one"},
            "setup":"set -e; test \"$(id -u)\" != 0; echo setup-once >> \"$NPM_CONFIG_CACHE/count\"; echo registry > \"$CARGO_HOME/registry/check\"; echo wheel > \"$PIP_CACHE_DIR/check\"; echo \"ready-$M90_VALUE\" > \"$ENTROPY_ENV_HOME/marker\""}),
        json!({"offline":true, "verification_command":
            "test \"$(cat \"$ENTROPY_ENV_HOME/marker\")\" = ready-one && grep -qx after answer.txt"}),
    );
    assert!(!f.repo.root.join("marker").exists());
    let card = f.card();
    let command = r#"printf 'marker:%s:count:%s\n' "$(cat "$ENTROPY_ENV_HOME/marker")" "$(wc -l < "$NPM_CONFIG_CACHE/count")""#;
    let result = run_card(&f.api().controller, &card, &policy(command, true)).unwrap();
    assert_eq!(result.checks["regression"], "passed", "{result:?}");
    assert_eq!(result.checks["base"], "failed", "{result:?}");
    assert_eq!(result.checks["environment"]["id"], id);
    let first = transcript(&f.api().controller, &card);
    assert!(first.contains("marker:ready-one:count:1"), "{first}");
    // The first card left its edit unpublished in the shared checkout, and
    // the next card waits for it (it would seal that edit into its own
    // candidate). Reconcile the checkout, as publishing the edit would.
    f.repo.git_ok(&["checkout", "--", "answer.txt"]);
    let build = f.build();
    assert_eq!(build["state"], "ready");
    assert!(build["size"].as_u64().unwrap() > 0);
    let card2 = f.card();
    f.request(
        "PUT",
        &format!("/api/cards/{card2}/environment"),
        json!({"environment_id":id}),
        200,
    );
    f.request(
        "PUT",
        &format!("/api/projects/{}/environment", f.project),
        json!({"environment_id":null}),
        200,
    );
    let cached = format!(
        r#"set -e; test "$(cat "$CARGO_HOME/registry/check")" = registry; test "$(cat "$PIP_CACHE_DIR/check")" = wheel; touch "$CARGO_HOME/.package-cache"; {command}"#
    );
    run_card(&f.api().controller, &card2, &policy(&cached, false)).unwrap();
    let second = transcript(&f.api().controller, &card2);
    assert!(second.contains("marker:ready-one:count:1"), "{second}");
    assert_eq!(f.build()["key"], build["key"]);
    let recorded = f.request(
        "GET",
        &format!("/api/cards/{card2}/environment"),
        Value::Null,
        200,
    );
    assert_eq!(recorded["last_run"]["revision"], build["revision"]);
    f.request("PUT", &path, json!({"name":"Test", "image":ALPINE, "caches":["npm"],
        "setup":"echo setup-once >> \"$NPM_CONFIG_CACHE/count\"; echo ready-updated > \"$ENTROPY_ENV_HOME/marker\""}), 200);
    let card3 = f.card();
    f.request(
        "PUT",
        &format!("/api/cards/{card3}/environment"),
        json!({"environment_id":id}),
        200,
    );
    run_card(&f.api().controller, &card3, &policy(command, false)).unwrap();
    assert_ne!(f.build()["revision"], build["revision"]);
    assert!(transcript(&f.api().controller, &card3).contains("marker:ready-updated:count:2"));
}

fn wait_running(f: &Fixture) -> String {
    let deadline = Instant::now() + TEST_WAIT;
    loop {
        if let Some(name) = f.running().into_iter().next() {
            return name;
        }
        assert!(Instant::now() < deadline, "container did not start");
        std::thread::sleep(Duration::from_millis(75));
    }
}

#[test]
fn offline_runtime_is_non_root_limited_and_stop_removes_the_container() {
    if !docker_ready() {
        return;
    }
    let f = Fixture::new();
    let (_, path) = f.setup(
        json!({"name":"Locked", "image":ALPINE}),
        json!({"offline":true,"sandbox":{"network":"host"}}),
    );
    f.request("POST", &format!("{path}/rebuild"), json!({}), 200);
    let card = f.card();
    let cmd = r#"set -e
        test "$(id -u)" != 0
        test ! -S /var/run/docker.sock
        test ! -e /sys/class/net/eth0
        if touch "$ENTROPY_ENV_HOME/should-fail" 2>/dev/null; then exit 11; fi
        touch /tmp/okay
        printf 'started\n' > /tmp/ready
        sleep 80 & wait"#;
    let controller = f.api().controller.clone();
    let child_card = card.clone();
    let join = std::thread::spawn(move || run_card(&controller, &child_card, &policy(cmd, false)));
    let name = wait_running(&f);
    let inspect: Value = serde_json::from_str(&docker(&["container", "inspect", &name])).unwrap();
    let host = &inspect[0]["HostConfig"];
    assert_eq!(host["NetworkMode"], "none");
    assert_eq!(host["Privileged"], false);
    assert_eq!(host["ReadonlyRootfs"], true);
    assert_eq!(host["NanoCpus"], 2_000_000_000u64);
    assert_eq!(host["Memory"], 2_147_483_648u64);
    assert_eq!(host["PidsLimit"], 256);
    assert_eq!(host["LogConfig"]["Type"], "none");
    assert_ne!(inspect[0]["Config"]["User"], "0:0");
    let ready = Instant::now() + TEST_WAIT;
    while !Command::new("docker")
        .args(["container", "exec", &name, "test", "-f", "/tmp/ready"])
        .output()
        .unwrap()
        .status
        .success()
    {
        assert!(
            Instant::now() < ready,
            "policy checks did not reach the blocking command"
        );
        std::thread::sleep(Duration::from_millis(40));
    }
    let session = f
        .api()
        .controller
        .sessions
        .card_sessions(&card)
        .unwrap()
        .pop()
        .unwrap();
    f.request(
        "POST",
        &format!("/api/sessions/{session}/inject"),
        json!({"kind":"stop"}),
        201,
    );
    assert_ne!(join.join().unwrap().unwrap().status, "review");
    assert!(f
        .objects(&["container", "ls", "-a", "--format", "{{.Names}}"])
        .is_empty());
}

fn verifier_reached_ready(f: &Fixture) -> bool {
    f.running().into_iter().any(|name| {
        Command::new("docker")
            .args(["container", "exec", &name, "test", "-f", "/tmp/ready"])
            .output()
            .unwrap()
            .status
            .success()
    })
}

// Best-effort stop of a card's session. Used when a run must be abandoned so
// the worker exits and releases its environment container before the fixture
// is cleaned up, instead of racing fixture teardown against a live container.
fn stop_card_session(f: &Fixture, card: &str) {
    if let Ok(mut sessions) = f.api().controller.sessions.card_sessions(card) {
        if let Some(session) = sessions.pop() {
            let _ = f.api().handle(
                "POST",
                &format!("/api/sessions/{session}/inject"),
                &json!({"kind":"stop"}).to_string(),
            );
        }
    }
}

#[test]
fn stop_interrupts_the_verifier_before_worker_handoff() {
    if !docker_ready() {
        return;
    }
    let f = Fixture::new();
    let (_, path) = f.setup(
        json!({"name":"Slow candidate", "image":ALPINE}),
        json!({"verification_command":"if grep -qx after answer.txt; then touch /tmp/ready; sleep 90; else exit 1; fi"}),
    );
    f.request("POST", &format!("{path}/rebuild"), json!({}), 200);
    let card = f.card();
    let controller = f.api().controller.clone();
    let card_id = card.clone();
    let join = std::thread::spawn(move || run_card(&controller, &card_id, &policy("true", true)));
    // Allow slow container preparation, but report an early exit immediately.
    let deadline = Instant::now() + Duration::from_secs(120);
    while !verifier_reached_ready(&f) {
        if join.is_finished() {
            panic!(
                "worker exited before verifier readiness: {:?}",
                join.join().unwrap()
            );
        }
        if Instant::now() >= deadline {
            stop_card_session(&f, &card);
            let exit_deadline = Instant::now() + TEST_WAIT;
            while !join.is_finished() && Instant::now() < exit_deadline {
                std::thread::sleep(Duration::from_millis(50));
            }
            panic!(
                "verifier readiness timed out; worker stopped: {}",
                join.is_finished()
            );
        }
        std::thread::sleep(Duration::from_millis(60));
    }
    let session = f
        .api()
        .controller
        .sessions
        .card_sessions(&card)
        .unwrap()
        .pop()
        .unwrap();
    let worker = f
        .api()
        .controller
        .lifecycle
        .run_for_card(&card)
        .unwrap()
        .unwrap();
    assert!(worker.terminal.is_none());
    f.request(
        "POST",
        &format!("/api/sessions/{session}/inject"),
        json!({"kind":"stop"}),
        201,
    );
    let outcome = join.join().unwrap().unwrap();
    assert_eq!(outcome.checks["regression"], "not_run", "{outcome:?}");
    assert_eq!(
        f.api()
            .controller
            .lifecycle
            .get(&worker.id)
            .unwrap()
            .unwrap()
            .terminal,
        Some(harness::lifecycle::TerminalKind::Blocked)
    );
    assert!(f.running().is_empty());
}

#[test]
fn stored_secrets_are_runtime_only_and_redacted() {
    if !docker_ready() {
        return;
    }
    let f = Fixture::new();
    let secret = "m90-private-line-9fe72\nlast-line-with-trailing-newline\n";
    f.secret(secret);
    f.setup(
        json!({"name":"With secret","image":ALPINE,
        "secrets":{"TEST_SECRET":"m90-token"},
        "setup":"test -z \"${TEST_SECRET+x}\"; echo no-secret-during-setup"}),
        json!({"local_only":true,"sandbox":{"network":"host"}}),
    );
    let card = f.card();
    let command =
        r#"test ! -e /sys/class/net/eth0 && test -n "$TEST_SECRET" && printf '%s' "$TEST_SECRET""#;
    run_card(&f.api().controller, &card, &policy(command, false)).unwrap();
    let transcript = transcript(&f.api().controller, &card);
    assert!(transcript.contains("[REDACTED]"), "{transcript}");
    assert!(!transcript.contains("m90-private-line-9fe72"));
    let build = f.build();
    assert!(build["log"]
        .as_str()
        .unwrap()
        .contains("no-secret-during-setup"));
    assert!(!build.to_string().contains("m90-private-line-9fe72"));
    let name = format!(
        "entropy-env-{}-{}-image",
        f.owner,
        build["key"].as_str().unwrap()
    );
    for args in [
        ["image", "history", "--no-trunc", name.as_str()].as_slice(),
        ["image", "inspect", name.as_str()].as_slice(),
    ] {
        let image = docker(args);
        assert!(!image.contains("m90-private-line-9fe72"));
        assert!(!image.contains("TEST_SECRET="));
    }
}

// This helper runs only in the child test binary, which the parent kills
// without running any destructors.
#[test]
fn orphan_worker() {
    if let (Ok(state), Ok(card)) = (
        std::env::var("M90_ORPHAN_STATE"),
        std::env::var("M90_ORPHAN_CARD"),
    ) {
        let ctrl = Controller::open_fixture(Path::new(&state), 1).unwrap();
        run_card(&ctrl, &card, &policy("sleep 90", false)).unwrap();
    }
}

#[test]
fn restart_reaps_containers_after_controller_dies() {
    if !docker_ready() {
        return;
    }
    let mut f = Fixture::new();
    let (_, path) = f.setup(json!({"name":"Crash","image":ALPINE}), json!({}));
    f.request("POST", &format!("{path}/rebuild"), json!({}), 200);
    let state = f.state.clone();
    let card = f.card();
    if !state.join("sessions.db").is_file() {
        drop(f.api.take());
    }
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "orphan_worker"])
        .env("M90_ORPHAN_STATE", &state)
        .env("M90_ORPHAN_CARD", &card)
        .spawn()
        .unwrap();
    let name = wait_running(&f);
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(f
        .objects(&["container", "ls", "-a", "--format", "{{.Names}}"])
        .contains(&name));
    // Only a controller that is alone on the state recovers.
    drop(f.api.take());
    let _restart = Controller::open_fixture(&state, 1).unwrap();
    assert!(f
        .objects(&["container", "ls", "-a", "--format", "{{.Names}}"])
        .is_empty());
}

#[test]
fn tracked_dockerfile_builds_only_when_network_policy_allows_it() {
    if !docker_ready() {
        return;
    }
    let f = Fixture::new();
    f.repo.write(
        "Dockerfile",
        &format!("FROM {ALPINE}\nCOPY answer.txt /from-dockerfile\n"),
    );
    f.repo.git_ok(&["add", "Dockerfile"]);
    f.repo.git_ok(&["commit", "-qm", "add Dockerfile"]);
    let (_, path) = f.setup(
        json!({"name":"Dockerfile test","dockerfile":"Dockerfile"}),
        json!({}),
    );
    f.request("POST", &format!("{path}/rebuild"), json!({}), 400);
    assert!(f.build()["log"]
        .as_str()
        .unwrap()
        .contains("Dockerfile builds need network permission"));
    f.request(
        "PATCH",
        &format!("/api/projects/{}/settings", f.project),
        json!({"sandbox":{"network":"host"}}),
        200,
    );
    f.request("POST", &format!("{path}/rebuild"), json!({}), 200);
    let card = f.card();
    let command = r#"if grep -qx before /from-dockerfile; then echo dockerfile-copy-worked; fi"#;
    run_card(&f.api().controller, &card, &policy(command, false)).unwrap();
    let output = transcript(&f.api().controller, &card);
    assert!(output.contains("dockerfile-copy-worked"), "{output}");
}

#[cfg(target_os = "linux")]
#[test]
fn resource_guard_cancels_standalone_dockerfile_build_and_plugin() {
    if !docker_ready() {
        return;
    }
    let f = Fixture::new();
    f.repo.write(
        "Dockerfile",
        &format!(
            "FROM {ALPINE}\nRUN sleep 18 && echo {}\n",
            uuid::Uuid::new_v4()
        ),
    );
    f.repo.git_ok(&["add", "Dockerfile"]);
    f.repo.git_ok(&["commit", "-qm", "add slow Dockerfile"]);
    let (_, path) = f.setup(
        json!({"name":"Slow build","dockerfile":"Dockerfile"}),
        json!({"sandbox":{"network":"host"}}),
    );
    let controller = f.api().controller.clone();
    let owner = controller
        .auth
        .setup_owner("docker-cancel", "fixture-password")
        .unwrap()
        .unwrap();
    let run = std::thread::spawn(move || {
        Api::new(controller).handle("POST", &format!("{path}/rebuild"), "{}")
    });
    let get_build = || f.request("GET", "/api/resources", Value::Null, 200)["resources"][0].clone();
    let until = Instant::now() + TEST_WAIT;
    let ticket = loop {
        if let Some(ticket) = get_build()["holders"].as_array().unwrap().first() {
            break ticket["id"].as_str().unwrap().to_owned();
        }
        assert!(
            Instant::now() < until && !run.is_finished(),
            "Dockerfile did not start"
        );
        std::thread::sleep(Duration::from_millis(30));
    };
    let environment_dir = f.state.join("environments");
    let plugin = loop {
        if let Some(process) = std::fs::read_dir("/proc")
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .find(|path| {
                std::fs::read(path.join("cmdline")).is_ok_and(|bytes| {
                    let mut argv = bytes.split(|byte| *byte == 0);
                    argv.next()
                        .is_some_and(|program| program.ends_with(b"/docker-buildx"))
                        && argv.any(|arg| arg == environment_dir.as_os_str().as_encoded_bytes())
                })
            })
        {
            break process;
        }
        assert!(
            Instant::now() < until && !run.is_finished(),
            "Buildx plugin not found"
        );
        std::thread::sleep(Duration::from_millis(30));
    };
    let stat = std::fs::read_to_string(plugin.join("stat")).unwrap();
    let group: u32 = stat
        .rsplit_once(") ")
        .unwrap()
        .1
        .split_whitespace()
        .nth(2)
        .unwrap()
        .parse()
        .unwrap();
    let (code, body) = f.api().handle_with_auth(
        "POST",
        &format!("/api/resources/tickets/{ticket}/cancel"),
        "{}",
        Some(&owner.token),
    );
    assert_eq!(code, 200, "{body}");
    let until = Instant::now() + TEST_WAIT;
    while !run.is_finished() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(30));
    }
    assert!(run.is_finished(), "canceled build did not exit");
    let (code, body) = run.join().unwrap();
    assert_eq!(code, 400, "{body}");
    assert!(body.contains("Resource ticket canceled"), "{body}");
    assert!(
        !std::fs::read_to_string(plugin.join("stat"))
            .is_ok_and(|stat| { !stat.rsplit_once(") ").unwrap().1.starts_with("Z ") }),
        "Buildx plugin still running after cancel"
    );
    assert_ne!(
        group,
        unsafe { libc::getpgrp() as u32 },
        "build and plugin were not isolated in a dedicated process group"
    );
    assert!(get_build()["holders"].as_array().unwrap().is_empty());
}
