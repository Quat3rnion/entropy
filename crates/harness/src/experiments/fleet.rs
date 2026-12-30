//! Native experiment dispatch for plan 4.3: pinned Entropy SSH hosts and
//! authenticated outbound workers.
//!
//! `dispatch` runs one approved measurement attempt to a terminal handoff;
//! `recover` reconciles the same stable attempt id after a disconnect. The
//! parent owns the SQLite reservation and the approval — this module owns
//! the transports, the leases, the durable artifact store and the honest
//! outcome rules:
//!
//! - Intent is persisted before any effect, behind one stable effect key.
//! - A dispatch whose outcome is unknown is never replayed; it blocks, the
//!   reservation is retained, and a person is escalated to.
//! - Only a terminal handoff finalizes an attempt; a lost transport does
//!   not. Reconciliation by stable attempt id may re-transfer the durable
//!   artifacts so evidence stays complete.
//! - Artifacts transfer in full, sealed by digest; log tails are display
//!   only and bounded. The manifest plus blobs replay from files without a
//!   database.
//! - Cancellation is audited: the worker kills its process group, releases
//!   the leases and hands off before it exits.

pub mod artifacts;
pub mod lease;
pub mod protocol;
pub mod registry;
pub mod transport;
pub mod worker;

use std::collections::BTreeMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use chrono::Utc;
use rusqlite::params;
use serde_json::{json, Value};

use crate::controller::Controller;
use crate::effect::{effect_key, EffectBegin};
use crate::experiments::private;

use artifacts::{AttemptState, Reassembly, Store};
use protocol::{ArtifactRef, Msg, Outcome};
use registry::WorkerRecord;
use transport::{InboundStream, SetReadTimeout as _};

/// Largest accepted GPU budget, seconds (seven days, like the rig).
pub const MAX_GPU_SECONDS: u64 = 604_800;
/// Margin added to the overall deadline after the budget and lease caps.
const DEADLINE_MARGIN: u64 = 300;
/// Cancellation grace before the controller treats a silent worker as lost.
const CANCEL_GRACE: Duration = Duration::from_secs(30);
/// How often the controller polls a recovering attempt for a reconnection.
const RECOVER_POLL: Duration = Duration::from_millis(250);
/// Fastest cadence for the parent heartbeat probe during a drive.
const HEARTBEAT_PERIOD: Duration = Duration::from_millis(500);
/// Read timeout that lets the driver poll its own deadlines.
const RECV_POLL: Duration = Duration::from_secs(1);
/// How long the controller waits for a worker's greeting before assuming
/// the worker does not send one. A current worker greets immediately after
/// the handshake; the window only bounds the wait for a silent peer.
const GREETING_WINDOW: Duration = Duration::from_secs(15);
/// How long a refetch may stay silent before the controller treats the
/// worker as gone.
const REFETCH_WINDOW: Duration = Duration::from_secs(60);

/// Most artifacts one attempt can transfer, and its largest report.
const MAX_ARTIFACTS: usize = 256;
pub(super) const REPORT_MAX: u64 = 1024 * 1024;
/// Limits on worker-supplied text in the logs.
const LOG_LINE_MAX: usize = 1024;
const LOG_MAX: u64 = 1024 * 1024;
/// Frames of one run that only add to the audit. Later ones are dropped.
const CHATTER_MAX: u32 = 64;
/// Connections that have not proved a token, per listener, and the time for
/// each proof step.
const UNAUTHENTICATED_MAX: usize = 8;
/// Authenticated connections that one worker can hold at a time.
const WORKER_CONNECTIONS_MAX: usize = 2;
/// The first sealed frame. A reconciliation can name 256 long files.
const FIRST_FRAME_MAX: u64 = 512 * 1024;
/// One reconciliation, from the first frame to the last.
const RECONCILE_WINDOW: Duration = Duration::from_secs(600);
/// Frames of one reconciliation that transfer no artifact.
const RECONCILE_OTHER_MAX: u32 = 64;
const PROOF_WINDOW: Duration = Duration::from_secs(10);

/// Worker text for a log or a record: no control characters, bounded.
fn clean(text: &str, max: usize) -> String {
    let mut out: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let mut end = out.len().min(max);
    while !out.is_char_boundary(end) {
        end -= 1;
    }
    out.truncate(end);
    out
}

mod drive;
mod inbound;
#[cfg(test)]
mod tests;

pub(super) use self::drive::acknowledged;
use self::drive::{
    build_evidence, drive_attempt, evidence_from_record, handshake, log_lines, Drive, DriveEvent,
    Receiver,
};
use self::inbound::{await_outbound, probe_greeting, spawn_local, spawn_ssh, Greeting};
pub use self::inbound::{
    configure, fleet_info, list_workers, register_worker, remove_worker, serve_inbound,
};
#[cfg(test)]
use self::inbound::{parked, refetch_and_finalize, serve, Channel, Limiter};

/// One validated job: the parent's immutable reservation plus its exact
/// input. Everything the fleet interprets is a string except `gpu_seconds`;
/// unknown extra fields are kept and bound into the job digest.
pub struct Job {
    pub id: String,
    pub project: String,
    pub card: String,
    pub variant: String,
    pub revision: String,
    pub patch: String,
    pub worker: String,
    pub workload: String,
    pub baseline: String,
    pub verifier: String,
    pub gpu_seconds: u64,
    /// The complete job value, canonicalized into the digest.
    pub raw: Value,
    pub digest: String,
}

fn safe_text(text: &str, max: usize) -> bool {
    !text.is_empty()
        && text.len() <= max
        && !text.contains('\0')
        && text.bytes().all(|b| b >= 0x20 && b != 0x7f)
}

fn field(value: &Value, key: &str, max: usize) -> Result<String, String> {
    let text = value[key]
        .as_str()
        .filter(|s| safe_text(s, max))
        .ok_or_else(|| format!("Missing or invalid {key}."))?;
    Ok(text.to_string())
}

fn safe_id(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 128
        // "." and ".." are legal filenames but path traversal once joined:
        // refuse them everywhere an id becomes a path component.
        && text != "."
        && text != ".."
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

impl Job {
    /// Parse and validate one job. Fail closed on anything malformed.
    pub fn parse(job: &Value) -> Result<Self, String> {
        let id = field(job, "id", 128)?;
        if !safe_id(&id) {
            return Err("Job id must be a safe identifier.".into());
        }
        let project = field(job, "project", 128)?;
        let card = field(job, "card", 128)?;
        let variant = field(job, "variant", 128)?;
        let revision = field(job, "revision", 128)?;
        let patch = job["patch"]
            .as_str()
            .filter(|s| !s.contains('\0') && s.len() <= 4 * 1024 * 1024)
            .ok_or("Missing or invalid patch.")?
            .to_string();
        let contract = &job["contract"];
        if !contract.is_object() {
            return Err("Missing contract.".into());
        }
        let worker = field(contract, "worker", 128)?;
        if !safe_id(&worker) {
            return Err("Contract worker must be a registered worker id.".into());
        }
        let workload = field(contract, "workload", 128)?;
        let baseline = field(contract, "baseline", 256)?;
        let verifier = field(contract, "verifier", 128)?;
        let gpu_seconds = contract["gpu_seconds"]
            .as_u64()
            .filter(|s| (1..=MAX_GPU_SECONDS).contains(s))
            .ok_or("Contract gpu_seconds must be 1 to 604800.")?;
        let digest = {
            let bytes = artifacts::canonical(job).map_err(|e| e.to_string())?;
            artifacts::sha256_hex(&bytes)
        };
        Ok(Self {
            id,
            project,
            card,
            variant,
            revision,
            patch,
            worker,
            workload,
            baseline,
            verifier,
            gpu_seconds,
            raw: job.clone(),
            digest,
        })
    }
}

fn fleet_root(c: &Controller) -> PathBuf {
    c.dir.join("experiments").join("fleet")
}

fn key_of(job_id: &str) -> String {
    effect_key(&["entropy-fleet-dispatch-v1", job_id])
}

fn now_epoch() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn approved_deadline(job: &Job) -> Result<u64, String> {
    let deadline = job.raw["contract"]["deadline"]
        .as_u64()
        .ok_or("Missing approval deadline.")?;
    if now_epoch().saturating_add(job.gpu_seconds) > deadline {
        return Err("The approved window cannot fit this measurement.".into());
    }
    Ok(deadline)
}

/// True when the worker is reached over a network: every registered kind
/// except a local child process. An unregistered worker counts as needing
/// the network, because dispatch would refuse it anyway.
pub(super) fn needs_network(c: &Controller, worker: &str) -> bool {
    registry::load(&fleet_root(c))
        .ok()
        .and_then(|workers| {
            workers
                .get(worker)
                .map(|record| record.kind != registry::WorkerKind::Local)
        })
        .unwrap_or(true)
}

/// Dispatch one approved measurement attempt to a terminal handoff.
pub fn dispatch(
    c: &Controller,
    job: &Value,
    heartbeat: &mut dyn FnMut() -> Result<(), String>,
) -> Result<Value, String> {
    let job = Job::parse(job)?;
    approved_deadline(&job)?;
    let store = Store::open(&c.dir);
    let root = fleet_root(c);
    let settings = registry::load_settings(&root)?;
    let workers = registry::load(&root)?;
    let record = workers
        .get(&job.worker)
        .ok_or_else(|| format!("Worker {} is not registered.", job.worker))?;
    if !record.verifiers.contains_key(&job.verifier) {
        return Err(format!(
            "Worker {} does not advertise verifier {}.",
            record.id, job.verifier
        ));
    }

    acknowledged(record)?;
    let queue = registry::queue_choice(record, &settings)?;

    // Persist intent before effects: the immutable job record first, then
    // the effect ledger behind one stable key per attempt id.
    let job_digest = store.save_job(&job.raw)?;
    if job_digest != job.digest {
        return Err("The job digest does not match its canonical form.".into());
    }
    let key = key_of(&job.id);
    let begin = c
        .effects
        .begin(&key, &job.id)
        .map_err(|e| format!("effect ledger: {e}"))?;
    let existing = store.load_attempt(&job.id).map_err(|e| e.to_string())?;
    match &begin {
        EffectBegin::Inserted(_) => {}
        EffectBegin::Existing(_) => match &existing {
            Some(state) if state.is_terminal() => {
                // A finalized attempt is never run again.
                return evidence_from_record(&store, state);
            }
            Some(state) if !state.started => {
                // Known not-started: dispatching the same attempt again is
                // safe and creates no second effect.
            }
            _ => {
                return Err(format!(
                    "Attempt {} already has an effect whose outcome is unknown; recover it with the same job. The reservation is retained and it is never replayed.",
                    job.id
                ))
            }
        },
    }
    let verifier_digest = record
        .verifiers
        .get(&job.verifier)
        .cloned()
        .ok_or("The verifier is not registered for this worker.")?;
    let mut state = AttemptState {
        attempt: job.id.clone(),
        job_digest: job.digest.clone(),
        worker: record.id.clone(),
        kind: format!("{:?}", record.kind).to_lowercase(),
        effect_key: key,
        phase: "dispatched".into(),
        started: false,
        created_at: now_epoch(),
        updated_at: now_epoch(),
        last_beat: None,
        last_beat_seq: None,
        bundle_digest: None,
        verifier: Some(job.verifier.clone()),
        verifier_digest: Some(verifier_digest.clone()),
        gpu_seconds_budget: job.gpu_seconds,
        gpu_seconds_used: None,
        start_epoch: None,
        end_epoch: None,
        outcome: None,
        exit_code: None,
        error: None,
        cancel_requested: None,
        leases: vec![],
        artifacts: vec![],
        manifest_ref: None,
        reconciled: false,
    };
    // Persist the unstarted intent before the liveness probe: a probe that
    // fails (cancelled, stale, or a refused network policy) must still leave
    // a known-unstarted record behind, so recovery can reconcile the attempt
    // instead of finding nothing to recover.
    store.save_attempt(&state)?;
    store.event(
        &job.id,
        "dispatch-intent",
        json!({
            "worker": record.id, "kind": state.kind, "gpu_seconds": job.gpu_seconds,
            "revision": job.revision,
        }),
    )?;
    // The parent's liveness and cancellation probe, before any effect.
    heartbeat()?;

    // Serialize comparisons per GPU: one live dispatch per worker.
    let _lock = lock_worker(&root, &record.id)?;
    // With no queue, only this record shows that a verifier can still run.
    if queue == "none" {
        if let Some(other) = open_run(&store, &record.id, &job.id)? {
            return Err(format!(
                "Attempt {other} on worker {} has no result and can still run. Reconcile it first.",
                record.id
            ));
        }
    }

    // Stage the bundle durably: the exact job with its verifier binding.
    let bundle = stage_bundle(&store, &job, &verifier_digest)?;

    let drive = match record.kind {
        registry::WorkerKind::Local => spawn_local(&c.dir, record, &settings, &job, &queue)?,
        registry::WorkerKind::Ssh => spawn_ssh(c, record, &settings, &job, &queue)?,
        registry::WorkerKind::Outbound => await_outbound(record, &settings)?,
    };
    let result = drive_attempt(
        c,
        &store,
        &settings,
        &job,
        &bundle,
        drive,
        heartbeat,
        &mut state,
        queue != "none",
    );
    if let Err(reason) = &result {
        if !state.is_terminal() {
            if state.started {
                state.phase = "unknown".into();
            }
            state
                .error
                .get_or_insert_with(|| clean(reason, LOG_LINE_MAX));
            state.updated_at = now_epoch();
            store.save_attempt(&state)?;
        }
    }
    result
}

/// Recover one attempt after a disconnect, by the same stable id.
pub fn recover(
    c: &Controller,
    job: &Value,
    heartbeat: &mut dyn FnMut() -> Result<(), String>,
) -> Result<Value, String> {
    let job = Job::parse(job)?;
    let store = Store::open(&c.dir);
    let root = fleet_root(c);
    let settings = registry::load_settings(&root)?;
    let (stored, stored_digest) = store
        .load_job(&job.id)?
        .ok_or_else(|| format!("No attempt is recorded for job {}.", job.id))?;
    if stored_digest != job.digest
        || artifacts::canonical(&stored).map_err(|e| e.to_string())?
            != artifacts::canonical(&job.raw).map_err(|e| e.to_string())?
    {
        return Err("The offered job does not match the stored reservation.".into());
    }
    let state = store
        .load_attempt(&job.id)?
        .ok_or_else(|| format!("No attempt state is recorded for job {}.", job.id))?;
    if state.is_terminal() {
        return evidence_from_record(&store, &state);
    }
    if !state.started {
        // The effect never ran: redispatching the same attempt is safe —
        // but only while the authorization that admitted this measurement
        // is still live. A cancelled or expired agent task withdraws it;
        // then the attempt is reconciled without executing anything.
        heartbeat()?;
        if !authorization_live(c, &job)? {
            return closed_unstarted(c, &store, &job, state);
        }
        store.event(&job.id, "recover-redispatch", json!({"phase": state.phase}))?;
        return dispatch(c, &job.raw, heartbeat);
    }
    // Started but not handed off: wait briefly for the worker to reconnect
    // and reconcile itself. The inbound listener records a reconnection
    // even when no dispatch is parked.
    let probe = settings.reconcile_probe_seconds;
    let deadline = Instant::now() + Duration::from_secs(probe);
    let mut last_beat = Instant::now() - Duration::from_secs(10);
    loop {
        if last_beat.elapsed() >= Duration::from_secs(5) {
            heartbeat()?;
            last_beat = Instant::now();
        }
        if let Some(fresh) = store.load_attempt(&job.id)? {
            if fresh.is_terminal() {
                return evidence_from_record(&store, &fresh);
            }
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "Attempt {} outcome is unknown and the worker did not reconcile within {probe}s. The reservation is retained; escalate to a person. Never replay it.",
                job.id
            ));
        }
        std::thread::sleep(RECOVER_POLL);
    }
}

/// The admission behind one measurement: an agent-task measurement may run
/// only while its task is live — running, uncancelled and inside its
/// deadline. Recovery must never redispatch a measurement whose
/// authorization has been withdrawn.
fn authorization_live(c: &Controller, job: &Job) -> Result<bool, String> {
    let Some(task) = job.raw["contract"]["agent_task"].as_str() else {
        return Ok(true);
    };
    let conn = c
        .board
        .conn_for_events()
        .map_err(|e| format!("board: {e}"))?;
    let live: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM experiment_agents WHERE id=?1 AND card=?2
             AND state='running' AND cancel=0 AND json_extract(spec,'$.limits.deadline')>?3)",
            params![task, job.card, Utc::now().timestamp()],
            |r| r.get(0),
        )
        .map_err(|e| format!("board: {e}"))?;
    Ok(live)
}

/// Close a known-unstarted attempt without executing it: the measurement's
/// authorization is gone, so the attempt ends cancelled with zero GPU
/// seconds. The effect is reconciled, never replayed, and the reservation
/// is released.
fn closed_unstarted(
    c: &Controller,
    store: &Store,
    job: &Job,
    mut state: AttemptState,
) -> Result<Value, String> {
    store.event(
        &job.id,
        "recover-cancel-unstarted",
        json!({"phase": state.phase}),
    )?;
    state.phase = "terminal".into();
    state.outcome = Some(Outcome::Canceled.as_str().into());
    state.gpu_seconds_used = Some(0);
    state.error = Some("The authorizing agent task is no longer live.".into());
    state.updated_at = now_epoch();
    let evidence = build_evidence(job, &state, &[], None, false, true);
    store.save_manifest(&job.id, &evidence)?;
    state.manifest_ref = Some(store.manifest_path(&job.id).display().to_string());
    store.save_attempt(&state)?;
    // The effect never ran: record the reconciliation instead of a
    // completion, so the attempt is never replayed.
    let _ = c.effects.reconcile(
        &key_of(&job.id),
        &state.manifest_ref.clone().unwrap_or_default(),
    );
    Ok(evidence)
}

// ---------------------------------------------------------------- staging

/// The staged bundle: file names with their digests and sizes, and the
/// digest both sides must agree on.
pub struct Bundle {
    files: Vec<(String, String, u64)>,
    digest: String,
}

fn stage_bundle(store: &Store, job: &Job, verifier_digest: &str) -> Result<Bundle, String> {
    let dir = store.attempt_dir(&job.id).join("bundle");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    // The delivered job carries the registered verifier digest in its
    // contract, so the verifier can check its own binding. The stored job
    // record stays the parent's immutable bytes.
    let mut delivered = job.raw.clone();
    delivered["contract"]["verifier_digest"] = json!(verifier_digest);
    let job_bytes = artifacts::canonical(&delivered).map_err(|e| e.to_string())?;
    let job_path = dir.join("JOB.json");
    registry::write_owner_only(&job_path, &job_bytes)?;
    let mut files = BTreeMap::new();
    let bytes = std::fs::read(&job_path).map_err(|e| e.to_string())?;
    files.insert(
        "JOB.json".to_string(),
        ArtifactRef {
            name: "JOB.json".to_string(),
            sha256: artifacts::sha256_hex(&bytes),
            bytes: bytes.len() as u64,
        },
    );
    let digest = artifacts::bundle_digest(&files);
    Ok(Bundle {
        files: files
            .into_iter()
            .map(|(name, reference)| (name, reference.sha256, reference.bytes))
            .collect(),
        digest,
    })
}

/// An attempt of this worker whose run was sent and has no result.
fn open_run(store: &Store, worker: &str, except: &str) -> Result<Option<String>, String> {
    let entries = match std::fs::read_dir(store.attempts_dir()) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("cannot read the attempts: {err}")),
    };
    for entry in entries {
        let name = entry.map_err(|e| e.to_string())?.file_name();
        let Some(name) = name.to_str().filter(|name| safe_id(name)) else {
            continue;
        };
        if name == except {
            continue;
        }
        if let Some(state) = store.load_attempt(name)? {
            if state.worker == worker && state.started && !state.is_terminal() {
                return Ok(Some(name.to_string()));
            }
        }
    }
    Ok(None)
}

/// Close the record of an attempt that the controller ends without a handoff.
/// A later connection finds it terminal and sends nothing for it.
pub(super) fn close_record(c: &Controller, job: &Value, reason: &str) -> Result<(), String> {
    let job = Job::parse(job)?;
    let store = Store::open(&c.dir);
    let Some(mut state) = store.load_attempt(&job.id)? else {
        return Ok(());
    };
    if state.is_terminal() {
        return Ok(());
    }
    store.event(&job.id, "closed", json!({"reason": reason}))?;
    state.phase = "terminal".into();
    state.outcome = Some(Outcome::Canceled.as_str().into());
    state.reconciled = true;
    state.error = Some(reason.into());
    state.updated_at = now_epoch();
    let evidence = build_evidence(&job, &state, &[], None, false, true);
    store.save_manifest(&job.id, &evidence)?;
    state.manifest_ref = Some(store.manifest_path(&job.id).display().to_string());
    store.save_attempt(&state)?;
    let _ = c.effects.reconcile(
        &key_of(&job.id),
        &state.manifest_ref.clone().unwrap_or_default(),
    );
    Ok(())
}

/// One non-blocking per-worker lock: comparisons serialize per GPU.
fn lock_worker(root: &std::path::Path, worker: &str) -> Result<Option<std::fs::File>, String> {
    let dir = root.join("locks");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join(format!("{worker}.lock"));
    let file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(&path)
        .map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        let held = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 };
        if !held {
            return Err(format!(
                "Worker {worker} already has a live dispatch; comparisons serialize per GPU."
            ));
        }
    }
    Ok(Some(file))
}
