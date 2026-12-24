//! A push list that GitHub does not answer is read again.

#![cfg(unix)]

use chrono::{DateTime, TimeDelta, Utc};
use harness::{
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
open(os.environ["FAKE_GH_STATE"]+".log","a").write(url+"\n")
at=state["at"]; repo="repos/example/project"
body=[]
if path=="user": body={"login":"entropy-bot"}
elif "/issues/" in path and path.count("/")==4: body={"id":1,"state":"open","created_at":"2000-01-01T00:00:00Z"}
elif path.endswith("/comments") and "/issues/" in path:
    body=[{"id":4,"created_at":at,"body":"A note","author_association":"MEMBER",
      "user":{"login":"helper"},"html_url":"https://github.com/example/project/pull/17#c4"}]
elif path==repo+"/pulls/17": body={"state":"open","author_association":"OWNER","user":{"login":"owner"},
    "head":{"sha":"a"*40,"ref":"topic","repo":{"full_name":"example/project"}}}
elif path.endswith("/check-runs"): body={"check_runs":[]}
elif path==repo+"/activity":
    code=state["activity"]
    if code!=200:
        sys.stdout.write("HTTP/2.0 %d No\r\n\r\n{}"%code)
        sys.stderr.write("gh: failed (HTTP %d)\n"%code); sys.exit(1)
    body=[{"id":7,"ref":"refs/heads/topic","activity_type":"push","timestamp":at,
      "after":"a"*40,"actor":{"login":"helper"}}]
sys.stdout.write("HTTP/2.0 200 OK\r\n\r\n"+json.dumps(body))
"#;

struct Fixture {
    api: Api,
    card: String,
    state: std::path::PathBuf,
    at: String,
    _repo: DisposableRepo,
}

impl Fixture {
    fn new(dir: &Path, activity: u16) -> Self {
        let api = Api::new(Arc::new(Controller::open_fixture(dir, 2).unwrap()));
        let repo = DisposableRepo::new("gh-push");
        repo.git_ok(&[
            "remote",
            "add",
            "origin",
            "https://github.com/example/project.git",
        ]);
        let controller = &api.controller;
        let project = controller.board.create_project("push").unwrap().id;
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
        let state = dir.join("gh-state.json");
        std::env::set_var("FAKE_GH_STATE", &state);
        let fixture = Self {
            api,
            card,
            state,
            at: (Utc::now() + TimeDelta::minutes(10)).to_rfc3339(),
            _repo: repo,
        };
        fixture.set(activity);
        fixture
    }

    fn set(&self, activity: u16) {
        let state = json!({"at":self.at,"activity":activity});
        std::fs::write(&self.state, state.to_string()).unwrap();
    }

    fn sweep(&self, after: TimeDelta) {
        self.api
            .controller
            .sweep_forge_feed(Utc::now() + after)
            .unwrap();
    }

    fn kinds(&self) -> Vec<String> {
        let path = format!("/api/cards/{}/forge/activity", self.card);
        let (_, body) = self.api.handle("GET", &path, "");
        let rows: Value = serde_json::from_str(&body).unwrap();
        let mut kinds: Vec<String> = rows
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["kind"].as_str().unwrap().to_owned())
            .collect();
        kinds.sort();
        kinds
    }

    /// How far ahead of now the last poll started to read.
    fn read_from(&self) -> TimeDelta {
        let log = std::fs::read_to_string(self.state.with_extension("json.log")).unwrap();
        let since = log
            .lines()
            .rev()
            .filter(|url| url.contains("/issues/17/comments"))
            .find_map(|url| url.split("since=").nth(1))
            .unwrap();
        since
            .split('&')
            .next()
            .unwrap()
            .parse::<DateTime<Utc>>()
            .unwrap()
            - Utc::now()
    }
}

#[test]
fn a_push_list_that_fails_is_read_again() {
    let dir = Controller::scratch("gh-push");
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("gh"), GH).unwrap();
    std::fs::set_permissions(bin.join("gh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var(
        "PATH",
        format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
    );

    // The other events arrive at once, and the push arrives after the outage.
    let f = Fixture::new(&dir.join("outage"), 500);
    f.sweep(TimeDelta::zero());
    assert_eq!(f.kinds(), ["comment"]);
    f.sweep(TimeDelta::hours(3));
    f.set(200);
    f.sweep(TimeDelta::hours(6));
    assert_eq!(f.kinds(), ["comment", "push"]);

    // A failure that stays does not make each poll larger without end.
    let f = Fixture::new(&dir.join("broken"), 500);
    f.sweep(TimeDelta::zero());
    f.sweep(TimeDelta::days(10));
    f.sweep(TimeDelta::days(11));
    let from = f.read_from();
    assert!(
        from > TimeDelta::days(2) && from < TimeDelta::days(4),
        "{from}"
    );

    // A refusal is an answer.
    let f = Fixture::new(&dir.join("refused"), 403);
    f.sweep(TimeDelta::zero());
    f.sweep(TimeDelta::days(1));
    f.sweep(TimeDelta::days(2));
    assert!(f.read_from() > TimeDelta::hours(20));
    std::fs::remove_dir_all(dir).unwrap();
}
