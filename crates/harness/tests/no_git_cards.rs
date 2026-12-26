//! Cards run in a project folder without Git: a plain folder, a repository
//! without a commit and a subfolder of a repository.

use harness::agent::{
    AgentError, InferenceRoute, InferenceRouter, ModelAdapter, ModelMessage, ModelResponse,
    ScriptedModel, ToolCall,
};
use harness::board::CardStatus;
use harness::card_run::{run_card, CardRunOutcome, CardRunPolicy};
use harness::controller::Controller;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// The limit of a wait for something that must come.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);
const KINDS: [&str; 3] = ["plain", "unborn", "subfolder"];

fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@localhost"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

struct Env {
    c: Arc<Controller>,
    api: harness::server::Api,
    project: String,
    dir: PathBuf,
    kind: &'static str,
}

fn env(kind: &'static str, name: &str) -> Env {
    let base = Controller::scratch(&format!("nogit-{kind}-{name}"));
    let dir = base.join("work");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("backup.sh"), "echo old\n").unwrap();
    match kind {
        "unborn" => {
            git(&dir, &["init", "-q"]);
        }
        "subfolder" => {
            git(&base, &["init", "-q"]);
            std::fs::write(base.join("top.txt"), "top\n").unwrap();
            git(&base, &["add", "top.txt"]);
            git(&base, &["commit", "-qm", "base"]);
        }
        "git" => {
            git(&dir, &["init", "-q"]);
            git(&dir, &["add", "."]);
            git(&dir, &["commit", "-qm", "base"]);
        }
        _ => {}
    }
    let mut controller =
        Controller::open_fixture(&Controller::scratch(&format!("nogit-c-{kind}-{name}")), 2)
            .unwrap();
    controller.explorer = harness::fs::FileExplorer::new(vec![base.canonicalize().unwrap()]);
    let c = Arc::new(controller);
    let project = c.board.create_project("demo").unwrap().id;
    let api = harness::server::Api::new(c.clone());
    let (status, body) = api.handle(
        "POST",
        &format!("/api/projects/{project}/location"),
        &json!({ "directory": dir }).to_string(),
    );
    assert_eq!(status, 200, "{kind}: enroll: {body}");
    Env {
        c,
        api,
        project,
        dir,
        kind,
    }
}

impl Env {
    fn card(&self, title: &str) -> String {
        let id = self
            .c
            .board
            .create_card(&self.project, title, "Do the work.", 3, &[])
            .unwrap()
            .id;
        self.c.board.ready(&id).unwrap();
        id
    }

    fn check(&self, command: &str) {
        let mut settings = self.c.board.project_settings(&self.project).unwrap();
        settings.verification_command = Some(command.into());
        self.c
            .board
            .set_project_settings(&self.project, &settings)
            .unwrap();
    }

    fn run(&self, card: &str, responses: Vec<ModelResponse>) -> CardRunOutcome {
        run_card(&self.c, card, &policy(responses))
            .unwrap_or_else(|error| panic!("{}: run: {error}", self.kind))
    }

    fn reviewed(&self, card: &str, responses: Vec<ModelResponse>) -> CardRunOutcome {
        let outcome = self.run(card, responses);
        assert_eq!(outcome.status, "review", "{}: {outcome:?}", self.kind);
        outcome
    }

    fn review(&self, card: &str) -> Value {
        let (status, body) =
            self.api
                .handle("GET", &format!("/api/cards/{card}/review/comments"), "");
        assert_eq!(status, 200, "{body}");
        serde_json::from_str(&body).unwrap()
    }

    fn patch(&self, card: &str) -> String {
        self.review(card)["patch"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    }

    /// The operator's approval, as the web client sends it.
    fn approve(&self, card: &str) {
        let review = self.review(card);
        let (status, body) = match review["attempt_id"].as_str() {
            Some(attempt) => {
                assert_eq!(review["publish_policy"], "patch_only", "{review}");
                self.api.handle(
                    "POST",
                    &format!("/api/cards/{card}/review/approve"),
                    &json!({"attempt_id": attempt}).to_string(),
                )
            }
            None => self
                .api
                .handle("POST", &format!("/api/cards/{card}/done"), "{}"),
        };
        assert_eq!(status, 200, "{}: approve: {body}", self.kind);
        assert_eq!(self.c.board.card(card).unwrap().status, CardStatus::Done);
    }

    /// The controller never initializes or commits in the folder.
    fn assert_untouched_git(&self) {
        match self.kind {
            "plain" => assert!(!self.dir.join(".git").exists()),
            "unborn" => assert_eq!(git(&self.dir, &["rev-list", "--all"]), ""),
            _ => {
                assert!(!self.dir.join(".git").exists());
                assert_eq!(
                    git(&self.dir, &["rev-list", "--count", "--all"]).trim(),
                    "1"
                );
            }
        }
    }
}

fn policy(responses: Vec<ModelResponse>) -> CardRunPolicy {
    CardRunPolicy {
        router_builder: Some(Box::new(move || {
            InferenceRouter::new(vec![Box::new(ScriptedModel::new(responses.clone()))])
        })),
        ..Default::default()
    }
}

/// Keeps what the model received.
struct Recorded(Arc<Mutex<String>>);

impl ModelAdapter for Recorded {
    fn route(&self) -> InferenceRoute {
        InferenceRoute::Scripted
    }

    fn infer(&self, messages: &[ModelMessage]) -> Result<ModelResponse, AgentError> {
        *self.0.lock().unwrap() = format!("{messages:?}");
        Ok(text("Finished."))
    }
}

fn call(name: &str, arguments: Value) -> ModelResponse {
    ModelResponse::ToolCalls(vec![ToolCall {
        id: uuid::Uuid::new_v4().to_string(),
        name: name.into(),
        arguments,
    }])
}

fn shell(command: &str) -> ModelResponse {
    call("managed_shell", json!({ "command": command }))
}

fn text(value: &str) -> ModelResponse {
    ModelResponse::Text(value.into())
}

fn edit(old: &str, new: &str) -> ModelResponse {
    call(
        "attributed_edit",
        json!({"path":"backup.sh","old_string":old,"new_string":new}),
    )
}

fn edits() -> Vec<ModelResponse> {
    vec![
        edit("echo old", "echo new"),
        call(
            "attributed_edit",
            json!({"path":"added.txt","after":"added\n"}),
        ),
        text("Changed the script."),
    ]
}

#[test]
fn a_shell_only_administration_card_reaches_approval() {
    for kind in KINDS {
        let e = env(kind, "ops");
        let card = e.card("Check the backup");
        let outcome = e.reviewed(
            &card,
            vec![shell("cat backup.sh"), text("Checked. The script runs.")],
        );
        assert_eq!(outcome.checks["regression"], "not_run", "{kind}");
        assert_eq!(outcome.checks["workspace"], "folder", "{kind}");
        assert_eq!(e.patch(&card), "", "{kind}");
        e.approve(&card);
        e.assert_untouched_git();
    }
}

#[test]
fn a_change_card_without_file_changes_needs_the_reminder_and_command_evidence() {
    for kind in KINDS {
        let e = env(kind, "nochange");
        let card = e.card("Fix the backup script");
        let claim = "NO_CHANGE: commands - repaired the script on the server, it exits 0 now";
        e.reviewed(
            &card,
            vec![shell("cat backup.sh"), text("Repaired."), text(claim)],
        );
        e.approve(&card);

        // A statement alone is not done.
        let card = e.card("Fix the backup script again");
        let outcome = e.run(&card, vec![text("Repaired."), text("Repaired.")]);
        assert_eq!(outcome.status, "blocked", "{kind}: {outcome:?}");
        assert!(
            outcome
                .error
                .as_deref()
                .unwrap()
                .contains("no attributed edits"),
            "{kind}: {outcome:?}"
        );
    }
}

#[test]
fn review_shows_changed_and_new_files_before_and_after() {
    for kind in KINDS {
        let e = env(kind, "edit");
        let card = e.card("Fix the backup script");
        let outcome = e.reviewed(&card, edits());
        assert_eq!(outcome.checks["regression"], "not_run", "{kind}");
        let patch = e.patch(&card);
        for line in ["-echo old", "+echo new", "+added", "b/added.txt"] {
            assert!(patch.contains(line), "{kind}: {line}: {patch}");
        }
        e.approve(&card);
        assert_eq!(
            std::fs::read_to_string(e.dir.join("backup.sh")).unwrap(),
            "echo new\n"
        );
        e.assert_untouched_git();
    }
}

#[test]
fn review_shows_a_file_that_a_command_changed() {
    let e = env("plain", "shellwrite");
    let card = e.card("Check the backup");
    let generator = call(
        "managed_shell",
        json!({"command": "echo noted > note.txt", "allowed": ["note.txt"]}),
    );
    e.reviewed(&card, vec![generator, text("Noted.")]);
    assert!(e.dir.join("note.txt").exists());
    assert!(e.patch(&card).contains("+noted"), "{}", e.patch(&card));
}

#[test]
fn checks_run_in_the_folder_and_a_failed_check_can_be_retried() {
    for kind in KINDS {
        let e = env(kind, "checks");
        e.check("test -f added.txt && grep -q newer backup.sh");
        let card = e.card("Fix the backup script");
        let failed = e.run(&card, edits());
        assert_eq!(failed.status, "blocked", "{kind}: {failed:?}");
        assert_eq!(failed.checks["regression"], "failed", "{kind}: {failed:?}");
        assert_eq!(failed.checks["base"], "not_run", "{kind}");

        e.c.board.unblock_card(&card).unwrap();
        let passed = e.reviewed(
            &card,
            vec![edit("echo new", "echo newer"), text("Retried.")],
        );
        assert_eq!(passed.checks["regression"], "passed", "{kind}: {passed:?}");
        assert_eq!(passed.checks["workspace"], "folder", "{kind}");
        assert!(
            passed.checks["notice"]
                .as_str()
                .unwrap()
                .contains("not in a clean copy"),
            "{kind}: {passed:?}"
        );
        // The review holds the changes of both attempts.
        let patch = e.patch(&card);
        for line in ["-echo old", "+echo newer", "b/added.txt"] {
            assert!(patch.contains(line), "{kind}: {line}: {patch}");
        }
        e.approve(&card);
        e.assert_untouched_git();
    }
}

#[test]
fn a_second_card_waits_only_while_the_first_one_runs() {
    for kind in KINDS {
        let e = env(kind, "two");
        let first = e.card("Fix the backup script");
        let second = e.card("Check the backup");
        let (c, id, dir) = (e.c.clone(), first.clone(), e.dir.clone());
        let running = std::thread::spawn(move || {
            run_card(
                &c,
                &id,
                &policy(vec![
                    edit("echo old", "echo new"),
                    shell("touch started; while [ ! -f go ]; do sleep 0.05; done"),
                    text("Done."),
                ]),
            )
        });
        wait_for(&dir.join("started"));
        let waiting = e.run(&second, vec![text("Checked.")]);
        assert_eq!(
            waiting.status, "waiting_for_checkout",
            "{kind}: {waiting:?}"
        );
        std::fs::write(e.dir.join("go"), "").unwrap();
        let outcome = running.join().unwrap().unwrap();
        assert_eq!(outcome.status, "review", "{kind}: {outcome:?}");
        // The unapproved changes of the first card do not hold the second one.
        e.reviewed(&second, vec![shell("cat backup.sh"), text("Checked.")]);
        e.approve(&second);
        e.approve(&first);
    }
}

fn wait_for(path: &Path) {
    let deadline = std::time::Instant::now() + TEST_WAIT;
    while !path.exists() {
        assert!(std::time::Instant::now() < deadline, "no {path:?}");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[test]
fn a_stopped_card_does_not_hold_the_folder() {
    for kind in KINDS {
        let e = env(kind, "stop");
        let card = e.card("Check the backup");
        let (c, id, dir) = (e.c.clone(), card.clone(), e.dir.clone());
        let stopper = std::thread::spawn(move || {
            wait_for(&dir.join("started"));
            c.block_card(&id, harness::board::BlockKind::NeedsInput, "stop")
                .unwrap();
        });
        let outcome = e.run(&card, vec![shell("touch started; sleep 3"), text("Done.")]);
        stopper.join().unwrap();
        assert_eq!(
            outcome.card_state,
            CardStatus::Blocked,
            "{kind}: {outcome:?}"
        );
        let next = e.card("Check the backup again");
        e.reviewed(&next, vec![shell("cat backup.sh"), text("Checked.")]);
    }
}

#[test]
fn a_saved_worktree_choice_falls_back_to_the_folder_and_says_so_once() {
    let e = env("unborn", "worktree");
    let card = e.card("Check the backup");
    let (status, body) = e.api.handle(
        "PUT",
        &format!("/api/cards/{card}/execution"),
        &json!({"worktree": true, "revision": 0}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    e.check("false");
    e.run(&card, vec![text("Checked.")]);
    e.c.board.unblock_card(&card).unwrap();
    e.check("true");
    e.reviewed(&card, vec![text("Checked.")]);
    let said =
        e.c.board
            .events(&card)
            .unwrap()
            .iter()
            .filter(|event| event.detail.contains("not in a separate worktree"))
            .count();
    assert_eq!(said, 1);
}

#[test]
fn functions_that_need_git_say_so_and_name_the_way_out() {
    for kind in KINDS {
        let e = env(kind, "needs");
        let card = e.card("Check the backup");
        let (status, body) = e
            .api
            .handle("GET", &format!("/api/cards/{card}/worktree"), "");
        assert_ne!(status, 200, "{body}");
        assert!(
            body.contains("needs a Git repository with a commit"),
            "{body}"
        );
        let (status, body) =
            e.api
                .handle("GET", &format!("/api/projects/{}/settings", e.project), "");
        assert_eq!(status, 200, "{body}");
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap()["git_base"],
            false
        );
    }
}

#[test]
fn a_folder_that_holds_the_whole_computer_is_not_enrolled() {
    let c = Arc::new(Controller::open_fixture(&Controller::scratch("nogit-root"), 1).unwrap());
    let project = c.board.create_project("demo").unwrap().id;
    assert!(harness::git_projects::locate(&c.board, &project, "/").is_err());
}

#[test]
fn an_unreachable_local_server_is_named_with_the_way_to_retry() {
    let e = env("plain", "offline-server");
    let (status, body) = e.api.handle(
        "POST",
        "/api/providers",
        &json!({"name": "local", "kind": "local", "model": "m", "endpoint": "http://127.0.0.1:9", "auth": {"type": "none"}}).to_string(),
    );
    assert!(status == 200 || status == 201, "{body}");
    let card = e.card("Check the backup");
    let outcome = run_card(&e.c, &card, &CardRunPolicy::default()).unwrap();
    let error = outcome.error.clone().unwrap_or_default();
    assert!(error.contains("not reachable"), "{outcome:?}");
    assert!(error.contains("unblock the card"), "{outcome:?}");
}

/// A committed checkout without Rust, below a folder with a Cargo workspace.
#[test]
fn a_project_without_a_manifest_never_gets_the_cargo_default() {
    let base = Controller::scratch("nogit-default-check");
    std::fs::create_dir_all(base.join("src")).unwrap();
    std::fs::write(
        base.join("Cargo.toml"),
        "[package]\nname = \"foreign\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[workspace]\n",
    )
    .unwrap();
    std::fs::write(base.join("src/lib.rs"), "").unwrap();
    for committed in [true, false] {
        let e = env("plain", if committed { "md-git" } else { "md-plain" });
        // Move the folder below the foreign workspace.
        let dir = base.join(if committed { "git" } else { "plain" });
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("README.md"), "# Notes\n").unwrap();
        if committed {
            git(&dir, &["init", "-q"]);
            git(&dir, &["add", "."]);
            git(&dir, &["commit", "-qm", "notes"]);
        }
        harness::git_projects::locate(&e.c.board, &e.project, dir.to_str().unwrap()).unwrap();
        let card = e.card("Check the backup");
        let outcome = e.reviewed(
            &card,
            vec![call("tests", json!({})), text("Checked. No tests here.")],
        );
        assert_eq!(outcome.checks["regression"], "not_run", "{outcome:?}");
        assert!(outcome.checks["command"].is_null(), "{outcome:?}");
        assert!(
            outcome.checks["notice"]
                .as_str()
                .unwrap_or_default()
                .contains("Cargo.toml")
                || !committed,
            "{outcome:?}"
        );
        let said =
            e.c.sessions
                .list(Some(&e.project))
                .unwrap()
                .iter()
                .flat_map(|s| e.c.sessions.transcript(&s.id).unwrap())
                .any(|entry| entry.text.contains("there is no default command"));
        assert!(said, "the tests tool ran a default command");
        e.approve(&card);
        // A configured Cargo command does not take the parent's manifest.
        e.check("cargo test --quiet");
        let card = e.card("Check the backup again");
        let refused = e.run(&card, vec![text("Checked.")]);
        assert_eq!(refused.status, "blocked", "{refused:?}");
        assert_eq!(refused.checks["regression"], "not_run", "{refused:?}");
    }
    assert!(!base.join("target").exists());
}

#[test]
fn a_wait_for_the_operator_holds_the_card_and_the_answer_returns_it_to_ready() {
    let e = env("unborn", "operator");
    e.check("touch checked");
    let card = e.card("Fix the backup script");
    let action = "run `sudo systemctl restart backup` on the server; sudo requires a password";
    let outcome = e.run(
        &card,
        vec![shell("cat backup.sh"), text(&format!("BLOCKED: {action}"))],
    );
    assert_eq!(outcome.status, "waiting_for_operator", "{outcome:?}");
    assert_eq!(outcome.card_state, CardStatus::Blocked);
    assert!(
        outcome.error.as_deref().unwrap().contains("sudo systemctl"),
        "{outcome:?}"
    );
    assert!(!e.dir.join("checked").exists(), "the check ran");
    let (status, body) = e.api.handle("GET", "/api/notifications", "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body.matches("Waiting for the operator").count(),
        1,
        "{body}"
    );
    assert!(body.contains("sudo requires a password"), "{body}");

    let pending =
        e.c.interactions
            .list(harness::interactions::Filter {
                card: Some(&card),
                ..Default::default()
            })
            .unwrap();
    assert_eq!(pending.len(), 1);
    let (status, body) = e.api.handle(
        "POST",
        &format!("/api/interactions/{}/answer", pending[0].id),
        &json!({"answer": {"answers": ["I restarted it"]}}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(e.c.board.card(&card).unwrap().status, CardStatus::Ready);
    let seen = Arc::new(Mutex::new(String::new()));
    let model = seen.clone();
    let next = CardRunPolicy {
        router_builder: Some(Box::new(move || {
            InferenceRouter::new(vec![Box::new(Recorded(model.clone()))])
        })),
        ..Default::default()
    };
    let outcome = run_card(&e.c, &card, &next).unwrap();
    // The card promises a change and this attempt makes none.
    assert_eq!(outcome.status, "blocked", "{outcome:?}");
    let seen = seen.lock().unwrap();
    assert!(
        seen.contains("I restarted it"),
        "no answer in the goal: {seen}"
    );
    assert!(
        seen.contains("notify alone does not hold the card"),
        "{seen}"
    );
}

#[test]
fn a_card_that_runs_its_check_reports_checking() {
    let e = env("plain", "checking");
    let command = "touch started; while [ ! -f go ]; do sleep 0.05; done";
    e.check(command);
    let card = e.card("Check the backup");
    let (c, id) = (e.c.clone(), card.clone());
    let running = std::thread::spawn(move || run_card(&c, &id, &policy(vec![text("Checked.")])));
    wait_for(&e.dir.join("started"));
    let (status, body) = e.api.handle("GET", &format!("/api/cards/{card}"), "");
    std::fs::write(e.dir.join("go"), "").unwrap();
    running.join().unwrap().unwrap();
    assert_eq!(status, 200, "{body}");
    let view: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(view["checking"]["command"], command, "{body}");
}

#[test]
fn a_specialist_card_gets_the_answer_of_the_operator() {
    let e = env("plain", "specialist");
    let (status, body) = e.api.handle(
        "POST",
        &format!("/api/projects/{}/profiles", e.project),
        r#"{"name":"Operations"}"#,
    );
    assert_eq!(status, 201, "{body}");
    let profile: Value = serde_json::from_str(&body).unwrap();
    let card = e.card("Check the backup");
    let (status, body) = e.api.handle(
        "PUT",
        &format!("/api/cards/{card}/profile"),
        &json!({"profile_id": profile["id"]}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let outcome = e.run(&card, vec![text("BLOCKED: unlock the key")]);
    assert_eq!(outcome.status, "waiting_for_operator", "{outcome:?}");
    let pending =
        e.c.interactions
            .list(harness::interactions::Filter {
                card: Some(&card),
                ..Default::default()
            })
            .unwrap();
    let (status, body) = e.api.handle(
        "POST",
        &format!("/api/interactions/{}/answer", pending[0].id),
        &json!({"answer": {"answers": ["It is unlocked"]}}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let seen = Arc::new(Mutex::new(String::new()));
    let model = seen.clone();
    let next = CardRunPolicy {
        router_builder: Some(Box::new(move || {
            InferenceRouter::new(vec![Box::new(Recorded(model.clone()))])
        })),
        ..Default::default()
    };
    run_card(&e.c, &card, &next).unwrap();
    assert!(
        seen.lock().unwrap().contains("It is unlocked"),
        "the answer is lost"
    );
}

fn allowed_shell(command: &str, file: &str) -> ModelResponse {
    call(
        "managed_shell",
        json!({"command": command, "allowed": [file]}),
    )
}

#[test]
fn review_does_not_show_what_somebody_else_changed() {
    let e = env("plain", "others");
    std::fs::write(e.dir.join("theirs.txt"), "one\n").unwrap();
    let card = e.card("Check the backup");
    e.check("false");
    e.run(
        &card,
        vec![
            allowed_shell("echo mine > mine.txt", "mine.txt"),
            text("Done."),
        ],
    );
    // The operator works in the folder between two attempts.
    std::fs::write(e.dir.join("theirs.txt"), "operator\n").unwrap();
    std::fs::write(e.dir.join("mine.txt"), "operator edit\n").unwrap();
    e.c.board.unblock_card(&card).unwrap();
    e.check("true");
    let outcome = e.reviewed(
        &card,
        vec![
            allowed_shell("echo two > theirs.txt", "theirs.txt"),
            text("Done."),
        ],
    );
    let patch = e.patch(&card);
    // The difference of each file starts where the card first changed it.
    assert!(patch.contains("-operator\n+two"), "{patch}");
    assert!(!patch.contains("-one"), "{patch}");
    assert!(!patch.contains("operator edit"), "{patch}");
    assert!(
        !outcome.checks["notice"]
            .as_str()
            .unwrap()
            .contains("between two steps"),
        "{outcome:?}"
    );
}

#[test]
fn a_step_that_did_not_finish_does_not_empty_the_review() {
    for (name, expired) in [("unfinished", false), ("expired", true)] {
        let e = env("plain", name);
        let card = e.card("Fix the backup script");
        e.check("false");
        e.run(&card, vec![edit("echo old", "echo new"), text("Done.")]);
        if expired {
            e.c.checkpoints
                .prune(chrono::Utc::now() + chrono::Duration::days(8))
                .unwrap();
        } else {
            rusqlite::Connection::open(e.c.dir.join("snapshots/checkpoints.db"))
                .unwrap()
                .execute("UPDATE checkpoints SET after_tree=NULL, changed='[]'", [])
                .unwrap();
        }
        e.c.board.unblock_card(&card).unwrap();
        e.check("true");
        let outcome = e.reviewed(&card, vec![edit("echo new", "echo newer"), text("Done.")]);
        assert_eq!(
            outcome.checks["changes"], "incomplete",
            "{name}: {outcome:?}"
        );
        assert!(e.patch(&card).contains("+echo newer"), "{name}");
    }
}

#[test]
fn generated_folders_do_not_use_up_the_snapshot_and_a_full_snapshot_says_so() {
    for (folder, full) in [("node_modules", false), ("data", true)] {
        let e = env("plain", folder);
        std::fs::create_dir_all(e.dir.join(folder)).unwrap();
        for index in 0..34 {
            let file = e.dir.join(folder).join(format!("{index:02}.bin"));
            std::fs::write(file, vec![index as u8; 2 * 1024 * 1024 - 1]).unwrap();
        }
        let card = e.card("Check the backup");
        let outcome = e.reviewed(
            &card,
            vec![
                allowed_shell(
                    "echo noted-by-a-line-that-does-not-fit-any-more > zz.txt",
                    "zz.txt",
                ),
                text("Done."),
            ],
        );
        let notice = outcome.checks["notice"].as_str().unwrap();
        assert_eq!(
            notice.contains("snapshot limit"),
            full,
            "{folder}: {notice}"
        );
        assert_eq!(e.patch(&card).contains("+noted"), !full, "{folder}");
    }
}

#[test]
fn a_folder_with_a_cargo_manifest_uses_the_default_check() {
    let e = env("plain", "rustfolder");
    std::fs::write(
        e.dir.join("Cargo.toml"),
        "[package]\nname = \"folderfix\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[workspace]\n",
    )
    .unwrap();
    std::fs::create_dir_all(e.dir.join("src")).unwrap();
    std::fs::write(e.dir.join("src/lib.rs"), "").unwrap();
    let card = e.card("Check the backup");
    let outcome = e.reviewed(&card, vec![text("Checked.")]);
    assert_eq!(outcome.checks["regression"], "passed", "{outcome:?}");
    assert_eq!(outcome.checks["command"], "cargo test --quiet");
}

#[test]
fn a_plain_folder_must_be_a_project_folder_that_the_picker_offers() {
    let e = env("plain", "roots");
    let location = format!("/api/projects/{}/location", e.project);
    let outside = Controller::scratch("nogit-outside");
    std::fs::create_dir_all(&outside).unwrap();
    for folder in [outside.as_path(), e.c.dir.as_path(), Path::new("/proc")] {
        let (status, body) = e.api.handle(
            "POST",
            &location,
            &json!({ "directory": folder }).to_string(),
        );
        assert_eq!(status, 400, "{folder:?}: {body}");
    }
    assert!(harness::git_projects::locate(&e.c.board, &e.project, "/proc").is_err());
}

#[test]
fn a_subfolder_is_told_to_import_the_repository_root() {
    let e = env("subfolder", "advice");
    let card = e.card("Check the backup");
    let (status, body) = e
        .api
        .handle("GET", &format!("/api/cards/{card}/worktree"), "");
    assert_ne!(status, 200, "{body}");
    assert!(body.contains("import the repository root"), "{body}");
}

#[test]
fn a_candidate_without_a_check_is_not_queued_for_publication() {
    let e = env("git", "publish");
    git(
        &e.dir,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/test/none.git",
        ],
    );
    harness::git_projects::locate_recording_origin(&e.c.board, &e.project, e.dir.to_str().unwrap())
        .unwrap();
    let (status, body) = e.api.handle(
        "PATCH",
        &format!("/api/projects/{}/settings", e.project),
        r#"{"publish_policy":"draft_pr"}"#,
    );
    assert_eq!(status, 200, "{body}");
    let card = e.card("Fix the backup script");
    let outcome = e.reviewed(&card, edits());
    assert_eq!(outcome.checks["unchecked"], true, "{outcome:?}");
    let attempt = e.review(&card)["attempt_id"].clone();
    let (status, body) = e.api.handle(
        "POST",
        &format!("/api/cards/{card}/review/approve"),
        &json!({"attempt_id": attempt, "publish_policy": "draft_pr"}).to_string(),
    );
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("Set a check command"), "{body}");
}

#[test]
fn a_command_that_does_not_run_asks_for_no_permission() {
    use harness::tool_permissions::{PermissionSet, ToolPermission, ToolRule};
    let e = env("plain", "noask");
    let mut set = PermissionSet::new(ToolPermission::Allow);
    set.rules
        .push(ToolRule::legacy("tests", ToolPermission::Ask));
    e.c.permissions.set("worker", &set).unwrap();
    let card = e.card("Check the backup");
    let mut run = policy(vec![call("tests", json!({})), text("No tests here.")]);
    run.approval_wait = Some(std::time::Duration::from_millis(200));
    let outcome = run_card(&e.c, &card, &run).unwrap();
    assert_eq!(outcome.status, "review", "{outcome:?}");
    assert!(e.c.permissions.pending(None).unwrap().is_empty());
}
