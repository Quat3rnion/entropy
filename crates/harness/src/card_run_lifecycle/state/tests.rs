use super::*;
use crate::dispatch::Dispatcher;
use std::io::BufRead;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;

struct Fixture {
    dir: PathBuf,
    board: Arc<Board>,
    card: String,
    attempt: String,
}

impl Fixture {
    fn legacy() -> Self {
        let dir = std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .join(format!("card-run-lifecycle-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let board = Arc::new(Board::open(&dir.join("board.db")).unwrap());
        let project = board.create_project("Card run").unwrap();
        let card = board
            .create_card(&project.id, "Run", "", 0, &[])
            .unwrap()
            .id;
        board.ready(&card).unwrap();
        let dispatcher = Dispatcher::new(board.clone(), 1);
        let attempt = dispatcher.dispatch(&project.id).unwrap().pop().unwrap().id;
        Self {
            dir,
            board,
            card,
            attempt,
        }
    }

    fn new() -> Self {
        let fixture = Self::legacy();
        start_in(&fixture.board.conn_for_events().unwrap(), &fixture.attempt).unwrap();
        fixture
    }

    fn run(&self) -> Run<'_> {
        Run::new(&self.board, &self.attempt)
    }

    fn assert_projection(&self, stage: Stage, progress: Progress) {
        let state = load(&self.board.conn_for_events().unwrap(), &self.attempt)
            .unwrap()
            .unwrap();
        assert_eq!(state.stage, stage);
        assert_eq!(state.progress, progress);
        let card = self.board.card(&self.card).unwrap();
        let attempt = self.board.attempts(&self.card).unwrap().pop().unwrap();
        let (card_status, finished) = match progress {
            Progress::Closed(_, status) => (status, true),
            _ => (CardStatus::Running, false),
        };
        assert_eq!(card.status, card_status);
        assert_eq!(attempt.finished_at.is_some(), finished);
    }

    fn stage(&self, run: &Run<'_>, stage: Stage, call: impl FnOnce(&str)) {
        let prepared = run.prepare(stage).unwrap();
        self.assert_projection(stage, Progress::Prepared);
        run.invoke(stage, |key| {
            self.assert_projection(stage, Progress::Started);
            assert_eq!(prepared, key);
            call(key);
        })
        .unwrap();
        if stage != Stage::Handoff {
            self.assert_projection(stage, Progress::Observed);
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn planner_editor_verifier_and_handoff_advance_the_owning_attempt() {
    let fixture = Fixture::new();
    let run = fixture.run();
    fixture.assert_projection(Stage::Reserved, Progress::Observed);
    assert!(run.prepare(Stage::Verify).is_err());
    let mut calls = Vec::new();
    for (stage, name) in [
        (Stage::Setup, "setup"),
        (Stage::Planner, "planner"),
        (Stage::Editor, "editor"),
        (Stage::Verify, "verify"),
    ] {
        fixture.stage(&run, stage, |key| calls.push((name, key.to_owned())));
    }
    fixture.stage(&run, Stage::Handoff, |_| {
        fixture
            .board
            .finish_card_run(&fixture.attempt, "{}", None, None)
            .unwrap();
    });
    fixture.assert_projection(
        Stage::Handoff,
        Progress::Closed(Exit::Review, CardStatus::Review),
    );
    assert_eq!(
        calls.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
        ["setup", "planner", "editor", "verify"]
    );
    assert_eq!(
        calls
            .iter()
            .map(|(_, key)| key)
            .collect::<std::collections::HashSet<_>>()
            .len(),
        4
    );
    assert!(run
        .invoke(Stage::Handoff, |_| panic!("not a second handoff"))
        .is_err());
}

#[test]
fn a_pre_change_attempt_is_not_adopted() {
    let fixture = Fixture::legacy();
    fixture
        .board
        .conn_for_events()
        .unwrap()
        .execute("DROP TABLE card_run_states", [])
        .unwrap();
    let board = Board::open(&fixture.dir.join("board.db")).unwrap();
    let run = Run::new(&board, &fixture.attempt);
    assert!(run.prepare(Stage::Setup).is_err());
    assert!(run
        .invoke(Stage::Setup, |_| panic!("legacy effect must not run"))
        .is_err());
    assert!(fixture.board.retry_attempt(&fixture.attempt).unwrap());
    assert!(
        load(&fixture.board.conn_for_events().unwrap(), &fixture.attempt)
            .unwrap()
            .is_none()
    );
}

const STEPS: [Stage; 5] = [
    Stage::Setup,
    Stage::Planner,
    Stage::Editor,
    Stage::Verify,
    Stage::Handoff,
];

#[test]
fn crash_child() {
    let Ok(path) = std::env::var("ENTROPY_LIFECYCLE_CRASH_PATH") else {
        return;
    };
    let board = Board::open(path.as_ref()).unwrap();
    let id = std::env::var("ENTROPY_LIFECYCLE_CRASH_ATTEMPT").unwrap();
    let stage: Stage =
        serde_json::from_str(&std::env::var("ENTROPY_LIFECYCLE_CRASH_STAGE").unwrap()).unwrap();
    let run = Run::new(&board, &id);
    for previous in STEPS.into_iter().take_while(|previous| *previous != stage) {
        run.prepare(previous).unwrap();
        run.invoke(previous, |_| {}).unwrap();
    }
    run.prepare(stage).unwrap();
    if std::env::var_os("ENTROPY_LIFECYCLE_CRASH_STARTED").is_some() {
        let key = run.claim(stage).unwrap();
        if let Ok(path) = std::env::var("ENTROPY_LIFECYCLE_CRASH_EFFECT") {
            std::fs::write(path, key).unwrap();
        }
    }
    if let Ok(session) = std::env::var("ENTROPY_LIFECYCLE_CRASH_SESSION") {
        run.project(Projection {
            session: Some((session, SessionStatus::Completed)),
            worker: Some(TerminalKind::Review),
        })
        .unwrap();
        board.finish_card_run(&id, "{}", None, None).unwrap();
    }
    println!("lifecycle child ready");
    loop {
        std::thread::park();
    }
}

fn kill_at(
    fixture: &Fixture,
    stage: Stage,
    started: bool,
    session: Option<&str>,
    effect: Option<&std::path::Path>,
) {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "card_run_lifecycle::state::tests::crash_child",
            "--nocapture",
        ])
        .env("ENTROPY_LIFECYCLE_CRASH_PATH", fixture.dir.join("board.db"))
        .env("ENTROPY_LIFECYCLE_CRASH_ATTEMPT", &fixture.attempt)
        .env(
            "ENTROPY_LIFECYCLE_CRASH_STAGE",
            serde_json::to_string(&stage).unwrap(),
        )
        .stdout(Stdio::piped());
    if started {
        command.env("ENTROPY_LIFECYCLE_CRASH_STARTED", "1");
    }
    if let Some(session) = session {
        command.env("ENTROPY_LIFECYCLE_CRASH_SESSION", session);
    }
    if let Some(effect) = effect {
        command.env("ENTROPY_LIFECYCLE_CRASH_EFFECT", effect);
    }
    let mut child = command.spawn().unwrap();
    let ready = std::io::BufReader::new(child.stdout.take().unwrap())
        .lines()
        .any(|line| line.unwrap().contains("lifecycle child ready"));
    assert!(ready, "stopped before crash point");
    child.kill().unwrap();
    assert!(!child.wait().unwrap().success());
}

#[test]
fn kill_after_prepare_resumes_once_and_kill_after_claim_refuses() {
    for stage in STEPS {
        for started in [false, true] {
            let fixture = Fixture::new();
            kill_at(&fixture, stage, started, None, None);
            fixture.assert_projection(
                stage,
                if started {
                    Progress::Started
                } else {
                    Progress::Prepared
                },
            );

            let reopened = Board::open(&fixture.dir.join("board.db")).unwrap();
            let resumed = Run::new(&reopened, &fixture.attempt);
            let mut calls = 0;
            let result = resumed.invoke(stage, |key| {
                assert_eq!(key, stage_key(&fixture.attempt, stage));
                calls += 1;
            });
            assert_eq!(result.is_ok(), !started);
            assert_eq!(calls, usize::from(!started));
            assert!(resumed.invoke(stage, |_| panic!("would replay")).is_err());
            let reopened = Run::new(&reopened, &fixture.attempt);
            for next in STEPS {
                assert!(
                    reopened.prepare(next).is_err(),
                    "cannot continue without the original inputs"
                );
            }
        }
    }
}

#[test]
fn kill_after_dispatch_does_not_repeat_an_unobserved_effect() {
    let fixture = Fixture::new();
    let output = fixture.dir.join("fake-editor-effect");
    kill_at(&fixture, Stage::Editor, true, None, Some(&output));
    fixture.assert_projection(Stage::Editor, Progress::Started);
    let reopened = Board::open(&fixture.dir.join("board.db")).unwrap();
    let run = Run::new(&reopened, &fixture.attempt);
    assert!(run
        .invoke(Stage::Editor, |_| panic!("would repeat the effect"))
        .is_err());
    assert_eq!(
        std::fs::read_to_string(output).unwrap(),
        stage_key(&fixture.attempt, Stage::Editor)
    );
}

#[test]
fn separate_sqlite_connections_cannot_both_claim_one_effect() {
    let fixture = Fixture::new();
    fixture.run().prepare(Stage::Setup).unwrap();
    let path = fixture.dir.join("board.db");
    let start = std::sync::Barrier::new(2);
    let calls = std::sync::atomic::AtomicUsize::new(0);
    let claim = || {
        let db = Board::open(&path).unwrap();
        start.wait();
        Run::new(&db, &fixture.attempt)
            .invoke(Stage::Setup, |_| {
                calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            })
            .is_ok()
    };
    std::thread::scope(|scope| {
        let left = scope.spawn(&claim);
        let right = scope.spawn(&claim);
        assert_ne!(left.join().unwrap(), right.join().unwrap());
    });
    assert_eq!(calls.into_inner(), 1);
    fixture.assert_projection(Stage::Setup, Progress::Observed);
}

#[test]
fn restart_repairs_worker_and_session_after_the_atomic_board_handoff() {
    let fixture = Fixture::new();
    let worker_path = fixture.dir.join("workers.db");
    let session_path = fixture.dir.join("sessions.db");
    let worker_id;
    let session_id;
    {
        let workers = Lifecycle::open(&worker_path).unwrap();
        let sessions = SessionRegistry::open(&session_path).unwrap();
        let card = fixture.board.card(&fixture.card).unwrap();
        worker_id = workers
            .start(&card.id, &fixture.attempt, "worker")
            .unwrap()
            .id;
        session_id = sessions.create_card_profile("worker", &card).unwrap().id;
        kill_at(&fixture, Stage::Handoff, true, Some(&session_id), None);
        fixture.assert_projection(
            Stage::Handoff,
            Progress::Closed(Exit::Review, CardStatus::Review),
        );
        assert_eq!(
            sessions.get(&session_id).unwrap().unwrap().status,
            SessionStatus::Running
        );
        assert_eq!(workers.get(&worker_id).unwrap().unwrap().terminal, None);
    }
    let board = Board::open(&fixture.dir.join("board.db")).unwrap();
    let workers = Lifecycle::open(&worker_path).unwrap();
    let sessions = SessionRegistry::open(&session_path).unwrap();
    reconcile(&board, &sessions, &workers).unwrap();
    let session = sessions.get(&session_id).unwrap().unwrap();
    assert_eq!(session.status, SessionStatus::Completed);
    assert_eq!(
        workers.get(&worker_id).unwrap().unwrap().terminal,
        Some(TerminalKind::Review)
    );
    reconcile(&board, &sessions, &workers).unwrap();
    assert_eq!(sessions.get(&session_id).unwrap().unwrap(), session);
    assert!(Run::new(&board, &fixture.attempt)
        .invoke(Stage::Handoff, |_| panic!("would replay"))
        .is_err());
}

#[test]
fn every_park_closes_the_attempt_with_its_existing_board_status() {
    use crate::board::plan::Draft;
    for exit in [
        Exit::Model,
        Exit::Spend,
        Exit::Forge,
        Exit::Operator,
        Exit::Children,
        Exit::PlanReady,
        Exit::Failed,
        Exit::Released,
    ] {
        let fixture = Fixture::new();
        let run = fixture.run();
        fixture.stage(&run, Stage::Setup, |_| {});
        if exit == Exit::PlanReady {
            fixture.board.begin_plan(&fixture.attempt).unwrap();
        }
        fixture.stage(
            &run,
            if exit == Exit::PlanReady {
                Stage::Planner
            } else {
                Stage::Editor
            },
            |_| {},
        );
        fixture.stage(&run, Stage::Handoff, |_| {
            let board = &fixture.board;
            let attempt = &fixture.attempt;
            match exit {
                Exit::Model => assert!(board
                    .release_for_model_phase(attempt, "{\"queue_id\":\"fixture\"}")
                    .unwrap()),
                Exit::Spend => assert!(board
                    .release_for_spending_with_checkout(attempt, "limit", None)
                    .unwrap()),
                Exit::Forge => {
                    let pull = crate::forge::Pull {
                        pr: 1,
                        url: "https://github.com/acme/fixture/pull/1".into(),
                        host: "github.com".into(),
                        path: "acme/fixture".into(),
                        branch: "main".into(),
                        kind: crate::forge::ForgeKind::GitHub,
                    };
                    let parked =
                        crate::forge_wait::Parked::publication(pull, chrono::Utc::now(), None);
                    assert!(board.release_for_forge(attempt, &parked).unwrap());
                }
                Exit::Operator => {
                    assert!(board.release_for_interaction(attempt, "answer").unwrap())
                }
                Exit::Children => assert!(board.park_for_children(attempt).unwrap()),
                Exit::PlanReady => {
                    board
                        .finish_plan(
                            attempt,
                            "session",
                            Draft {
                                steps: vec!["check".into()],
                                files: vec![],
                                checks: vec![],
                            },
                            "{}",
                        )
                        .unwrap();
                }
                Exit::Failed => {
                    board
                        .finish_card_run(attempt, "{}", Some("failed"), None)
                        .unwrap();
                }
                Exit::Released => assert!(board.retry_attempt(attempt).unwrap()),
                _ => unreachable!(),
            }
        });
        let card = match exit {
            Exit::PlanReady => CardStatus::PlanReady,
            Exit::Released => CardStatus::Ready,
            _ => CardStatus::Blocked,
        };
        fixture.assert_projection(Stage::Handoff, Progress::Closed(exit, card));
    }
}

#[test]
fn approval_enqueues_the_exact_attempt_in_the_same_transaction() {
    use crate::policy::Policy;
    use serde_json::json;

    let fixture = Fixture::new();
    let run = fixture.run();
    for stage in [Stage::Setup, Stage::Editor, Stage::Verify] {
        fixture.stage(&run, stage, |_| {});
    }
    fixture.stage(&run, Stage::Handoff, |_| {
        fixture
            .board
            .finish_card_run(&fixture.attempt, "{}", None, None)
            .unwrap();
    });
    let card = fixture.board.card(&fixture.card).unwrap();
    let sha = "0123456789012345678901234567890123456789";
    let mut calls = 0;
    for commit in [false, true] {
        let mut db = fixture.board.conn_for_events().unwrap();
        let tx = db.transaction().unwrap();
        super::super::handoff_publication(
            &tx,
            &card,
            &fixture.attempt,
            sha,
            &json!({}),
            Policy::DraftPrMr,
            None,
            |pending| {
                calls += 1;
                assert_eq!(pending.attempt, fixture.attempt);
                assert_eq!(pending.candidate_revision, sha);
                let state = load(&tx, &fixture.attempt).unwrap().unwrap();
                assert_eq!(
                    state.publication_key,
                    Some(effect_key(&[
                        "card-run-publish-v1",
                        &card.id,
                        &fixture.attempt
                    ]))
                );
                tx.execute("CREATE TABLE IF NOT EXISTS fake_publish (attempt TEXT)", [])
                    .unwrap();
                tx.execute("INSERT INTO fake_publish VALUES (?1)", [&pending.attempt])
                    .unwrap();
                Ok(())
            },
        )
        .unwrap();
        if commit {
            tx.commit().unwrap();
            assert!(load(&db, &fixture.attempt)
                .unwrap()
                .unwrap()
                .publication_key
                .is_some());
            assert_eq!(
                db.query_row("SELECT count(*) FROM fake_publish", [], |r| r
                    .get::<_, i64>(0))
                    .unwrap(),
                1
            );
        } else {
            tx.rollback().unwrap();
            assert!(load(&db, &fixture.attempt)
                .unwrap()
                .unwrap()
                .publication_key
                .is_none());
        }
    }
    assert_eq!(
        calls, 2,
        "SQL enqueue can be retried after a rolled-back transaction"
    );
}

#[test]
fn reconcile_does_not_resurrect_worker_run_for_closed_attempt() {
    let fixture = Fixture::new();
    let workers = Lifecycle::open(&fixture.dir.join("workers.db")).unwrap();
    let sessions = SessionRegistry::open(&fixture.dir.join("sessions.db")).unwrap();
    let board = fixture.board.clone();
    let attempt = fixture.attempt.clone();
    BEFORE_ENSURE_RESERVED.with(|hook| {
        hook.replace(Some(Box::new(move || {
            // Simulate a cross-process close completing after the pre-check
            // and before ensure_reserved inserts a worker_runs row.
            board.release_attempt_and_hold(&attempt).unwrap();
        })));
    });
    reconcile(&fixture.board, &sessions, &workers).unwrap();
    if let Some(worker) = workers.run_for_attempt(&fixture.attempt).unwrap() {
        assert!(
            worker.terminal.is_some(),
            "orphaned active worker run survived close race: {worker:?}"
        );
    }
}
