//! A worker that ends after its reservation releases the exact attempt,
//! whatever path started it.

use super::*;
use crate::agent::{InferenceRouter, ModelResponse, ScriptedModel};
use crate::board::CardStatus;
use crate::controller::Controller;
use crate::fixture::DisposableRepo;
use std::sync::Arc;

const MANUAL: &str = "The card run stopped while this attempt was running.";
const AUTOMATIC: &str = "The automatic worker stopped while this attempt was running.";
const INJECTED: &str = "injected outcome failure";

#[derive(Clone, Copy, PartialEq)]
enum Fail {
    Error,
    Panic,
}

struct Fixture {
    c: Arc<Controller>,
    _repo: DisposableRepo,
    project: String,
    provider: String,
}

fn fixture(name: &str) -> Fixture {
    let repo = DisposableRepo::new(name);
    let c = Arc::new(Controller::open_fixture(&Controller::scratch(name), 1).unwrap());
    let project = c.board.create_project("Settlement").unwrap().id;
    crate::git_projects::locate(&c.board, &project, repo.root.to_str().unwrap()).unwrap();
    // Nothing listens here: no model ever answers.
    let provider = c
        .providers
        .create_with_protocol(
            "local",
            crate::provider_config::ProviderKind::Local,
            "fixture",
            Some("http://127.0.0.1:9"),
            crate::provider_config::AuthSource::None,
            crate::provider_config::ProviderProtocol::OpenAI,
        )
        .unwrap()
        .id;
    Fixture {
        c,
        _repo: repo,
        project,
        provider,
    }
}

impl Fixture {
    fn card(&self) -> String {
        let card = self
            .c
            .board
            .create_card(&self.project, "run", "", 0, &[])
            .unwrap();
        self.c.board.ready(&card.id).unwrap();
        card.id
    }

    fn put(&self, card: &str, body: Value) {
        let (status, text) = crate::server::Api::new(self.c.clone()).handle(
            "PUT",
            &format!("/api/cards/{card}/execution"),
            &body.to_string(),
        );
        assert_eq!(status, 200, "{text}");
    }

    /// Run `card` until its planner phase parks behind a busy provider.
    fn park(&self, card: &str) {
        self.phases(card);
        self.c.gate.set_limit(&self.provider, Some(1)).unwrap();
        let busy = self.c.gate.try_acquire(&self.provider).unwrap();
        let parked = run_card(&self.c, card, &short_wait()).unwrap();
        assert_eq!(parked.status, "waiting_on_model", "{parked:?}");
        assert_eq!(self.notes(card, "Attempt outcome unknown"), 0);
        assert!(self.open(card).is_empty());
        drop(busy);
    }

    fn phases(&self, card: &str) {
        let target = json!({"provider_id": self.provider, "model": "fixture"});
        self.put(
            card,
            json!({"planner_model": target.clone(), "editor_model": target}),
        );
    }

    fn open(&self, card: &str) -> Vec<String> {
        self.c
            .board
            .attempts(card)
            .unwrap()
            .into_iter()
            .filter(|attempt| attempt.finished_at.is_none())
            .map(|attempt| attempt.id)
            .collect()
    }

    fn notes(&self, card: &str, title: &str) -> usize {
        self.c
            .notifications
            .list(false)
            .unwrap()
            .iter()
            .filter(|n| n.card_id.as_deref() == Some(card) && n.title == title)
            .count()
    }

    fn assert_settled(&self, card: &str, attempts: usize, reason: &str) {
        let all = self.c.board.attempts(card).unwrap();
        assert_eq!(all.len(), attempts, "nothing is replayed: {all:?}");
        assert!(self.open(card).is_empty(), "the attempt is still open");
        assert_eq!(self.c.board.card(card).unwrap().status, CardStatus::Blocked);
        let block = self.c.board.blocks(card).unwrap().pop().unwrap();
        assert!(block.reason.starts_with(reason), "{block:?}");
        assert!(block.reason.contains("unknown"), "{block:?}");
        assert_eq!(
            self.c.board.active_dispatch_slots(&self.project).unwrap(),
            0
        );
        assert_eq!(self.notes(card, "Attempt outcome unknown"), 1);
        assert_eq!(self.notes(card, "Dispatch ended without a receipt"), 0);
        assert_eq!(self.notes(card, "Automatic dispatch needs attention"), 0);
    }
}

fn short_wait() -> CardRunPolicy {
    CardRunPolicy {
        phase_queue_wait: Some(Duration::from_millis(100)),
        ..Default::default()
    }
}

/// Stop the run from recording its own outcome, or make the worker panic.
fn inject(c: &Controller, fail: Fail) {
    if fail == Fail::Panic {
        panic!("injected worker panic");
    }
    c.board
        .conn_for_events()
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER IF NOT EXISTS injected BEFORE INSERT ON events
             WHEN NEW.kind='attempt.run_outcome' AND NEW.detail NOT LIKE '%\"outcome\":\"unknown\"%'
             BEGIN SELECT RAISE(ABORT,'injected outcome failure'); END;",
        )
        .unwrap();
}

/// Inject on this thread, after the reservation and before model I/O.
fn arm(c: &Arc<Controller>, fail: Fail) {
    let c = c.clone();
    BEFORE_MODEL_CONTEXT.with(|hook| hook.replace(Some(Box::new(move || inject(&c, fail)))));
}

fn scripted(
    c: &Arc<Controller>,
    before: impl Fn(&Controller) + Send + Sync + 'static,
) -> CardRunPolicy {
    let c = c.clone();
    CardRunPolicy {
        router_builder: Some(Box::new(move || {
            before(&c);
            InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
                ModelResponse::Text("Done.".into()),
            ]))])
        })),
        ..Default::default()
    }
}

/// The caller of a failing run still gets an error.
fn assert_returns_error<T: std::fmt::Debug>(fail: Fail, run: impl FnOnce() -> Result<T, String>) {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run))
        .expect("the panic must not leave the run");
    let error = result.expect_err("the run must report its failure");
    let expected = match fail {
        Fail::Error => INJECTED,
        Fail::Panic => "injected worker panic",
    };
    assert!(error.contains(expected), "{error}");
}

fn manual(fail: Fail) {
    let f = fixture("settle-manual");
    let card = f.card();
    let policy = scripted(&f.c, move |c| inject(c, fail));
    assert_returns_error(fail, || run_card(&f.c, &card, &policy));
    f.assert_settled(&card, 1, MANUAL);
    assert_eq!(
        f.c.lifecycle
            .run_for_card(&card)
            .unwrap()
            .unwrap()
            .terminal
            .map(|_| ()),
        Some(())
    );
}

#[test]
fn a_manual_run_error_releases_the_attempt_and_reaches_the_caller() {
    manual(Fail::Error);
}

#[test]
fn a_manual_run_panic_releases_the_attempt_and_reaches_the_caller() {
    manual(Fail::Panic);
}

fn legacy_auto_run_card(fail: Fail) {
    let f = fixture("settle-auto-run-card");
    let card = f.card();
    arm(&f.c, fail);
    assert_returns_error(fail, || f.c.auto_run_card(&card, 3));
    f.assert_settled(&card, 1, MANUAL);
}

#[test]
fn an_auto_run_card_error_releases_the_attempt() {
    legacy_auto_run_card(Fail::Error);
}

#[test]
fn an_auto_run_card_panic_releases_the_attempt() {
    legacy_auto_run_card(Fail::Panic);
}

fn override_sweep(fail: Fail) {
    let f = fixture("settle-override-sweep");
    let card = f.card();
    f.put(&card, json!({"auto_run": true}));
    arm(&f.c, fail);
    assert_returns_error(fail, || f.c.auto_sweep());
    f.assert_settled(&card, 1, MANUAL);
}

#[test]
fn an_override_sweep_error_releases_the_attempt() {
    override_sweep(Fail::Error);
}

#[test]
fn an_override_sweep_panic_releases_the_attempt() {
    override_sweep(Fail::Panic);
}

fn queued_resume(fail: Fail) {
    let f = fixture("settle-queued");
    let card = f.card();
    f.park(&card);
    arm(&f.c, fail);
    assert_returns_error(fail, || f.c.drain_provider_queues());
    // The parked attempt and the resumed one. No third one.
    f.assert_settled(&card, 2, MANUAL);
}

#[test]
fn a_resumed_phase_error_releases_the_new_attempt() {
    queued_resume(Fail::Error);
}

#[test]
fn a_resumed_phase_panic_releases_the_new_attempt() {
    queued_resume(Fail::Panic);
}

fn dispatch_that_cannot_record(fail: Fail) {
    let f = fixture("settle-dispatch");
    let card = f.card();
    // The dispatch handler cannot record its own failure either.
    inject(&f.c, Fail::Error);
    arm(&f.c, fail);
    f.c.tick(&f.project).unwrap();
    f.assert_settled(&card, 1, MANUAL);
}

#[test]
fn a_dispatch_error_that_cannot_be_recorded_releases_the_attempt() {
    dispatch_that_cannot_record(Fail::Error);
}

#[test]
fn a_dispatch_panic_that_cannot_be_recorded_releases_the_attempt() {
    dispatch_that_cannot_record(Fail::Panic);
}

#[test]
fn a_reservation_that_fails_after_its_claim_releases_the_attempt() {
    let f = fixture("settle-claim");
    let card = f.card();
    rusqlite::Connection::open(f.c.dir.join("journal.db"))
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER lost BEFORE INSERT ON intents
             BEGIN SELECT RAISE(ABORT,'injected'); END;",
        )
        .unwrap();
    let outcome = run_card(&f.c, &card, &Default::default()).unwrap();
    assert_eq!(outcome.status, "blocked", "{outcome:?}");
    assert_eq!(outcome.card_state, CardStatus::Blocked, "{outcome:?}");
    assert!(outcome.error.unwrap().contains("injected"));
    f.assert_settled(&card, 1, MANUAL);
}

fn operator_stop(fail: Fail) {
    let f = fixture("settle-stopped");
    let card = f.card();
    let id = card.clone();
    let policy = scripted(&f.c, move |c| {
        for session in c.sessions.card_sessions(&id).unwrap() {
            c.sessions.stop(&session, None).unwrap();
        }
        inject(c, fail);
    });
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_card(&f.c, &card, &policy)
    }));
    assert!(!matches!(result, Ok(Ok(_))), "{result:?}");
    assert_eq!(f.open(&card).len(), 1, "the operator owns this attempt");
    assert_eq!(f.c.board.card(&card).unwrap().status, CardStatus::Running);
    assert_eq!(f.notes(&card, "Attempt outcome unknown"), 0);
}

#[test]
fn an_operator_stop_is_not_settled_after_an_error() {
    operator_stop(Fail::Error);
}

#[test]
fn an_operator_stop_is_not_settled_after_a_panic() {
    operator_stop(Fail::Panic);
}

fn autonomous_queued_resume(fail: Fail) {
    let f = fixture("settle-auto-queued");
    let reviewer = crate::agents::AgentDefinition {
        name: "settlement-reviewer".into(),
        scope: crate::agents::AgentScope::Project(f.project.clone()),
        ..f.c.agents.global().unwrap()
    };
    f.c.agents.upsert(&reviewer).unwrap();
    let profile =
        f.c.save_profile(
            &f.project,
            None,
            crate::profiles::ProfileConfig {
                name: "Reviewer".into(),
                agent: Some(reviewer.name),
                ..Default::default()
            },
        )
        .unwrap()
        .id;
    let settings = ProjectSettings {
        auto_triage: true,
        auto_review_profile: Some(profile.clone()),
        auto_review_binding: Some(f.c.auto_review_identity(&f.project, &profile).unwrap().2),
        verification_command: Some("test -f app.rs".into()),
        ..Default::default()
    };
    f.c.board
        .set_project_settings(&f.project, &settings)
        .unwrap();
    let card =
        f.c.board
            .create_triage_card(&f.project, "Update", "", 0)
            .unwrap();
    let claim = f.c.board.claim_auto_triage(&card).unwrap().unwrap();
    let decision = crate::auto_triage::decision::Decision::parse(
        r#"{"kind":"single","specification":{"goal":"Update","approach":"Edit app.rs","acceptance_checks":["app.rs exists"]}}"#,
    )
    .unwrap();
    f.c.board.apply_auto_triage(&claim, &decision).unwrap();
    let card = card.id;
    f.phases(&card);
    f.c.gate.set_limit(&f.provider, Some(1)).unwrap();
    let busy = f.c.gate.try_acquire(&f.provider).unwrap();
    let parked =
        f.c.auto_sweep_project(&f.project, &settings, &short_wait())
            .unwrap()
            .remove(0);
    assert_eq!(parked.status, "waiting_on_model", "{parked:?}");
    assert!(f.open(&card).is_empty());
    drop(busy);
    arm(&f.c, fail);
    assert_returns_error(fail, || f.c.drain_provider_queues());
    f.assert_settled(&card, 2, AUTOMATIC);
}

#[test]
fn an_autonomous_resumed_phase_error_releases_the_new_attempt() {
    autonomous_queued_resume(Fail::Error);
}

#[test]
fn an_autonomous_resumed_phase_panic_releases_the_new_attempt() {
    autonomous_queued_resume(Fail::Panic);
}

#[test]
fn an_external_agent_run_is_settled_only_with_proof_that_it_ended() {
    use crate::card_run_lifecycle::dispatch::unproven_stop;
    assert!(unproven_stop(false, true, false).is_none());
    assert!(unproven_stop(true, true, true).is_some());
    assert!(unproven_stop(true, false, false).is_some());
    let proven = cfg!(any(target_os = "linux", target_os = "android"));
    assert_eq!(unproven_stop(true, false, true).is_none(), proven);
}
