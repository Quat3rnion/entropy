//! A check whose workflow run cannot be read does not guide a run.

#![cfg(unix)]

use chrono::{DateTime, TimeDelta, Utc};
use harness::{
    board::CardStatus,
    controller::Controller,
    fixture::DisposableRepo,
    forge_store::{link_payload, ForgeLinkKind},
    server::Api,
};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;

const GH: &str = r#"#!/usr/bin/python3
import json,os,sys
state=json.load(open(os.environ["FAKE_GH_STATE"]))
url=sys.argv[-1]; path=url.split("?")[0]
at=state["at"]; repo="repos/example/project"
def fail(code):
    sys.stdout.write("HTTP/2.0 %d No\r\n\r\n{}"%code)
    why="API rate limit exceeded" if state["run"]=="limit" else "failed"
    sys.stderr.write("gh: %s (HTTP %d)\n"%(why,code)); sys.exit(1)
body=[]
if path=="user": body={"login":"entropy-bot"}
elif "/issues/" in path and path.count("/")==4: body={"id":1,"state":"open","created_at":"2000-01-01T00:00:00Z"}
elif path==repo+"/pulls/17": body={"state":"open","author_association":"OWNER","user":{"login":"owner"},
    "head":{"sha":"a"*40,"ref":"topic","repo":{"full_name":"example/project"}}}
elif path.endswith("/check-runs"):
    body={"check_runs":[{"id":n,"name":"test","status":"completed",
      "conclusion":"failure","completed_at":at,"head_sha":"a"*40,
      "details_url":"https://github.com/example/project/actions/runs/%d/job/6"%n}
      for n in range(5,5+state["checks"])]}
elif path==repo+"/actions/runs":
    if state["list"]!=200: fail(state["list"])
    body={"workflow_runs":[]}
elif "/actions/runs/" in path:
    if state["run"]=="limit": fail(403)
    if isinstance(state["run"],int): fail(state["run"])
    body={"head_repository":{"full_name":state["run"]},"triggering_actor":{"login":"someone"}}
sys.stdout.write("HTTP/2.0 200 OK\r\n\r\n"+json.dumps(body))
"#;

/// The time of the first sweep. A notice is sent once a day, so all sweeps of
/// a test must fall on one date.
fn start() -> DateTime<Utc> {
    let now = Utc::now();
    let later = now + TimeDelta::hours(1);
    if (now + TimeDelta::minutes(30)).date_naive() == now.date_naive() {
        now
    } else {
        later
    }
}

struct Fixture {
    api: Api,
    project: String,
    card: String,
    state: std::path::PathBuf,
    start: DateTime<Utc>,
    at: String,
    _repo: DisposableRepo,
}

impl Fixture {
    fn new(dir: &Path, run: Value, list: u16, checks: u32) -> Self {
        let api = Api::new(Arc::new(Controller::open_fixture(dir, 2).unwrap()));
        let repo = DisposableRepo::new("gh-lookup");
        repo.git_ok(&[
            "remote",
            "add",
            "origin",
            "https://github.com/example/project.git",
        ]);
        let controller = &api.controller;
        let project = controller.board.create_project("lookup").unwrap().id;
        harness::git_projects::locate(&controller.board, &project, repo.root.to_str().unwrap())
            .unwrap();
        let card = controller
            .board
            .create_card(&project, "Change", "Do the work", 1, &[])
            .unwrap()
            .id;
        controller
            .forge
            .link(&link_payload(
                &card,
                &project,
                ForgeLinkKind::MergeRequest,
                "github.com/example/project",
                &json!({"iid":17,"title":"Change","state":"opened",
                    "web_url":"https://github.com/example/project/pull/17"}),
            ))
            .unwrap();
        controller.board.ready(&card).unwrap();
        controller.board.mark_running(&card).unwrap();
        let state = dir.join("gh-state.json");
        std::env::set_var("FAKE_GH_STATE", &state);
        let fixture = Self {
            api,
            project,
            card,
            state,
            start: start(),
            at: (start() + TimeDelta::minutes(10)).to_rfc3339(),
            _repo: repo,
        };
        fixture.set(run, list, checks);
        fixture
    }

    fn set(&self, run: Value, list: u16, checks: u32) {
        let state = json!({"at":self.at,"run":run,"list":list,"checks":checks});
        std::fs::write(&self.state, state.to_string()).unwrap();
    }

    fn sweep(&self, minutes: i64) {
        self.api
            .controller
            .sweep_forge_feed(self.start + TimeDelta::minutes(minutes))
            .unwrap();
    }

    fn finish_card(&self) {
        let board = &self.api.controller.board;
        board.request_review(&self.card).unwrap();
        board.mark_done(&self.card).unwrap();
    }

    fn status(&self) -> CardStatus {
        self.api.controller.board.card(&self.card).unwrap().status
    }

    fn notes(&self) -> Vec<String> {
        let (_, body) = self.api.handle("GET", "/api/notifications", "");
        let rows: Value = serde_json::from_str(&body).unwrap();
        rows.as_array()
            .unwrap()
            .iter()
            .filter(|n| n["title"].as_str().unwrap().starts_with("Forge: "))
            .map(|n| n["body"].as_str().unwrap().to_owned())
            .collect()
    }

    fn texts(&self) -> Vec<String> {
        let path = format!("/api/cards/{}/forge/activity", self.card);
        let (_, body) = self.api.handle("GET", &path, "");
        let rows: Value = serde_json::from_str(&body).unwrap();
        rows.as_array()
            .unwrap()
            .iter()
            .filter(|row| row["not_on_allowlist"] == true)
            .map(|row| row["text"].as_str().unwrap().to_owned())
            .collect()
    }
}

#[test]
fn a_check_without_a_readable_run_is_not_trusted() {
    let dir = Controller::scratch("gh-run");
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("gh"), GH).unwrap();
    std::fs::set_permissions(bin.join("gh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var(
        "PATH",
        format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
    );

    for (name, first, run, list, reason) in [
        (
            "forbidden",
            json!(403),
            json!(403),
            403,
            "read access to Actions",
        ),
        (
            "hidden",
            json!(404),
            json!(404),
            404,
            "read access to Actions",
        ),
        ("absent", json!(404), json!(404), 200, "no record"),
        (
            "later",
            json!(500),
            json!(403),
            403,
            "read access to Actions",
        ),
    ] {
        let f = Fixture::new(&dir.join(name), first, list, 2);
        f.finish_card();
        f.sweep(0);
        f.set(run, list, 3);
        f.sweep(3);
        f.sweep(20);
        assert_eq!(f.status(), CardStatus::Done, "{name}");
        let texts = f.texts();
        assert_eq!(texts.len(), 3, "{name}");
        assert!(
            texts.iter().all(|text| text.contains(reason)),
            "{name}: {texts:?}"
        );
        let notes = f.notes();
        assert!(
            notes.iter().all(|note| note.contains(reason)),
            "{name}: {notes:?}"
        );
        // One notice for the missing permission, not one for each check.
        if name != "absent" {
            assert_eq!(notes.len(), 1, "{name}: {notes:?}");
        }
    }

    // A rate limit is not a missing permission.
    let f = Fixture::new(&dir.join("limit"), json!("limit"), 200, 1);
    f.finish_card();
    f.sweep(0);
    assert_eq!(f.status(), CardStatus::Done);
    assert!(f.notes().is_empty() && f.texts().is_empty());
    f.set(json!("example/project"), 200, 1);
    f.sweep(120);
    assert_eq!(f.status(), CardStatus::Ready);
    std::fs::remove_dir_all(dir).unwrap();
}
