//! End-to-end fleet tests (plan 4.3): a real local worker process, a real
//! socket transport and a fake measurement verifier. No real GPU and no
//! deployment: the queue CLI is faked, the verifier is a script, and the
//! evidence is checked from the controller side.
//!
//! Run: `cargo test -p harness --test experiments_fleet`
//!
//! Linux only, like the fleet itself: the tests spawn the worker and rely on
//! the same process semantics.
#![cfg(target_os = "linux")]

use harness::controller::Controller;
use harness::experiments::fleet;
use serde_json::{json, Value};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

fn write_exec(path: &Path, content: &str) {
    std::fs::write(path, content).expect("write script");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
}

/// A directory with the mode that a worker root must have.
fn private_dir(path: &Path) {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .expect("private directory");
}

/// A queue CLI that always grants, records nothing, and accepts releases.
fn fake_queue(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("fake-queue");
    write_exec(
        &path,
        r#"#!/bin/sh
case "$1" in
  acquire|wait)
    echo '{"status":"granted","ticket":{"id":"fake-ticket","state":"granted"},"position":null,"eta_sec":null,"pending_reason":null}'
    exit 0
    ;;
  release|cancel)
    exit 0
    ;;
esac
exit 2
"#,
    );
    path
}

/// A verifier that reads JOB.json and OUT_DIR, writes a report and
/// evidence, and exits with the requested code.
fn fake_verifier(
    dir: &Path,
    name: &str,
    exit_code: i32,
    valid: bool,
) -> (std::path::PathBuf, String) {
    let path = dir.join(name);
    let report = json!({
        "version": 1,
        "valid": valid,
        "session_pass": false,
        "checks": {"admission": "passed", "timing": if valid {"passed"} else {"failed"}},
        "error": if valid { Value::Null } else { json!("injected failure") },
    });
    write_exec(
        &path,
        &format!(
            r#"#!/bin/sh
set -e
job="$1"
out="$2"
[ -f "$job" ] || {{ echo "no job file" >&2; exit 64; }}
[ -d "$out" ] || {{ echo "no output directory" >&2; exit 64; }}
[ -z "$(ls -A "$out")" ] || {{ echo "output directory is not empty" >&2; exit 65; }}
grep -q '"patch"' "$job" || {{ echo "job has no patch" >&2; exit 66; }}
echo "fake measurement: running workload"
mkdir -p "$out"
cat > "$out/report.json" <<'REPORT'
{report}
REPORT
printf 'exactness payload' > "$out/exactness.json"
printf 'provenance payload' > "$out/provenance.json"
printf 'candidate patch payload' > "$out/candidate.patch"
exit {code}
"#,
            report = report,
            code = exit_code
        ),
    );
    let digest = harness::experiments::fleet::artifacts::sha256_hex(
        &std::fs::read(&path).expect("read verifier"),
    );
    (path, digest)
}

fn job_json(worker: &str, verifier: &str, attempt: &str) -> Value {
    json!({
        "id": attempt,
        "project": "kernels",
        "card": "card-1",
        "variant": "one",
        "revision": "a".repeat(64),
        "patch": "--- a/crates/kernels/rms_norm.loom\n+++ b/crates/kernels/rms_norm.loom\n@@ -1 +1 @@\n-a\n+b\n",
        "contract": {
            "baseline": "b".repeat(40),
            "worker": worker,
            "workload": "fake",
            "verifier": verifier,
            "edit_paths": ["crates/kernels/rms_norm.loom"],
            "model": "fixture",
            "tools": ["measure"],
            "gpu_seconds": 10,
            "max_gpu_seconds": 100,
            "max_attempts": 5,
            "deadline": chrono::Utc::now().timestamp() + 600,
            "model_budget_micros": 1000
        },
        "key": "e2e-key",
        "actor": "tester"
    })
}

fn setup(
    worker_name: &str,
    verifier_name: &str,
    exit_code: i32,
    valid: bool,
) -> (Controller, String) {
    let dir = Controller::scratch(&format!("fleet-e2e-{worker_name}"));
    let c = Controller::open_fixture(&dir, 1).expect("controller");
    let fake_queue = fake_queue(&dir);
    fleet::configure(&c, &json!({"queue_bin": fake_queue.display().to_string()}))
        .expect("configure queue");
    let (verifier, digest) = fake_verifier(&dir, verifier_name, exit_code, valid);
    // The worker binds verifiers under its own root.
    let root = harness::experiments::fleet::transport::controller_scratch(&dir);
    let verifiers = root.join("verifiers");
    private_dir(&verifiers);
    std::fs::copy(&verifier, verifiers.join(verifier_name)).expect("install verifier");
    let spec = json!({
        "id": worker_name,
        "kind": "local",
        "unconfined_local": true,
        "token": "e2e-token-0123456789abcdef",
        "binary": env!("CARGO_BIN_EXE_entropy-experiment-worker"),
        "verifiers": {verifier_name: digest},
    });
    fleet::register_worker(&c, &spec).expect("register worker");
    (c, verifiers.join(verifier_name).display().to_string())
}

#[test]
fn a_local_worker_and_its_children_get_a_cleared_environment() {
    let worker = format!("environment-{}", std::process::id());
    let verifier = format!("environment-verifier-{}", std::process::id());
    let attempt = format!("environment-attempt-{}", std::process::id());
    let (c, file) = setup(&worker, &verifier, 0, true);
    let seen = c.dir.join("queue-environment");
    write_exec(
        &c.dir.join("fake-queue"),
        &format!(
            r#"#!/bin/sh
env >> {}
case "$1" in
  acquire|wait) echo '{{"status":"granted","ticket":{{"id":"t","state":"granted"}}}}' ;;
esac
exit 0
"#,
            seen.display()
        ),
    );
    fleet::dispatch(&c, &job_json(&worker, &verifier, &attempt), &mut || Ok(())).unwrap();
    std::fs::remove_file(file).unwrap();
    let seen = std::fs::read_to_string(seen).unwrap();
    assert!(!seen.contains("ENTROPY_FLEET_TOKEN"), "{seen}");
    assert!(!seen.contains("CARGO_MANIFEST_DIR"), "{seen}");
}

/// A controller with one local worker and no fleet queue.
fn without_fleet_queue(name: &str, queue: Option<&str>) -> (Controller, Result<Value, String>) {
    let dir = Controller::scratch(&format!("fleet-queue-{name}"));
    let c = Controller::open_fixture(&dir, 1).expect("controller");
    let (verifier, digest) = fake_verifier(&dir, "queue-verifier", 0, true);
    let verifiers = fleet::transport::controller_scratch(&dir).join("verifiers");
    private_dir(&verifiers);
    std::fs::copy(&verifier, verifiers.join("queue-verifier")).unwrap();
    let mut spec = json!({"id":name,"kind":"local","unconfined_local":true,
        "token":"e2e-token-0123456789abcdef",
        "binary":env!("CARGO_BIN_EXE_entropy-experiment-worker"),
        "verifiers":{"queue-verifier":digest}});
    if let Some(queue) = queue {
        spec["queue"] = json!(queue);
    }
    let registered = fleet::register_worker(&c, &spec);
    (c, registered)
}

#[test]
fn a_registration_without_a_queue_choice_is_refused() {
    let (_, registered) = without_fleet_queue("unchosen", None);
    let error = registered.unwrap_err();
    assert!(error.contains("\"queue\":\"none\""), "{error}");
    assert!(error.contains("resource-queue"), "{error}");
    let (_, relative) = without_fleet_queue("relative", Some("bin/queue"));
    assert!(relative.is_err());
}

#[test]
fn a_worker_without_a_queue_measures_with_no_lease() {
    let (c, registered) = without_fleet_queue("unleased", Some("none"));
    assert_eq!(registered.unwrap()["queue"], "none");
    assert_eq!(fleet::list_workers(&c).unwrap()[0]["queue"], "none");
    let job = job_json("unleased", "queue-verifier", "unleased-attempt");
    let evidence = fleet::dispatch(&c, &job, &mut || Ok(())).expect("measures");
    assert_eq!(evidence["state"], "completed", "{evidence}");
    assert_eq!(evidence["leases"], json!([]));
}

#[test]
fn a_configured_queue_program_must_work() {
    let (c, registered) = without_fleet_queue("broken", Some("search"));
    assert_eq!(registered.unwrap()["queue"], "search");
    let dir = Controller::scratch("broken-queue");
    std::fs::create_dir_all(&dir).unwrap();
    let queue = dir.join("queue");
    write_exec(&queue, "#!/bin/sh\nexit 2\n");
    let spec = json!({"id":"broken","kind":"local","unconfined_local":true,
        "token":"e2e-token-0123456789abcdef",
        "binary":env!("CARGO_BIN_EXE_entropy-experiment-worker"),
        "queue":queue,"verifiers":{"queue-verifier":"a".repeat(64)}});
    assert_eq!(
        fleet::register_worker(&c, &spec).unwrap()["queue"],
        queue.display().to_string()
    );
    let job = job_json("broken", "queue-verifier", "broken-attempt");
    let result = fleet::dispatch(&c, &job, &mut || Ok(()));
    assert!(
        !matches!(&result, Ok(evidence) if evidence["state"] == "completed"),
        "{result:?}"
    );
}

#[test]
fn expired_approval_never_reaches_a_worker() {
    let worker = format!("deadline-{}", std::process::id());
    let verifier = format!("deadline-verifier-{}", std::process::id());
    let attempt = format!("expired-{}", std::process::id());
    let (c, file) = setup(&worker, &verifier, 0, true);
    let mut job = job_json(&worker, &verifier, &attempt);
    job["contract"]["deadline"] = json!(chrono::Utc::now().timestamp() - 1);
    let result = fleet::dispatch(&c, &job, &mut || Ok(()));
    let root = Path::new(&file)
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    std::fs::remove_file(file).unwrap();
    assert!(result.is_err(), "expired approval launched a verifier");
    assert!(!root.join(attempt).exists());
}

#[test]
fn a_completed_measurement_returns_complete_replayable_evidence() {
    let worker = format!("e2e-pass-{}", std::process::id());
    let verifier = format!("e2e-pass-verifier-{}", std::process::id());
    let attempt = format!("e2e-attempt-{}", std::process::id());
    let (c, _) = setup(&worker, &verifier, 0, true);
    let job = job_json(&worker, &verifier, &attempt);

    let mut beats = 0u64;
    let evidence = fleet::dispatch(&c, &job, &mut || {
        beats += 1;
        Ok(())
    })
    .expect("dispatch must complete");

    // The result carries the measured runtime and the verifier's decision.
    let gpu_seconds = evidence["gpu_seconds"].as_u64().expect("gpu_seconds");
    assert!(gpu_seconds <= 10, "the runtime fits the reservation");
    assert_eq!(evidence["state"], json!("completed"));
    assert_eq!(evidence["cancelled"], json!(false));
    assert_eq!(
        evidence["valid"],
        json!(true),
        "the report's decision is preserved"
    );
    assert_eq!(evidence["session_pass"], json!(false));
    assert_eq!(evidence["attempt_id"], json!(attempt));
    assert_eq!(evidence["worker"], json!(worker));
    assert!(beats > 0, "the parent heartbeat was exercised");

    // Every artifact transferred in full, sealed by digest, on disk.
    let artifacts = evidence["artifacts"].as_array().expect("artifacts");
    let names: Vec<&str> = artifacts
        .iter()
        .map(|a| a["name"].as_str().expect("name"))
        .collect();
    for required in [
        "report.json",
        "exactness.json",
        "provenance.json",
        "candidate.patch",
        "captured-output.log",
    ] {
        assert!(
            names.contains(&required),
            "missing artifact {required}: {names:?}"
        );
    }
    for artifact in artifacts {
        let sha256 = artifact["sha256"].as_str().expect("sha256");
        let bytes = artifact["bytes"].as_u64().expect("bytes");
        let blob = std::fs::read(
            harness::experiments::fleet::artifacts::Store::open(&c.dir)
                .blobs_dir(&attempt)
                .join(sha256),
        )
        .expect("blob exists");
        assert_eq!(blob.len() as u64, bytes, "the blob is whole");
        assert_eq!(
            harness::experiments::fleet::artifacts::sha256_hex(&blob),
            sha256,
            "the blob matches its digest"
        );
    }
    // The display tail is separate and bounded.
    let tail = std::fs::read_to_string(
        harness::experiments::fleet::artifacts::Store::open(&c.dir).log_tail_path(&attempt),
    )
    .unwrap_or_default();
    assert!(!tail.is_empty(), "the verifier output was streamed");

    // Recovery replays the recorded evidence without a second run.
    let replayed = fleet::recover(&c, &job, &mut || Ok(())).expect("recover replays");
    assert_eq!(replayed["state"], json!("completed"));
    assert_eq!(replayed["replayed"], json!(true));
    assert_eq!(replayed["gpu_seconds"], evidence["gpu_seconds"]);

    // A second dispatch of the same finalized attempt never reruns it.
    let again = fleet::dispatch(&c, &job, &mut || Ok(())).expect("idempotent");
    assert_eq!(again["replayed"], json!(true));
}

#[test]
fn a_failed_measurement_still_transfers_its_evidence() {
    let worker = format!("e2e-fail-{}", std::process::id());
    let verifier = format!("e2e-fail-verifier-{}", std::process::id());
    let attempt = format!("e2e-fail-attempt-{}", std::process::id());
    let (c, _) = setup(&worker, &verifier, 1, false);
    let job = job_json(&worker, &verifier, &attempt);

    let evidence = fleet::dispatch(&c, &job, &mut || Ok(())).expect("dispatch finalizes");
    assert_eq!(evidence["state"], json!("failed"));
    assert_eq!(
        evidence["valid"],
        json!(false),
        "the report survives failure"
    );
    assert_eq!(evidence["exit_code"], json!(1));
    let artifacts = evidence["artifacts"].as_array().expect("artifacts");
    let names: Vec<&str> = artifacts
        .iter()
        .map(|a| a["name"].as_str().expect("name"))
        .collect();
    assert!(
        names.contains(&"report.json"),
        "failure evidence is preserved: {names:?}"
    );
    assert!(names.contains(&"captured-output.log"));

    let replayed = fleet::recover(&c, &job, &mut || Ok(())).expect("replay");
    assert_eq!(replayed["state"], json!("failed"));
}

#[test]
fn an_unregistered_verifier_is_refused_before_any_effect() {
    let worker = format!("e2e-unknown-{}", std::process::id());
    let attempt = format!("e2e-unknown-attempt-{}", std::process::id());
    let dir = Controller::scratch(&format!("fleet-e2e-{worker}"));
    let c = Controller::open_fixture(&dir, 1).expect("controller");
    let fake_queue = fake_queue(&dir);
    fleet::configure(&c, &json!({"queue_bin": fake_queue.display().to_string()}))
        .expect("configure");
    let spec = json!({
        "id": worker,
        "kind": "local",
        "unconfined_local": true,
        "token": "e2e-token-0123456789abcdef",
        "binary": env!("CARGO_BIN_EXE_entropy-experiment-worker"),
        "verifiers": {"known": "a".repeat(64)},
    });
    fleet::register_worker(&c, &spec).expect("register");
    let job = job_json(&worker, "unknown-verifier", &attempt);
    let err = fleet::dispatch(&c, &job, &mut || Ok(())).expect_err("must refuse");
    assert!(err.contains("does not advertise"), "{err}");
}

// ------------------------------------------------------------------ proxy

/// A test-owned byte relay between the worker and the controller listener,
/// so the test can drop the transport at a chosen moment. The relay holds
/// the worker until the controller's dispatch has durably staged its
/// bundle (the staged JOB.json is the last slow step before dispatch
/// parks), plus a safety margin, and only then joins the worker to the
/// listener — so the connection is never consumed by the reconcile path
/// before the dispatch is waiting for it.
#[derive(Clone)]
struct Proxy {
    stop: Arc<AtomicBool>,
    threads: Arc<Mutex<Vec<JoinHandle<()>>>>,
}

impl Proxy {
    /// Drop the transport: both directions stop within one poll interval
    /// and their sockets close, which is exactly a cable cut.
    fn kill(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let mut threads = self.threads.lock().expect("proxy threads");
        for thread in std::mem::take(&mut *threads) {
            let _ = thread.join();
        }
    }
}

fn start_proxy(proxy_path: &Path, listener_path: &Path, gate: &Path) -> Proxy {
    std::fs::remove_file(proxy_path).ok();
    let listener = UnixListener::bind(proxy_path).expect("bind proxy socket");
    let target = listener_path.to_path_buf();
    let gate = gate.to_path_buf();
    let stop = Arc::new(AtomicBool::new(false));
    let threads: Arc<Mutex<Vec<JoinHandle<()>>>> = Arc::new(Mutex::new(vec![]));
    let accept_stop = Arc::clone(&stop);
    let accept_threads = Arc::clone(&threads);
    std::thread::spawn(move || {
        let (worker_side, _peer) = match listener.accept() {
            Ok(pair) => pair,
            Err(_) => return,
        };
        // Hold the worker until the bundle is staged, plus a margin:
        // only in-memory work remains between that and the park.
        let deadline = std::time::Instant::now() + Duration::from_secs(120);
        loop {
            if accept_stop.load(Ordering::SeqCst) {
                return;
            }
            if gate.is_file() {
                break;
            }
            if std::time::Instant::now() >= deadline {
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        std::thread::sleep(Duration::from_millis(500));
        let controller_side = match fleet::transport::connect_unix(&target) {
            Ok(stream) => stream,
            Err(_) => return,
        };
        let (Ok(wa), Ok(ca)) = (worker_side.try_clone(), controller_side.try_clone()) else {
            return;
        };
        let stop1 = Arc::clone(&accept_stop);
        let handle1 = std::thread::spawn(move || shuttle(worker_side, ca, stop1));
        let stop2 = Arc::clone(&accept_stop);
        let handle2 = std::thread::spawn(move || shuttle(controller_side, wa, stop2));
        accept_threads
            .lock()
            .expect("proxy threads")
            .extend([handle1, handle2]);
    });
    Proxy { stop, threads }
}

/// Copy bytes one way until end of stream, a write fails, or the test asks
/// the relay to stop. Read timeouts poll the stop flag; idle time is not
/// an error.
fn shuttle(mut from: UnixStream, mut to: UnixStream, stop: Arc<AtomicBool>) {
    from.set_read_timeout(Some(Duration::from_millis(20))).ok();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        match from.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => {
                if to.write_all(&buffer[..n]).is_err() {
                    break;
                }
            }
            Err(ref e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => continue, // a read timeout: poll the stop flag
        }
    }
    stop.store(true, Ordering::SeqCst);
}

/// A verifier that counts its own runs and produces one large artifact, so
/// an artifact transfer lasts long enough for the test to interrupt it.
fn fat_verifier(worker_root: &Path, count_file: &Path) -> String {
    let name = "dc-big";
    let path = worker_root.join("verifiers").join(name);
    write_exec(
        &path,
        &format!(
            r#"#!/bin/sh
set -e
job="$1"
out="$2"
echo run >> "{count}"
[ -f "$job" ] || exit 64
[ -d "$out" ] || exit 64
mkdir -p "$out"
cat > "$out/report.json" <<'REPORT'
{{"version":1,"valid":true,"session_pass":false,"checks":{{"admission":"passed","timing":"passed"}}}}
REPORT
dd if=/dev/zero of="$out/big.bin" bs=1M count=48 status=none
exit 0
"#,
            count = count_file.display()
        ),
    );
    name.to_string()
}

#[test]
fn a_disconnected_handoff_is_refetched_without_rerunning_the_verifier() {
    let pid = std::process::id();
    let base = Controller::scratch("fleet-dc");
    private_dir(&base.join("worker").join("verifiers"));
    let worker_root = base.join("worker");
    let marker = base.join("proof.marker");
    let count_file = base.join("verifier-runs");
    let proxy_path = base.join("proxy.sock");
    let _ = std::fs::remove_file(&marker);
    let _ = std::fs::remove_file(&count_file);

    // The controller name is kept short: the listener's unix socket path
    // must fit SUN_LEN.
    let c = Controller::open_fixture(&Controller::scratch("fleedc"), 1).expect("controller");
    let dir = c.dir.clone();
    let fake_queue = fake_queue(&dir);
    fleet::configure(
        &c,
        &json!({
            "queue_bin": fake_queue.display().to_string(),
            "reconcile_probe_seconds": 30,
        }),
    )
    .expect("configure");

    let worker = format!("dc-out-{pid}");
    let token = "dc-token-0123456789abcdef";
    let verifier = fat_verifier(&worker_root, &count_file);
    let digest = harness::experiments::fleet::artifacts::sha256_hex(
        &std::fs::read(worker_root.join("verifiers").join(&verifier)).expect("read verifier"),
    );
    fleet::register_worker(
        &c,
        &json!({
            "id": worker,
            "kind": "outbound",
            "token": token,
            "verifiers": {verifier.clone(): digest},
        }),
    )
    .expect("register worker");

    let _inbound = fleet::serve_inbound(&c).expect("inbound listener");
    let listener_path = dir.join("experiments").join("fleet").join("inbound.sock");
    let attempt = format!("dc-attempt-{pid}");
    let job = job_json(&worker, &verifier, &attempt);
    let gate = dir
        .join("experiments")
        .join("fleet")
        .join("attempts")
        .join(&attempt)
        .join("bundle")
        .join("JOB.json");

    // The proxy holds the worker until dispatch has durably recorded its
    // intent, then joins it to the listener.
    let proxy = start_proxy(&proxy_path, &listener_path, &gate);

    // The first worker: token via the environment, never argv; it signals
    // the moment its terminal proof is durable.
    let mut first = std::process::Command::new(env!("CARGO_BIN_EXE_entropy-experiment-worker"))
        .arg("--transport")
        .arg("outbound")
        .arg("--endpoint")
        .arg(format!("unix:{}", proxy_path.display()))
        .arg("--worker-id")
        .arg(&worker)
        .arg("--root")
        .arg(&worker_root)
        .arg("--queue")
        .arg(&fake_queue)
        .arg("--heartbeat")
        .arg("5")
        .arg("--proof-marker")
        .arg(&marker)
        .env(harness::experiments::fleet::worker::TOKEN_ENV, token)
        .spawn()
        .expect("spawn first worker");

    // The watcher drops the transport the moment the terminal proof is
    // durable — before the handoff can deliver all artifacts.
    let watcher = {
        let mut proxy = proxy.clone();
        let marker = marker.clone();
        std::thread::spawn(move || {
            for _ in 0..30000 {
                if marker.is_file() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            proxy.kill();
        })
    };

    let dispatched = fleet::dispatch(&c, &job, &mut || Ok(()));
    let _ = watcher.join();
    let first_status = first.wait().expect("wait first worker");
    assert!(
        dispatched.is_err(),
        "the dropped transport must not complete the handoff: {dispatched:?}"
    );
    assert!(
        !first_status.success(),
        "the interrupted worker must not succeed: {first_status}"
    );

    // The controller kept the reservation with an unknown outcome.
    let store = harness::experiments::fleet::artifacts::Store::open(&dir);
    let state = store
        .load_attempt(&attempt)
        .expect("load attempt")
        .expect("the attempt is recorded");
    assert!(state.started, "the run had been sent");
    assert!(!state.is_terminal(), "a dropped handoff finalizes nothing");

    // The worker's terminal proof is durable, with the full artifact list.
    let proof: Value = serde_json::from_str(
        &std::fs::read_to_string(worker_root.join(&attempt).join("state.json"))
            .expect("terminal proof"),
    )
    .expect("proof json");
    assert_eq!(proof["phase"], json!("terminal"));
    assert_eq!(proof["outcome"], json!("completed"));
    let proof_artifacts = proof["artifacts"].as_array().expect("proof artifacts");
    let proof_names: Vec<&str> = proof_artifacts
        .iter()
        .map(|a| a["name"].as_str().expect("name"))
        .collect();
    for required in ["report.json", "big.bin", "captured-output.log"] {
        assert!(
            proof_names.contains(&required),
            "the proof is missing {required}: {proof_names:?}"
        );
    }

    // Restart the worker under the same isolated scratch: it reports its
    // proof, and the listener refetches the evidence. The transport is
    // healthy now, so it dials the listener directly.
    let mut restart = std::process::Command::new(env!("CARGO_BIN_EXE_entropy-experiment-worker"))
        .arg("--transport")
        .arg("outbound")
        .arg("--endpoint")
        .arg(format!("unix:{}", listener_path.display()))
        .arg("--worker-id")
        .arg(&worker)
        .arg("--root")
        .arg(&worker_root)
        .env(harness::experiments::fleet::worker::TOKEN_ENV, token)
        .spawn()
        .expect("spawn restarted worker");

    // Recover by the same stable id: the refetched evidence comes back whole.
    let evidence =
        fleet::recover(&c, &job, &mut || Ok(())).expect("recovery replays the refetched evidence");
    let restart_status = restart.wait().expect("wait restarted worker");
    assert!(
        restart_status.success(),
        "the reconciling worker failed: {restart_status}"
    );

    assert_eq!(evidence["state"], json!("completed"));
    assert_eq!(
        evidence["valid"],
        json!(true),
        "the report's decision is preserved"
    );
    assert_eq!(evidence["session_pass"], json!(false));
    assert_eq!(evidence["attempt_id"], json!(attempt));
    assert_eq!(evidence["worker"], json!(worker));
    assert_eq!(evidence["replayed"], json!(true));
    assert_eq!(evidence["reconciled"], json!(true));
    let gpu_seconds = evidence["gpu_seconds"].as_u64().expect("gpu_seconds");
    assert!(gpu_seconds <= 10, "the runtime fits the reservation");

    // The evidence is digest-identical to the proof the worker recorded.
    let artifacts = evidence["artifacts"].as_array().expect("artifacts");
    assert_eq!(
        artifacts.len(),
        proof_artifacts.len(),
        "the refetch returned the full list"
    );
    for (expected, actual) in proof_artifacts.iter().zip(artifacts) {
        assert_eq!(expected, actual, "artifact references must match the proof");
    }
    for artifact in artifacts {
        let sha256 = artifact["sha256"].as_str().expect("sha256");
        let bytes = artifact["bytes"].as_u64().expect("bytes");
        let blob = std::fs::read(store.blobs_dir(&attempt).join(sha256)).expect("blob exists");
        assert_eq!(blob.len() as u64, bytes, "the blob is whole");
        assert_eq!(
            harness::experiments::fleet::artifacts::sha256_hex(&blob),
            sha256,
            "the blob matches its digest"
        );
    }

    // The verifier ran exactly once across both worker lives.
    let runs = std::fs::read_to_string(&count_file).unwrap_or_default();
    assert_eq!(
        runs.lines().count(),
        1,
        "the verifier must run exactly once: {runs:?}"
    );

    let _ = std::fs::remove_dir_all(&base);
}

// ---------------------------------------------------------------- review round

/// A controller with one local worker whose verifier is `body`, a shell script
/// that gets the job file and the output directory.
fn local_worker(name: &str, body: &str, queue: &str) -> (Controller, std::path::PathBuf) {
    let dir = Controller::scratch(name);
    let c = Controller::open_fixture(&dir, 1).expect("controller");
    let verifiers = fleet::transport::controller_scratch(&dir).join("verifiers");
    private_dir(&verifiers);
    let verifier = verifiers.join("check");
    write_exec(
        &verifier,
        &format!("#!/bin/sh\nset -e\nout=\"$2\"\n{body}\n"),
    );
    let digest = harness::experiments::fleet::artifacts::sha256_hex(
        &std::fs::read(&verifier).expect("verifier"),
    );
    fleet::register_worker(
        &c,
        &json!({"id":"w","kind":"local","unconfined_local":true,"queue":queue,
            "token":"e2e-token-0123456789abcdef",
            "binary":env!("CARGO_BIN_EXE_entropy-experiment-worker"),
            "verifiers":{"check":digest}}),
    )
    .expect("register");
    (c, verifier)
}

const REPORT: &str = r#"printf '{"valid":true,"session_pass":false}' > "$out/report.json""#;

fn measure(c: &Controller) -> Result<Value, String> {
    fleet::dispatch(c, &job_json("w", "check", "a1"), &mut || Ok(()))
}

fn names(evidence: &Value) -> Vec<&str> {
    evidence["artifacts"]
        .as_array()
        .expect("artifacts")
        .iter()
        .map(|a| a["name"].as_str().expect("name"))
        .collect()
}

#[test]
fn a_local_worker_serves_a_long_state_directory() {
    let (c, _) = local_worker(&"state".repeat(30), REPORT, "none");
    assert_eq!(measure(&c).expect("handoff")["state"], "completed");
}

#[test]
fn an_outbound_worker_serves_a_long_state_directory() {
    let dir = Controller::scratch(&"outbound".repeat(20));
    let c = Controller::open_fixture(&dir, 1).expect("controller");
    let root = Controller::scratch("outbound-root");
    private_dir(&root.join("verifiers"));
    let verifier = root.join("verifiers/check");
    write_exec(&verifier, &format!("#!/bin/sh\nout=\"$2\"\n{REPORT}\n"));
    let digest = harness::experiments::fleet::artifacts::sha256_hex(
        &std::fs::read(&verifier).expect("verifier"),
    );
    let token = "e2e-token-0123456789abcdef";
    fleet::register_worker(
        &c,
        &json!({"id":"w","kind":"outbound","queue":"none","token":token,"verifiers":{"check":digest}}),
    )
    .expect("register");
    fleet::serve_inbound(&c).expect("inbound listener");
    let socket = dir.join("experiments/fleet/inbound.sock");
    assert!(socket.as_os_str().len() > 160);
    let mut worker = std::process::Command::new(env!("CARGO_BIN_EXE_entropy-experiment-worker"))
        .args([
            "--transport",
            "outbound",
            "--worker-id",
            "w",
            "--queue",
            "none",
        ])
        .arg("--endpoint")
        .arg(format!("unix:{}", socket.display()))
        .arg("--root")
        .arg(&root)
        .env(fleet::worker::TOKEN_ENV, token)
        .spawn()
        .expect("spawn worker");
    let evidence = measure(&c);
    let _ = worker.kill();
    let _ = worker.wait();
    assert_eq!(evidence.expect("handoff")["state"], "completed");
}

#[test]
fn a_verifier_file_named_like_the_captured_log_does_not_strand_the_attempt() {
    let body = format!("{REPORT}\necho mine > \"$out/verifier.log\"\necho captured");
    let (c, _) = local_worker("collide-log", &body, "none");
    let evidence = measure(&c).expect("handoff");
    assert_eq!(evidence["state"], "completed", "{evidence}");
    assert!(names(&evidence).contains(&"verifier.log"));
    assert!(names(&evidence).contains(&"captured-output.log"));
    assert!(names(&evidence).len() == 3, "{evidence}");
}

/// Each of these outputs ends the attempt as failed, never as unknown.
#[test]
fn outputs_over_the_controller_limits_end_the_attempt_as_failed() {
    let long = "n".repeat(220);
    for (name, body, why) in [
        ("many", "i=0; while [ $i -lt 300 ]; do echo $i > \"$out/f$i\"; i=$((i+1)); done".to_string(), "256"),
        ("long", format!("echo x > \"$out/{long}\""), "name"),
        ("twice", "mkdir \"$out/a\"; echo 1 > \"$out/a/b\"; echo 2 > \"$out/a__b\"".to_string(), "a__b"),
        ("file", "head -c 3000000 /dev/zero > \"$out/big\"".to_string(), "big"),
        ("total", "head -c 1500000 /dev/zero > \"$out/x\"; head -c 1700000 /dev/urandom > \"$out/y\"".to_string(), "limit"),
        ("report", "head -c 1100000 /dev/zero > \"$out/report.json\"".to_string(), "report.json"),
        ("link", "echo '{}' > \"$out/../outside\"; rm \"$out/report.json\"; ln -s \"$out/../outside\" \"$out/report.json\"".to_string(), "report.json"),
    ] {
        let (c, _) = local_worker(&format!("limit-{name}"), &format!("{REPORT}\n{body}"), "none");
        fleet::configure(
            &c,
            &json!({"file_max_bytes": 2 * 1024 * 1024, "artifact_max_bytes": 3 * 1024 * 1024}),
        )
        .expect("limits");
        let evidence = measure(&c).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(evidence["state"], "failed", "{name}: {evidence}");
        let error = evidence["error"].as_str().unwrap_or_default();
        assert!(error.contains(why), "{name}: {error}");
    }
}

#[test]
fn a_verifier_that_resolves_outside_its_directory_does_not_run() {
    let (c, verifier) = local_worker("escape", REPORT, "none");
    let outside = c.dir.join("outside-verifier");
    std::fs::rename(&verifier, &outside).unwrap();
    std::os::unix::fs::symlink(&outside, &verifier).unwrap();
    let result = measure(&c);
    assert!(
        !result.as_ref().is_ok_and(|e| e["state"] == "completed"),
        "{result:?}"
    );
}

#[test]
fn a_verifier_that_changes_during_the_lease_wait_does_not_run() {
    let ran = Controller::scratch("swap-ran");
    let (c, verifier) = local_worker("swap", REPORT, "search");
    let queue = c.dir.join("swap-queue");
    write_exec(
        &queue,
        &format!(
            r#"#!/bin/sh
case "$1" in
  acquire|wait)
    printf '#!/bin/sh\necho x > {ran}\n' > {verifier}
    echo '{{"status":"granted","ticket":{{"id":"t","state":"granted"}}}}' ;;
esac
exit 0
"#,
            ran = ran.display(),
            verifier = verifier.display()
        ),
    );
    fleet::configure(&c, &json!({"queue_bin": queue.display().to_string()})).unwrap();
    fleet::register_worker(
        &c,
        &json!({"id":"w","kind":"local","unconfined_local":true,
            "token":"e2e-token-0123456789abcdef",
            "binary":env!("CARGO_BIN_EXE_entropy-experiment-worker"),
            "verifiers":{"check": harness::experiments::fleet::artifacts::sha256_hex(
                &std::fs::read(&verifier).unwrap())}}),
    )
    .unwrap();
    let _ = measure(&c);
    assert!(!ran.exists(), "the changed verifier ran");
}

#[test]
fn another_process_cannot_read_the_worker_environment() {
    let root = Controller::scratch("environ-root");
    private_dir(&root);
    let mut worker = std::process::Command::new(env!("CARGO_BIN_EXE_entropy-experiment-worker"))
        .args(["--transport", "outbound", "--worker-id", "w"])
        .args(["--endpoint", "unix:/nonexistent/entropy.sock"])
        .arg("--root")
        .arg(&root)
        .env(fleet::worker::TOKEN_ENV, "e2e-token-0123456789abcdef")
        .spawn()
        .expect("spawn worker");
    let path = format!("/proc/{}/environ", worker.id());
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    let mut refused = false;
    while !refused && std::time::Instant::now() < deadline {
        refused = std::fs::read(&path).is_err_and(|e| e.kind() == ErrorKind::PermissionDenied);
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = worker.kill();
    let _ = worker.wait();
    assert!(refused, "{path} is readable");
}

#[test]
fn a_local_worker_gets_its_token_on_a_pipe() {
    let (c, _) = local_worker("pipe-token", REPORT, "none");
    let seen = c.dir.join("seen");
    let binary = c.dir.join("recording-worker");
    write_exec(
        &binary,
        &format!(
            "#!/bin/sh\nenv > {seen}.env\necho \"$@\" > {seen}.argv\nhead -n 1 > {seen}.stdin\n",
            seen = seen.display()
        ),
    );
    fleet::configure(&c, &json!({"connect_timeout_seconds": 5})).unwrap();
    fleet::register_worker(
        &c,
        &json!({"id":"w","kind":"local","unconfined_local":true,"queue":"none",
            "token":"e2e-token-0123456789abcdef","binary":binary,
            "verifiers":{"check":"a".repeat(64)}}),
    )
    .unwrap();
    assert!(measure(&c).is_err());
    let read = |suffix: &str| {
        std::fs::read_to_string(format!("{}.{suffix}", seen.display())).unwrap_or_default()
    };
    assert!(!read("env").contains("e2e-token"), "{}", read("env"));
    assert!(!read("argv").contains("e2e-token"), "{}", read("argv"));
    assert_eq!(read("stdin").trim(), "e2e-token-0123456789abcdef");
}

/// A queue that never grants. It logs each call and ends the ticket after
/// about one minute, so a worker that ignores the controller still exits.
fn busy_queue(path: &Path, log: &Path) {
    write_exec(
        path,
        &format!(
            r#"#!/bin/sh
echo "$@" >> {log}
case "$1" in
  acquire) echo '{{"status":"waiting","ticket":{{"id":"busy-ticket"}}}}'; exit 75 ;;
  wait)
    sleep 0.2
    [ "$(grep -c '^wait' {log})" -lt 300 ] || exit 1
    echo '{{"status":"waiting","ticket":{{"id":"busy-ticket"}}}}'; exit 75 ;;
esac
exit 0
"#,
            log = log.display()
        ),
    );
}

fn queued(log: &Path) -> bool {
    std::fs::read_to_string(log).is_ok_and(|calls| calls.lines().any(|c| c.starts_with("wait")))
}

#[test]
fn a_cancel_during_the_lease_wait_ends_the_attempt_without_gpu_time() {
    let worker = format!("lease-cancel-{}", std::process::id());
    let verifier = format!("lease-cancel-verifier-{}", std::process::id());
    let attempt = format!("lease-cancel-attempt-{}", std::process::id());
    let (c, _) = setup(&worker, &verifier, 0, true);
    let log = c.dir.join("queue-calls");
    busy_queue(&c.dir.join("fake-queue"), &log);
    let job = job_json(&worker, &verifier, &attempt);
    let evidence = fleet::dispatch(&c, &job, &mut || {
        if queued(&log) {
            Err("The attempt was cancelled.".into())
        } else {
            Ok(())
        }
    })
    .expect("a cancel during the lease wait has a terminal handoff");
    assert_eq!(evidence["state"], "canceled", "{evidence}");
    assert_eq!(evidence["gpu_seconds"], 0, "{evidence}");
    let calls = std::fs::read_to_string(&log).unwrap();
    assert!(calls.contains("cancel --ticket busy-ticket"), "{calls}");
}

#[test]
fn an_approval_that_expires_during_the_lease_wait_ends_without_gpu_time() {
    let worker = format!("lease-expiry-{}", std::process::id());
    let verifier = format!("lease-expiry-verifier-{}", std::process::id());
    let attempt = format!("lease-expiry-attempt-{}", std::process::id());
    let (c, _) = setup(&worker, &verifier, 0, true);
    let log = c.dir.join("queue-calls");
    busy_queue(&c.dir.join("fake-queue"), &log);
    let mut job = job_json(&worker, &verifier, &attempt);
    // The 10 second job stops fitting after about 10 seconds of waiting.
    job["contract"]["deadline"] = json!(chrono::Utc::now().timestamp() + 20);
    let evidence = fleet::dispatch(&c, &job, &mut || Ok(()))
        .expect("an expiry during the lease wait has a terminal handoff");
    assert_eq!(evidence["state"], "failed", "{evidence}");
    assert_eq!(evidence["gpu_seconds"], 0, "{evidence}");
    assert_eq!(
        evidence["error"], "the approval expired during the lease wait",
        "{evidence}"
    );
    let calls = std::fs::read_to_string(&log).unwrap();
    assert!(calls.contains("cancel --ticket busy-ticket"), "{calls}");
}

#[test]
fn a_disconnect_during_the_lease_wait_releases_the_queue_place() {
    let pid = std::process::id();
    let base = Controller::scratch("fleet-lw");
    private_dir(&base.join("worker").join("verifiers"));
    let worker_root = base.join("worker");
    let count_file = base.join("verifier-runs");
    let proxy_path = base.join("proxy.sock");
    let log = base.join("queue-calls");
    let queue = base.join("queue");
    busy_queue(&queue, &log);
    let c = Controller::open_fixture(&Controller::scratch("fleelw"), 1).expect("controller");
    let dir = c.dir.clone();
    let worker = format!("lw-out-{pid}");
    let token = "lw-token-0123456789abcdef";
    let verifier = fat_verifier(&worker_root, &count_file);
    let digest = harness::experiments::fleet::artifacts::sha256_hex(
        &std::fs::read(worker_root.join("verifiers").join(&verifier)).expect("read verifier"),
    );
    fleet::register_worker(
        &c,
        &json!({"id": worker, "kind": "outbound", "token": token, "queue": queue,
            "verifiers": {verifier.clone(): digest}}),
    )
    .expect("register worker");
    let _inbound = fleet::serve_inbound(&c).expect("inbound listener");
    let listener_path = dir.join("experiments").join("fleet").join("inbound.sock");
    let attempt = format!("lw-attempt-{pid}");
    let job = job_json(&worker, &verifier, &attempt);
    let gate = dir
        .join("experiments/fleet/attempts")
        .join(&attempt)
        .join("bundle/JOB.json");
    let mut proxy = start_proxy(&proxy_path, &listener_path, &gate);
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_entropy-experiment-worker"))
        .args(["--transport", "outbound", "--worker-id", &worker])
        .arg("--endpoint")
        .arg(format!("unix:{}", proxy_path.display()))
        .arg("--root")
        .arg(&worker_root)
        .arg("--queue")
        .arg(&queue)
        .env(harness::experiments::fleet::worker::TOKEN_ENV, token)
        .spawn()
        .expect("spawn worker");
    let watcher = {
        let log = log.clone();
        std::thread::spawn(move || {
            for _ in 0..6000 {
                if queued(&log) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            proxy.kill();
        })
    };
    let dispatched = fleet::dispatch(&c, &job, &mut || Ok(()));
    watcher.join().unwrap();
    assert!(dispatched.is_err(), "{dispatched:?}");
    child.wait().expect("wait worker");
    let calls = std::fs::read_to_string(&log).unwrap();
    assert!(calls.contains("cancel --ticket busy-ticket"), "{calls}");
    assert!(!count_file.exists(), "the verifier ran");
    let proof: Value = serde_json::from_str(
        &std::fs::read_to_string(worker_root.join(&attempt).join("state.json")).expect("state"),
    )
    .expect("state json");
    assert_eq!(proof["phase"], "terminal", "{proof}");
    assert_eq!(proof["outcome"], "canceled", "{proof}");
    assert_eq!(proof["gpu_seconds"], 0, "{proof}");
}

#[test]
fn a_disconnect_during_a_run_releases_the_leases_and_keeps_the_proof() {
    let pid = std::process::id();
    let base = Controller::scratch("fleet-lost");
    private_dir(&base.join("worker").join("verifiers"));
    let worker_root = base.join("worker");
    let started = base.join("verifier-started");
    let queue_log = base.join("queue-calls");
    let proxy_path = base.join("proxy.sock");
    let c = Controller::open_fixture(&Controller::scratch("fleelo"), 1).expect("controller");
    let dir = c.dir.clone();
    let queue = dir.join("logging-queue");
    write_exec(
        &queue,
        &format!(
            r#"#!/bin/sh
echo "$1" >> {}
case "$1" in
  acquire|wait) echo '{{"status":"granted","ticket":{{"id":"t","state":"granted"}}}}' ;;
esac
exit 0
"#,
            queue_log.display()
        ),
    );
    fleet::configure(
        &c,
        &json!({"queue_bin": queue.display().to_string(), "reconcile_probe_seconds": 5}),
    )
    .expect("configure");
    let worker = format!("lost-out-{pid}");
    let token = "lost-token-0123456789abcdef";
    let verifier = "lost-verifier";
    let path = worker_root.join("verifiers").join(verifier);
    write_exec(
        &path,
        &format!(
            "#!/bin/sh\necho run > {}\nexec sleep 60\n",
            started.display()
        ),
    );
    let digest = fleet::artifacts::sha256_hex(&std::fs::read(&path).expect("read verifier"));
    fleet::register_worker(
        &c,
        &json!({"id": worker, "kind": "outbound", "token": token,
            "verifiers": {verifier: digest}}),
    )
    .expect("register worker");
    let _inbound = fleet::serve_inbound(&c).expect("inbound listener");
    let listener_path = dir.join("experiments").join("fleet").join("inbound.sock");
    let attempt = format!("lost-attempt-{pid}");
    let job = job_json(&worker, verifier, &attempt);
    let gate = dir
        .join("experiments/fleet/attempts")
        .join(&attempt)
        .join("bundle/JOB.json");
    let proxy = start_proxy(&proxy_path, &listener_path, &gate);
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_entropy-experiment-worker"))
        .args(["--transport", "outbound", "--endpoint"])
        .arg(format!("unix:{}", proxy_path.display()))
        .args(["--worker-id", &worker, "--root"])
        .arg(&worker_root)
        .arg("--queue")
        .arg(&queue)
        .args(["--heartbeat", "5"])
        .env(fleet::worker::TOKEN_ENV, token)
        .spawn()
        .expect("spawn worker");
    let watcher = {
        let mut proxy = proxy.clone();
        let started = started.clone();
        std::thread::spawn(move || {
            for _ in 0..6000 {
                if started.is_file() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            proxy.kill();
        })
    };
    let dispatched = fleet::dispatch(&c, &job, &mut || Ok(()));
    let _ = watcher.join();
    child.wait().expect("wait worker");
    assert!(dispatched.is_err(), "{dispatched:?}");

    let calls = std::fs::read_to_string(&queue_log).expect("queue calls");
    assert_eq!(
        calls.lines().filter(|line| *line == "release").count(),
        2,
        "both leases are released: {calls}"
    );
    let proof: Value = serde_json::from_str(
        &std::fs::read_to_string(worker_root.join(&attempt).join("state.json")).expect("state"),
    )
    .expect("state json");
    assert_eq!(proof["phase"], json!("terminal"), "{proof}");
    let _ = std::fs::remove_dir_all(&base);
}
