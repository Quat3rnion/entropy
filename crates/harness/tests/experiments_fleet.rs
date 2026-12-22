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
    std::fs::create_dir_all(&verifiers).expect("verifiers dir");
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
    std::fs::create_dir_all(&verifiers).unwrap();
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
        "verifier.log",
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
    assert!(names.contains(&"verifier.log"));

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
        let controller_side = match UnixStream::connect(&target) {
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
    let base = Path::new("/arboretum").join(format!("entropy-fleet-dc-{pid}"));
    std::fs::create_dir_all(base.join("worker").join("verifiers")).expect("scratch base");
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
            for _ in 0..15000 {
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
    for required in ["report.json", "big.bin", "verifier.log"] {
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
