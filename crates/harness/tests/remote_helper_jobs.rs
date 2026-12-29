//! Remote agent jobs over the helper protocol, against real disposable
//! local repositories. Runs only under `TMPDIR=/arboretum` and never
//! touches a live host, a model or a network service.
#![cfg(unix)]

use harness::remote_helper::{jobs, jobs::JobState, Client, HelperServer};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Serialises tests that touch the sandbox probe: the bwrap path is read
/// from the process environment, so the fail-closed test must own it while
/// it runs.
static SANDBOX: Mutex<()> = Mutex::new(());

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("entropy-remote-jobs-{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=Entropy Test",
            "-c",
            "user.email=test@example.com",
        ])
        .args(args)
        .output()
        .expect("git is available");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A repository with one commit, ready to be selected as a job root.
fn seeded_repo(tag: &str) -> PathBuf {
    let dir = scratch(tag);
    git(&dir, &["init", "-b", "main", "."]);
    git(&dir, &["config", "user.name", "Entropy Test"]);
    git(&dir, &["config", "user.email", "test@example.com"]);
    std::fs::write(dir.join("app.txt"), "first\n").unwrap();
    git(&dir, &["add", "app.txt"]);
    git(&dir, &["commit", "-m", "first commit"]);
    dir
}

fn connected() -> (Client<UnixStream, UnixStream>, std::thread::JoinHandle<()>) {
    let (client_side, mut server_side) = UnixStream::pair().unwrap();
    let handle = std::thread::spawn(move || {
        let mut reader = server_side.try_clone().unwrap();
        let mut server = HelperServer::new();
        server.serve(&mut reader, &mut server_side);
    });
    let mut client = Client::new(client_side.try_clone().unwrap(), client_side);
    client.hello().unwrap();
    (client, handle)
}

fn select(client: &mut Client<UnixStream, UnixStream>, path: impl AsRef<Path>) -> String {
    client
        .select_root(path.as_ref().to_str().unwrap())
        .unwrap()
        .root
}

/// Poll a job until it reaches a terminal state; a running job past the
/// deadline fails the test.
fn wait_terminal(
    client: &mut Client<UnixStream, UnixStream>,
    root: &str,
    job: &str,
) -> harness::remote_helper::jobs::JobStatus {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let status = client
            .job_status(root, job)
            .expect("the job stays pollable");
        if status.state != JobState::Running {
            return status;
        }
        assert!(
            Instant::now() < deadline,
            "the job never reached a terminal state"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn run_to_end(
    client: &mut Client<UnixStream, UnixStream>,
    root: &str,
    card: &str,
    script: &str,
) -> harness::remote_helper::jobs::JobStatus {
    let _guard = SANDBOX.lock().unwrap_or_else(|err| err.into_inner());
    let launch = client
        .job_start(
            root,
            card,
            "/bin/sh",
            &["-c".to_string(), script.to_string()],
            &Default::default(),
        )
        .expect("the job starts");
    assert!(!launch.replay, "a fresh start never replays");
    let job = launch.job.expect("a fresh start returns a job handle");
    wait_terminal(client, root, &job)
}

#[test]
fn a_job_runs_in_an_isolated_card_worktree() {
    let (mut client, server) = connected();
    let repo = seeded_repo("main");
    let root = select(&mut client, &repo);

    let status = run_to_end(
        &mut client,
        &root,
        "card-a",
        "echo hello-job; pwd > marker.txt",
    );
    assert_eq!(status.state, JobState::Succeeded, "{status:?}");
    assert_eq!(status.exit_code, Some(0));
    assert!(!status.truncated);
    assert!(status.heartbeat >= status.started_at);
    let worktree = PathBuf::from(&status.worktree);
    assert_ne!(worktree, repo, "the job never runs in the shared tree");
    assert!(worktree.join("marker.txt").is_file());
    assert!(
        !repo.join("marker.txt").exists(),
        "the shared tree stays clean"
    );
    assert!(String::from_utf8_lossy(&base64_decode(&status.output)).contains("hello-job"));

    // A different card sees none of it.
    let other = run_to_end(&mut client, &root, "card-b", "test ! -f marker.txt");
    assert_eq!(other.state, JobState::Succeeded);
    assert_ne!(other.worktree, status.worktree);

    // The same card reuses its worktree across jobs.
    let again = run_to_end(&mut client, &root, "card-a", "test -f marker.txt");
    assert_eq!(again.state, JobState::Succeeded);
    assert_eq!(again.worktree, status.worktree);

    drop(client);
    server.join().unwrap();
}

#[test]
fn replay_never_runs_the_same_effect_twice() {
    let (mut client, server) = connected();
    let repo = seeded_repo("replay");
    let root = select(&mut client, &repo);
    // The counter lives inside the worktree: the confined run can only
    // write where the sandbox admits it.
    let script = "echo run >> runs.txt".to_string();

    let _guard = SANDBOX.lock().unwrap_or_else(|err| err.into_inner());
    let first = client
        .job_start(
            &root,
            "card-a",
            "/bin/sh",
            &["-c".to_string(), script.clone()],
            &Default::default(),
        )
        .unwrap();
    assert!(!first.replay);
    let job = first.job.clone().unwrap();
    let worktree = first
        .worktree
        .clone()
        .expect("a fresh start names the worktree");
    let done = wait_terminal(&mut client, &root, &job);
    assert_eq!(done.state, JobState::Succeeded);

    // The identical start again: the record comes back, the command does
    // not run a second time.
    let retry = client
        .job_start(
            &root,
            "card-a",
            "/bin/sh",
            &["-c".to_string(), script.clone()],
            &Default::default(),
        )
        .unwrap();
    assert!(retry.replay);
    assert_eq!(retry.effect_key, first.effect_key);
    assert_eq!(retry.job.as_deref(), Some(job.as_str()));
    drop(_guard);

    let counter = PathBuf::from(&worktree).join("runs.txt");
    let lines = std::fs::read_to_string(&counter).unwrap();
    assert_eq!(lines.lines().count(), 1, "the effect ran exactly once");

    drop(client);
    server.join().unwrap();
}

#[test]
fn cancel_and_timeout_end_a_runaway_job() {
    let (mut client, server) = connected();
    let repo = seeded_repo("cancel");
    let root = select(&mut client, &repo);

    let _guard = SANDBOX.lock().unwrap_or_else(|err| err.into_inner());
    let mut options = harness::remote_helper::jobs::JobOptions {
        mode: Some("off".into()),
        ..Default::default()
    };
    let launch = client
        .job_start(
            &root,
            "card-a",
            "/bin/sh",
            &["-c".to_string(), "sleep 60".to_string()],
            &options,
        )
        .unwrap();
    let job = launch.job.unwrap();
    std::thread::sleep(Duration::from_millis(200));
    client.job_cancel(&root, &job).unwrap();
    let status = wait_terminal(&mut client, &root, &job);
    assert_eq!(status.state, JobState::Cancelled);
    // A finished job cannot be cancelled again.
    assert_eq!(client.job_cancel(&root, &job).unwrap_err().code, "conflict");
    // An unknown job is honest about it.
    assert_eq!(
        client.job_status(&root, "not-a-job").unwrap_err().code,
        "not_found"
    );
    options.timeout_ms = Some(500);
    let launch = client
        .job_start(
            &root,
            "card-b",
            "/bin/sh",
            &["-c".to_string(), "sleep 60".to_string()],
            &options,
        )
        .unwrap();
    let status = wait_terminal(&mut client, &root, &launch.job.unwrap());
    assert_eq!(status.state, JobState::TimedOut);
    drop(client);
    drop(server);
    drop(_guard);
}

#[test]
fn required_mode_fails_closed_when_bwrap_is_unavailable() {
    let (mut client, server) = connected();
    let repo = seeded_repo("failclosed");
    let root = select(&mut client, &repo);
    let _guard = SANDBOX.lock().unwrap_or_else(|err| err.into_inner());
    let missing = scratch("no-bwrap").join("bwrap");
    std::env::set_var("ENTROPY_BWRAP", &missing);
    let options = harness::remote_helper::jobs::JobOptions {
        mode: Some("required".into()),
        ..Default::default()
    };
    let err = client
        .job_start(
            &root,
            "card-a",
            "/bin/sh",
            &["-c".to_string(), "true".to_string()],
            &options,
        )
        .unwrap_err();
    assert_eq!(
        err.code, "forbidden",
        "a refused confinement is not downgraded"
    );
    std::env::remove_var("ENTROPY_BWRAP");
    drop(client);
    server.join().unwrap();
    drop(_guard);
}

#[test]
fn output_stays_bounded() {
    let (mut client, server) = connected();
    let repo = seeded_repo("bounded");
    let root = select(&mut client, &repo);
    let status = run_to_end(
        &mut client,
        &root,
        "card-a",
        "yes entropy-job-line | head -c 400000",
    );
    assert_eq!(status.state, JobState::Succeeded);
    assert!(status.truncated, "the overflow is flagged, never hidden");
    let output = base64_decode(&status.output);
    assert!(output.len() <= harness::remote_helper::jobs::MAX_JOB_OUTPUT);
    drop(client);
    server.join().unwrap();
}

#[test]
fn concurrent_jobs_are_bounded() {
    let (mut client, server) = connected();
    let repo = seeded_repo("bounded-jobs");
    let root = select(&mut client, &repo);
    let _guard = SANDBOX.lock().unwrap_or_else(|err| err.into_inner());
    let options = harness::remote_helper::jobs::JobOptions {
        mode: Some("off".into()),
        ..Default::default()
    };
    let mut jobs = Vec::new();
    for index in 0..harness::remote_helper::jobs::MAX_JOBS {
        let launch = client
            .job_start(
                &root,
                &format!("card-{index}"),
                "/bin/sh",
                &["-c".to_string(), "sleep 60".to_string()],
                &options,
            )
            .unwrap();
        jobs.push(launch.job.unwrap());
    }
    let err = client
        .job_start(
            &root,
            "overflow",
            "/bin/sh",
            &["-c".to_string(), "true".to_string()],
            &options,
        )
        .unwrap_err();
    assert_eq!(err.code, "overloaded");
    for job in &jobs {
        client.job_cancel(&root, job).unwrap();
    }
    for job in &jobs {
        assert_eq!(
            wait_terminal(&mut client, &root, job).state,
            JobState::Cancelled
        );
    }
    drop(client);
    server.join().unwrap();
    drop(_guard);
}

#[test]
fn reconcile_reports_a_durable_outcome_after_a_restart() {
    let state = scratch("ledger");
    let registry = jobs::Registry::open(&state).unwrap();
    let (client_side, mut server_side) = UnixStream::pair().unwrap();
    let mut server = HelperServer::with_jobs(registry);
    let handle = std::thread::spawn(move || {
        let mut reader = server_side.try_clone().unwrap();
        server.serve(&mut reader, &mut server_side);
    });
    let mut client = Client::new(client_side.try_clone().unwrap(), client_side);
    client.hello().unwrap();
    let repo = seeded_repo("durable");
    let root = select(&mut client, &repo);

    let script = "echo durable-run".to_string();
    let launch = client
        .job_start(
            &root,
            "card-a",
            "/bin/sh",
            &["-c".to_string(), script.clone()],
            &Default::default(),
        )
        .unwrap();
    let key = launch.effect_key.clone();
    let done = wait_terminal(&mut client, &root, &launch.job.unwrap());
    assert_eq!(done.state, JobState::Succeeded);
    drop(client);
    handle.join().unwrap();

    // A fresh helper process over the same state directory: the outcome
    // survives, and the key never runs again.
    let registry = jobs::Registry::open(&state).unwrap();
    let (client_side, mut server_side) = UnixStream::pair().unwrap();
    let mut server = HelperServer::with_jobs(registry);
    let handle = std::thread::spawn(move || {
        let mut reader = server_side.try_clone().unwrap();
        server.serve(&mut reader, &mut server_side);
    });
    let mut client = Client::new(client_side.try_clone().unwrap(), client_side);
    client.hello().unwrap();
    let root = select(&mut client, &repo);

    let report = client.job_reconcile(&root, &key).unwrap();
    assert!(report.found);
    assert_eq!(report.state, Some(JobState::Succeeded));
    assert!(!report.live);
    let retry = client
        .job_start(
            &root,
            "card-a",
            "/bin/sh",
            &["-c".to_string(), script],
            &Default::default(),
        )
        .unwrap();
    assert!(retry.replay);
    assert_eq!(retry.effect_key, key);
    assert!(
        retry.job.is_none(),
        "a record without a live job has no handle"
    );
    let unknown = client
        .job_reconcile(&root, "0".repeat(64).as_str())
        .unwrap();
    assert!(!unknown.found);
    drop(client);
    handle.join().unwrap();
}

fn base64_decode(text: &str) -> Vec<u8> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(text)
        .unwrap()
}
