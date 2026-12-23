use chrono::{Duration, Utc};
use harness::agent::{InferenceRouter, ModelResponse, ScriptedModel, ToolCall};
use harness::card_run::{run_card, CardRunPolicy};
use harness::controller::Controller;
use harness::fixture::DisposableRepo;
use harness::forge::{ChangeState, ChangeStatus, Check, CheckState, ForgeError, ForgeKind};
use harness::publish_worker::{Destination, PublishForge, PublishedPr};
use harness::server::Api;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::{Arc, Mutex};

fn request(api: &Api, method: &str, path: &str, body: Value) -> (u16, Value) {
    let (status, body) = api.handle_with_auth(method, path, &body.to_string(), None);
    (status, serde_json::from_str(&body).unwrap())
}

struct Fixture {
    api: Api,
    repo: DisposableRepo,
    project: String,
}

impl Fixture {
    fn new() -> Self {
        Self::mocked(ForgeKind::GitHub).0
    }

    fn mocked(kind: ForgeKind) -> (Self, Arc<MockForge>) {
        let repo = DisposableRepo::new("m80-publish");
        repo.write(
            "Cargo.toml",
            "[package]\nname = \"m80-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        );
        repo.write("src/lib.rs", "pub const VALUE: u32 = 7;\n");
        repo.git_ok(&["add", "."]);
        repo.git_ok(&["commit", "-qm", "fixture"]);
        let remote = match kind {
            ForgeKind::GitHub => "https://github.com/test/publish.git",
            ForgeKind::GitLab => "https://gitlab.example/test/publish.git",
        };
        repo.git_ok(&["remote", "add", "origin", remote]);
        let forge = Arc::new(MockForge::new(kind, repo.head()));
        let controller = Controller::open_fixture(&Controller::scratch("m80"), 1)
            .unwrap()
            .with_publish_forge(forge.clone());
        (Self::enroll(repo, controller), forge)
    }

    fn enroll(repo: DisposableRepo, controller: Controller) -> Self {
        let project = controller.board.create_project("publication").unwrap().id;
        harness::git_projects::locate(&controller.board, &project, repo.root.to_str().unwrap())
            .unwrap();
        Self {
            api: Api::new(Arc::new(controller)),
            repo,
            project,
        }
    }

    fn approve(&self, mode: &str, path: &str, before: &str, after: &str) -> (String, String) {
        self.approve_with(mode, path, before, after, |_| {})
    }

    fn approve_with(
        &self,
        mode: &str,
        path: &str,
        before: &str,
        after: &str,
        select: impl FnOnce(&mut Value),
    ) -> (String, String) {
        let (status, result) = request(
            &self.api,
            "PATCH",
            &format!("/api/projects/{}/settings", self.project),
            json!({"publish_policy":mode}),
        );
        assert_eq!(status, 200, "{result}");
        let card = self
            .api
            .controller
            .board
            .create_card(&self.project, "Update fixture", "Check the result", 1, &[])
            .unwrap()
            .id;
        let edit = json!({"path":path, "old_string":before, "new_string":after});
        let result = run_card(
            &self.api.controller,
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
        assert_eq!(result.status, "review", "{result:?}");
        let mut decision = json!({"publish_policy":mode});
        select(&mut decision);
        if let Some(target) = decision.get_mut("secondary_publication") {
            target["candidate_revision"] = result.checks["candidate_revision"].clone();
            let (status, review) = request(
                &self.api,
                "GET",
                &format!("/api/cards/{card}/review/comments"),
                Value::Null,
            );
            assert_eq!(status, 200, "{review}");
            decision["attempt_id"] = review["attempt_id"].clone();
        }
        let (status, result2) = request(
            &self.api,
            "POST",
            &format!("/api/cards/{card}/review/approve"),
            decision,
        );
        assert_eq!(status, 200, "{result2}");
        (
            card,
            result.checks["candidate_revision"].as_str().unwrap().into(),
        )
    }

    fn publication(&self, card: &str) -> Value {
        let (status, body) = request(
            &self.api,
            "GET",
            &format!("/api/cards/{card}/publish"),
            Value::Null,
        );
        assert_eq!(status, 200, "{body}");
        body
    }

    fn step(&self, second: i64) {
        self.api
            .controller
            .sweep_publications(Utc::now() + Duration::seconds(second))
            .unwrap();
    }

    fn restart(&mut self, forge: Arc<MockForge>) {
        let controller = Controller::open_fixture(&self.api.controller.dir, 1)
            .unwrap()
            .with_publish_forge(forge);
        self.api = Api::new(Arc::new(controller));
    }
}

#[test]
fn approval_queues_the_exact_git_candidate_for_publication() {
    let f = Fixture::new();
    let (card, sha) = f.approve("auto_merge", "src/lib.rs", "= 7", "= 8");
    let state = f.publication(&card);
    assert_eq!(state["state"], "requested");
    assert_eq!(state["candidate_revision"], sha);
    assert!(f
        .repo
        .git(&["cat-file", "-e", &format!("{sha}^{{commit}}")])
        .status
        .success());
    let (_, board_card) = request(&f.api, "GET", &format!("/api/cards/{card}"), Value::Null);
    assert_eq!(board_card["publish"], state);
}

const MERGED: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

#[test]
fn secondary_approval_replaces_primary_and_rejects_remote_swap() {
    let (f, primary) = Fixture::mocked(ForgeKind::GitHub);
    f.repo
        .git_ok(&["remote", "add", "mirror", "git@github.com:other/repo.git"]);
    let base = format!("/api/projects/{}/forge/upstreams", f.project);
    let (s, u) = request(
        &f.api,
        "POST",
        &base,
        json!({"platform":"github","host":"github.com","repository":"other/repo","roles":["publish_target"]}),
    );
    assert_eq!(s, 201, "{u}");
    let (card,_)=f.approve_with("auto_merge","src/lib.rs","= 7","= 8",|d| d["secondary_publication"]=json!({"upstream_id":u["id"],"repository_key":u["repository_key"],"action":"branch"}));
    assert_eq!(
        f.publication(&card)["secondary_publication"]["upstream_id"],
        u["id"]
    );
    f.repo.git_ok(&[
        "remote",
        "set-url",
        "mirror",
        "git@github.com:other/swapped.git",
    ]);
    f.step(1);
    assert_eq!(f.publication(&card)["state"], "failed");
    assert!(primary.remote.lock().unwrap().head.is_none());
}

struct MockForge {
    kind: ForgeKind,
    remote: Mutex<Remote>,
}

struct Remote {
    base: String,
    head: Option<String>,
    branch: Option<String>,
    opened: usize,
    merges: usize,
    state: ChangeState,
    check: CheckState,
    review: Option<String>,
    lose_open: bool,
    advance_on_merge: Option<String>,
    /// How many of the next status reads fail.
    status_outages: usize,
    status_fails_after_merge: bool,
    /// How many of the next merges fail before they send the request.
    merge_outages: usize,
}

impl MockForge {
    fn new(kind: ForgeKind, base: String) -> Self {
        Self {
            kind,
            remote: Mutex::new(Remote {
                base,
                head: None,
                branch: None,
                opened: 0,
                merges: 0,
                state: ChangeState::Open,
                check: CheckState::Queued,
                review: None,
                lose_open: false,
                advance_on_merge: None,
                status_outages: 0,
                status_fails_after_merge: false,
                merge_outages: 0,
            }),
        }
    }
}

impl PublishForge for MockForge {
    fn forge_kind(&self) -> ForgeKind {
        self.kind
    }
    fn base(&self, _dest: &Destination) -> Result<String, ForgeError> {
        Ok(self.remote.lock().unwrap().base.clone())
    }
    fn find(&self, _dest: &Destination, branch: &str) -> Result<Option<PublishedPr>, ForgeError> {
        let r = self.remote.lock().unwrap();
        Ok(
            (r.opened > 0 && r.branch.as_deref() == Some(branch)).then(|| PublishedPr {
                number: 7,
                head: r.head.clone().unwrap(),
            }),
        )
    }
    fn fetch_base(&self, _dest: &Destination, _repo: &Path) -> Result<(), ForgeError> {
        Ok(())
    }
    fn push(
        &self,
        _dest: &Destination,
        path: &Path,
        branch: &str,
        candidate: &str,
        previous: Option<&str>,
    ) -> Result<(), ForgeError> {
        let repo = DisposableRepo::wrap(path.into());
        repo.git_ok(&["cat-file", "-e", &format!("{candidate}^{{commit}}")]);
        let mut r = self.remote.lock().unwrap();
        assert_eq!(r.head.as_deref(), previous);
        r.head = Some(candidate.into());
        r.branch = Some(branch.into());
        r.check = CheckState::Queued;
        r.review = None;
        Ok(())
    }
    fn open(
        &self,
        _dest: &Destination,
        branch: &str,
        title: &str,
        body: &str,
        draft: bool,
    ) -> Result<PublishedPr, ForgeError> {
        let mut r = self.remote.lock().unwrap();
        assert_eq!(r.branch.as_deref(), Some(branch));
        assert_eq!(title, "Update fixture");
        assert!(
            body.contains("Check the result")
                && body.contains(&r.base)
                && body.contains(r.head.as_deref().unwrap())
                && body.contains("regression passed")
        );
        r.opened += 1;
        r.state = if draft {
            ChangeState::Draft
        } else {
            ChangeState::Open
        };
        if std::mem::take(&mut r.lose_open) {
            return Err(ForgeError::LostResponse);
        }
        Ok(PublishedPr {
            number: 7,
            head: r.head.clone().unwrap(),
        })
    }
    fn status(&self, _dest: &Destination, number: u64) -> Result<ChangeStatus, ForgeError> {
        let mut r = self.remote.lock().unwrap();
        assert_eq!(number, 7);
        if r.status_outages > 0 {
            r.status_outages -= 1;
            return Err(ForgeError::Read("fixture forge returned HTTP 502".into()));
        }
        let checks = vec![Check {
            name: "fixture CI".into(),
            status: r.check,
            url: None,
            started_at: None,
            finished_at: None,
        }];
        Ok(ChangeStatus {
            state: r.state,
            mergeable: Some(true),
            head_sha: r.head.clone().unwrap(),
            overall: ChangeStatus::overall(&checks),
            checks,
            review_decision: r.review.clone(),
            merge_commit: (r.state == ChangeState::Merged).then(|| MERGED.into()),
        })
    }
    fn merge(
        &self,
        _dest: &Destination,
        number: u64,
        head: &str,
        base: &str,
    ) -> Result<(), ForgeError> {
        let mut r = self.remote.lock().unwrap();
        if r.merge_outages > 0 {
            r.merge_outages -= 1;
            return Err(ForgeError::Unavailable(
                "fixture forge returned HTTP 503".into(),
            ));
        }
        if let Some(next) = r.advance_on_merge.take() {
            r.base = next;
        }
        if r.base != base {
            return Err(ForgeError::Stale {
                actual: r.base.clone(),
            });
        }
        assert_eq!(number, 7);
        assert_eq!(r.head.as_deref(), Some(head));
        assert_eq!(r.state, ChangeState::Open);
        assert_eq!(r.check, CheckState::Success);
        r.merges += 1;
        r.state = ChangeState::Merged;
        if r.status_fails_after_merge {
            r.status_outages = 1;
        }
        Ok(())
    }
    fn failed_log(
        &self,
        _dest: &Destination,
        _number: u64,
        _check: &Check,
    ) -> Result<Option<String>, ForgeError> {
        Ok(Some("fixture CI rejected the edit".into()))
    }
}

#[test]
fn policies_park_and_only_merge_at_the_right_gate() {
    for (mode, kind, green_state, initial) in [
        ("patch_only", ForgeKind::GitHub, "", ChangeState::Open),
        (
            "draft_pr",
            ForgeKind::GitLab,
            "draft_open",
            ChangeState::Draft,
        ),
        (
            "approval",
            ForgeKind::GitHub,
            "waiting_for_review",
            ChangeState::Open,
        ),
        ("auto_merge", ForgeKind::GitHub, "merged", ChangeState::Open),
    ] {
        let (f, forge) = Fixture::mocked(kind);
        let (card, sha) = f.approve(mode, "src/lib.rs", "= 7", "= 8");
        f.step(1);
        if mode == "patch_only" {
            assert!(f.publication(&card).is_null());
            assert_eq!(forge.remote.lock().unwrap().opened, 0);
        } else {
            let open = f.publication(&card);
            assert_eq!(open["state"], "pr_open");
            assert_eq!(open["candidate_revision"], sha);
            assert_eq!(open["number"], 7);
            assert!(open["branch"].as_str().unwrap().starts_with("entropy/"));
            assert_eq!(forge.remote.lock().unwrap().state, initial);
            f.step(10);
            let (_, blocked) = request(&f.api, "GET", &format!("/api/cards/{card}"), Value::Null);
            assert_eq!(blocked["status"], "blocked");
            assert_eq!(blocked["publish"]["state"], "waiting_on_checks");
            assert_eq!(
                blocked["waiting_on_forge"]["check_details"][0]["name"],
                "fixture CI"
            );
            forge.remote.lock().unwrap().check = CheckState::Success;
            f.step(22);
            assert_eq!(f.publication(&card)["state"], green_state, "{mode}");
            if mode != "auto_merge" {
                assert_eq!(forge.remote.lock().unwrap().merges, 0);
                if mode == "draft_pr" {
                    // The operator finishes the draft on the forge, not in Entropy.
                    forge.remote.lock().unwrap().state = ChangeState::Merged;
                } else {
                    forge.remote.lock().unwrap().review = Some("APPROVED".into());
                }
                f.step(105);
            }
            assert_eq!(f.publication(&card)["merge_commit"], MERGED);
            assert_eq!(
                forge.remote.lock().unwrap().merges,
                usize::from(mode != "draft_pr")
            );
        }
        let (_, final_card) = request(&f.api, "GET", &format!("/api/cards/{card}"), Value::Null);
        assert_eq!(final_card["status"], "done");
    }
}

#[test]
fn a_failed_status_read_keeps_the_publication_active_after_restart() {
    let (mut f, forge) = Fixture::mocked(ForgeKind::GitHub);
    let (card, _) = f.approve("auto_merge", "src/lib.rs", "= 7", "= 8");
    f.step(1);
    forge.remote.lock().unwrap().status_outages = 2;
    f.step(10);
    let state = f.publication(&card);
    assert_eq!(state["state"], "pr_open", "{state}");
    assert!(state["reason"].as_str().unwrap().contains("502"), "{state}");
    f.restart(forge.clone());
    f.step(100);
    assert_eq!(f.publication(&card)["state"], "pr_open");
    forge.remote.lock().unwrap().check = CheckState::Success;
    f.step(1000);
    let state = f.publication(&card);
    assert_eq!(state["state"], "merged", "{state}");
    assert!(state["reason"].is_null(), "{state}");
}

#[test]
fn a_failed_read_after_the_merge_records_the_merge_later() {
    let (f, forge) = Fixture::mocked(ForgeKind::GitHub);
    let (card, _) = f.approve("auto_merge", "src/lib.rs", "= 7", "= 8");
    f.step(1);
    {
        let mut r = forge.remote.lock().unwrap();
        r.check = CheckState::Success;
        r.status_fails_after_merge = true;
    }
    f.step(10);
    assert_eq!(f.publication(&card)["state"], "merging");
    f.step(100);
    assert_eq!(f.publication(&card)["merge_commit"], MERGED);
    assert_eq!(forge.remote.lock().unwrap().merges, 1);
}

#[test]
fn a_merge_that_was_not_sent_runs_again() {
    let (mut f, forge) = Fixture::mocked(ForgeKind::GitHub);
    let (card, _) = f.approve("auto_merge", "src/lib.rs", "= 7", "= 8");
    f.step(1);
    {
        let mut r = forge.remote.lock().unwrap();
        r.check = CheckState::Success;
        r.merge_outages = 1;
    }
    f.step(10);
    assert_eq!(f.publication(&card)["state"], "merging");
    f.restart(forge.clone());
    f.step(100);
    assert_eq!(f.publication(&card)["merge_commit"], MERGED);
    assert_eq!(forge.remote.lock().unwrap().merges, 1);
}

#[test]
fn repeated_read_failures_end_the_publication_with_the_last_error() {
    let (f, forge) = Fixture::mocked(ForgeKind::GitHub);
    let (card, _) = f.approve("auto_merge", "src/lib.rs", "= 7", "= 8");
    f.step(1);
    forge.remote.lock().unwrap().status_outages = 1000;
    for pass in 1..10 {
        f.step(pass * 600);
    }
    assert_eq!(f.publication(&card)["state"], "pr_open");
    for pass in 10..60 {
        f.step(pass * 600);
    }
    let state = f.publication(&card);
    assert_eq!(state["state"], "failed", "{state}");
    assert!(state["reason"].as_str().unwrap().contains("502"), "{state}");
    assert!(forge.remote.lock().unwrap().status_outages > 900);
}

#[test]
fn lost_open_response_reconciles_after_controller_restart() {
    let (mut f, forge) = Fixture::mocked(ForgeKind::GitHub);
    let (card, _) = f.approve("auto_merge", "src/lib.rs", "= 7", "= 8");
    forge.remote.lock().unwrap().lose_open = true;
    f.step(1);
    assert_eq!(f.publication(&card)["state"], "pushing");
    assert!(f.publication(&card)["number"].is_null());
    assert_eq!(forge.remote.lock().unwrap().opened, 1);
    f.restart(forge.clone());
    f.step(10);
    assert_eq!(f.publication(&card)["state"], "pr_open");
    assert_eq!(f.publication(&card)["number"], 7);
    assert_eq!(forge.remote.lock().unwrap().opened, 1);
    forge.remote.lock().unwrap().check = CheckState::Success;
    f.step(20);
    assert_eq!(f.publication(&card)["merge_commit"], MERGED);
}

#[test]
fn target_advance_at_merge_rebuilds_and_requires_checks_for_the_new_head() {
    let (f, forge) = Fixture::mocked(ForgeKind::GitHub);
    let (card, original) = f.approve("auto_merge", "src/lib.rs", "= 7", "= 8");
    f.step(1);
    f.repo.write("unrelated.txt", "new target\n");
    f.repo.git_ok(&["add", "unrelated.txt"]);
    f.repo.git_ok(&["commit", "-qm", "advance target"]);
    let base = f.repo.head();
    {
        let mut r = forge.remote.lock().unwrap();
        r.advance_on_merge = Some(base.clone());
        r.check = CheckState::Success;
    }
    f.step(10);
    assert_eq!(f.publication(&card)["state"], "pushing");
    assert_eq!(f.publication(&card)["base_revision"], base);
    let rebuilt = f.publication(&card)["candidate_revision"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(rebuilt, original);
    let parent = f.repo.git(&["rev-parse", &format!("{rebuilt}^")]);
    assert_eq!(String::from_utf8_lossy(&parent.stdout).trim(), base);
    f.step(20);
    f.step(30);
    assert_eq!(f.publication(&card)["state"], "waiting_on_checks");
    assert_eq!(forge.remote.lock().unwrap().opened, 1);
    assert_eq!(forge.remote.lock().unwrap().merges, 0);
    forge.remote.lock().unwrap().check = CheckState::Success;
    f.step(40);
    assert_eq!(f.publication(&card)["merge_commit"], MERGED);
}

#[test]
fn failures_requeue_with_a_log_and_closed_prs_require_operator_action() {
    let (f, forge) = Fixture::mocked(ForgeKind::GitHub);
    let (card, _) = f.approve("auto_merge", "src/lib.rs", "= 7", "= 8");
    let path = format!("/api/cards/{card}");
    f.step(1);
    forge.remote.lock().unwrap().check = CheckState::Failure;
    f.step(10);
    assert_eq!(f.publication(&card)["state"], "failed");
    assert_eq!(
        request(&f.api, "GET", &path, Value::Null).1["status"],
        "ready"
    );
    let events = request(&f.api, "GET", &format!("{path}/events"), Value::Null).1;
    assert!(events
        .as_array()
        .unwrap()
        .iter()
        .any(|event| event["kind"] == "forge.wait_resolved"
            && event["detail"]
                .as_str()
                .unwrap()
                .contains("fixture CI rejected the edit")));
    let retry = format!("{path}/publish/retry");
    assert_eq!(request(&f.api, "POST", &retry, json!({})).0, 400);
    assert_eq!(
        request(&f.api, "POST", &retry, json!({"confirm":true})).0,
        200
    );
    f.step(20);
    forge.remote.lock().unwrap().state = ChangeState::Closed;
    f.step(30);
    assert_eq!(f.publication(&card)["state"], "closed");
    assert_eq!(
        request(&f.api, "GET", &path, Value::Null).1["status"],
        "blocked"
    );
    assert_eq!(
        request(
            &f.api,
            "POST",
            &format!("{path}/publish/abandon"),
            json!({"confirm":true})
        )
        .0,
        200
    );
    assert_eq!(f.publication(&card)["state"], "abandoned");
    assert_eq!(
        request(&f.api, "GET", &path, Value::Null).1["status"],
        "ready"
    );
    assert_eq!(forge.remote.lock().unwrap().opened, 1);
}

#[test]
#[cfg(unix)]
fn gitlab_cli_publishes_the_sealed_head_after_its_own_pipeline() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    // Confine fake CLI PATH and credentials to this test's subprocess.
    if let Some(dir) = std::env::var_os("M80_GITLAB_CLI_FIXTURE") {
        let dir = Path::new(&dir);
        let (f, _) = Fixture::mocked(ForgeKind::GitLab);
        f.repo.git_ok(&["branch", "-M", "main"]);
        let f = Fixture::enroll(
            f.repo,
            Controller::open_fixture(&Controller::scratch("m80-glab"), 1).unwrap(),
        );
        let base = f.repo.head();
        std::fs::write(dir.join("base"), &base).unwrap();
        let (card, sha) = f.approve("auto_merge", "src/lib.rs", "= 7", "= 8");

        f.step(0); // GitLab accepts the MR, but the CLI loses the response.
        f.step(6); // Recover by source branch, without creating a second MR.
        let opened = f.publication(&card);
        assert_eq!(opened["state"], "pr_open", "{opened}");
        assert_eq!(opened["number"], 7);
        assert_eq!(opened["candidate_revision"], sha);

        f.step(12); // An older green pipeline does not authorize this head.
        assert_eq!(f.publication(&card)["state"], "waiting_on_checks");
        std::fs::write(dir.join("phase"), "skipped").unwrap();
        f.step(18);
        assert_eq!(f.publication(&card)["state"], "waiting_on_checks");
        std::fs::write(dir.join("phase"), "success").unwrap();
        f.step(24);
        let merged = f.publication(&card);
        assert_eq!(merged["state"], "merged", "{merged}");
        assert_eq!(merged["merge_commit"], "c".repeat(40));
        assert_eq!(
            request(&f.api, "GET", &format!("/api/cards/{card}"), Value::Null).1["status"],
            "done"
        );

        f.repo.git_ok(&["restore", "src/lib.rs"]);
        for file in ["pushed", "created", "merged"] {
            std::fs::remove_file(dir.join(file)).unwrap();
        }
        std::fs::write(dir.join("manual"), "").unwrap();
        let (manual_card, _) = f.approve("approval", "src/lib.rs", "= 7", "= 9");
        f.step(0);
        f.step(6);
        f.step(12);
        let waiting = f.publication(&manual_card);
        assert_eq!(waiting["state"], "waiting_for_review", "{waiting}");
        assert_eq!(waiting["number"], 8);
        assert_eq!(
            waiting["reason"],
            "Waiting for a maintainer to merge on GitLab (Entropy can't confirm which revision was approved)"
        );
        assert!(
            !dir.join("merged").exists(),
            "Entropy merged without approval"
        );
        std::fs::write(dir.join("merged"), "").unwrap(); // A maintainer merged on GitLab.
        f.step(28);
        let merged = f.publication(&manual_card);
        assert_eq!(merged["state"], "merged", "{merged}");
        assert_eq!(merged["merge_commit"], "c".repeat(40));
        assert!(merged["reason"].is_null(), "{merged}");
        assert_eq!(
            request(
                &f.api,
                "GET",
                &format!("/api/cards/{manual_card}"),
                Value::Null
            )
            .1["status"],
            "done"
        );

        f.repo.git_ok(&["restore", "src/lib.rs"]);
        for file in ["pushed", "created", "merged", "manual"] {
            std::fs::remove_file(dir.join(file)).unwrap();
        }
        std::fs::write(dir.join("phase"), "failed").unwrap();
        let (failed_card, _) = f.approve("auto_merge", "src/lib.rs", "= 7", "= 10");
        f.step(0);
        f.step(6);
        f.step(12);
        let failed = f.publication(&failed_card);
        assert_eq!(failed["state"], "failed", "{failed}");
        let path = format!("/api/cards/{failed_card}");
        assert_eq!(
            request(&f.api, "GET", &path, Value::Null).1["status"],
            "ready"
        );
        let (_, events) = request(&f.api, "GET", &format!("{path}/events"), Value::Null);
        assert!(events.as_array().unwrap().iter().any(|event| {
            event["kind"] == "forge.wait_resolved"
                && event["detail"]
                    .as_str()
                    .is_some_and(|detail| detail.contains("fixture job failed"))
        }));
        assert!(!dir.join("merged").exists());
        return;
    }

    let scratch = DisposableRepo::new("m80-cli");
    let dir = &scratch.root;
    let real_git = Command::new("which").arg("git").output().unwrap();
    assert!(real_git.status.success());
    std::fs::write(dir.join("real-git"), real_git.stdout).unwrap();
    for (name, script) in [
        ("git", include_str!("fixtures/m80_gitlab_git.py")),
        ("glab", include_str!("fixtures/m80_gitlab_cli.py")),
    ] {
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
            "gitlab_cli_publishes_the_sealed_head_after_its_own_pipeline",
            "--nocapture",
        ])
        .env("PATH", path)
        .env("M80_GITLAB_CLI_FIXTURE", dir)
        .env("GITLAB_TOKEN", "fixture-token-for-a-different-host")
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
#[ignore = "writes only to the operator-approved GitHub test repository"]
fn live_controller_publication() {
    let path = std::env::var("M80_LIVE_REPO").expect("set M80_LIVE_REPO to the test clone");
    let repo = DisposableRepo::wrap(path.into());
    let origin = repo.git(&["remote", "get-url", "origin"]);
    assert!(origin.status.success());
    assert_eq!(
        String::from_utf8_lossy(&origin.stdout).trim(),
        "https://github.com/Quat3rnion/entropy-publish-test.git"
    );
    let f = Fixture::enroll(
        repo,
        Controller::open_fixture(&Controller::scratch("m80-live"), 1).unwrap(),
    );
    let settings = format!("/api/projects/{}/settings", f.project);
    // The local verifier is a syntax check; forge CI exercises the
    // behavior. The broken addition must reach forge CI, not local failure.
    let response = request(
        &f.api,
        "PATCH",
        &settings,
        json!({"verification_command":"sh -n src/lib.sh"}),
    );
    assert_eq!(response.0, 200, "{response:?}");
    let contents = f.repo.read("src/lib.sh");
    let (base, passing) = if contents.contains("$1 + $2") {
        ("$1 + $2", "$2 + $1")
    } else {
        ("$2 + $1", "$1 + $2")
    };
    for (mode, path, before, after, expected) in [
        ("auto_merge", "src/lib.sh", base, passing, "merged"),
        ("auto_merge", "src/lib.sh", passing, "$2 - $1", "failed"),
    ] {
        let (card, sha) = f.approve(mode, path, before, after);
        println!("Live card {card}: verified {sha}");
        let start = std::time::Instant::now();
        let mut latest = Value::Null;
        loop {
            f.step(0);
            let state = f.publication(&card);
            if state != latest {
                println!("Publication: {state}");
                latest = state.clone();
            }
            match state["state"].as_str().unwrap() {
                "merged" | "failed" | "closed" => {
                    assert_eq!(state["state"], expected, "{state}");
                    let card_path = format!("/api/cards/{card}");
                    let row = request(&f.api, "GET", &card_path, Value::Null).1;
                    let events =
                        request(&f.api, "GET", &format!("{card_path}/events"), Value::Null).1;
                    if expected == "merged" {
                        assert_eq!(row["status"], "done");
                        // The first run edits the scratch clone. Reset only its
                        // attributed file, then enroll the new live target base.
                        f.repo.git_ok(&["restore", "src/lib.sh"]);
                        f.repo.git_ok(&["pull", "--ff-only"]);
                        let merge = state["merge_commit"].as_str().unwrap();
                        let rev = f.repo.git(&["rev-list", "--parents", "-n1", merge]);
                        let parents: Vec<_> = std::str::from_utf8(&rev.stdout)
                            .unwrap()
                            .split_whitespace()
                            .collect();
                        assert_eq!(parents.len(), 3);
                        assert_eq!(parents[2], sha);
                    } else {
                        assert_eq!(row["status"], "ready");
                        let log = events
                            .as_array()
                            .unwrap()
                            .iter()
                            .find(|event| event["kind"] == "forge.wait_resolved")
                            .unwrap();
                        println!("Next-run evidence: {}", log["detail"]);
                        assert!(log["detail"].as_str().unwrap().contains("add failed"));
                    }
                    break;
                }
                _ => {}
            }
            assert!(
                start.elapsed() < std::time::Duration::from_secs(240),
                "{state}"
            );
            std::thread::sleep(std::time::Duration::from_secs(5));
        }
    }
}

#[test]
fn a_draft_that_cannot_be_read_sends_one_warning() {
    let (f, forge) = Fixture::mocked(ForgeKind::GitHub);
    let (card, _) = f.approve("draft_pr", "src/lib.rs", "= 7", "= 8");
    f.step(1);
    forge.remote.lock().unwrap().check = CheckState::Success;
    f.step(10);
    f.step(100);
    assert_eq!(f.publication(&card)["state"], "draft_open");
    forge.remote.lock().unwrap().status_outages = 1000;
    for pass in 1..60 {
        f.step(100 + pass * 600);
    }
    assert_eq!(f.publication(&card)["state"], "draft_open");
    let warnings = f
        .api
        .controller
        .notifications
        .list(false)
        .unwrap()
        .into_iter()
        .filter(|n| n.title == "Draft publication cannot be read")
        .collect::<Vec<_>>();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(warnings[0].card_id.as_deref(), Some(card.as_str()));
    assert!(warnings[0].body.contains("502"), "{}", warnings[0].body);
}
