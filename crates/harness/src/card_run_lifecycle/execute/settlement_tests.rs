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

/// A real process that works in `directory`, ended on drop.
#[cfg(target_os = "linux")]
struct Worker(std::process::Child);

#[cfg(target_os = "linux")]
impl Worker {
    fn in_directory(directory: &std::path::Path) -> Self {
        Self(
            std::process::Command::new("sleep")
                .arg("60")
                .current_dir(directory)
                .spawn()
                .unwrap(),
        )
    }
}

#[cfg(target_os = "linux")]
impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Fixture {
    fn sandbox_off(&self) {
        let mut settings = self.c.board.project_settings(&self.project).unwrap();
        settings.sandbox.mode = crate::sandbox::Mode::Off;
        self.c
            .board
            .set_project_settings(&self.project, &settings)
            .unwrap();
    }

    fn assert_left_open(&self, card: &str, why: &str) {
        assert_eq!(self.open(card).len(), 1, "the worker can still write");
        assert_eq!(self.c.board.card(card).unwrap().status, CardStatus::Running);
        let notes: Vec<_> = self
            .c
            .notifications
            .list(false)
            .unwrap()
            .into_iter()
            .filter(|n| n.title == "Running card needs a release")
            .collect();
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].body.contains(why), "{}", notes[0].body);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn an_unconfined_run_with_a_live_process_stays_open() {
    for fail in [Fail::Error, Fail::Panic] {
        let f = fixture("settle-unconfined");
        f.sandbox_off();
        let card = f.card();
        let worker = Worker::in_directory(&f._repo.root);
        let policy = scripted(&f.c, move |c| inject(c, fail));
        assert_returns_error(fail, || run_card(&f.c, &card, &policy));
        let directory = f._repo.root.canonicalize().unwrap();
        f.assert_left_open(
            &card,
            &format!(
                "Another process is working in {} (process {})",
                directory.display(),
                worker.0.id()
            ),
        );
        drop(worker);
        f.c.release_card(&card).unwrap();
        assert!(f.open(&card).is_empty());
        assert_eq!(f.c.board.attempts(&card).unwrap().len(), 1);
        assert_eq!(f.notes(&card, "Attempt outcome unknown"), 0);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn an_unconfined_dispatched_panic_with_a_live_process_stays_open() {
    let f = fixture("settle-unconfined-dispatch");
    f.sandbox_off();
    let card = f.card();
    let _worker = Worker::in_directory(&f._repo.root);
    arm(&f.c, Fail::Panic);
    f.c.tick(&f.project).unwrap();
    f.assert_left_open(&card, "Another process is working in");
}

#[cfg(target_os = "linux")]
#[test]
fn an_unconfined_run_without_a_process_is_settled() {
    let f = fixture("settle-unconfined-clean");
    f.sandbox_off();
    let card = f.card();
    let policy = scripted(&f.c, |c| inject(c, Fail::Error));
    assert_returns_error(Fail::Error, || run_card(&f.c, &card, &policy));
    f.assert_settled(&card, 1, MANUAL);
}

#[test]
fn a_stop_while_settlement_waits_keeps_the_attempt() {
    let f = fixture("settle-stop-late");
    let card = f.card();
    let c = f.c.clone();
    let id = card.clone();
    crate::card_run_lifecycle::dispatch::AFTER_SERVERS_STOPPED.set(Some(Box::new(move || {
        for session in c.sessions.card_sessions(&id).unwrap() {
            c.sessions.stop(&session, None).unwrap();
        }
    })));
    let policy = scripted(&f.c, |c| inject(c, Fail::Error));
    assert_returns_error(Fail::Error, || run_card(&f.c, &card, &policy));
    assert_eq!(f.open(&card).len(), 1, "the operator stopped this attempt");
    assert_eq!(f.notes(&card, "Attempt outcome unknown"), 0);
}

#[test]
fn the_legacy_sweep_checks_a_lowered_attempt_limit_first() {
    let f = fixture("legacy-limit");
    let card = f.card();
    f.put(&card, json!({"auto_run": true, "auto_max_attempts": 2}));
    for n in 0..2 {
        f.c.board
            .conn_for_events()
            .unwrap()
            .execute(
                "INSERT INTO events (at, card_id, kind, detail) VALUES (?1, ?2, 'attempt.run_outcome', ?3)",
                rusqlite::params![
                    chrono::Utc::now().to_rfc3339(),
                    card,
                    json!({"attempt_id": format!("old-{n}"), "instructions": [], "error": "failed", "files_changed": "", "failed_checks": []}).to_string()
                ],
            )
            .unwrap();
    }
    assert_eq!(consecutive_failures(&f.c.board, &card).unwrap(), 2);
    f.c.auto_sweep().unwrap();
    assert!(f.c.board.attempts(&card).unwrap().is_empty());
    assert_eq!(f.c.board.card(&card).unwrap().status, CardStatus::Ready);
}

fn operator(c: &Arc<Controller>, card: &str, action: &str) {
    let (status, text) = crate::server::Api::new(c.clone()).handle(
        "POST",
        &format!("/api/cards/{card}/{action}"),
        "",
    );
    assert_eq!(status, 200, "{text}");
}

/// A run during which the operator pauses the card.
fn paused_run(c: &Arc<Controller>, card: &str) -> CardRunPolicy {
    let (c, card) = (c.clone(), card.to_owned());
    CardRunPolicy {
        router_builder: Some(Box::new(move || {
            operator(&c, &card, "pause");
            InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
                ModelResponse::Text("Done.".into()),
            ]))])
        })),
        ..Default::default()
    }
}

#[test]
fn a_paused_manual_run_frees_the_card_for_the_next_run() {
    let f = fixture("settle-paused-manual");
    let card = f.card();
    let _ = run_card(&f.c, &card, &paused_run(&f.c, &card));
    assert!(f.open(&card).is_empty(), "the attempt is still open");
    assert_eq!(f.c.board.card(&card).unwrap().status, CardStatus::Paused);
    assert_eq!(f.c.board.active_dispatch_slots(&f.project).unwrap(), 0);
    operator(&f.c, &card, "resume");
    let outcome = run_card(&f.c, &card, &scripted(&f.c, |_| {})).unwrap();
    assert_eq!(
        f.c.board.attempts(&card).unwrap().len(),
        2,
        "a new attempt is reserved: {outcome:?}"
    );
    assert!(f.open(&card).is_empty());
}

#[cfg(target_os = "linux")]
#[test]
fn a_paused_unconfined_run_with_a_live_process_stays_open() {
    let f = fixture("settle-paused-live");
    f.sandbox_off();
    let card = f.card();
    let worker = Worker::in_directory(&f._repo.root);
    let _ = run_card(&f.c, &card, &paused_run(&f.c, &card));
    assert_eq!(f.open(&card).len(), 1, "a process can still write");
    assert_eq!(f.notes(&card, "Stopped card keeps an open attempt"), 1);

    // The operator inspects the card and closes the attempt.
    drop(worker);
    let listed =
        f.c.stalled_cards(&f.project, chrono::Duration::minutes(10))
            .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["card_id"], card.as_str());
    assert_eq!(listed[0]["stopped"], true);
    operator(&f.c, &card, "release");
    assert!(f.open(&card).is_empty());
    assert_eq!(f.c.board.card(&card).unwrap().status, CardStatus::Paused);
    assert!(
        f.c.release_card(&card).is_err(),
        "nothing is left to release"
    );
    operator(&f.c, &card, "resume");
    let _ = run_card(&f.c, &card, &scripted(&f.c, |_| {}));
    assert_eq!(f.c.board.attempts(&card).unwrap().len(), 2);
}

#[test]
fn a_paused_autonomous_run_frees_the_card_for_the_next_run() {
    use crate::agents::{AgentDefinition, AgentScope};
    use crate::model_routing::{ModelRoute, ModelTarget};
    use tiny_http::{Response, Server};

    let repo = DisposableRepo::new("settle-paused-auto");
    let c =
        Arc::new(Controller::open_fixture(&Controller::scratch("settle-paused-auto"), 1).unwrap());
    let project = c.board.create_project("Settlement").unwrap().id;
    crate::git_projects::locate(&c.board, &project, repo.root.to_str().unwrap()).unwrap();
    let reviewer = AgentDefinition {
        name: "independent-reviewer".into(),
        soul_md: String::new(),
        system_prompt: "Review the candidate.".into(),
        model: String::new(),
        planner_model: None,
        editor_model: None,
        tool_allow: vec![],
        scope: AgentScope::Project(project.clone()),
    };
    c.agents.upsert(&reviewer).unwrap();
    let profile = c
        .save_profile(
            &project,
            None,
            crate::profiles::ProfileConfig {
                name: "Reviewer".into(),
                agent: Some(reviewer.name),
                ..Default::default()
            },
        )
        .unwrap();
    let settings = ProjectSettings {
        auto_triage: true,
        auto_review_binding: Some(c.auto_review_identity(&project, &profile.id).unwrap().2),
        auto_review_profile: Some(profile.id),
        local_only: true,
        verification_command: Some("true".into()),
        ..Default::default()
    };
    c.board.set_project_settings(&project, &settings).unwrap();
    let card = c
        .board
        .create_triage_card(&project, "Fix total", "Sum the rows.", 0)
        .unwrap()
        .id;
    let triage = c
        .board
        .claim_auto_triage(&c.board.card(&card).unwrap())
        .unwrap()
        .unwrap();
    let decision = crate::auto_triage::decision::Decision::parse(
        r#"{"kind":"single","specification":{"goal":"Fix total","approach":"Sum rows","acceptance_checks":["Total is correct"]}}"#,
    )
    .unwrap();
    c.board.apply_auto_triage(&triage, &decision).unwrap();
    let server = Server::http("127.0.0.1:0").unwrap();
    let provider = c
        .providers
        .create(
            "local",
            crate::provider_config::ProviderKind::Local,
            "fixture",
            Some(&format!("http://{}", server.server_addr())),
            crate::provider_config::AuthSource::None,
        )
        .unwrap();
    c.routes
        .upsert(&ModelRoute {
            key: card.clone(),
            project_id: Some(project.clone()),
            primary: ModelTarget {
                provider_id: provider.id,
                model: "fixture".into(),
            },
            fallbacks: vec![],
        })
        .unwrap();
    let (pauser, paused) = (c.clone(), card.clone());
    std::thread::spawn(move || {
        for (index, mut request) in server.incoming_requests().enumerate() {
            std::io::copy(request.as_reader(), &mut std::io::sink()).unwrap();
            if index == 0 {
                operator(&pauser, &paused, "pause");
            }
            let _ = request.respond(Response::from_string(
                r#"{"choices":[{"message":{"content":"Done."}}]}"#,
            ));
        }
    });
    let run = || {
        run_card_autonomous(
            &c,
            &card,
            &CardRunPolicy::default(),
            &settings,
            &RunClaim::default(),
        )
    };
    let open = || {
        let attempts = c.board.attempts(&card).unwrap();
        attempts.iter().filter(|a| a.finished_at.is_none()).count()
    };
    let _ = run();
    assert_eq!(open(), 0, "the attempt is still open");
    assert_eq!(c.board.card(&card).unwrap().status, CardStatus::Paused);
    operator(&c, &card, "resume");
    let outcome = run();
    assert_eq!(
        c.board.attempts(&card).unwrap().len(),
        2,
        "a new attempt is reserved: {outcome:?}"
    );
    assert_eq!(open(), 0);
}

#[test]
fn dispatched_worker_panic_settles_with_panicked_true() {
    // Part 1: dispatched panic preserves redacted panic evidence in worker_error.
    let f = fixture("settle-dispatch-panic-evidence");
    let card = f.card();
    let c = f.c.clone();
    BEFORE_MODEL_CONTEXT.with(|hook| {
        hook.replace(Some(Box::new(move || {
            let _ = &c;
            panic!("boom token=sk-1234567890abcdefghijklmnop");
        })))
    });
    f.c.tick(&f.project).unwrap();
    let events = f.c.board.events(&card).unwrap();
    let outcome = events
        .iter()
        .find(|e| e.kind == "attempt.run_outcome")
        .expect("attempt.run_outcome recorded");
    assert!(
        outcome.detail.contains("boom"),
        "expected panic evidence in outcome detail, got {}",
        outcome.detail
    );
    assert!(
        !outcome.detail.contains("sk-1234567890abcdefghijklmnop"),
        "panic evidence must be redacted: {}",
        outcome.detail
    );

    // Part 2: dispatched ACP panic calls settle(..., true), so even a confined
    // attempt is treated as unproven and left open with a release notification.
    let f = fixture("settle-dispatch-acp-panic");
    let card = f.card();
    let attempt = format!("attempt-{}", uuid::Uuid::new_v4());
    let policy = CardRunPolicy {
        acp: Some(crate::acp_client::card::AcpCardTarget {
            agent: "fixture-acp".into(),
            model_id: None,
        }),
        ..Default::default()
    };
    let session = std::cell::OnceCell::new();
    let reserved = || {
        panic!("acp boom sk-1234567890abcdefghijklmnop");
    };
    let result = run_card_stream(
        &f.c,
        &card,
        &policy,
        None,
        None,
        None,
        false,
        Some(StartSignal::Dispatch {
            attempt: &attempt,
            reserved: &reserved,
            session: &session,
            queue_head: None,
            unattended: false,
        }),
    );
    let _ = result;
    f.assert_left_open(&card, "The external agent process was not ended");
}
