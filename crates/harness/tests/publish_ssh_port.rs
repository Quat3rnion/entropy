//! Publication to a self-hosted GitLab whose SSH port is not 22, and the
//! operator action that records a located checkout's origin as `git_url`.

use chrono::{Duration, Utc};
use harness::agent::{InferenceRouter, ModelResponse, ScriptedModel, ToolCall};
use harness::card_run::{run_card, CardRunPolicy};
use harness::controller::Controller;
use harness::fixture::DisposableRepo;
use harness::server::Api;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;

const ORIGIN: &str = "ssh://git@git.space.home:2222/Quaternion/entropy.git";

fn request(api: &Api, method: &str, path: &str, body: Value) -> (u16, Value) {
    let (status, body) = api.handle_with_auth(method, path, &body.to_string(), None);
    (status, serde_json::from_str(&body).unwrap())
}

/// A located local checkout with `origin`, as an operator enrolls it.
fn enrolled(origin: Option<&str>) -> (Api, DisposableRepo, String) {
    let repo = DisposableRepo::new("ssh-port");
    repo.write(
        "Cargo.toml",
        "[package]\nname = \"port-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    repo.write("src/lib.rs", "pub const VALUE: u32 = 7;\n");
    repo.git_ok(&["add", "."]);
    repo.git_ok(&["commit", "-qm", "fixture"]);
    repo.git_ok(&["branch", "-M", "main"]);
    if let Some(origin) = origin {
        repo.git_ok(&["remote", "add", "origin", origin]);
    }
    let controller = Controller::open_fixture(&Controller::scratch("ssh-port"), 1).unwrap();
    let project = controller.board.create_project("publication").unwrap().id;
    harness::git_projects::locate(&controller.board, &project, repo.root.to_str().unwrap())
        .unwrap();
    (Api::new(Arc::new(controller)), repo, project)
}

fn record_origin(api: &Api, project: &str, directory: &Path) -> (u16, Value) {
    request(
        api,
        "POST",
        &format!("/api/projects/{project}/location"),
        json!({"directory": directory, "record_origin": true}),
    )
}

#[test]
fn operator_records_the_origin_of_a_located_checkout() {
    let (api, repo, project) = enrolled(Some(ORIGIN));
    assert_eq!(
        api.controller.board.project(&project).unwrap().git_url,
        None
    );
    // The operator's checkout can sit on a feature branch at this time.
    repo.git_ok(&["switch", "-qc", "feature"]);
    let (status, body) = record_origin(&api, &project, &repo.root);
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["git_url"], ORIGIN);
    assert_eq!(body["default_branch"], "main", "{body}");
    let stored = api.controller.board.project(&project).unwrap();
    assert_eq!(stored.git_url.as_deref(), Some(ORIGIN));
}

#[test]
fn origin_recording_refuses_unusable_or_ambiguous_origins() {
    let refused = |origin: Option<&str>, setup: &[&str]| {
        let (api, repo, project) = enrolled(origin);
        if !setup.is_empty() {
            repo.git_ok(setup);
        }
        let (status, body) = record_origin(&api, &project, &repo.root);
        assert_eq!(status, 400, "{origin:?} {setup:?}: {body}");
        let stored = api.controller.board.project(&project).unwrap();
        assert_eq!(stored.git_url, None, "{origin:?} {setup:?}");
    };
    refused(None, &[]);
    refused(Some("https://user:secret@git.space.home/g/p.git"), &[]);
    refused(Some("ssh://git:secret@git.space.home:2222/g/p.git"), &[]);
    refused(Some("ssh://git@-oProxyCommand:2222/g/p.git"), &[]);
    refused(Some("ssh://git@git.space.home:99999/g/p.git"), &[]);
    refused(Some("https://git.space.home:8443/g/p.git"), &[]);
    refused(Some("git@codeberg.org:owner/repository.git"), &[]);
    // A rewrite makes the stored URL differ from the URL that Git uses.
    refused(
        Some(ORIGIN),
        &[
            "config",
            "url.ssh://git@other.example/.insteadOf",
            "ssh://git@git.space.home:2222/",
        ],
    );
    refused(
        Some(ORIGIN),
        &[
            "config",
            "--add",
            "remote.origin.url",
            "ssh://git@git.space.home:2222/other/project.git",
        ],
    );
}

#[cfg(unix)]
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
program, path = shlex.split(args[-1])
assert args[-2] == "git@git.space.home" and path == "/Quaternion/entropy.git", args
assert program in ("git-upload-pack", "git-receive-pack"), args
os.execvp("git", ["git", program.removeprefix("git-"), str(root / "remote.git")])
"#;

#[cfg(unix)]
const FAKE_GLAB: &str = r#"#!/usr/bin/env python3
"""The GitLab API calls that open one merge request."""
import json, subprocess, sys
from pathlib import Path
from urllib.parse import parse_qs, unquote, urlsplit
root = Path(__file__).resolve().parent
args = sys.argv[1:]
assert args[:3] == ["api", "--hostname", "git.space.home"], args
endpoint = urlsplit(args[3])
path = unquote(endpoint.path)
project = "projects/Quaternion/entropy"
created = root / "created"
if path == f"{project}/repository/branches/main":
    reply = {"commit": {"id": (root / "base").read_text()}}
else:
    if "--method" in args:
        fields = dict(a.split("=", 1) for i, a in enumerate(args) if args[i - 1] in ("-f", "-F"))
        created.write_text(fields["source_branch"])
    branch = created.read_text() if created.exists() else ""
    head = subprocess.check_output(
        ["git", "-C", str(root / "remote.git"), "rev-parse", f"refs/heads/{branch}"], text=True
    ).strip() if branch else ""
    mr = {"iid": 7, "sha": head, "source_branch": branch, "target_branch": "main",
          "source_project_id": 1, "target_project_id": 1, "project_id": 1,
          "draft": True, "state": "opened", "head_pipeline": None}
    if path == f"{project}/merge_requests" and "--method" not in args:
        reply = [mr] if branch and parse_qs(endpoint.query)["source_branch"] == [branch] else []
    else:
        assert path in (f"{project}/merge_requests", f"{project}/merge_requests/7"), args
        reply = mr
print(json.dumps(reply))
"#;

#[test]
#[cfg(unix)]
fn gitlab_cli_pushes_over_the_origin_ssh_port() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    // Confine the fake CLIs' PATH to a child process of this test.
    if let Some(dir) = std::env::var_os("SSH_PORT_CLI_FIXTURE") {
        publish_through_fake_clis(Path::new(&dir));
        return;
    }
    let scratch = DisposableRepo::new("ssh-port-cli");
    let dir = &scratch.root;
    for (name, script) in [("ssh", FAKE_SSH), ("glab", FAKE_GLAB)] {
        let path = dir.join(name);
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = std::env::join_paths(
        std::iter::once(dir.clone())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let status = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "gitlab_cli_pushes_over_the_origin_ssh_port",
            "--nocapture",
        ])
        .env("PATH", path)
        .env("SSH_PORT_CLI_FIXTURE", dir)
        .status()
        .unwrap();
    assert!(status.success());
}

fn publish_through_fake_clis(dir: &Path) {
    let (api, repo, project) = enrolled(Some(ORIGIN));
    let bare = dir.join("remote.git");
    repo.git_ok(&["clone", "-q", "--bare", ".", bare.to_str().unwrap()]);
    std::fs::write(dir.join("base"), repo.head()).unwrap();
    let (status, body) = record_origin(&api, &project, &repo.root);
    assert_eq!(status, 200, "{body}");
    let (status, body) = request(
        &api,
        "PATCH",
        &format!("/api/projects/{project}/settings"),
        json!({"publish_policy": "draft_pr"}),
    );
    assert_eq!(status, 200, "{body}");
    let card = api
        .controller
        .board
        .create_card(&project, "Update fixture", "Check the result", 1, &[])
        .unwrap()
        .id;
    let edit = json!({"path": "src/lib.rs", "old_string": "= 7", "new_string": "= 8"});
    let run = run_card(
        &api.controller,
        &card,
        &CardRunPolicy {
            router_builder: Some(Box::new(move || {
                InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
                    ModelResponse::ToolCalls(vec![ToolCall {
                        id: "edit".into(),
                        name: "attributed_edit".into(),
                        arguments: edit.clone(),
                    }]),
                    ModelResponse::Text("updated fixture".into()),
                ]))])
            })),
            ..CardRunPolicy::default()
        },
    )
    .unwrap();
    assert_eq!(run.status, "review", "{run:?}");
    let sha = run.checks["candidate_revision"].as_str().unwrap();
    let (status, body) = request(
        &api,
        "POST",
        &format!("/api/cards/{card}/review/approve"),
        json!({"publish_policy": "draft_pr"}),
    );
    assert_eq!(status, 200, "{body}");
    api.controller
        .sweep_publications(Utc::now() + Duration::seconds(1))
        .unwrap();
    let (status, state) = request(
        &api,
        "GET",
        &format!("/api/cards/{card}/publish"),
        Value::Null,
    );
    assert_eq!(status, 200, "{state}");
    assert_eq!(state["state"], "pr_open", "{state}");

    let log = std::fs::read_to_string(dir.join("ssh.log")).unwrap();
    let calls: Vec<Vec<String>> = log
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(calls
        .iter()
        .any(|args| args.last().unwrap().starts_with("git-receive-pack")));
    for args in &calls {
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
    let branch = format!("refs/heads/{}", state["branch"].as_str().unwrap());
    let head = DisposableRepo::wrap(bare.clone()).git(&["rev-parse", &branch]);
    assert_eq!(String::from_utf8_lossy(&head.stdout).trim(), sha);
}
