//! Experiment cards from review to publication, on the card flow's fake forge.
use super::*;
use crate::experiments::hooks;
use sha2::{Digest, Sha256};
use std::rc::Rc;

const PATCH: &str = "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n-pub const VALUE: u32 = 7;\n+pub const VALUE: u32 = 8;\n";

struct Experiment {
    flow: Flow,
    owner: String,
    project: String,
    start: DateTime<Utc>,
}

/// Every experiment Git call on this thread must find the board lock free.
fn require_free_board(flow: &Flow) {
    let c = flow.api.controller.clone();
    hooks::ON_GIT.set(Some(Box::new(move || {
        assert!(
            c.board.conn_for_events().is_ok(),
            "Git ran while this thread held the board lock"
        );
    })));
}

fn sha(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn board_sql(c: &Controller, sql: &str, values: &[&str]) {
    let conn = c.board.conn_for_events().unwrap();
    conn.execute(sql, rusqlite::params_from_iter(values))
        .unwrap();
}

/// Change the recorded decision, as a concurrent writer would.
fn change_decision(c: &Controller, card: &str) {
    board_sql(
        c,
        "UPDATE experiments SET payload=json_set(payload,'$.decision.preview','changed') WHERE card=?1",
        &[card],
    );
}

impl Experiment {
    fn call(&self, request: Value) -> Result<Value, String> {
        self.flow
            .api
            .controller
            .experiment(&self.owner, &self.project, request)
    }

    /// A card in Review whose sealed candidate is the winner of a finished
    /// experiment. The measurements are recorded directly.
    fn finished(dir: &Path) -> Self {
        let flow = Flow::new(dir);
        let c = flow.api.controller.clone();
        let card = flow.card.clone();
        let project = c.board.card(&card).unwrap().project_id;
        // The automatic review sweep never runs here: an operator approves.
        c.sweep_auto_triage().unwrap();
        c.sweep_auto_work().unwrap();
        assert_stage(&c, &card, CardStatus::Review, &["card.review"]);
        let owner = c
            .auth
            .setup_owner("owner", "fixture-pass")
            .unwrap()
            .unwrap()
            .token;
        require_free_board(&flow);
        let this = Self {
            flow,
            owner,
            project,
            start: Utc::now(),
        };
        this.call(json!({"op":"enable","enabled":true})).unwrap();
        c.experiment_fleet(
            &this.owner,
            json!({"op":"register","project":this.project,"worker":{"id":"w1","kind":"outbound","queue":"none",
                "token":"fixture-credential-private","verifiers":{"loom":"a".repeat(64)}}}),
        )
        .unwrap();
        // A hypothesis starts before the card reaches review.
        let status = |sql: &str| board_sql(&c, sql, &[&card]);
        status("UPDATE cards SET status='ready' WHERE id=?1");
        this.call(json!({"op":"create","card":card,"hypothesis":"Raise the value"}))
            .unwrap();
        status("UPDATE cards SET status='review' WHERE id=?1");
        this.call(json!({"op":"variant","card":card,"name":"one","patch":PATCH}))
            .unwrap();
        let contract = json!({"baseline":this.flow.base,"worker":"w1","workload":"fixture",
            "verifier":"loom","edit_paths":["src/lib.rs"],"model":"fixture","tools":["measure"],
            "gpu_seconds":10,"max_gpu_seconds":100,"max_attempts":8,
            "deadline":Utc::now().timestamp()+3600,"model_budget_micros":1});
        this.call(json!({"op":"approve","card":card,"contract":contract,"refresh_branch":"main"}))
            .unwrap();
        this
    }

    fn measure_and_finish(&self) {
        self.measure_with_guard(1.0);
    }

    fn measure_with_guard(&self, guard_ratio: f64) {
        let c = &self.flow.api.controller;
        let card = &self.flow.card;
        let view = self.call(json!({"op":"inspect","card":card})).unwrap();
        let exp = &view["experiment"];
        let revision = sha(PATCH);
        for id in ["run-1", "run-2"] {
            let mut contract = exp["contract"].clone();
            contract["handbook"] = json!("snapshot");
            contract["worker_pin"] = exp["worker_pin"].clone();
            let job = json!({"id":id,"project":self.project,"card":card,"variant":"one",
                "revision":revision,"patch":PATCH,"contract":contract,"key":id,"actor":"owner",
                "policy_pin":exp["policy_pin"]});
            let guard = json!({"1x37":{"ratio":guard_ratio,"passed":true}});
            let result = json!({"state":"completed","valid":true,"session_pass":true,"control":false,
                "replayed":false,"reconciled":false,"cancelled":false,"attempt_id":id,"job_id":id,
                "variant":"one","revision":revision,"guards":guard,
                "timings":{"1x2304":{"ratio":0.8,"passed":true,"ranges_separated":true},"1x37":{"ratio":guard_ratio}}});
            board_sql(
                c,
                "INSERT INTO experiment_attempts(id,card,effect_key,worker,actor,job,state,heartbeat,charge,result)
                 VALUES(?1,?2,?1,'w1','owner',?3,'completed',0,10,?4)",
                &[id, card, &job.to_string(), &result.to_string()],
            );
        }
        let preview = self.call(json!({"op":"preview","card":card})).unwrap();
        assert_eq!(preview["eligible"], true, "{preview}");
        self.call(json!({"op":"finish","card":card,"preview":preview["pin"]}))
            .unwrap();
        let preview = self.call(json!({"op":"preview","card":card})).unwrap();
        assert_eq!(preview["eligible"], true, "{preview}");
        assert!(preview["verified_candidate"].is_string(), "{preview}");
    }

    fn approve_review(&self) -> (u16, String) {
        self.flow.api.handle_with_auth(
            "POST",
            &format!("/api/cards/{}/review/approve", self.flow.card),
            "{}",
            None,
        )
    }

    fn pass(&mut self) -> Value {
        self.start += Duration::seconds(10);
        self.flow
            .api
            .controller
            .sweep_publications(self.start)
            .unwrap();
        self.flow.publication()
    }

    fn open_merge_request(dir: &Path) -> Self {
        let mut this = Self::finished(dir);
        this.measure_and_finish();
        let (status, body) = this.approve_review();
        assert_eq!(status, 200, "{body}");
        let state = this.pass();
        assert_eq!(state["state"], "pr_open", "{state}");
        this
    }

    /// A commit on the remote target, as the merge of another card makes one.
    fn merge_elsewhere(&self) -> String {
        let bare = &self.flow.bare;
        let tree = git(bare, &["rev-parse", "main^{tree}"]);
        let commit = git(
            bare,
            &[
                "-c",
                "user.name=GitLab",
                "-c",
                "user.email=gitlab@example.invalid",
                "commit-tree",
                &tree,
                "-p",
                "main",
                "-m",
                "Another card",
            ],
        );
        git(bare, &["update-ref", "refs/heads/main", &commit]);
        commit
    }

    /// Move the enrolled default branch with the real merge follow-up.
    fn follow_other_merge(&self) {
        let c = &self.flow.api.controller;
        let commit = self.merge_elsewhere();
        let other = c
            .board
            .create_card(&self.project, "Other", "", 0, &[])
            .unwrap();
        let project = c.board.project(&self.project).unwrap();
        let dest = crate::forge::Destination::from_project(&project).unwrap();
        c.follow_merge(&other, &dest, &commit);
        assert_eq!(
            git(&self.flow.repo.root, &["rev-parse", "refs/heads/main"]),
            commit,
            "{}",
            dump(c, &other.id)
        );
    }

    /// Merge the open request on the forge, outside the controller.
    fn merge_on_forge(&self, dir: &Path) {
        let bare = &self.flow.bare;
        let branch = self.flow.publication()["branch"]
            .as_str()
            .unwrap()
            .to_owned();
        let head = git(bare, &["rev-parse", &format!("refs/heads/{branch}")]);
        let tree = git(bare, &["rev-parse", &format!("{head}^{{tree}}")]);
        let commit = git(
            bare,
            &[
                "-c",
                "user.name=GitLab",
                "-c",
                "user.email=gitlab@example.invalid",
                "commit-tree",
                &tree,
                "-p",
                "main",
                "-p",
                &head,
                "-m",
                "Merge branch",
            ],
        );
        git(bare, &["update-ref", "refs/heads/main", &commit]);
        std::fs::write(dir.join("merged"), commit).unwrap();
    }
}

fn moved_local_target(dir: &Path) {
    let mut exp = Experiment::open_merge_request(dir);
    exp.follow_other_merge();
    let state = exp.pass();
    assert_eq!(state["state"], "waiting_on_checks", "{state}");
    exp.merge_on_forge(dir);
    let state = exp.pass();
    assert_eq!(state["state"], "merged", "{state}");
    let c = &exp.flow.api.controller;
    assert_stage(c, &exp.flow.card, CardStatus::Done, &["publish.merged"]);
}

fn changed_winner(dir: &Path) {
    let mut exp = Experiment::open_merge_request(dir);
    change_decision(&exp.flow.api.controller, &exp.flow.card);
    let state = exp.pass();
    assert_eq!(state["state"], "failed", "{state}");
    assert!(
        state["reason"].as_str().unwrap().contains("Experiment"),
        "{state}"
    );
}

fn changed_winner_then_merged(dir: &Path) {
    let mut exp = Experiment::open_merge_request(dir);
    change_decision(&exp.flow.api.controller, &exp.flow.card);
    exp.merge_on_forge(dir);
    let state = exp.pass();
    assert_eq!(state["state"], "merged", "{state}");
    let c = &exp.flow.api.controller;
    assert_stage(c, &exp.flow.card, CardStatus::Done, &["publish.merged"]);
}

fn changed_candidate(dir: &Path) {
    let mut exp = Experiment::open_merge_request(dir);
    let branch = exp.flow.publication()["branch"]
        .as_str()
        .unwrap()
        .to_owned();
    let other = exp.merge_elsewhere();
    git(
        &exp.flow.bare,
        &["update-ref", &format!("refs/heads/{branch}"), &other],
    );
    let state = exp.pass();
    assert_eq!(state["state"], "failed", "{state}");
    assert!(
        state["reason"].as_str().unwrap().contains("candidate"),
        "{state}"
    );
}

/// Before the merge request exists the full check stays.
fn moved_target_before_the_push(dir: &Path) {
    let mut exp = Experiment::finished(dir);
    exp.measure_and_finish();
    let (status, body) = exp.approve_review();
    assert_eq!(status, 200, "{body}");
    exp.follow_other_merge();
    let state = exp.pass();
    assert_eq!(state["state"], "failed", "{state}");
    assert!(
        state["reason"].as_str().unwrap().contains("target changed"),
        "{state}"
    );
    assert!(!dir.join("created").exists(), "a merge request was opened");
}

fn approval_sees_a_change_after_git(dir: &Path) {
    let exp = Experiment::finished(dir);
    exp.measure_and_finish();
    let (c, card) = (exp.flow.api.controller.clone(), exp.flow.card.clone());
    let ran = Rc::new(std::cell::Cell::new(false));
    let seen = ran.clone();
    hooks::AFTER_GIT.set(Some(Box::new(move || {
        seen.set(true);
        change_decision(&c, &card);
    })));
    let (status, body) = exp.approve_review();
    assert!(ran.get(), "no Git work before the transaction");
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("while Git ran"), "{body}");
    let c = &exp.flow.api.controller;
    assert_eq!(
        c.board.card(&exp.flow.card).unwrap().status,
        CardStatus::Review
    );
    assert!(c.board.publication(&exp.flow.card).unwrap().is_none());
}

fn publication_sees_a_change_after_git(dir: &Path) {
    let mut exp = Experiment::finished(dir);
    exp.measure_and_finish();
    let (status, body) = exp.approve_review();
    assert_eq!(status, 200, "{body}");
    let (c, card) = (exp.flow.api.controller.clone(), exp.flow.card.clone());
    hooks::AFTER_GIT.set(Some(Box::new(move || change_decision(&c, &card))));
    // The pass that raced does nothing: no push and no failure.
    let state = exp.pass();
    assert_eq!(state["state"], "requested", "{state}");
    assert!(!dir.join("created").exists(), "a merge request was opened");
    let state = exp.pass();
    assert_eq!(state["state"], "failed", "{state}");
    assert!(!dir.join("created").exists(), "a merge request was opened");
}

/// The automatic reviewer approves through the same check.
fn automatic_review_runs_git_without_the_lock(dir: &Path) {
    let exp = Experiment::finished(dir);
    exp.measure_and_finish();
    let ran = Rc::new(std::cell::Cell::new(false));
    let seen = ran.clone();
    hooks::AFTER_GIT.set(Some(Box::new(move || seen.set(true))));
    let c = &exp.flow.api.controller;
    c.sweep_auto_review().unwrap();
    assert!(
        ran.get(),
        "no Git work on this thread: {}",
        dump(c, &exp.flow.card)
    );
    assert_stage(
        c,
        &exp.flow.card,
        CardStatus::Review,
        &["auto_review.finished", "review.publish_requested"],
    );
}

/// No finished winner: the automatic approval settles the claim for the
/// operator and requests no publication.
fn automatic_review_of_an_unfinished_experiment(dir: &Path) {
    let exp = Experiment::finished(dir);
    let c = &exp.flow.api.controller;
    c.sweep_auto_review().unwrap();
    assert_stage(
        c,
        &exp.flow.card,
        CardStatus::Review,
        &["auto_review.finished"],
    );
    assert!(!kinds(c, &exp.flow.card)
        .iter()
        .any(|kind| kind == "review.publish_requested"));
    let open: i64 = c
        .board
        .conn_for_events()
        .unwrap()
        .query_row(
            "SELECT count(*) FROM auto_review_claims WHERE result IS NULL",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(open, 0, "{}", dump(c, &exp.flow.card));
}

/// Refresh runs Git too; the lock check covers it.
fn refresh_runs_git_without_the_lock(dir: &Path) {
    let exp = Experiment::finished(dir);
    exp.follow_other_merge();
    let detail = exp
        .call(json!({"op":"refresh","card":exp.flow.card}))
        .unwrap();
    assert_eq!(
        detail["baseline"],
        git(&exp.flow.repo.root, &["rev-parse", "refs/heads/main"]).as_str()
    );
}

macro_rules! forge_test {
    ($name:ident, $body:ident) => {
        #[test]
        fn $name() {
            in_fake_forge(
                concat!("experiment_publication::", stringify!($name)),
                $body,
            );
        }
    };
}

forge_test!(
    a_moved_local_target_does_not_fail_an_open_publication,
    moved_local_target
);
forge_test!(a_changed_winner_fails_an_open_publication, changed_winner);
forge_test!(
    an_observed_merge_completes_the_card_after_a_change,
    changed_winner_then_merged
);
forge_test!(
    a_changed_candidate_fails_an_open_publication,
    changed_candidate
);
forge_test!(
    a_moved_target_still_stops_the_first_push,
    moved_target_before_the_push
);
forge_test!(
    approval_refuses_a_change_made_after_git,
    approval_sees_a_change_after_git
);
forge_test!(
    publication_retries_a_change_made_after_git,
    publication_sees_a_change_after_git
);
forge_test!(
    automatic_review_settles_an_unfinished_experiment,
    automatic_review_of_an_unfinished_experiment
);
forge_test!(
    automatic_review_runs_git_without_the_board_lock,
    automatic_review_runs_git_without_the_lock
);
forge_test!(
    refresh_runs_git_without_the_board_lock,
    refresh_runs_git_without_the_lock
);

/// 1.02 - 1.0 does not survive a JSON round trip with the same bits.
fn inexact_guard_regression(dir: &Path) {
    let mut experiment = Experiment::finished(dir);
    experiment.measure_with_guard(1.02);
    let (status, body) = experiment.approve_review();
    assert_eq!(status, 200, "{body}");
    let state = experiment.pass();
    assert_eq!(state["state"], "pr_open", "{state}");
}
forge_test!(
    a_winner_with_an_inexact_guard_regression_stays_publishable,
    inexact_guard_regression
);
