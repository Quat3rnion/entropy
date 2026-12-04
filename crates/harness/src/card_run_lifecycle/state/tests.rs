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
    let run = fixture.run();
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

#[test]
fn crash_child() {
    let Ok(path) = std::env::var("ENTROPY_LIFECYCLE_CRASH_PATH") else {
        return;
    };
    let board = Board::open(path.as_ref()).unwrap();
    let id = std::env::var("ENTROPY_LIFECYCLE_CRASH_ATTEMPT").unwrap();
    let run = Run::new(&board, &id);
    run.prepare(Stage::Setup).unwrap();
    if std::env::var_os("ENTROPY_LIFECYCLE_CRASH_STARTED").is_some() {
        run.claim(Stage::Setup).unwrap();
    }
    println!("lifecycle child ready");
    loop {
        std::thread::park();
    }
}

#[test]
fn kill_after_prepare_resumes_once_and_kill_after_claim_refuses() {
    for started in [false, true] {
        let fixture = Fixture::new();
        let path = fixture.dir.join("board.db");
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "card_run_lifecycle::state::tests::crash_child",
                "--nocapture",
            ])
            .env("ENTROPY_LIFECYCLE_CRASH_PATH", &path)
            .env("ENTROPY_LIFECYCLE_CRASH_ATTEMPT", &fixture.attempt)
            .stdout(Stdio::piped());
        if started {
            command.env("ENTROPY_LIFECYCLE_CRASH_STARTED", "1");
        }
        let mut child = command.spawn().unwrap();
        let ready = std::io::BufReader::new(child.stdout.take().unwrap())
            .lines()
            .any(|line| line.unwrap().contains("lifecycle child ready"));
        assert!(ready, "stopped before crash point");
        child.kill().unwrap();
        assert!(!child.wait().unwrap().success());

        fixture.assert_projection(
            Stage::Setup,
            if started {
                Progress::Started
            } else {
                Progress::Prepared
            },
        );
        let reopened = Board::open(&path).unwrap();
        let resumed = Run::new(&reopened, &fixture.attempt);
        let mut calls = 0;
        let result = resumed.invoke(Stage::Setup, |key| {
            assert_eq!(key, stage_key(&fixture.attempt, Stage::Setup));
            calls += 1;
        });
        assert_eq!(result.is_ok(), !started);
        assert_eq!(calls, usize::from(!started));
        assert!(resumed
            .invoke(Stage::Setup, |_| panic!("would replay"))
            .is_err());
        assert!(Run::new(&reopened, &fixture.attempt)
            .prepare(Stage::Editor)
            .is_err());
    }
}

#[test]
fn restart_repairs_worker_and_session_after_the_atomic_board_handoff() {
    let fixture = Fixture::new();
    let run = fixture.run();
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
        fixture.stage(&run, Stage::Setup, |_| {});
        fixture.stage(&run, Stage::Editor, |_| {});
        fixture.stage(&run, Stage::Verify, |_| {});
        fixture.stage(&run, Stage::Handoff, |_| {
            run.project(Projection {
                session: Some((session_id.clone(), SessionStatus::Completed)),
                worker: Some(TerminalKind::Review),
            })
            .unwrap();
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
