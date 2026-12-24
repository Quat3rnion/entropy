//! GitHub lookups behind the trust of an event, through a scripted `gh`.

#![cfg(unix)]

use chrono::{TimeDelta, Utc};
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
path=sys.argv[-1].split("?")[0]
at=state["at"]; repo="repos/example/project"
def fail(code):
    sys.stderr.write("gh: failed (HTTP %d)\n"%code); sys.exit(1)
body=[]
if path=="user": body={"login":"entropy-bot"}
elif "/issues/" in path and path.count("/")==4: body={"id":1,"state":"open","created_at":"2000-01-01T00:00:00Z"}
elif path.endswith("/comments") and "/issues/" in path and state["comment"]:
    body=[{"id":4,"created_at":at,"body":"Guide the run","author_association":"MEMBER",
      "user":{"login":"helper"},"html_url":"https://github.com/example/project/pull/17#c4"}]
elif path==repo+"/pulls/17": body={"state":"open","author_association":"OWNER","user":{"login":"owner"},
    "head":{"sha":"a"*40,"ref":"topic","repo":{"full_name":"example/project"}}}
elif path.endswith("/check-runs"):
    body={"check_runs":[] if state["comment"] else [{"id":9,"name":"test","status":"completed",
      "conclusion":"failure","completed_at":at,"head_sha":"a"*40,
      "details_url":"https://github.com/example/project/actions/runs/5/job/6"}]}
elif path==repo+"/actions/runs/5":
    if state["run"]=="error": fail(500)
    body={"head_repository":{"full_name":state["run"]},"triggering_actor":{"login":"someone"}}
elif path==repo+"/collaborators/helper/permission": body={"permission":state["permission"]}
sys.stdout.write("HTTP/2.0 200 OK\r\n\r\n"+json.dumps(body))
"#;

struct Fixture {
    api: Api,
    project: String,
    card: String,
    state: std::path::PathBuf,
    at: String,
    _repo: DisposableRepo,
}

impl Fixture {
    fn new(dir: &Path, comment: bool, run: &str) -> Self {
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
            at: (Utc::now() + TimeDelta::minutes(10)).to_rfc3339(),
            _repo: repo,
        };
        fixture.set(comment, run, "write");
        fixture
    }

    fn set(&self, comment: bool, run: &str, permission: &str) {
        let state = json!({"at":self.at,"comment":comment,"run":run,"permission":permission});
        std::fs::write(&self.state, state.to_string()).unwrap();
    }

    fn sweep(&self, minutes: i64) {
        self.api
            .controller
            .sweep_forge_feed(Utc::now() + TimeDelta::minutes(minutes))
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
}

#[test]
fn github_lookups_decide_only_with_an_answer() {
    let dir = Controller::scratch("gh-lookup");
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("gh"), GH).unwrap();
    std::fs::set_permissions(bin.join("gh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var(
        "PATH",
        format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
    );

    // The workflow run cannot be read, and later shows another repository.
    for (run, expected) in [
        ("someone/project", CardStatus::Done),
        ("example/project", CardStatus::Ready),
    ] {
        let f = Fixture::new(&dir.join(run.replace('/', "-")), false, "error");
        f.finish_card();
        f.sweep(0);
        assert_eq!(f.status(), CardStatus::Done, "{run}");
        f.set(false, run, "write");
        f.sweep(3);
        assert_eq!(f.status(), expected, "{run}");
    }

    // A pending comment of an account that lost write access.
    let f = Fixture::new(&dir.join("removed"), true, "error");
    f.sweep(0);
    f.set(true, "error", "read");
    let sessions = &f.api.controller.sessions;
    let session = sessions.create("agent", &f.project, "goal").unwrap();
    sessions.link_card(&f.card, &session.id).unwrap();
    f.sweep(6);
    assert!(sessions.injections(&session.id).unwrap().is_empty());
    let path = format!("/api/cards/{}/forge/activity", f.card);
    let (_, body) = f.api.handle("GET", &path, "");
    let feed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(feed[0]["not_on_allowlist"], true, "{body}");
    std::fs::remove_dir_all(dir).unwrap();
}
