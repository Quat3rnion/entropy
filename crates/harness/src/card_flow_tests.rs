//! One card from Triage to a merged commit, driven only by the timer sweeps.
//!
//! All external parts are fixtures: loopback model endpoints, a bare
//! repository as the remote, and fake `ssh` and `glab` programs. The test runs
//! itself again as a child process, so PATH and TMPDIR do not change in the
//! parent test process.
#![cfg(unix)]

use crate::agents::{AgentDefinition, AgentScope};
use crate::board::CardStatus;
use crate::controller::Controller;
use crate::fixture::DisposableRepo;
use crate::model_routing::{ModelRoute, ModelTarget};
use crate::profiles::ProfileConfig;
use crate::provider_config::{AuthSource, ProviderKind};
use crate::server::Api;
use crate::sessions::SessionStatus;
use chrono::{DateTime, Duration, Utc};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use tiny_http::{Response, Server};

// The experiment publication tests reuse this module's forge fixture.
#[cfg(target_os = "linux")]
#[path = "experiments/publication_tests.rs"]
mod experiment_publication;

const FIXTURE_ENV: &str = "CARD_FLOW_FIXTURE";
const ORIGIN: &str = "ssh://git@git.space.home:2222/Quaternion/entropy.git";
const BEFORE: &str = "pub const VALUE: u32 = 7;\n";
const AFTER: &str = "pub const VALUE: u32 = 8;\n";
/// Fails on the base revision and on every tree without the edit.
const VERIFY: &str = "grep -q 'VALUE: u32 = 8' src/lib.rs";
/// The controller-owned ref of the fixture's destination.
fn merged_ref() -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest("gitlab\ngit.space.home\nQuaternion/entropy");
    let digest: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    format!("refs/entropy/merged/{digest}/main")
}

const FAKE_SSH: &str = r#"#!/usr/bin/env python3
"""Record the SSH arguments, then serve the Git command from a local bare repository."""
import json, os, shlex, sys
from pathlib import Path
root = Path(__file__).resolve().parent
args = sys.argv[1:]
with (root / "ssh.log").open("a") as log:
    log.write(json.dumps(args) + "\n")
if "-p" not in args or args[args.index("-p") + 1] != "2222":
    sys.exit(255)  # Port 22 on this host does not answer.
if (root / "fetch-down").exists() and "git-upload-pack" in args[-1]:
    sys.exit(255)
program, path = shlex.split(args[-1])
assert args[-2] == "git@git.space.home" and path == "/Quaternion/entropy.git", args
assert program in ("git-upload-pack", "git-receive-pack"), args
os.execvp("git", ["git", program.removeprefix("git-"), str(root / "remote.git")])
"#;

/// A GitLab project with `merge` as its merge method. A merge makes a real
/// merge commit in the bare repository and moves `main`.
const FAKE_GLAB: &str = r#"#!/usr/bin/env python3
"""The GitLab API calls that publish and merge one merge request."""
import json, os, subprocess, sys
from pathlib import Path
from urllib.parse import parse_qs, unquote, urlsplit
root = Path(__file__).resolve().parent
args = sys.argv[1:]
with (root / "glab.log").open("a") as log:
    log.write(json.dumps(args) + "\n")
assert args[:3] == ["api", "--hostname", "git.space.home"], args
endpoint = urlsplit(args[3])
path = unquote(endpoint.path)
query = parse_qs(endpoint.query)
project = "projects/Quaternion/entropy"
method = args[args.index("--method") + 1] if "--method" in args else "GET"
fields = dict(a.split("=", 1) for i, a in enumerate(args) if args[i - 1] in ("-f", "-F"))
identity = dict(os.environ, GIT_AUTHOR_NAME="GitLab", GIT_AUTHOR_EMAIL="gitlab@example.invalid",
                GIT_COMMITTER_NAME="GitLab", GIT_COMMITTER_EMAIL="gitlab@example.invalid")

def git(*command):
    return subprocess.check_output(
        ["git", "-C", str(root / "remote.git"), *command], text=True, env=identity).strip()

created = root / "created"
merged = root / "merged"

def merge_request():
    branch = created.read_text()
    head = git("rev-parse", f"refs/heads/{branch}")
    phase = root / "pipeline"
    status = phase.read_text() if phase.exists() else "running"
    return {"iid": 7, "sha": head, "source_branch": branch, "target_branch": "main",
            "source_project_id": 1, "target_project_id": 1, "project_id": 1,
            "draft": False, "state": "merged" if merged.exists() else "opened",
            "detailed_merge_status": "mergeable",
            "merge_commit_sha": merged.read_text() if merged.exists() else None,
            "squash_commit_sha": None,
            "head_pipeline": None if status == "none" else {"id": 81, "sha": head, "status": status}}

mr_path = f"{project}/merge_requests"
if path == project and method == "GET":
    reply = {"id": 1, "merge_method": "merge", "squash_option": "default_off"}
elif path == f"{project}/repository/branches/main" and method == "GET":
    reply = {"commit": {"id": git("rev-parse", "refs/heads/main")}}
elif path == mr_path and method == "GET":
    found = created.exists() and query["source_branch"] == [created.read_text()]
    reply = [merge_request()] if found else []
elif path == mr_path and method == "POST":
    assert not created.exists(), "duplicate merge request"
    assert fields["target_branch"] == "main" and not fields["title"].startswith("Draft:"), args
    created.write_text(fields["source_branch"])
    reply = merge_request()
elif path == f"{mr_path}/7" and method == "GET":
    reply = merge_request()
elif path == f"{project}/pipelines/81/jobs" and method == "GET":
    reply = [{"name": "test", "status": merge_request()["head_pipeline"]["status"],
              "web_url": "https://git.space.home/Quaternion/entropy/-/jobs/91"}]
elif path == f"{mr_path}/7/merge" and method == "PUT":
    mr = merge_request()
    assert not merged.exists(), "duplicate merge"
    assert mr["head_pipeline"]["status"] == "success", "merge without a green pipeline"
    assert fields["sha"] == mr["sha"] and fields["squash"] == "false", args
    target = git("rev-parse", "refs/heads/main")
    tree = git("merge-tree", "--write-tree", target, mr["sha"])
    commit = git("commit-tree", tree, "-p", target, "-p", mr["sha"], "-m", "Merge branch")
    git("update-ref", "refs/heads/main", commit, target)
    merged.write_text(commit)
    reply = merge_request()
else:
    raise AssertionError(args)
print(json.dumps(reply))
"#;

#[test]
fn a_card_ships_from_triage_to_a_merged_commit() {
    in_fake_forge("a_card_ships_from_triage_to_a_merged_commit", ship_one_card);
}

#[test]
fn a_named_required_job_that_did_not_run_stops_the_merge() {
    in_fake_forge(
        "a_named_required_job_that_did_not_run_stops_the_merge",
        refuse_without_the_required_job,
    );
}

/// Run `body` in a child process that finds the fake `ssh` and `glab` first.
fn in_fake_forge(name: &str, body: fn(&Path)) {
    if let Some(dir) = std::env::var_os(FIXTURE_ENV) {
        let dir = Path::new(&dir);
        body(dir);
        std::fs::write(dir.join("finished"), "").unwrap();
        return;
    }
    let test = format!("card_flow_tests::{name}");
    for program in ["git", "sh", "python3"] {
        let found = Command::new("sh")
            .args(["-c", &format!("command -v {program}")])
            .output()
            .expect("this test needs `sh` on PATH");
        assert!(
            found.status.success(),
            "this test needs `{program}` on PATH"
        );
    }
    // Everything, including the child's scratch root, is under this directory.
    let scratch = DisposableRepo::new("card-flow");
    let bin = scratch.root.join("bin");
    let tmp = scratch.root.join("tmp");
    for dir in [&bin, &tmp] {
        std::fs::create_dir_all(dir).unwrap();
    }
    for (name, script) in [("ssh", FAKE_SSH), ("glab", FAKE_GLAB)] {
        let path = bin.join(name);
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = std::env::join_paths(
        std::iter::once(bin.clone())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &test, "--nocapture"])
        .env("PATH", path)
        .env("TMPDIR", &tmp)
        .env(FIXTURE_ENV, &bin)
        .status()
        .unwrap();
    assert!(
        status.success(),
        "the card flow failed; see the output above"
    );
    assert!(
        bin.join("finished").exists(),
        "the child process did not run {test}"
    );
}

/// A loopback OpenAI-compatible endpoint that records every request.
struct Model {
    server: Arc<Server>,
    requests: Arc<Mutex<Vec<Value>>>,
}

impl Model {
    fn serve(reply: impl Fn(usize) -> Value + Send + 'static) -> Self {
        let server = Arc::new(Server::http("127.0.0.1:0").unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (listener, seen) = (server.clone(), requests.clone());
        std::thread::spawn(move || {
            for mut request in listener.incoming_requests() {
                let mut body = String::new();
                request.as_reader().read_to_string(&mut body).unwrap();
                let n = {
                    let mut seen = seen.lock().unwrap();
                    seen.push(serde_json::from_str(&body).unwrap_or(Value::Null));
                    seen.len() - 1
                };
                let body = json!({
                    "choices": [{"message": reply(n), "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 11, "completion_tokens": 7}
                });
                let _ = request.respond(Response::from_string(body.to_string()));
            }
        });
        Self { server, requests }
    }

    fn requests(&self) -> Vec<Value> {
        self.requests.lock().unwrap().clone()
    }

    /// Route `key` to this endpoint and return the provider ID.
    fn route(&self, c: &Controller, project: Option<&str>, key: &str, model: &str) -> String {
        let provider = c
            .providers
            .create(
                model,
                ProviderKind::Local,
                model,
                Some(&format!("http://{}/v1", self.server.server_addr())),
                AuthSource::None,
            )
            .unwrap();
        c.routes
            .upsert(&ModelRoute {
                key: key.into(),
                project_id: project.map(str::to_owned),
                primary: ModelTarget {
                    provider_id: provider.id.clone(),
                    model: model.into(),
                },
                fallbacks: vec![],
            })
            .unwrap();
        provider.id
    }
}

impl Drop for Model {
    fn drop(&mut self) {
        self.server.unblock();
    }
}

fn request(api: &Api, method: &str, path: &str, body: Value) -> Value {
    let (status, text) = api.handle_with_auth(method, path, &body.to_string(), None);
    assert!((200..300).contains(&status), "{method} {path}: {text}");
    serde_json::from_str(&text).unwrap()
}

fn kinds(c: &Controller, card: &str) -> Vec<String> {
    let events = c.board.events(card).unwrap();
    events.into_iter().map(|event| event.kind).collect()
}

fn dump(c: &Controller, card: &str) -> String {
    let events = c.board.events(card).unwrap();
    let lines: Vec<_> = events
        .iter()
        .map(|event| format!("{} {}", event.kind, event.detail))
        .collect();
    format!(
        "card is {:?}\n{}",
        c.board.card(card).unwrap().status,
        lines.join("\n")
    )
}

#[track_caller]
fn assert_stage(c: &Controller, card: &str, status: CardStatus, events: &[&str]) {
    let actual = c.board.card(card).unwrap().status;
    assert_eq!(actual, status, "{}", dump(c, card));
    let recorded = kinds(c, card);
    for event in events {
        assert!(
            recorded.iter().any(|kind| kind == event),
            "missing event {event}: {}",
            dump(c, card)
        );
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = DisposableRepo::wrap(dir.to_path_buf()).git(args);
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn json_lines(path: PathBuf) -> Vec<Vec<String>> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn event(c: &Controller, card: &str, kind: &str) -> Value {
    let events = c.board.events(card).unwrap();
    let found = events.iter().find(|event| event.kind == kind);
    let found = found.unwrap_or_else(|| panic!("missing event {kind}: {}", dump(c, card)));
    serde_json::from_str(&found.detail).unwrap()
}

/// A configured project with one new card in Triage, and its fake services.
struct Flow {
    api: Api,
    repo: DisposableRepo,
    bare: PathBuf,
    base: String,
    card: String,
    reviewer_profile: String,
    triage: Model,
    worker: Model,
    reviewer: Model,
}

impl Flow {
    fn new(dir: &Path) -> Self {
        // The enrolled local checkout and its remote.
        let repo = DisposableRepo::new("card-flow-checkout");
        repo.write("src/lib.rs", BEFORE);
        repo.git_ok(&["add", "."]);
        repo.git_ok(&["commit", "-qm", "fixture"]);
        repo.git_ok(&["branch", "-M", "main"]);
        let bare = dir.join("remote.git");
        repo.git_ok(&["clone", "-q", "--bare", ".", bare.to_str().unwrap()]);
        repo.git_ok(&["remote", "add", "origin", ORIGIN]);
        let base = repo.head();

        let triage = Model::serve(|_| {
            let plan = json!({"kind": "single", "specification": {
                "goal": "Raise the value",
                "approach": "Edit src/lib.rs",
                "acceptance_checks": ["VALUE is 8."]
            }});
            json!({"role": "assistant", "content": plan.to_string()})
        });
        let worker = Model::serve(|n| {
            if n == 0 {
                let arguments =
                    json!({"path": "src/lib.rs", "old_string": "= 7", "new_string": "= 8"})
                        .to_string();
                json!({"role": "assistant", "content": null, "tool_calls": [{
                    "id": "edit", "type": "function",
                    "function": {"name": "attributed_edit", "arguments": arguments}
                }]})
            } else {
                json!({"role": "assistant", "content": "VALUE is now 8."})
            }
        });
        let reviewer = Model::serve(|_| {
            let verdict = json!({"decision": "approve", "rationale": "Verified.", "findings": []});
            json!({"role": "assistant", "content": verdict.to_string()})
        });

        let controller = Controller::open_fixture(&Controller::scratch("card-flow"), 1).unwrap();
        let api = Api::new(Arc::new(controller));
        let c = &api.controller;
        let project = c.board.create_project("Card flow").unwrap().id;
        let located = request(
            &api,
            "POST",
            &format!("/api/projects/{project}/location"),
            json!({"directory": repo.root, "record_origin": true}),
        );
        assert_eq!(located["git_url"], ORIGIN, "{located}");
        assert_eq!(located["default_branch"], "main", "{located}");

        triage.route(c, None, "orchestrator", "triage-fixture");
        worker.route(c, Some(&project), "worker", "worker-fixture");
        reviewer.route(c, Some(&project), "independent", "review-fixture");
        c.agents
            .upsert(&AgentDefinition {
                name: "independent".into(),
                soul_md: String::new(),
                system_prompt: "Check the change.".into(),
                model: String::new(),
                planner_model: None,
                editor_model: None,
                tool_allow: vec![],
                scope: AgentScope::Project(project.clone()),
            })
            .unwrap();
        let reviewer_profile = c
            .save_profile(
                &project,
                None,
                ProfileConfig {
                    name: "Independent".into(),
                    agent: Some("independent".into()),
                    ..Default::default()
                },
            )
            .unwrap()
            .id;
        request(
            &api,
            "PATCH",
            &format!("/api/projects/{project}/settings"),
            json!({
                "auto_triage": true,
                "auto_dispatch": true,
                "auto_review_profile": reviewer_profile,
                "verification_command": VERIFY,
                "publish_policy": "auto_merge",
                "sandbox": {"mode": "off"},
            }),
        );
        let settings = c.board.project_settings(&project).unwrap();
        assert_eq!(settings.sandbox.mode, crate::sandbox::Mode::Off);
        assert!(settings.auto_review_binding.is_some());

        let card = c
            .board
            .create_triage_card(&project, "Raise the value", "Set VALUE to 8", 0)
            .unwrap()
            .id;
        Self {
            api,
            repo,
            bare,
            base,
            card,
            reviewer_profile,
            triage,
            worker,
            reviewer,
        }
    }

    fn publication(&self) -> Value {
        let path = format!("/api/cards/{}/publish", self.card);
        request(&self.api, "GET", &path, Value::Null)
    }

    /// Create one more card and return the revision its worktree starts from.
    fn next_card_base(&self, override_base: Option<&str>) -> String {
        let c = &self.api.controller;
        let project = c.board.card(&self.card).unwrap().project_id;
        let card = c.board.create_card(&project, "Next", "", 0, &[]).unwrap();
        if let Some(base) = override_base {
            request(
                &self.api,
                "PUT",
                &format!("/api/cards/{}/execution", card.id),
                json!({"worktree": true, "base_branch": base, "revision": 0}),
            );
        }
        let record = c.card_worktree(&card.id).unwrap();
        git(
            Path::new(record["path"].as_str().unwrap()),
            &["rev-parse", "HEAD"],
        )
    }

    fn remote_main(&self) -> String {
        git(&self.bare, &["rev-parse", "refs/heads/main"])
    }

    /// Drive the card with the timer sweeps until its merge request is open.
    /// Returns the sealed candidate revision and the publication clock.
    fn open_merge_request(&self) -> (String, DateTime<Utc>) {
        let Self {
            api,
            repo,
            bare,
            base,
            reviewer_profile,
            triage,
            worker,
            reviewer,
            ..
        } = self;
        let c = &api.controller;
        let card = self.card.clone();
        // Triage: one pass admits one card and sends one model request.
        c.sweep_auto_triage().unwrap();
        assert_stage(
            c,
            &card,
            CardStatus::Todo,
            &[
                "auto_triage.claimed",
                "card.specified",
                "auto_triage.single",
            ],
        );
        assert_eq!(triage.requests().len(), 1);
        assert!(c.board.attempts(&card).unwrap().is_empty());

        // Work: one pass promotes Todo to Ready, reserves the slot, runs both
        // model turns and verifies the candidate.
        c.sweep_auto_work().unwrap();
        assert_stage(
            c,
            &card,
            CardStatus::Review,
            &[
                "card.promoted",
                "attempt.reserved",
                "card.dispatched",
                "card.review",
            ],
        );
        assert_eq!(worker.requests().len(), 2, "{}", dump(c, &card));
        let attempts = c.board.attempts(&card).unwrap();
        assert_eq!(attempts.len(), 1, "{}", dump(c, &card));
        let review = request(
            &api,
            "GET",
            &format!("/api/cards/{card}/review/comments"),
            Value::Null,
        );
        let checks = &review["checks"];
        assert_eq!(checks["regression"], "passed", "{review}");
        assert_eq!(checks["base"], "failed", "{review}");
        // The shared tree is the card worktree, which holds the edit.
        assert_eq!(checks["shared_tree"], "passed", "{review}");
        assert_eq!(checks["base_revision"], base.as_str(), "{review}");
        let candidate = checks["candidate_revision"].as_str().unwrap().to_owned();
        assert!(
            candidate.len() == 40 && candidate.bytes().all(|b| b.is_ascii_hexdigit()),
            "{candidate}"
        );
        assert_eq!(repo.read("src/lib.rs"), BEFORE);
        let admission = c
            .board
            .autonomous_review_admission(&card)
            .unwrap()
            .unwrap_or_else(|| panic!("no review admission: {}", dump(c, &card)));

        // Review: one pass sends one model request and records the verdict.
        c.sweep_auto_review().unwrap();
        assert_stage(
            c,
            &card,
            CardStatus::Review,
            &["auto_review.finished", "review.publish_requested"],
        );
        assert_eq!(reviewer.requests().len(), 1);
        let sessions = c.sessions.list(None).unwrap();
        let review_sessions: Vec<_> = sessions.iter().filter(|s| s.is_auto_review()).collect();
        assert_eq!(review_sessions.len(), 1);
        assert_eq!(&review_sessions[0].profile_id, reviewer_profile);
        assert_eq!(review_sessions[0].status, SessionStatus::Completed);
        assert_ne!(review_sessions[0].id, admission.implementer_session);
        let implementer = c
            .sessions
            .get(&admission.implementer_session)
            .unwrap()
            .unwrap();
        assert_ne!(&implementer.profile_id, reviewer_profile);
        assert_eq!(admission.candidate_revision, candidate);

        assert_eq!(self.publication()["state"], "requested");
        // Publication advances one durable step for each due poll, and the next
        // poll is 5 seconds later. Pass 1 pushes and opens the merge request.
        let start = Utc::now();
        c.sweep_publications(start + Duration::seconds(1)).unwrap();
        assert_eq!(
            self.publication()["state"],
            "pr_open",
            "{}",
            self.publication()
        );
        assert_eq!(self.publication()["number"], 7);
        // While the forge works, the card is parked on a `waiting_on_forge` block.
        assert_stage(c, &card, CardStatus::Blocked, &["card.blocked"]);
        let branch = self.publication()["branch"].as_str().unwrap().to_owned();
        assert_eq!(
            git(bare, &["rev-parse", &format!("refs/heads/{branch}")]),
            candidate
        );
        (candidate, start)
    }
}

fn ship_one_card(dir: &Path) {
    let flow = Flow::new(dir);
    let (candidate, start) = flow.open_merge_request();
    let Flow {
        api,
        repo,
        bare,
        base,
        triage,
        worker,
        reviewer,
        ..
    } = &flow;
    let c = &api.controller;
    let card = flow.card.clone();
    // No operator step: the card has no completion contract.
    assert!(!kinds(c, &card)
        .iter()
        .any(|k| k == "completion.contract_set"));

    // Pass 2: GitLab has no pipeline for the head yet. Pass 3: it runs.
    // Neither can merge.
    for (seconds, pipeline) in [(10, "none"), (20, "running")] {
        std::fs::write(dir.join("pipeline"), pipeline).unwrap();
        c.sweep_publications(start + Duration::seconds(seconds))
            .unwrap();
        let state = flow.publication();
        assert_eq!(state["state"], "waiting_on_checks", "{pipeline}: {state}");
        assert_eq!(&flow.remote_main(), base, "{pipeline}");
        assert_stage(
            c,
            &card,
            CardStatus::Blocked,
            &["publish.waiting_on_checks"],
        );
    }
    // Pass 4 sees the green pipeline, merges and observes the merge.
    let before_merge = json_lines(dir.join("ssh.log")).len();
    std::fs::write(dir.join("pipeline"), "success").unwrap();
    c.sweep_publications(start + Duration::seconds(30)).unwrap();
    let merged = flow.publication();
    assert_eq!(merged["state"], "merged", "{merged}");
    assert_stage(
        c,
        &card,
        CardStatus::Done,
        &[
            "publish.pr_open",
            "publish.waiting_on_checks",
            "publish.merged",
            "card.done",
        ],
    );
    assert!(
        merged["check_details"]
            .as_array()
            .unwrap()
            .iter()
            .any(|check| check["name"] == "test" && check["status"] == "success"),
        "{merged}"
    );

    // Later timer ticks must not replay an effect or a model request.
    c.sweep_auto_triage().unwrap();
    c.sweep_auto_work().unwrap();
    c.sweep_auto_review().unwrap();
    c.sweep_publications(start + Duration::seconds(600))
        .unwrap();
    assert_eq!(triage.requests().len(), 1, "{:#?}", triage.requests());
    assert_eq!(worker.requests().len(), 2, "{:#?}", worker.requests());
    assert_eq!(reviewer.requests().len(), 1, "{:#?}", reviewer.requests());
    assert_eq!(c.board.attempts(&card).unwrap().len(), 1);
    assert_eq!(c.board.card(&card).unwrap().status, CardStatus::Done);
    for event in c.board.events(&card).unwrap() {
        let bad = ["needs_", "fail", "stopped", "recurrence", "dependency_wait"]
            .iter()
            .any(|word| event.kind.contains(word))
            || event.detail.contains("needs_operator");
        // The only permitted block is the normal wait for the forge.
        let blocked = event.kind == "card.blocked"
            && serde_json::from_str::<Value>(&event.detail).unwrap()["kind"] != "waiting_on_forge";
        assert!(!bad && !blocked, "{}", dump(c, &card));
    }

    // The remote: a merge commit whose second parent is the sealed candidate.
    let head = git(bare, &["rev-parse", "refs/heads/main"]);
    assert_eq!(merged["merge_commit"], head.as_str(), "{merged}");
    assert_eq!(&git(bare, &["rev-parse", "main^1"]), base);
    assert_eq!(git(bare, &["rev-parse", "main^2"]), candidate);
    assert_eq!(git(bare, &["show", "main:src/lib.rs"]), AFTER.trim());

    let ssh = json_lines(dir.join("ssh.log"));
    assert!(ssh
        .iter()
        .any(|args| args.last().unwrap().starts_with("git-receive-pack")));
    for args in &ssh {
        for option in [
            "/dev/null",
            "-oBatchMode=yes",
            "-oStrictHostKeyChecking=yes",
            "-oForwardAgent=no",
            "2222",
        ] {
            assert!(args.iter().any(|arg| arg == option), "{option}: {args:?}");
        }
    }
    let writes: Vec<_> = json_lines(dir.join("glab.log"))
        .into_iter()
        .filter(|args| args.iter().any(|arg| arg == "--method"))
        .collect();
    assert_eq!(writes.len(), 2, "one open and one merge: {writes:?}");

    // The controller ref and the clean local `main` follow the merge.
    assert_eq!(git(&repo.root, &["rev-parse", &merged_ref()]), head);
    assert_eq!(
        git(&repo.root, &["rev-parse", "refs/heads/main"]),
        head,
        "{}",
        dump(c, &card)
    );
    assert_eq!(repo.read("src/lib.rs"), AFTER);
    assert_eq!(git(&repo.root, &["status", "--porcelain"]), "");
    // The fetch used the enrolled SSH port; the loop above checks its options.
    assert!(ssh[before_merge..]
        .iter()
        .any(|args| args.last().unwrap().starts_with("git-upload-pack")));
    assert_eq!(
        event(c, &card, "publish.base_updated")["tip"],
        head.as_str()
    );

    // The next card starts from the merge commit.
    assert_eq!(flow.next_card_base(None), head);
    // An override base branch ignores the controller ref.
    repo.git_ok(&["branch", "pinned", base]);
    assert_eq!(&flow.next_card_base(Some("pinned")), base);

    println!("{}", dump(c, &card));
}

/// Merge the open request with `prepare` applied to the enrolled checkout first.
/// Returns the flow and the merge commit on the remote.
fn merge_with(dir: &Path, prepare: impl FnOnce(&Flow)) -> (Flow, String) {
    let flow = Flow::new(dir);
    let (_, start) = flow.open_merge_request();
    prepare(&flow);
    std::fs::write(dir.join("pipeline"), "success").unwrap();
    let c = &flow.api.controller;
    c.sweep_publications(start + Duration::seconds(10)).unwrap();
    assert_eq!(flow.publication()["state"], "merged");
    assert_stage(c, &flow.card, CardStatus::Done, &["publish.merged"]);
    let head = flow.remote_main();
    (flow, head)
}

fn keep_dirty_checkout(dir: &Path) {
    let edit = "pub const VALUE: u32 = 100; // operator\n";
    let (flow, head) = merge_with(dir, |flow| flow.repo.write("src/lib.rs", edit));
    let c = &flow.api.controller;
    assert_eq!(
        git(&flow.repo.root, &["rev-parse", "refs/heads/main"]),
        flow.base
    );
    assert_eq!(flow.repo.read("src/lib.rs"), edit);
    assert_eq!(
        git(&flow.repo.root, &["status", "--porcelain"]),
        "M src/lib.rs"
    );
    let kept = event(c, &flow.card, "publish.base_kept");
    assert!(
        kept["reason"].as_str().unwrap().contains("tracked files"),
        "{kept}"
    );
    assert_eq!(kept["new_cards_start_from"], merged_ref(), "{kept}");
    assert_eq!(flow.next_card_base(None), head);
}

fn keep_diverged_branch(dir: &Path) {
    let mut local = String::new();
    let (flow, head) = merge_with(dir, |flow| {
        flow.repo.write("local.txt", "operator work\n");
        flow.repo.git_ok(&["add", "."]);
        flow.repo.git_ok(&["commit", "-qm", "local only"]);
        local = flow.repo.head();
    });
    let c = &flow.api.controller;
    assert_eq!(
        git(&flow.repo.root, &["rev-parse", "refs/heads/main"]),
        local
    );
    assert_eq!(git(&flow.repo.root, &["rev-parse", &merged_ref()]), head);
    let kept = event(c, &flow.card, "publish.base_kept");
    assert!(
        kept["reason"]
            .as_str()
            .unwrap()
            .contains("not in the merged"),
        "{kept}"
    );
    assert_eq!(kept["new_cards_start_from"], "main", "{kept}");
    assert_eq!(flow.next_card_base(None), local);
}

fn move_branch_that_is_not_checked_out(dir: &Path) {
    let (flow, head) = merge_with(dir, |flow| {
        flow.repo.git_ok(&["switch", "-qc", "feature"]);
        flow.repo.write("src/lib.rs", "// uncommitted\n");
    });
    assert_eq!(
        git(&flow.repo.root, &["rev-parse", "refs/heads/main"]),
        head
    );
    assert_eq!(git(&flow.repo.root, &["rev-parse", "HEAD"]), flow.base);
    assert_eq!(
        git(&flow.repo.root, &["symbolic-ref", "HEAD"]),
        "refs/heads/feature"
    );
    assert_eq!(flow.repo.read("src/lib.rs"), "// uncommitted\n");
    let c = &flow.api.controller;
    assert_eq!(
        event(c, &flow.card, "publish.base_updated")["tip"],
        head.as_str()
    );
    assert_eq!(flow.next_card_base(None), head);
}

fn survive_a_failed_fetch(dir: &Path) {
    let (flow, head) = merge_with(dir, |_| {
        std::fs::write(dir.join("fetch-down"), "").unwrap();
    });
    let c = &flow.api.controller;
    let merged = flow.publication();
    assert_eq!(merged["merge_commit"], head.as_str(), "{merged}");
    assert!(merged["reason"].is_null(), "{merged}");
    assert!(!DisposableRepo::wrap(flow.repo.root.clone())
        .git(&["rev-parse", "--verify", &merged_ref()])
        .status
        .success());
    assert_eq!(
        git(&flow.repo.root, &["rev-parse", "refs/heads/main"]),
        flow.base
    );
    let failed = event(c, &flow.card, "publish.base_fetch_failed");
    assert!(!failed["reason"].as_str().unwrap().is_empty(), "{failed}");
    // No retry loop: a later sweep does not fetch again.
    let calls = json_lines(dir.join("ssh.log")).len();
    c.sweep_publications(Utc::now() + Duration::seconds(600))
        .unwrap();
    assert_eq!(json_lines(dir.join("ssh.log")).len(), calls);
    assert_eq!(flow.next_card_base(None), flow.base);
}

#[test]
fn a_dirty_enrolled_checkout_is_left_alone_after_a_merge() {
    in_fake_forge(
        "a_dirty_enrolled_checkout_is_left_alone_after_a_merge",
        keep_dirty_checkout,
    );
}

#[test]
fn a_diverged_default_branch_is_left_alone_after_a_merge() {
    in_fake_forge(
        "a_diverged_default_branch_is_left_alone_after_a_merge",
        keep_diverged_branch,
    );
}

#[test]
fn a_default_branch_that_is_not_checked_out_moves_after_a_merge() {
    in_fake_forge(
        "a_default_branch_that_is_not_checked_out_moves_after_a_merge",
        move_branch_that_is_not_checked_out,
    );
}

#[test]
fn a_failed_fetch_after_a_merge_changes_nothing() {
    in_fake_forge(
        "a_failed_fetch_after_a_merge_changes_nothing",
        survive_a_failed_fetch,
    );
}

#[test]
fn a_project_without_a_forge_keeps_the_old_card_base() {
    let repo = DisposableRepo::new("card-flow-local");
    let base = repo.head();
    repo.git_ok(&["branch", "-M", "main"]);
    let c = Controller::open_fixture(&Controller::scratch("card-flow"), 1).unwrap();
    let project = c.board.create_project("Local").unwrap().id;
    crate::git_projects::locate(&c.board, &project, repo.root.to_str().unwrap()).unwrap();
    // A stray ref of the controller name must not matter without a forge.
    repo.git_ok(&["switch", "-qc", "other"]);
    repo.write("other.txt", "x\n");
    repo.git_ok(&["add", "."]);
    repo.git_ok(&["commit", "-qm", "other"]);
    repo.git_ok(&["update-ref", &merged_ref(), "HEAD"]);
    let card = c.board.create_card(&project, "Local", "", 0, &[]).unwrap();
    let record = c.card_worktree(&card.id).unwrap();
    assert_eq!(record["base_branch"], "main", "{record}");
    let path = PathBuf::from(record["path"].as_str().unwrap());
    assert_eq!(git(&path, &["rev-parse", "HEAD"]), base);
}

/// The project moves to another checkout between the fetch and the follow-up.
fn move_project_during_the_fetch(dir: &Path) {
    let other = dir.join("other");
    let (flow, _) = merge_with(dir, |flow| {
        flow.repo
            .git_ok(&["clone", "-q", ".", other.to_str().unwrap()]);
        git(&other, &["remote", "set-url", "origin", ORIGIN]);
        let c = flow.api.controller.clone();
        let project = c.board.card(&flow.card).unwrap().project_id;
        let other = other.clone();
        crate::forge::merged_base::hooks::AFTER_FETCH.set(Some(Box::new(move || {
            crate::git_projects::locate(&c.board, &project, other.to_str().unwrap()).unwrap();
        })));
    });
    assert_eq!(git(&other, &["rev-parse", "refs/heads/main"]), flow.base);
    assert_eq!(git(&other, &["for-each-ref", "refs/entropy/merged"]), "");
    assert_eq!(
        git(&flow.repo.root, &["rev-parse", "refs/heads/main"]),
        flow.base
    );
    assert_eq!(
        git(&flow.repo.root, &["for-each-ref", "refs/entropy/merged"]),
        ""
    );
    let failed = event(
        &flow.api.controller,
        &flow.card,
        "publish.base_fetch_failed",
    );
    assert!(
        failed["reason"].as_str().unwrap().contains("changed"),
        "{failed}"
    );
}

#[test]
fn a_project_that_moves_during_the_follow_up_is_left_alone() {
    in_fake_forge(
        "a_project_that_moves_during_the_follow_up_is_left_alone",
        move_project_during_the_fetch,
    );
}

/// A sweep that runs while the fetch is in flight does not start a dependent.
fn sweep_during_the_fetch(dir: &Path) {
    let next = Arc::new(Mutex::new(String::new()));
    let seen = Arc::new(Mutex::new(None));
    let (flow, head) = merge_with(dir, |flow| {
        let c = flow.api.controller.clone();
        let project = c.board.card(&flow.card).unwrap().project_id;
        let card = c
            .board
            .create_card(&project, "Next", "", 0, &[])
            .unwrap()
            .id;
        request(
            &flow.api,
            "PUT",
            &format!("/api/cards/{card}/execution"),
            json!({"worktree": true, "revision": 0}),
        );
        c.board.ready(&card).unwrap();
        c.board.link(&flow.card, &card).unwrap();
        *next.lock().unwrap() = card.clone();
        let seen = seen.clone();
        crate::forge::merged_base::hooks::BEFORE_FETCH.set(Some(Box::new(move || {
            c.sweep_auto_work().unwrap();
            *seen.lock().unwrap() = Some((
                c.board.card(&card).unwrap().status,
                c.board.attempts(&card).unwrap().len(),
                c.forge.worktree_get(&card).unwrap().map(|row| row.2),
            ));
        })));
    });
    let seen = seen.lock().unwrap().clone().unwrap();
    assert_eq!(seen, (CardStatus::Ready, 0, None));
    let c = &flow.api.controller;
    let card = next.lock().unwrap().clone();
    c.sweep_auto_work().unwrap();
    let path = c.forge.worktree_get(&card).unwrap().unwrap().0;
    assert_eq!(
        git(Path::new(&path), &["merge-base", "HEAD", &head]),
        head,
        "{}",
        dump(c, &card)
    );
}

#[test]
fn a_dependent_card_waits_for_the_post_merge_fetch() {
    in_fake_forge(
        "a_dependent_card_waits_for_the_post_merge_fetch",
        sweep_during_the_fetch,
    );
}

/// A contract names a pipeline job that the pipeline does not have. A green
/// pipeline is then not enough to merge.
fn refuse_without_the_required_job(dir: &Path) {
    let flow = Flow::new(dir);
    let c = &flow.api.controller;
    request(
        &flow.api,
        "POST",
        &format!("/api/cards/{}/contract", flow.card),
        json!({"checks": ["regression", "lint"]}),
    );
    let (_, start) = flow.open_merge_request();
    std::fs::write(dir.join("pipeline"), "success").unwrap();
    c.sweep_publications(start + Duration::seconds(10)).unwrap();
    let state = flow.publication();
    assert_eq!(state["state"], "failed", "{state}");
    assert!(
        state["reason"].as_str().unwrap().contains("lint"),
        "{state}"
    );
    assert_eq!(flow.remote_main(), flow.base);
    assert_stage(c, &flow.card, CardStatus::Review, &["publish.failed"]);
}
