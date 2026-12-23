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

/// Receives the artifacts of one attempt within the configured limits. A blob
/// is named by its checked digest and stays inside the blobs directory.
struct Receiver<'a> {
    store: &'a Store,
    attempt: &'a str,
    file_max: u64,
    total_max: u64,
    total: u64,
    open: Option<(ArtifactRef, Reassembly)>,
    received: Vec<ArtifactRef>,
}

impl<'a> Receiver<'a> {
    fn new(store: &'a Store, attempt: &'a str) -> Result<Self, String> {
        let settings = registry::load_settings(store.root())?;
        // What the attempt already holds counts, whoever sent it.
        let total = match std::fs::read_dir(store.blobs_dir(attempt)) {
            Ok(entries) => entries
                .flatten()
                .filter_map(|entry| entry.metadata().ok())
                .map(|meta| meta.len())
                .sum(),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => 0,
            Err(err) => return Err(format!("cannot read the blobs: {err}")),
        };
        Ok(Self {
            store,
            attempt,
            file_max: settings.file_max_bytes,
            total_max: settings.artifact_max_bytes,
            total,
            open: None,
            received: vec![],
        })
    }

    fn start(&mut self, file: &ArtifactRef, chunks: u32) -> Result<Reassembly, String> {
        let name = &file.name;
        if let Some((open, _)) = &self.open {
            return Err(format!(
                "artifact {} was still open when {name} started",
                open.name
            ));
        }
        if self.received.iter().any(|r| r.name == *name) {
            return Err(format!("artifact {name} was already transferred"));
        }
        if self.received.len() >= MAX_ARTIFACTS {
            return Err("The attempt has too many artifacts.".into());
        }
        if file.bytes > self.file_max {
            return Err(format!("artifact {name} exceeds the file limit"));
        }
        if name == "report.json" && file.bytes > REPORT_MAX {
            return Err("report.json exceeds 1 MiB".into());
        }
        if u64::from(chunks) > file.bytes.div_ceil(1024).max(1) {
            return Err(format!("artifact {name} declares too many chunks"));
        }
        self.total = self.total.saturating_add(file.bytes);
        if self.total > self.total_max {
            return Err("The artifacts exceed the attempt limit.".into());
        }
        let blobs = self.store.blobs_dir(self.attempt);
        private::dir_all(&blobs).map_err(|e| e.to_string())?;
        let blobs = blobs.canonicalize().map_err(|e| e.to_string())?;
        let root = self
            .store
            .root()
            .canonicalize()
            .map_err(|e| e.to_string())?;
        if !blobs.starts_with(&root) {
            return Err("The blobs directory leaves the fleet store.".into());
        }
        Reassembly::create(
            blobs.join(&file.sha256),
            name,
            &file.sha256,
            file.bytes,
            chunks,
        )
    }

    /// One chunk. Returns the reference when the file is complete.
    fn push(
        &mut self,
        file: ArtifactRef,
        chunk: u32,
        chunks: u32,
        data: &str,
    ) -> Result<Option<ArtifactRef>, String> {
        use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine};
        // Checked again here: the digest becomes a file name.
        protocol::validate(&Msg::Artifact {
            attempt: self.attempt.into(),
            name: file.name.clone(),
            sha256: file.sha256.clone(),
            bytes: file.bytes,
            chunk,
            chunks,
            data: String::new(),
        })?;
        let payload = STANDARD_NO_PAD
            .decode(data)
            .map_err(|e| format!("artifact chunk not base64: {e}"))?;
        if chunk == 0 {
            let reassembly = self.start(&file, chunks)?;
            self.open = Some((file.clone(), reassembly));
        }
        let (open, reassembly) = self
            .open
            .as_mut()
            .ok_or("artifact chunk without an open file")?;
        if *open != file {
            return Err(format!(
                "artifact chunk for {} while {} is open",
                file.name, open.name
            ));
        }
        reassembly.push(chunk, &payload)?;
        if chunk + 1 != chunks {
            return Ok(None);
        }
        let (file, reassembly) = self.open.take().expect("open artifact");
        reassembly.finish()?;
        self.received.push(file.clone());
        Ok(Some(file))
    }
}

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

// ---------------------------------------------------------------- sessions

/// A controller-driven worker session, whatever transport carries it.
enum Drive {
    Ssh(transport::SshSession),
    Sealed(transport::SealedSession<InboundStream>),
    /// A local worker runs as a child of the controller, reaped in the
    /// background when it exits after its handoff.
    Local {
        session: transport::SealedSession<InboundStream>,
    },
}

/// What one driver poll produced.
enum DriveEvent {
    Frame(Msg),
    /// The read timed out: run the deadline and staleness checks, poll again.
    Tick,
    /// End of stream.
    Eof,
}

impl Drive {
    fn send(&mut self, msg: &Msg) -> Result<(), String> {
        match self {
            Self::Ssh(session) => session.send(msg),
            Self::Sealed(session) => session.send(msg),
            Self::Local { session, .. } => session.send(msg),
        }
    }

    fn recv_event(&mut self) -> Result<DriveEvent, String> {
        let result = match self {
            Self::Ssh(session) => session.recv(),
            Self::Sealed(session) => session.recv(),
            Self::Local { session, .. } => session.recv(),
        };
        match result {
            Ok(Some(msg)) => Ok(DriveEvent::Frame(msg)),
            Ok(None) => Ok(DriveEvent::Eof),
            Err(err) => {
                let lower = err.to_lowercase();
                if lower.contains("timed out")
                    || lower.contains("would block")
                    || lower.contains("resource temporarily unavailable")
                    || lower.contains("interrupted")
                {
                    Ok(DriveEvent::Tick)
                } else {
                    Err(err)
                }
            }
        }
    }
}

// ---------------------------------------------------------------- driving

#[allow(clippy::too_many_arguments)]
fn drive_attempt(
    c: &Controller,
    store: &Store,
    settings: &registry::Settings,
    job: &Job,
    bundle: &Bundle,
    mut drive: Drive,
    heartbeat: &mut dyn FnMut() -> Result<(), String>,
    state: &mut AttemptState,
    // The registration requires the GPU and the quiet build lease.
    leased: bool,
) -> Result<Value, String> {
    // The worker greets first: it reports what it durably remembers before
    // any bundle traffic, so a restarted worker is never handed a bundle
    // that crosses a reconciliation, and a finished attempt is never run
    // twice.
    match probe_greeting(&store, &c.effects, job, &mut drive, state)? {
        Greeting::Proceed => {}
        Greeting::Replayed(evidence) => return Ok(evidence),
    }

    // Deliver the bundle, chunk by chunk, then its digest.
    for (name, sha256, bytes) in &bundle.files {
        let path = store.attempt_dir(&job.id).join("bundle").join(name);
        let data = std::fs::read(&path).map_err(|e| e.to_string())?;
        let chunks = artifacts::chunk_payloads(&data, settings.chunk_bytes);
        for (index, chunk) in chunks.iter().enumerate() {
            drive.send(&Msg::BundleFile {
                attempt: job.id.clone(),
                name: name.clone(),
                sha256: sha256.clone(),
                bytes: *bytes,
                chunk: index as u32,
                chunks: chunks.len() as u32,
                data: chunk.clone(),
            })?;
        }
    }
    drive.send(&Msg::BundleDone {
        attempt: job.id.clone(),
        digest: bundle.digest.clone(),
    })?;
    store.event(
        &job.id,
        "bundle-sent",
        json!({"files": bundle.files.len(), "digest": bundle.digest}),
    )?;

    // Run: the effect is real from this point on.
    let overall_deadline = approved_deadline(job)?.min(
        now_epoch()
            + settings.gpu_wait_seconds
            + settings.quiet_wait_seconds
            + job.gpu_seconds
            + DEADLINE_MARGIN,
    );
    heartbeat()?;
    // Once the send starts, delivery can be ambiguous. A crash between
    // sending and persisting must never make this job dispatchable again.
    state.started = true;
    state.phase = "running".into();
    state.updated_at = now_epoch();
    store.save_attempt(state)?;
    drive.send(&Msg::Run {
        attempt: job.id.clone(),
        verifier: job.verifier.clone(),
        digest: state
            .verifier_digest
            .clone()
            .ok_or("The verifier digest is missing.")?,
        workload: job.workload.clone(),
        baseline: job.baseline.clone(),
        gpu_seconds: job.gpu_seconds,
        deadline: overall_deadline,
        file_max: settings.file_max_bytes,
        total_max: settings.artifact_max_bytes,
    })?;
    store.event(
        &job.id,
        "run-sent",
        json!({"gpu_seconds": job.gpu_seconds, "deadline": overall_deadline}),
    )?;

    // For SSH sessions nothing polls the driver, so a watchdog enforces the
    // deadline and the heartbeat-staleness window from outside: it kills the
    // client, which surfaces as end of stream. Sealed sessions poll
    // themselves with a read timeout.
    let watchdog_last = std::sync::Arc::new(std::sync::Mutex::new(Instant::now()));
    let _watchdog = match &drive {
        Drive::Ssh(session) => {
            let pid = session.pid() as i32;
            let stale = Duration::from_secs(settings.heartbeat_seconds.max(15) * 4);
            let last = std::sync::Arc::clone(&watchdog_last);
            let thread = std::thread::spawn(move || {
                loop {
                    std::thread::sleep(Duration::from_millis(250));
                    let quiet = last.lock().map(|t| t.elapsed()).unwrap_or_default();
                    if quiet > stale || now_epoch() >= overall_deadline {
                        #[cfg(unix)]
                        unsafe {
                            libc::kill(pid, libc::SIGKILL);
                        }
                        #[cfg(not(unix))]
                        let _ = pid;
                    }
                    // When the session ends, the child exits; reap it and
                    // stand down so the watchdog never outlives its run.
                    #[cfg(unix)]
                    {
                        let status =
                            unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) };
                        if status != 0 {
                            return;
                        }
                    }
                    #[cfg(not(unix))]
                    return;
                }
            });
            Some(thread)
        }
        _ => None,
    };

    let mut receiver = Receiver::new(store, &job.id)?;
    let mut chatter = 0u32;
    let stale = Duration::from_secs(settings.heartbeat_seconds.max(15) * 4);
    let mut last_frame = Instant::now();
    let mut last_heartbeat = Instant::now() - Duration::from_secs(10);
    let mut last_beat_write = Instant::now() - Duration::from_secs(10);
    let mut cancel_at: Option<Instant> = None;

    loop {
        // Cancellation, once requested, escalates to a hard stop.
        if let Some(at) = cancel_at {
            if at.elapsed() > CANCEL_GRACE {
                break;
            }
        }
        if now_epoch() >= overall_deadline && cancel_at.is_none() {
            cancel_at = Some(request_cancel(
                store,
                job,
                state,
                &mut drive,
                "The overall deadline expired.",
            )?);
        }
        if last_frame.elapsed() > stale && cancel_at.is_none() {
            cancel_at = Some(request_cancel(
                store,
                job,
                state,
                &mut drive,
                "The worker stopped beating.",
            )?);
        }
        if last_heartbeat.elapsed() >= HEARTBEAT_PERIOD {
            // The parent heartbeat doubles as the cancellation probe: an
            // error means cancelled or stale, and the attempt must stop.
            if heartbeat().is_err() && cancel_at.is_none() {
                cancel_at = Some(request_cancel(
                    store,
                    job,
                    state,
                    &mut drive,
                    "Cancelled or stale attempt.",
                )?);
            }
            last_heartbeat = Instant::now();
        }
        match drive.recv_event()? {
            DriveEvent::Tick => continue,
            DriveEvent::Eof => {
                if cancel_at.is_some() {
                    break;
                }
                if state.started {
                    state.phase = "unknown".into();
                    state.error = Some("the transport closed without a terminal handoff".into());
                    state.updated_at = now_epoch();
                    store.save_attempt(state)?;
                    store.event(&job.id, "transport-lost", json!({}))?;
                    return Err(format!(
                        "Attempt {} lost its transport without a terminal handoff; the outcome is unknown and is never replayed. Recover it with the same job. The reservation is retained.",
                        job.id
                    ));
                }
                return Err(format!(
                    "The worker closed before the run; attempt {} has no effect and may be dispatched again.",
                    job.id
                ));
            }
            DriveEvent::Frame(msg) => {
                last_frame = Instant::now();
                if matches!(
                    msg,
                    Msg::Hello { .. }
                        | Msg::Caps { .. }
                        | Msg::Lease { .. }
                        | Msg::LeaseReleased { .. }
                        | Msg::Ready { .. }
                        | Msg::Ack { .. }
                        | Msg::Unknown { .. }
                ) {
                    chatter = chatter.saturating_add(1);
                }
                let drop_chatter = chatter > CHATTER_MAX;
                if _watchdog.is_some() {
                    if let Ok(mut guard) = watchdog_last.lock() {
                        *guard = Instant::now();
                    }
                }
                match msg {
                    Msg::Hello { worker, .. } => {
                        if !drop_chatter {
                            let worker = clean(&worker, 128);
                            store.event(&job.id, "worker-hello", json!({"worker": worker}))?;
                        }
                    }
                    Msg::Reconcile { state: remembered } => {
                        if remembered.attempt != job.id {
                            drive.send(&Msg::Ack {
                                note: "done".into(),
                            })?;
                            store.event(
                                &job.id,
                                "reconcile-other-attempt",
                                json!({"attempt": remembered.attempt}),
                            )?;
                            continue;
                        }
                        if !state.started {
                            // A redispatched attempt: the worker's memory is
                            // pre-run, so let it proceed fresh over the new
                            // bundle. Nothing was executed, so nothing is lost.
                            drive.send(&Msg::Ack {
                                note: "fresh".into(),
                            })?;
                            store.event(
                                &job.id,
                                "reconcile-fresh",
                                json!({"phase": remembered.phase}),
                            )?;
                            continue;
                        }
                        // A reconciliation during a live drive means the
                        // worker restarted mid-run: escalate honestly.
                        drive.send(&Msg::Ack {
                            note: "escalate".into(),
                        })?;
                        state.phase = "unknown".into();
                        state.reconciled = true;
                        state.error = Some("the worker restarted mid-run".into());
                        state.updated_at = now_epoch();
                        store.save_attempt(state)?;
                        store.event(
                            &job.id,
                            "reconcile-midrun",
                            json!({"phase": remembered.phase}),
                        )?;
                        return Err(format!(
                            "Attempt {} restarted on the worker while its outcome was unknown; escalate. Recover it with the same job.",
                            job.id
                        ));
                    }
                    Msg::Caps { .. }
                    | Msg::Lease { .. }
                    | Msg::LeaseReleased { .. }
                    | Msg::Ready { .. }
                    | Msg::Ack { .. }
                    | Msg::Unknown { .. }
                        if drop_chatter => {}
                    Msg::Caps { info } => {
                        let info: BTreeMap<String, String> = info
                            .iter()
                            .take(32)
                            .map(|(k, v)| (clean(k, 128), clean(v, 256)))
                            .collect();
                        log_lines(store, &job.id, caps_lines(&info))?;
                        store.event(&job.id, "caps", json!({"info": info}))?;
                    }
                    Msg::BundleVerified { digest, .. } => {
                        store.event(&job.id, "bundle-verified", json!({"digest": digest}))?;
                        state.phase = "bundle".into();
                        state.bundle_digest = Some(clean(&digest, 128));
                        state.updated_at = now_epoch();
                        store.save_attempt(state)?;
                    }
                    Msg::VerifierBound {
                        verifier, digest, ..
                    } => {
                        let (verifier, digest) = (clean(&verifier, 128), clean(&digest, 128));
                        log_lines(
                            store,
                            &job.id,
                            vec![format!("DIAG digest verified {digest} for {verifier}")],
                        )?;
                        store.event(
                            &job.id,
                            "verifier-bound",
                            json!({"verifier": verifier, "digest": digest}),
                        )?;
                    }
                    Msg::Lease {
                        resource, ticket, ..
                    } => {
                        log_lines(store, &job.id, vec![format!("LEASE {resource} {ticket}")])?;
                        if state.leases.len() < 8 {
                            state.leases.push(protocol::LeaseRef { resource, ticket });
                        }
                        state.updated_at = now_epoch();
                        store.save_attempt(state)?;
                        store.event(&job.id, "lease", json!({"leases": state.leases}))?;
                    }
                    Msg::LeaseReleased {
                        resource, ticket, ..
                    } => {
                        log_lines(
                            store,
                            &job.id,
                            vec![format!("LEASE-RELEASED {resource} {ticket}")],
                        )?;
                        store.event(
                            &job.id,
                            "lease-released",
                            json!({"resource": resource, "ticket": ticket}),
                        )?;
                    }
                    Msg::Start { epoch, .. } => {
                        let holds = |name: &str| state.leases.iter().any(|l| l.resource == name);
                        if leased && !(holds("gpu") && holds("build-quiet")) {
                            return Err("The worker started without the leases that its \
                                        registration requires."
                                .into());
                        }
                        log_lines(store, &job.id, vec![format!("START {epoch}")])?;
                        state.start_epoch = Some(epoch);
                        state.updated_at = now_epoch();
                        store.save_attempt(state)?;
                        store.event(&job.id, "start", json!({"epoch": epoch}))?;
                    }
                    Msg::End { epoch, .. } => {
                        log_lines(store, &job.id, vec![format!("END {epoch}")])?;
                        state.end_epoch = Some(epoch);
                        state.updated_at = now_epoch();
                        store.save_attempt(state)?;
                        store.event(&job.id, "end", json!({"epoch": epoch}))?;
                    }
                    Msg::Beat { seq, at, .. } => {
                        if last_beat_write.elapsed() >= Duration::from_secs(5) {
                            state.last_beat = Some(at);
                            state.last_beat_seq = Some(seq);
                            state.updated_at = now_epoch();
                            store.save_attempt(state)?;
                            last_beat_write = Instant::now();
                        }
                    }
                    Msg::LogTail { data, .. } => {
                        store.append_log_tail(&job.id, &data, settings.log_tail_bytes)?;
                    }
                    Msg::Artifact {
                        attempt,
                        name,
                        sha256,
                        bytes,
                        chunk,
                        chunks,
                        data,
                    } => {
                        if attempt != job.id {
                            return Err(format!(
                                "The worker transferred an artifact for {attempt}, not {}.",
                                job.id
                            ));
                        }
                        let file = ArtifactRef {
                            name,
                            sha256,
                            bytes,
                        };
                        if let Some(reference) = receiver.push(file, chunk, chunks, &data)? {
                            store.event(&job.id, "artifact", json!({"file": reference}))?;
                        }
                    }
                    Msg::Done {
                        attempt,
                        outcome,
                        exit_code,
                        gpu_seconds,
                        start_epoch,
                        end_epoch,
                        error,
                        artifacts,
                        ..
                    } => {
                        if attempt != job.id {
                            return Err(format!(
                                "The terminal handoff names {attempt}, not {}",
                                job.id
                            ));
                        }
                        return finalize(
                            c,
                            store,
                            job,
                            state,
                            outcome,
                            exit_code,
                            gpu_seconds,
                            start_epoch,
                            end_epoch,
                            error,
                            artifacts,
                            receiver.received,
                        );
                    }
                    Msg::Fault { message, .. } => {
                        return faulted(c, store, job, state, message);
                    }
                    Msg::Cancel { .. }
                    | Msg::Run { .. }
                    | Msg::BundleFile { .. }
                    | Msg::BundleDone { .. } => {
                        return Err("The worker sent a controller frame.".into())
                    }
                    Msg::Ready { .. } | Msg::Ack { .. } | Msg::Unknown { .. } => {
                        store.event(&job.id, "ignored-frame", json!({"kind": "ack or unknown"}))?;
                    }
                }
            }
        }
    }
    // Cancellation grace expired, or the transport ended after a cancel.
    state.phase = "unknown".into();
    state.error = Some("cancellation received no terminal handoff".into());
    state.updated_at = now_epoch();
    store.save_attempt(state)?;
    store.event(&job.id, "cancel-no-handoff", json!({}))?;
    Err(format!(
        "Attempt {} cancellation received no terminal handoff; the outcome is unknown and the reservation is retained. Recover it with the same job.",
        job.id
    ))
}

fn request_cancel(
    store: &Store,
    job: &Job,
    state: &mut AttemptState,
    drive: &mut Drive,
    reason: &str,
) -> Result<Instant, String> {
    state.cancel_requested = Some(reason.into());
    state.updated_at = now_epoch();
    store.save_attempt(state)?;
    store.event(&job.id, "cancel", json!({"reason": reason}))?;
    let _ = drive.send(&Msg::Cancel {
        attempt: job.id.clone(),
        reason: reason.into(),
    });
    Ok(Instant::now())
}

/// A worker fault is a pre-run failure: no measurement ran, so the attempt
/// ends failed with zero GPU seconds and the effect is completed.
fn faulted(
    c: &Controller,
    store: &Store,
    job: &Job,
    state: &mut AttemptState,
    message: String,
) -> Result<Value, String> {
    let message = clean(&message, 4096);
    store.event(&job.id, "fault", json!({"message": message}))?;
    log_lines(store, &job.id, vec![format!("ERROR {message}")])?;
    state.phase = "terminal".into();
    state.outcome = Some("failed".into());
    state.error = Some(message);
    state.gpu_seconds_used = Some(0);
    state.updated_at = now_epoch();
    let evidence = build_evidence(job, state, &[], None, false, false);
    store.save_manifest(&job.id, &evidence)?;
    state.manifest_ref = Some(store.manifest_path(&job.id).display().to_string());
    store.save_attempt(state)?;
    let _ = c.effects.complete(
        &key_of(&job.id),
        &state.manifest_ref.clone().unwrap_or_default(),
    );
    Ok(evidence)
}

#[allow(clippy::too_many_arguments)]
fn finalize(
    c: &Controller,
    store: &Store,
    job: &Job,
    state: &mut AttemptState,
    outcome: Outcome,
    exit_code: Option<i32>,
    gpu_seconds: u64,
    start_epoch: Option<u64>,
    end_epoch: Option<u64>,
    error: Option<String>,
    artifacts: Vec<ArtifactRef>,
    received: Vec<ArtifactRef>,
) -> Result<Value, String> {
    // The handoff list must match what actually arrived, file for file.
    if artifacts.len() != received.len() {
        return Err(format!(
            "The terminal handoff lists {} artifacts but {} arrived.",
            artifacts.len(),
            received.len()
        ));
    }
    for (expected, actual) in artifacts.iter().zip(&received) {
        if expected != actual {
            return Err(format!(
                "The terminal handoff does not match the transferred artifacts."
            ));
        }
    }
    if gpu_seconds > job.gpu_seconds {
        return Err(format!(
            "The worker charged {gpu_seconds} GPU seconds over the {} second reservation.",
            job.gpu_seconds
        ));
    }
    let error = error.map(|e| clean(&e, 4096));
    // The report is evidence for every outcome: a failed measurement
    // still carries what the verifier observed. A completed
    // measurement without a readable report is incomplete.
    let mut report = None;
    if let Some(sha256) = received
        .iter()
        .find(|r| r.name == "report.json")
        .map(|r| &r.sha256)
    {
        let bytes = store.load_blob(&job.id, sha256)?;
        match serde_json::from_slice::<Value>(&bytes) {
            Ok(value) => report = Some(value),
            Err(err) => {
                if outcome == Outcome::Completed {
                    return Err(format!("report.json is not valid JSON: {err}"));
                }
                // A failed measurement keeps its other evidence even
                // when the report itself is unreadable.
                store.event(
                    &job.id,
                    "report-unreadable",
                    json!({"error": err.to_string()}),
                )?;
            }
        }
    }
    if outcome == Outcome::Completed && report.is_none() {
        return Err("A completed measurement has no report.json.".into());
    }
    log_lines(
        store,
        &job.id,
        vec![format!("JOB-EXIT {}", exit_code.unwrap_or(-1))],
    )?;
    if let Some(error) = &error {
        log_lines(store, &job.id, vec![format!("ERROR {error}")])?;
    }
    state.phase = "terminal".into();
    state.outcome = Some(outcome.as_str().into());
    state.exit_code = exit_code;
    state.gpu_seconds_used = Some(gpu_seconds);
    if start_epoch.is_some() {
        state.start_epoch = start_epoch;
    }
    if end_epoch.is_some() {
        state.end_epoch = end_epoch;
    }
    state.error = error;
    state.artifacts = received.clone();
    state.updated_at = now_epoch();
    let evidence = build_evidence(job, state, &received, report, false, false);
    store.save_manifest(&job.id, &evidence)?;
    state.manifest_ref = Some(store.manifest_path(&job.id).display().to_string());
    store.save_attempt(state)?;
    store.event(
        &job.id,
        "terminal-handoff",
        json!({"outcome": state.outcome, "gpu_seconds": gpu_seconds}),
    )?;
    let _ = c.effects.complete(
        &key_of(&job.id),
        &state.manifest_ref.clone().unwrap_or_default(),
    );
    Ok(evidence)
}

/// Assemble the evidence object. Verifier report fields come first; fleet
/// fields always win, so `gpu_seconds` is the measured runtime and
/// `cancelled` reflects the handoff outcome.
fn build_evidence(
    job: &Job,
    state: &AttemptState,
    artifacts: &[ArtifactRef],
    report: Option<Value>,
    replayed: bool,
    reconciled: bool,
) -> Value {
    let mut evidence = match report {
        Some(Value::Object(map)) => Value::Object(map),
        _ => json!({}),
    };
    let cancelled = state.outcome.as_deref() == Some("canceled");
    let object = evidence.as_object_mut().expect("object");
    object.insert("attempt_id".into(), json!(state.attempt));
    object.insert("job_id".into(), json!(job.id));
    object.insert("job_digest".into(), json!(state.job_digest));
    object.insert("project".into(), json!(job.project));
    object.insert("card".into(), json!(job.card));
    object.insert("variant".into(), json!(job.variant));
    object.insert("revision".into(), json!(job.revision));
    object.insert("worker".into(), json!(state.worker));
    object.insert("worker_kind".into(), json!(state.kind));
    object.insert(
        "state".into(),
        json!(state.outcome.clone().unwrap_or_else(|| "unknown".into())),
    );
    object.insert("cancelled".into(), json!(cancelled));
    object.insert(
        "gpu_seconds".into(),
        json!(state.gpu_seconds_used.unwrap_or(0)),
    );
    object.insert("gpu_seconds_budget".into(), json!(state.gpu_seconds_budget));
    object.insert("start_epoch".into(), json!(state.start_epoch));
    object.insert("end_epoch".into(), json!(state.end_epoch));
    object.insert("exit_code".into(), json!(state.exit_code));
    object.insert("error".into(), json!(state.error));
    object.insert("artifacts".into(), json!(artifacts));
    object.insert("leases".into(), json!(state.leases));
    object.insert("replayed".into(), json!(replayed));
    object.insert("reconciled".into(), json!(reconciled));
    object.insert("recorded_at".into(), json!(Utc::now().to_rfc3339()));
    evidence
}

/// Rebuild the recorded evidence of a finalized attempt, for replays and
/// recovery after the worker is long gone.
fn evidence_from_record(store: &Store, state: &AttemptState) -> Result<Value, String> {
    let manifest = store.load_manifest(&state.attempt)?.ok_or_else(|| {
        format!(
            "Attempt {} is recorded but its manifest is missing; the evidence cannot be replayed.",
            state.attempt
        )
    })?;
    let mut evidence = manifest;
    if let Some(object) = evidence.as_object_mut() {
        object.insert("replayed".into(), json!(true));
    }
    Ok(evidence)
}

fn caps_lines(info: &BTreeMap<String, String>) -> Vec<String> {
    info.iter()
        .map(|(key, value)| format!("CAP {key}={value}"))
        .collect()
}

fn log_lines(store: &Store, job_id: &str, lines: Vec<String>) -> Result<(), String> {
    if lines.is_empty() {
        return Ok(());
    }
    let path = store.attempt_dir(job_id).join("worker.log");
    use std::io::Write;
    let mut file = private::append(&path).map_err(|e| e.to_string())?;
    let mut size = file.metadata().map_err(|e| e.to_string())?.len();
    for line in lines {
        let line = clean(&line, LOG_LINE_MAX - 1);
        size += line.len() as u64 + 1;
        if size > LOG_MAX {
            break;
        }
        writeln!(file, "{line}").map_err(|e| e.to_string())?;
    }
    file.sync_all().map_err(|e| e.to_string())
}

// ---------------------------------------------------------------- transports

/// Authenticate one connecting worker and derive its session keys. The
/// token never travels: the worker proves possession with a SHA-256 proof.
/// Complete the sealed handshake. `hello_line` is the worker's first
/// plaintext frame, already read by the caller: the listener identifies
/// the worker before authenticating, so its peek reader owns the line and
/// the raw stream cannot hand it over twice.
fn handshake(
    mut stream: InboundStream,
    hello_line: String,
    record: &WorkerRecord,
) -> Result<
    (
        transport::SealedSession<InboundStream>,
        InboundStream,
        protocol::SessionKeys,
    ),
    String,
> {
    let token = record
        .token
        .as_deref()
        .ok_or("The registered worker has no token.")?;
    let hello: Msg = protocol::decode(&hello_line)?;
    let (worker, nonce, proof) = match hello {
        Msg::Hello {
            protocol: version,
            worker,
            nonce,
            proof,
        } => {
            if version != protocol::PROTOCOL {
                return Err(format!(
                    "Worker {} speaks protocol {version}, the controller speaks {}. Install \
                     the worker of this release.",
                    clean(&worker, 128),
                    protocol::PROTOCOL
                ));
            }
            (worker, nonce, proof)
        }
        other => return Err(format!("The handshake began with {other:?}.")),
    };
    if worker != record.id {
        return Err(format!(
            "The worker announced {worker}, expected {}.",
            record.id
        ));
    }
    if !protocol::proof_matches(token, &worker, &nonce, &proof) {
        return Err(format!("Worker {worker} failed authentication."));
    }
    let server_nonce = protocol::session_nonce();
    transport::write_line(
        &mut stream,
        &Msg::Ready {
            nonce: server_nonce.clone(),
        },
    )?;
    let keys = protocol::SessionKeys::derive(token, nonce.as_bytes(), server_nonce.as_bytes());
    let read_half = stream.dup()?;
    let mut session = transport::SealedSession::new(stream, keys.clone());
    let _ = session.set_read_timeout(RECV_POLL);
    Ok((session, read_half, keys))
}

/// A local record from before the acknowledgement does not start.
pub(super) fn acknowledged(record: &WorkerRecord) -> Result<(), String> {
    if record.kind == registry::WorkerKind::Local && !record.unconfined_local {
        return Err(format!(
            "Worker {} runs outside the sandbox as the controller user. The Owner must register \
             it again with unconfined_local before it can start.",
            record.id
        ));
    }
    Ok(())
}

/// Spawn a local worker as a child of the controller on a private socket.
fn spawn_local(
    state_dir: &std::path::Path,
    record: &WorkerRecord,
    settings: &registry::Settings,
    job: &Job,
    queue: &str,
) -> Result<Drive, String> {
    let scratch = transport::controller_scratch(state_dir);
    let binary = record
        .binary
        .as_ref()
        .ok_or("A local worker record has no binary.")?;
    if !binary.is_file() {
        return Err(format!("Worker binary {} is missing.", binary.display()));
    }
    let token = record
        .token
        .as_deref()
        .ok_or("A local worker record has no token.")?
        .to_string();
    // The private socket is named by a stable digest of the attempt id.
    private::owned_dir(&scratch)?;
    let short = artifacts::sha256_hex(job.id.as_bytes());
    let sock = scratch.join(format!("local-{}.sock", &short[..16]));
    let _ = std::fs::remove_file(&sock);
    let listener =
        transport::bind_unix(&sock).map_err(|e| format!("cannot bind {}: {e}", sock.display()))?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let mut command = std::process::Command::new(binary);
    command
        .arg("--transport")
        .arg("outbound")
        .arg("--endpoint")
        .arg(format!("unix:{}", sock.display()))
        .arg("--worker-id")
        .arg(&record.id)
        .arg("--root")
        .arg(&scratch);
    // Nothing of the controller's environment reaches the worker. It needs
    // PATH and HOME to find the resource-queue CLI and its store.
    command.env_clear();
    for name in ["PATH", "HOME", "XDG_CONFIG_HOME", "RESOURCE_QUEUE_DIR"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    // The secret goes on a pipe: it is not in argv, which `ps` shows, and not
    // in the environment, which `/proc` shows.
    command
        .args(["--token-from", "stdin"])
        .stdin(std::process::Stdio::piped());
    command.arg("--queue").arg(queue);
    #[cfg(unix)]
    unsafe {
        use std::os::unix::process::CommandExt as _;
        command.pre_exec(|| {
            // Die with the controller, no matter how it dies.
            libc::prctl(
                libc::PR_SET_PDEATHSIG,
                libc::SIGKILL as libc::c_long,
                0,
                0,
                0,
            );
            Ok(())
        });
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("could not spawn the local worker: {e}"))?;
    if let Some(mut pipe) = child.stdin.take() {
        use std::io::Write as _;
        // A worker that exits at once is found by the accept below.
        let _ = writeln!(pipe, "{token}");
    }
    // Accept within the connect window.
    let deadline = Instant::now() + Duration::from_secs(settings.connect_timeout_seconds);
    let stream = loop {
        match listener.accept() {
            Ok((stream, _)) => break InboundStream::Unix(stream),
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = std::fs::remove_file(&sock);
                    return Err(format!(
                        "Local worker {} did not connect within {} seconds; no effect occurred.",
                        record.id, settings.connect_timeout_seconds
                    ));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("inbound accept failed: {err}"));
            }
        }
    };
    let _ = std::fs::remove_file(&sock);
    // The local worker speaks the outbound protocol: it announces itself
    // before the sealed session starts.
    let InboundStream::Unix(unix) = &stream else {
        return Err("A local worker uses a Unix socket.".into());
    };
    unix.set_nonblocking(false)
        .and_then(|()| unix.set_read_timeout(Some(PROOF_WINDOW)))
        .map_err(|e| format!("cannot limit the connection: {e}"))?;
    use std::io::Read as _;
    let mut greeting = Until(stream.dup()?, Instant::now() + PROOF_WINDOW).take(4096);
    let hello_line = transport::read_line(&mut greeting)?
        .ok_or("The local worker closed during the handshake.")?;
    let (session, _read_half, _keys) = handshake(stream, hello_line, record)?;
    // Reap the child in the background: it exits right after its handoff,
    // and a long-lived controller must not accumulate zombies.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(Drive::Local { session })
}

/// Launch one pinned SSH host worker: resolved profile, deployed binary,
/// fixed invocation.
fn spawn_ssh(
    c: &Controller,
    record: &WorkerRecord,
    settings: &registry::Settings,
    job: &Job,
    queue: &str,
) -> Result<Drive, String> {
    let root = fleet_root(c);
    let host_id = record
        .host
        .as_deref()
        .ok_or("An SSH worker record has no host profile.")?;
    let profile = transport::resolve_ssh_profile(&c.dir, host_id)?;
    let known_hosts = root.join("known_hosts");
    transport::write_known_hosts(&known_hosts, &profile)?;
    let binary = settings
        .worker_binary
        .clone()
        .unwrap_or_else(|| root.join("bin").join("entropy-experiment-worker"));
    if !binary.is_file() {
        return Err(format!(
            "The worker binary {} does not exist on the controller.",
            binary.display()
        ));
    }
    let digest = registry::sha256_file(&binary)?;
    // Without a configured directory the path is relative to the remote home.
    let configured = record
        .scratch
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let directory = if configured.is_empty() {
        transport::HOME_SCRATCH
    } else {
        &configured
    };
    let remote_bin = format!("{directory}/workers/{digest}");
    if !transport::remote_has_digest(&profile, settings, &known_hosts, &remote_bin, &digest) {
        transport::deploy_worker(
            &profile,
            settings,
            &known_hosts,
            &binary,
            &digest,
            &remote_bin,
        )?;
    }
    // A path here names a program on the worker host.
    let command = transport::worker_launch_command(
        &remote_bin,
        &job.id,
        &configured,
        Some(std::path::Path::new(queue)),
        &digest,
    );
    let session = transport::SshSession::spawn(&profile, settings, &known_hosts, &command)?;
    Ok(Drive::Ssh(session))
}

// ---------------------------------------------------------------- outbound

fn parked() -> &'static std::sync::Mutex<
    BTreeMap<String, mpsc::Sender<transport::SealedSession<InboundStream>>>,
> {
    static PARKED: std::sync::OnceLock<
        std::sync::Mutex<BTreeMap<String, mpsc::Sender<transport::SealedSession<InboundStream>>>>,
    > = std::sync::OnceLock::new();
    PARKED.get_or_init(Default::default)
}

/// Set once the outbound listener is serving. One shared flag: marking
/// and checking must be the same variable, or dispatch would refuse to
/// park while the listener is already running.
static INBOUND_RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn inbound_running() -> bool {
    INBOUND_RUNNING.load(std::sync::atomic::Ordering::SeqCst)
}

fn mark_inbound_running() {
    INBOUND_RUNNING.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// Wait for an outbound worker to connect and take the handed-over session.
fn await_outbound(record: &WorkerRecord, settings: &registry::Settings) -> Result<Drive, String> {
    if !inbound_running() {
        return Err(
            "The controller has no inbound worker listener. See its notification. No job was sent."
                .into(),
        );
    }
    let (sender, receiver) = mpsc::channel();
    parked()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(record.id.clone(), sender);
    let session = receiver
        .recv_timeout(Duration::from_secs(settings.connect_timeout_seconds))
        .map_err(|_| {
            parked()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&record.id);
            format!(
                "Outbound worker {} did not connect within {} seconds; no effect occurred.",
                record.id, settings.connect_timeout_seconds
            )
        })?;
    parked()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&record.id);
    Ok(Drive::Sealed(session))
}

/// Run the outbound listener: authenticate connecting workers, hand parked
/// dispatches their session, and reconcile restarted workers durably. The
/// parent starts this once at controller boot.
pub fn serve_inbound(c: &Controller) -> Result<std::thread::JoinHandle<()>, String> {
    let root = fleet_root(c);
    let settings = registry::load_settings(&root)?;
    let inbound = transport::Inbound::bind(&root, &settings)?;
    mark_inbound_running();
    let dir = c.dir.clone();
    let effects = c.effects.clone();
    let notifications = c.notifications.clone();
    eprintln!("entropy fleet inbound: listening on {}", inbound.endpoint());
    Ok(std::thread::spawn(move || {
        let store = Store::open(&dir);
        // Each listener has its own slots, so one cannot use up the other's.
        let unix = std::sync::Arc::new(AtomicUsize::new(0));
        let tcp = std::sync::Arc::new(AtomicUsize::new(0));
        serve(
            &notifications,
            || loop {
                match inbound.accept() {
                    Ok((stream, label)) => {
                        let counter = if label.starts_with("tcp:") {
                            &tcp
                        } else {
                            &unix
                        };
                        let slot = Slot::take(counter);
                        // A full listener closes the connection.
                        if let Some(slot) = slot {
                            return Some(Ok((stream, slot)));
                        }
                    }
                    Err(err) => return Some(Err(err)),
                }
            },
            |(stream, slot)| handle_connection(&store, &effects, stream, slot),
        );
    }))
}

/// One place for a connection that has not proved a token yet.
struct Slot(std::sync::Arc<AtomicUsize>);

impl Slot {
    fn take(counter: &std::sync::Arc<AtomicUsize>) -> Option<Self> {
        Self::take_below(counter, UNAUTHENTICATED_MAX)
    }

    fn take_below(counter: &std::sync::Arc<AtomicUsize>, max: usize) -> Option<Self> {
        let slot = Self(counter.clone());
        (counter.fetch_add(1, Ordering::SeqCst) < max).then_some(slot)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Limits the lines that failed connections write.
#[derive(Default)]
struct Limiter {
    last: Option<Instant>,
    skipped: u64,
}

impl Limiter {
    /// `Some(skipped)` when a line may be written now: one in ten seconds.
    fn allow(&mut self, now: Instant) -> Option<u64> {
        if self
            .last
            .is_some_and(|last| now.duration_since(last) < Duration::from_secs(10))
        {
            self.skipped += 1;
            return None;
        }
        self.last = Some(now);
        Some(std::mem::take(&mut self.skipped))
    }
}

/// The accept loop of the listener, one thread for each connection. A
/// connection that fails or panics is reported and the loop goes on. The
/// operator gets one notification for this controller run.
fn serve<T: Send>(
    notifications: &crate::notifications::NotificationStore,
    mut accept: impl FnMut() -> Option<Result<T, String>>,
    handle: impl Fn(T) -> Result<(), String> + Sync,
) {
    let notified = AtomicBool::new(false);
    let lines = std::sync::Mutex::new(Limiter::default());
    let report = |failure: String| {
        let text = crate::traces::TraceStore::redact(&format!(
            "An experiment worker connection failed: {}",
            clean(&failure, LOG_LINE_MAX)
        ));
        let allowed = lines
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .allow(Instant::now());
        if let Some(skipped) = allowed {
            eprintln!("entropy fleet inbound: {text} ({skipped} earlier lines left out)");
        }
        if !notified.swap(true, Ordering::SeqCst)
            && notifications
                .append(
                    crate::notifications::NotificationKind::Warning,
                    "Experiment worker connection failed",
                    &text,
                    None,
                    None,
                )
                .is_err()
        {
            notified.store(false, Ordering::SeqCst);
        }
    };
    let panicked = |panic: Box<dyn std::any::Any + Send>| {
        format!(
            "panic: {}",
            panic
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("no message")
        )
    };
    let (report, panicked, handle) = (&report, &panicked, &handle);
    std::thread::scope(|scope| loop {
        match catch_unwind(AssertUnwindSafe(&mut accept)) {
            Ok(None) => break,
            Ok(Some(Ok(connection))) => {
                let spawned = std::thread::Builder::new().spawn_scoped(scope, move || {
                    match catch_unwind(AssertUnwindSafe(|| handle(connection))) {
                        Ok(Ok(())) => {}
                        Ok(Err(err)) => report(err),
                        Err(panic) => report(panicked(panic)),
                    }
                });
                // The connection closes with the closure that did not start.
                if let Err(err) = spawned {
                    report(format!("cannot start a connection thread: {err}"));
                }
            }
            Ok(Some(Err(err))) => {
                report(err);
                // Do not spin on a listener that keeps failing.
                std::thread::sleep(Duration::from_secs(1));
            }
            Err(panic) => report(panicked(panic)),
        }
    });
}

/// Reads until a fixed time, so that a slow peer cannot hold a connection.
struct Until<R>(R, Instant);

impl<R: std::io::Read> std::io::Read for Until<R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if Instant::now() >= self.1 {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        self.0.read(buffer)
    }
}

fn handle_connection(
    store: &Store,
    effects: &std::sync::Arc<crate::effect::EffectLedger>,
    mut stream: InboundStream,
    slot: Slot,
) -> Result<(), String> {
    use std::io::Read as _;
    stream
        .set_read_timeout(PROOF_WINDOW)
        .and_then(|()| stream.set_write_timeout(PROOF_WINDOW))
        .map_err(|e| format!("cannot limit the connection: {e}"))?;
    // Find out who is calling before authenticating.
    let mut greeting = Until(stream.dup()?, Instant::now() + PROOF_WINDOW).take(4096);
    let hello_line =
        transport::read_line(&mut greeting)?.ok_or("The worker closed during the handshake.")?;
    let hello: Msg = protocol::decode(&hello_line)?;
    let worker = match &hello {
        Msg::Hello { worker, .. } => worker.clone(),
        _ => return Err("The handshake did not begin with a greeting.".into()),
    };
    let root = store.root().to_path_buf();
    let workers = registry::load(&root)?;
    let Some(record) = workers.get(&worker) else {
        return Err(format!("Unregistered worker {worker}."));
    };
    let (mut session, read_half, _keys) = handshake(stream, hello_line, record)?;
    // A greeting can be a replay. Only the first sealed frame proves that the
    // peer holds the token for this connection.
    let _ = session.set_read_timeout(PROOF_WINDOW);
    let closer = read_half.dup()?;
    session.prove(&mut Until(read_half, Instant::now() + PROOF_WINDOW).take(FIRST_FRAME_MAX))?;
    let _ = session.set_read_timeout(RECV_POLL);
    drop(slot);
    let turn = worker_turn(&root, &worker);
    let _held = Slot::take_below(&turn.connections, WORKER_CONNECTIONS_MAX)
        .ok_or_else(|| format!("Worker {worker} holds too many connections."))?;
    // A parked dispatch gets its session; everyone else reconciles. A
    // dispatch may still be parking when an eager worker connects, so
    // give the parked registry a fair window before the worker is
    // misread as a reconciling one: an early connection is never consumed
    // by the reconcile path while its dispatch is about to park.
    let wait_deadline = Instant::now() + Duration::from_secs(10);
    let maybe_parked = loop {
        let found = parked()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&worker);
        if found.is_some() {
            break found;
        }
        if Instant::now() >= wait_deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    if let Some(sender) = maybe_parked {
        let _ = sender.send(session);
        return Ok(());
    }
    // A reconciling worker can be slow; bound the wait. One reconciliation at
    // a time writes the records of one worker's attempts, and the socket
    // closes when the window ends.
    let _one = turn
        .reconciling
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _ = session.set_read_timeout(Duration::from_secs(30));
    let (finished, wait) = mpsc::channel::<()>();
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .spawn_scoped(scope, move || {
                if wait.recv_timeout(RECONCILE_WINDOW) == Err(mpsc::RecvTimeoutError::Timeout) {
                    closer.shutdown();
                }
            })
            .map_err(|e| format!("cannot limit the reconciliation: {e}"))?;
        let result = reconcile_connection(store, effects, &worker, &mut session);
        drop(finished);
        result
    })
}

/// What one worker's authenticated connections share.
#[derive(Default)]
struct WorkerTurn {
    connections: std::sync::Arc<AtomicUsize>,
    reconciling: std::sync::Mutex<()>,
}

fn worker_turn(root: &std::path::Path, worker: &str) -> std::sync::Arc<WorkerTurn> {
    type Turns = BTreeMap<(PathBuf, String), std::sync::Arc<WorkerTurn>>;
    static TURNS: std::sync::Mutex<Turns> = std::sync::Mutex::new(BTreeMap::new());
    TURNS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entry((root.to_path_buf(), worker.to_string()))
        .or_default()
        .clone()
}

/// Record a restarted worker's reconciliation: re-transfer its durable
/// artifacts and finalize the attempt it remembers.
fn reconcile_connection(
    store: &Store,
    effects: &std::sync::Arc<crate::effect::EffectLedger>,
    worker: &str,
    session: &mut transport::SealedSession<InboundStream>,
) -> Result<(), String> {
    let remembered = loop {
        match session.recv()? {
            Some(Msg::Reconcile { state }) => break state,
            Some(_) => {
                session.send(&Msg::Ack {
                    note: "escalate".into(),
                })?;
                return Ok(());
            }
            None => return Ok(()),
        }
    };
    // An unsafe id ("." or ".." among them) must never reach a path join:
    // refuse it before the store touches the filesystem. No event can be
    // keyed by the untrusted id itself, so the refusal is the response.
    if !safe_id(&remembered.attempt) {
        session.send(&Msg::Ack {
            note: "reject".into(),
        })?;
        return Ok(());
    }
    let attempt = remembered.attempt.clone();
    let Some(mut state) = store.load_attempt(&attempt)? else {
        // Nothing of this attempt is recorded; say so and keep the listener
        // alive for whatever the worker sends next.
        session.send(&Msg::Ack {
            note: "done".into(),
        })?;
        return Ok(());
    };
    // Reconciliation only acts on attempts the reporting worker owns: the
    // authenticated worker id must match the recorded owner.
    if state.worker != worker {
        session.send(&Msg::Ack {
            note: "reject".into(),
        })?;
        store.event(
            &attempt,
            "reconcile-unowned",
            json!({"reported": worker, "owner": state.worker}),
        )?;
        return Ok(());
    }
    if state.is_terminal() {
        // Already recorded and complete; nothing to refetch.
        session.send(&Msg::Ack {
            note: "done".into(),
        })?;
        return Ok(());
    }
    if !remembered.is_terminal() {
        let pre_run = matches!(remembered.phase.as_str(), "connected" | "bundle");
        // A greeting never resets a started or uncertain effect: only a
        // record that never sent the run may fall back to a safe
        // redispatch, and only on a pre-run report.
        if pre_run && !state.started && state.phase != "unknown" {
            // Pre-run: the effect never touched the GPU, so the attempt is
            // safe to dispatch again. Mark it redispatchable; the owner's
            // next recover call may restart it.
            state.phase = "dispatched".into();
            state.reconciled = true;
            state.updated_at = now_epoch();
            store.save_attempt(&state)?;
            store.event(
                &attempt,
                "reconcile-presafe",
                json!({"worker": worker, "phase": remembered.phase}),
            )?;
            session.send(&Msg::Ack {
                note: "fresh".into(),
            })?;
            return Ok(());
        }
        // Mid-run, or a record that already owns a started or uncertain
        // effect: the outcome is unknown and must never be replayed.
        state.phase = "unknown".into();
        state.reconciled = true;
        state.updated_at = now_epoch();
        store.save_attempt(&state)?;
        store.event(
            &attempt,
            "reconcile-nonterminal",
            json!({"worker": worker, "phase": remembered.phase}),
        )?;
        session.send(&Msg::Ack {
            note: "escalate".into(),
        })?;
        return Ok(());
    }
    // No run was sent for this attempt, so no result of it can exist.
    if !state.started {
        session.send(&Msg::Ack {
            note: "reject".into(),
        })?;
        store.event(
            &attempt,
            "reconcile-never-started",
            json!({"worker": worker}),
        )?;
        return Ok(());
    }
    // Terminal: refetch the durable artifacts so evidence is complete.
    session.send(&Msg::Ack {
        note: "refetch".into(),
    })?;
    let mut chan = InboundChannel { session };
    let until = Instant::now() + RECONCILE_WINDOW;
    refetch_and_finalize(
        store, effects, worker, &attempt, &mut state, &mut chan, until,
    )
}

// ---------------------------------------------------------------- reconciliation

/// One end of a fleet connection. The controller speaks this protocol over
/// two transports — a driven session and an inbound listener connection —
/// and the reconciliation handoff is shared by both.
trait Channel {
    /// One logical read: `Ok(Some(msg))` is a frame, `Ok(None)` is end of
    /// stream, `Err` is fatal.
    fn recv(&mut self) -> Result<Option<Msg>, String>;
}

/// A driven session as a channel. Poll timeouts are absorbed here so the
/// shared code sees a stream, not a tick; a worker that stays silent for
/// the whole window is treated as gone.
struct DriveChannel<'a> {
    drive: &'a mut Drive,
}

impl Channel for DriveChannel<'_> {
    fn recv(&mut self) -> Result<Option<Msg>, String> {
        let quiet = Instant::now();
        loop {
            match self.drive.recv_event()? {
                DriveEvent::Frame(msg) => return Ok(Some(msg)),
                DriveEvent::Eof => return Ok(None),
                DriveEvent::Tick => {
                    if quiet.elapsed() > REFETCH_WINDOW {
                        return Ok(None);
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        }
    }
}

/// An inbound listener connection as a channel. The session speaks the
/// controller's framing: worker frames open under the worker direction.
struct InboundChannel<'a> {
    session: &'a mut transport::SealedSession<InboundStream>,
}

impl Channel for InboundChannel<'_> {
    fn recv(&mut self) -> Result<Option<Msg>, String> {
        self.session.recv()
    }
}

/// Accept a terminal attempt's durable handoff and finalize the stored
/// reservation from it. The worker re-transfers every artifact; the
/// controller verifies the list and the digests, records the evidence and
/// never executes anything.
fn refetch_and_finalize(
    store: &Store,
    effects: &std::sync::Arc<crate::effect::EffectLedger>,
    worker: &str,
    attempt: &str,
    state: &mut AttemptState,
    chan: &mut dyn Channel,
    until: Instant,
) -> Result<(), String> {
    // A refetch sends every file again. Entries come from the directory
    // listing: no worker text is in a path.
    match std::fs::read_dir(store.blobs_dir(attempt)) {
        Ok(entries) => {
            for entry in entries {
                let path = entry.map_err(|e| e.to_string())?.path();
                std::fs::remove_file(path).map_err(|e| format!("cannot clear the blobs: {e}"))?;
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(format!("cannot read the blobs: {err}")),
    }
    let mut receiver = Receiver::new(store, attempt)?;
    let mut other = 0u32;
    let done = loop {
        let frame = chan.recv()?;
        if Instant::now() >= until {
            return Err("The reconciliation took too long.".into());
        }
        match frame {
            Some(Msg::Artifact {
                name,
                sha256,
                bytes,
                chunk,
                chunks,
                data,
                ..
            }) => {
                let file = ArtifactRef {
                    name,
                    sha256,
                    bytes,
                };
                receiver.push(file, chunk, chunks, &data)?;
            }
            Some(Msg::Done {
                attempt: done_attempt,
                outcome,
                exit_code,
                gpu_seconds,
                start_epoch,
                end_epoch,
                error,
                artifacts,
                ..
            }) => {
                if done_attempt != attempt {
                    return Err("The reconciliation handoff names another attempt.".into());
                }
                break Some((
                    outcome,
                    exit_code,
                    gpu_seconds,
                    start_epoch,
                    end_epoch,
                    error,
                    artifacts,
                ));
            }
            Some(_) => {
                other += 1;
                if other > RECONCILE_OTHER_MAX {
                    return Err("The reconciliation sent too many other frames.".into());
                }
            }
            None => return Ok(()),
        }
    };
    let Some((outcome, exit_code, gpu_seconds, start_epoch, end_epoch, error, artifacts)) = done
    else {
        return Ok(());
    };
    let received = receiver.received;
    let error = error.map(|e| clean(&e, 4096));
    if gpu_seconds > state.gpu_seconds_budget {
        return Err("The reconciled runtime exceeds the reservation.".into());
    }
    if artifacts.len() != received.len() {
        return Err("The reconciled handoff does not match the transferred artifacts.".into());
    }
    for (expected, actual) in artifacts.iter().zip(&received) {
        if expected != actual {
            return Err("The reconciled handoff does not match the transferred artifacts.".into());
        }
    }
    store.event(
        attempt,
        "reconcile-terminal",
        json!({"worker": worker, "artifacts": received.len()}),
    )?;
    log_lines(
        store,
        attempt,
        vec![format!("JOB-EXIT {}", exit_code.unwrap_or(-1))],
    )?;
    state.phase = "terminal".into();
    state.outcome = Some(outcome.as_str().into());
    state.exit_code = exit_code;
    state.gpu_seconds_used = Some(gpu_seconds);
    if start_epoch.is_some() {
        state.start_epoch = start_epoch;
    }
    if end_epoch.is_some() {
        state.end_epoch = end_epoch;
    }
    state.error = error;
    state.artifacts = received.clone();
    state.reconciled = true;
    state.updated_at = now_epoch();
    // The job binding comes from the stored reservation.
    let job = store
        .load_job(attempt)?
        .map(|(job, _)| job)
        .ok_or("The reconciled attempt has no stored job.")?;
    let job = Job::parse(&job)?;
    // The report is evidence for every outcome, exactly as finalize does.
    let mut report = None;
    if let Some(sha256) = received
        .iter()
        .find(|r| r.name == "report.json")
        .map(|r| &r.sha256)
    {
        let bytes = store.load_blob(attempt, sha256)?;
        match serde_json::from_slice::<Value>(&bytes) {
            Ok(value) => report = Some(value),
            Err(err) => {
                if outcome == Outcome::Completed {
                    return Err(format!("report.json is not valid JSON: {err}"));
                }
                store.event(
                    attempt,
                    "report-unreadable",
                    json!({"error": err.to_string()}),
                )?;
            }
        }
    }
    if outcome == Outcome::Completed && report.is_none() {
        return Err("A completed measurement has no report.json.".into());
    }
    let evidence = build_evidence(&job, state, &received, report, false, true);
    store.save_manifest(attempt, &evidence)?;
    state.manifest_ref = Some(store.manifest_path(attempt).display().to_string());
    store.save_attempt(state)?;
    // Record the downstream outcome without executing anything: the effect
    // was observed on the worker, never replayed by the controller.
    let _ = effects.reconcile(
        &key_of(attempt),
        &state.manifest_ref.clone().unwrap_or_default(),
    );
    Ok(())
}

/// What reading the worker's greeting decided.
enum Greeting {
    /// No reconciliation applies: carry on with the bundle.
    Proceed,
    /// The worker already owned this attempt's evidence and it was
    /// refetched and finalized; dispatch returns that evidence.
    Replayed(Value),
}

/// Read the worker's greeting before any bundle traffic. A restarted
/// worker reports what it durably remembers; a worker with nothing to
/// remember reports an empty state. The acknowledgement decides what
/// happens next, so a bundle can never cross a reconciliation and a
/// finished attempt is never run twice.
fn probe_greeting(
    store: &Store,
    effects: &std::sync::Arc<crate::effect::EffectLedger>,
    job: &Job,
    drive: &mut Drive,
    state: &mut AttemptState,
) -> Result<Greeting, String> {
    let deadline = Instant::now() + GREETING_WINDOW;
    let frame = loop {
        match drive.recv_event()? {
            DriveEvent::Frame(msg) => break Some(msg),
            DriveEvent::Eof => break None,
            DriveEvent::Tick => {
                if Instant::now() >= deadline {
                    break None;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    };
    let Some(msg) = frame else {
        // EOF or a silent peer: carry on with the bundle; the driver loop
        // surfaces any real transport problem.
        return Ok(Greeting::Proceed);
    };
    let Msg::Reconcile { state: remembered } = msg else {
        // An unexpected first frame: record it and carry on.
        store.event(
            &job.id,
            "unexpected-greeting-frame",
            json!({"frame": format!("{msg:?}")}),
        )?;
        return Ok(Greeting::Proceed);
    };
    if remembered.is_terminal() && remembered.attempt != job.id {
        fetch_older_result(store, effects, job, drive, &remembered.attempt)?;
    }
    if remembered.attempt.is_empty() || remembered.attempt != job.id {
        // Nothing to reconcile for this attempt: an empty report, or
        // another attempt's report. Acknowledge and carry on.
        drive.send(&Msg::Ack {
            note: "done".into(),
        })?;
        store.event(
            &job.id,
            "greet-nothing-to-reconcile",
            json!({"attempt": remembered.attempt}),
        )?;
        return Ok(Greeting::Proceed);
    }
    if remembered.is_terminal() {
        // A terminal claim is only honoured when the attempt belongs to
        // the worker being driven: evidence is never reconciled across
        // workers.
        let owned = store
            .load_attempt(&job.id)?
            .map(|s| s.worker == job.worker)
            .unwrap_or(false);
        if !owned {
            drive.send(&Msg::Ack {
                note: "reject".into(),
            })?;
            state.phase = "unknown".into();
            state.reconciled = true;
            state.error = Some("a worker claimed a terminal attempt it does not own".into());
            state.updated_at = now_epoch();
            store.save_attempt(state)?;
            store.event(
                &job.id,
                "reconcile-unowned",
                json!({"worker": job.worker, "claim": remembered.attempt}),
            )?;
            return Err(format!(
                "Worker {} claimed terminal attempt {} that it does not own; escalate. The reservation is retained and it is never replayed.",
                job.worker, job.id
            ));
        }
        if !state.started {
            drive.send(&Msg::Ack {
                note: "reject".into(),
            })?;
            store.event(
                &job.id,
                "reconcile-never-started",
                json!({"worker": job.worker}),
            )?;
            return Err(format!(
                "Worker {} claims a result for attempt {}, which was never run.",
                job.worker, job.id
            ));
        }
        // The worker already finished this attempt and the controller
        // never recorded the handoff: refetch the durable evidence instead
        // of running it a second time.
        drive.send(&Msg::Ack {
            note: "refetch".into(),
        })?;
        let mut chan = DriveChannel { drive };
        let until = Instant::now() + RECONCILE_WINDOW;
        refetch_and_finalize(
            store,
            effects,
            &job.worker,
            &job.id,
            state,
            &mut chan,
            until,
        )?;
        let finalized = store
            .load_attempt(&job.id)?
            .ok_or("The refetched attempt vanished from the store.")?;
        return Ok(Greeting::Replayed(evidence_from_record(store, &finalized)?));
    }
    let pre_run = matches!(remembered.phase.as_str(), "connected" | "bundle");
    // A greeting never resets a started or uncertain effect: only a record
    // that never sent the run may fall back to a safe fresh dispatch.
    if pre_run && !state.started && state.phase != "unknown" {
        // The worker's memory is pre-run and no effect was sent: nothing
        // touched the GPU, so a fresh dispatch over a new bundle is safe.
        drive.send(&Msg::Ack {
            note: "fresh".into(),
        })?;
        store.event(
            &job.id,
            "reconcile-fresh",
            json!({"phase": remembered.phase}),
        )?;
        return Ok(Greeting::Proceed);
    }
    // The worker remembers more than the controller does: it is mid-run,
    // or its memory contradicts the reservation. Never relaunch it.
    drive.send(&Msg::Ack {
        note: "escalate".into(),
    })?;
    state.phase = "unknown".into();
    state.reconciled = true;
    state.error = Some("the worker remembers an attempt the controller cannot confirm".into());
    state.updated_at = now_epoch();
    store.save_attempt(state)?;
    store.event(
        &job.id,
        "reconcile-midrun",
        json!({"phase": remembered.phase}),
    )?;
    Err(format!(
        "Attempt {} already exists on worker {} with an unknown outcome; escalate to a person. The reservation is retained and it is never replayed.",
        job.id, job.worker
    ))
}

/// The worker reports only its newest attempt, so a new bundle would hide the
/// result of an older one for good. If the older attempt was sent to this
/// worker and has no result, fetch it now. This dispatch then ends before any
/// bundle or run is sent, so the same job can be sent again.
fn fetch_older_result(
    store: &Store,
    effects: &std::sync::Arc<crate::effect::EffectLedger>,
    job: &Job,
    drive: &mut Drive,
    older: &str,
) -> Result<(), String> {
    if !safe_id(older) {
        return Ok(());
    }
    let Some(mut state) = store.load_attempt(older)? else {
        return Ok(());
    };
    if state.worker != job.worker || !state.started || state.is_terminal() {
        return Ok(());
    }
    drive.send(&Msg::Ack {
        note: "refetch".into(),
    })?;
    let until = Instant::now() + RECONCILE_WINDOW;
    let mut chan = DriveChannel { drive };
    let fetched = refetch_and_finalize(
        store,
        effects,
        &job.worker,
        older,
        &mut state,
        &mut chan,
        until,
    );
    let outcome = match fetched {
        Ok(()) if state.is_terminal() => "The controller recorded it".to_string(),
        Ok(()) => "The worker did not send all of it".to_string(),
        Err(err) => format!("The controller could not record it ({err})"),
    };
    Err(format!(
        "Worker {} held the result of attempt {older}. {outcome}. Attempt {} did not start; send it again. If this repeats, close attempt {older}.",
        job.worker, job.id
    ))
}

// ---------------------------------------------------------------- registration

/// Register or replace one fleet worker (the owner interface for plan 4.3).
pub fn register_worker(c: &Controller, spec: &Value) -> Result<Value, String> {
    let root = fleet_root(c);
    let mut workers = registry::load(&root)?;
    let record = registry::parse_record(spec)?;
    let queue = registry::queue_choice(&record, &registry::load_settings(&root)?)?;
    if record.kind == registry::WorkerKind::Local
        && queue.starts_with('/')
        && !std::path::Path::new(&queue).is_file()
    {
        return Err(format!("The queue program {queue} is not a file."));
    }
    if record.kind == registry::WorkerKind::Ssh {
        // The profile must exist and be confirmed before registration.
        let host = record.host.as_deref().expect("An SSH record has a host.");
        transport::resolve_ssh_profile(&c.dir, host)?;
    }
    workers.insert(record.id.clone(), record.clone());
    registry::save(&root, &workers)?;
    Ok(registry::registration_view(&root, &record))
}

/// List registered workers without secrets.
pub fn list_workers(c: &Controller) -> Result<Value, String> {
    let root = fleet_root(c);
    let workers = registry::load(&root)?;
    let views: Vec<Value> = workers
        .values()
        .map(|record| registry::registration_view(&root, record))
        .collect();
    Ok(json!(views))
}

/// Remove one registered worker. Live dispatches are unaffected.
pub fn remove_worker(c: &Controller, id: &str) -> Result<Value, String> {
    let root = fleet_root(c);
    let mut workers = registry::load(&root)?;
    let removed = workers.remove(id).is_some();
    if removed {
        registry::save(&root, &workers)?;
    }
    Ok(json!({"id": id, "removed": removed}))
}

/// Update fleet settings; omitted fields keep their current value.
pub fn configure(c: &Controller, spec: &Value) -> Result<Value, String> {
    let root = fleet_root(c);
    let settings = registry::load_settings(&root)?;
    let merged = merge_settings(settings, spec)?;
    merged.validate()?;
    registry::save_settings(&root, &merged)?;
    serde_json::to_value(&merged).map_err(|e| e.to_string())
}

fn merge_settings(current: registry::Settings, spec: &Value) -> Result<registry::Settings, String> {
    let partial: registry::Settings =
        serde_json::from_value(spec.clone()).map_err(|e| format!("invalid settings: {e}"))?;
    let object = spec.as_object().ok_or("Settings must be an object.")?;
    let mut merged = current;
    macro_rules! take {
        ($name:ident) => {
            if object.contains_key(stringify!($name)) {
                merged.$name = partial.$name;
            }
        };
    }
    take!(queue_bin);
    take!(ssh_bin);
    take!(worker_binary);
    take!(inbound_unix);
    take!(inbound_tcp);
    take!(heartbeat_seconds);
    take!(connect_timeout_seconds);
    take!(reconcile_probe_seconds);
    take!(chunk_bytes);
    take!(artifact_max_bytes);
    take!(file_max_bytes);
    take!(log_tail_bytes);
    take!(gpu_wait_seconds);
    take!(quiet_wait_seconds);
    take!(hold_margin_seconds);
    Ok(merged)
}

/// What an owner needs to wire workers up: the inbound endpoint and the
/// worker launch shape. Never contains tokens or key material.
pub fn fleet_info(c: &Controller) -> Result<Value, String> {
    let root = fleet_root(c);
    let settings = registry::load_settings(&root)?;
    Ok(json!({
        "fleet_root": root.display().to_string(),
        "inbound_unix": if settings.inbound_unix {
            json!(transport::inbound_endpoint(&root))
        } else {
            Value::Null
        },
        "inbound_tcp": settings.inbound_tcp,
        "worker_launch": "entropy-experiment-worker --transport outbound --endpoint <endpoint> --worker-id <id>",
        "worker_token": "Set ENTROPY_FLEET_TOKEN to the registered token in the worker's environment.",
    }))
}

#[cfg(test)]
mod listener_tests {
    use super::*;

    #[test]
    fn the_listener_survives_a_failing_connection_and_tells_the_operator_once() {
        let c = Controller::open_fixture(&Controller::scratch("fleet-serve"), 1).unwrap();
        let mut queue = vec![
            Err("accept token=sk-test-abcdefghijklmnop1234567890".to_string()),
            Ok(1),
            Ok(2),
            Ok(3),
        ]
        .into_iter();
        let handled = std::sync::Mutex::new(vec![]);
        serve(
            &c.notifications,
            || queue.next(),
            |connection| {
                handled.lock().unwrap().push(connection);
                match connection {
                    1 => panic!("bad frame"),
                    2 => Err("refused".into()),
                    _ => Ok(()),
                }
            },
        );
        let mut handled = handled.into_inner().unwrap();
        handled.sort();
        assert_eq!(handled, [1, 2, 3]);
        let notes = c.notifications.list(false).unwrap();
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(!notes[0].body.contains("sk-test-"), "{}", notes[0].body);
    }

    #[test]
    fn a_listener_that_cannot_bind_does_not_stop_the_controller() {
        let c = Controller::open_fixture(&Controller::scratch("fleet-unbound"), 1).unwrap();
        // A directory in the way of the socket: it cannot be removed or bound.
        std::fs::create_dir_all(c.dir.join("experiments/fleet/inbound.sock/x")).unwrap();
        let project = c.board.create_project("GPU").unwrap();
        let owner = c
            .auth
            .setup_owner("owner", "fixture-pass")
            .unwrap()
            .unwrap();
        c.experiment_fleet(
            &owner.token,
            json!({"op":"register","project":project.id,"worker":{"id":"w1","kind":"outbound","queue":"none",
                "token":"fixture-credential-private","verifiers":{"loom":"a".repeat(64)}}}),
        )
        .unwrap();
        c.start_experiment_listener().unwrap();
        let notes = c.notifications.list(false).unwrap();
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].body.contains("outbound"), "{}", notes[0].body);
    }
}

#[cfg(test)]
mod security_tests {
    use super::*;
    use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine};
    use std::io::{BufRead, Read, Write};
    use std::os::unix::net::UnixStream;

    struct Frames(std::vec::IntoIter<Msg>);
    impl Channel for Frames {
        fn recv(&mut self) -> Result<Option<Msg>, String> {
            Ok(self.0.next())
        }
    }

    fn state(attempt: &str) -> AttemptState {
        serde_json::from_value(json!({
            "attempt":attempt,"job_digest":"d","worker":"w1","kind":"outbound","effect_key":"k",
            "phase":"unknown","started":true,"created_at":1,"updated_at":1,"last_beat":null,
            "last_beat_seq":null,"bundle_digest":null,"verifier":null,"verifier_digest":null,
            "gpu_seconds_budget":10,"gpu_seconds_used":null,"start_epoch":null,"end_epoch":null,
            "outcome":null,"exit_code":null,"error":null,"cancel_requested":null,"leases":[],
            "artifacts":[],"manifest_ref":null,"reconciled":false
        }))
        .unwrap()
    }

    fn artifact(name: &str, sha256: &str, data: &[u8]) -> Msg {
        Msg::Artifact {
            attempt: "a1".into(),
            name: name.into(),
            sha256: sha256.into(),
            bytes: data.len() as u64,
            chunk: 0,
            chunks: 1,
            data: STANDARD_NO_PAD.encode(data),
        }
    }

    fn refetch(c: &Controller, frames: Vec<Msg>) -> Result<(), String> {
        let store = Store::open(&c.dir);
        std::fs::create_dir_all(store.attempt_dir("a1")).unwrap();
        refetch_and_finalize(
            &store,
            &c.effects,
            "w1",
            "a1",
            &mut state("a1"),
            &mut Frames(frames.into_iter()),
            Instant::now() + Duration::from_secs(60),
        )
    }

    #[test]
    fn a_worker_digest_cannot_reach_a_file_outside_the_blobs() {
        let c = Controller::open_fixture(&Controller::scratch("fleet-digest"), 1).unwrap();
        let victim = c.dir.join("victim");
        std::fs::write(&victim, "keep").unwrap();
        // blobs is <dir>/experiments/fleet/attempts/a1/blobs.
        for digest in [
            "../../../../../victim".to_string(),
            victim.display().to_string(),
        ] {
            let error = refetch(&c, vec![artifact("x", &digest, b"z")]).unwrap_err();
            assert!(error.contains("digest"), "{error}");
            assert_eq!(
                std::fs::read_to_string(&victim).unwrap(),
                "keep",
                "{digest}"
            );
        }
    }

    #[test]
    fn artifact_limits_are_enforced() {
        let c = Controller::open_fixture(&Controller::scratch("fleet-limits"), 1).unwrap();
        let root = c.dir.join("experiments/fleet");
        let settings = registry::Settings {
            file_max_bytes: 2 * 1024 * 1024,
            artifact_max_bytes: 3 * 1024 * 1024,
            ..Default::default()
        };
        registry::save_settings(&root, &settings).unwrap();
        let one = |name: &str, size: usize| {
            let data = vec![7u8; size];
            artifact(name, &artifacts::sha256_hex(&data), &data)
        };
        let refused = |frames: Vec<Msg>, why: &str| {
            let error = refetch(&c, frames).unwrap_err();
            assert!(error.contains(why), "{why}: {error}");
        };
        refused(vec![one("big", 2 * 1024 * 1024 + 1)], "file limit");
        refused(
            vec![one("a", 2 * 1024 * 1024), one("b", 1024 * 1024 + 1)],
            "attempt limit",
        );
        refused(vec![one("report.json", 1024 * 1024 + 1)], "report.json");
        refused(
            (0..257).map(|n| one(&format!("f{n}"), 1)).collect(),
            "too many",
        );
        let mut chunked = one("c", 1);
        if let Msg::Artifact { chunks, .. } = &mut chunked {
            *chunks = 1000;
        }
        refused(vec![chunked], "chunks");
    }

    #[test]
    fn worker_text_in_the_log_is_clean_and_bounded() {
        let c = Controller::open_fixture(&Controller::scratch("fleet-log"), 1).unwrap();
        let store = Store::open(&c.dir);
        std::fs::create_dir_all(store.attempt_dir("a1")).unwrap();
        for _ in 0..3000 {
            log_lines(
                &store,
                "a1",
                vec![format!("CAP x=a\nSTART 1\u{1b}{}", "y".repeat(5000))],
            )
            .unwrap();
        }
        let log = std::fs::read_to_string(store.attempt_dir("a1").join("worker.log")).unwrap();
        assert!(log.len() <= 1024 * 1024, "{}", log.len());
        assert!(log
            .lines()
            .all(|l| l.starts_with("CAP ") && l.len() <= 1024));
        assert!(!log.contains('\u{1b}'));
    }

    #[test]
    fn fleet_files_and_directories_are_private_from_the_start() {
        use std::os::unix::fs::PermissionsExt;
        let c = Controller::open_fixture(&Controller::scratch("fleet-modes"), 1).unwrap();
        let store = Store::open(&c.dir);
        let blob = store.blobs_dir("a1").join(artifacts::sha256_hex(b"z"));
        let mut re =
            Reassembly::create(blob.clone(), "x", &artifacts::sha256_hex(b"z"), 1, 1).unwrap();
        re.push(0, b"z").unwrap();
        re.finish().unwrap();
        log_lines(&store, "a1", vec!["START 1".into()]).unwrap();
        store.event("a1", "start", json!({})).unwrap();
        store.append_log_tail("a1", "tail", 1024).unwrap();
        let mode =
            |path: &std::path::Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        for file in [
            blob.clone(),
            store.attempt_dir("a1").join("worker.log"),
            store.events_path("a1"),
            store.log_tail_path("a1"),
        ] {
            assert_eq!(mode(&file), 0o600, "{}", file.display());
        }
        assert_eq!(mode(&store.blobs_dir("a1")), 0o700);
        assert_eq!(mode(&store.attempt_dir("a1")), 0o700);
    }

    #[test]
    fn the_owner_help_names_no_fixed_directory_and_no_token_flag() {
        let c = Controller::open_fixture(&Controller::scratch("fleet-help"), 1).unwrap();
        let info = fleet_info(&c).unwrap().to_string();
        assert!(!info.contains("--token"), "{info}");
        assert!(!info.contains("/arboretum/entropy-fleet"), "{info}");
        assert!(!transport::scratch_root().unwrap().starts_with("/arboretum"));
    }

    fn listener(name: &str, id: &str, tcp: Option<u16>) -> Controller {
        let c = Controller::open_fixture(&Controller::scratch(name), 1).unwrap();
        let settings = registry::Settings {
            inbound_tcp: tcp.map(|port| format!("127.0.0.1:{port}")),
            ..Default::default()
        };
        registry::save_settings(&fleet_root(&c), &settings).unwrap();
        let record = registry::parse_record(&json!({"id":id,"kind":"outbound",
            "token":"fixture-credential-private"}))
        .unwrap();
        let workers = BTreeMap::from([(id.to_string(), record)]);
        registry::save(&fleet_root(&c), &workers).unwrap();
        serve_inbound(&c).unwrap();
        c
    }

    fn hello(stream: &mut UnixStream, id: &str) -> Option<String> {
        let nonce = protocol::session_nonce();
        transport::write_line(
            stream,
            &Msg::Hello {
                protocol: protocol::PROTOCOL,
                worker: id.into(),
                proof: protocol::auth_proof("fixture-credential-private", id, &nonce),
                nonce,
            },
        )
        .unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut line = String::new();
        std::io::BufReader::new(stream).read_line(&mut line).ok()?;
        (!line.is_empty()).then_some(line)
    }

    #[test]
    fn a_silent_connection_blocks_nobody_and_is_closed() {
        use std::os::unix::fs::PermissionsExt;
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let c = listener("sil", "silent-w", Some(port));
        let path = fleet_root(&c).join("inbound.sock");
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(fleet_root(&c))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        let mut silent = transport::connect_unix(&path).unwrap();
        let start = Instant::now();
        let mut worker = transport::connect_unix(&path).unwrap();
        assert!(
            hello(&mut worker, "silent-w").is_some(),
            "the listener is blocked"
        );
        assert!(start.elapsed() < Duration::from_secs(5));
        silent
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        assert_eq!(silent.read(&mut [0u8; 1]).unwrap(), 0, "not closed");
        assert!(start.elapsed() < Duration::from_secs(25));
        silent.write_all(b"x").ok();
    }

    #[test]
    fn a_hello_alone_does_not_take_a_parked_dispatch() {
        let c = listener("rep", "replay-w", None);
        let (sender, receiver) = mpsc::channel();
        parked().lock().unwrap().insert("replay-w".into(), sender);
        let mut replayed = transport::connect_unix(&fleet_root(&c).join("inbound.sock")).unwrap();
        assert!(hello(&mut replayed, "replay-w").is_some());
        assert!(
            receiver.recv_timeout(Duration::from_secs(2)).is_err(),
            "a replayed greeting took the dispatch"
        );
        parked().lock().unwrap().remove("replay-w");
    }

    #[test]
    fn a_refetch_starts_from_an_empty_blob_directory() {
        let c = Controller::open_fixture(&Controller::scratch("fleet-refill"), 1).unwrap();
        let store = Store::open(&c.dir);
        let blobs = store.blobs_dir("a1");
        std::fs::create_dir_all(&blobs).unwrap();
        for name in ["left-behind", "other.part"] {
            std::fs::write(blobs.join(name), vec![0u8; 100]).unwrap();
        }
        assert_eq!(Receiver::new(&store, "a1").unwrap().total, 200);
        refetch(&c, vec![artifact("x", &artifacts::sha256_hex(b"z"), b"z")]).unwrap();
        assert!(!blobs.join("left-behind").exists());
        assert!(!blobs.join("other.part").exists());
    }

    fn done() -> Msg {
        Msg::Done {
            attempt: "a1".into(),
            outcome: Outcome::Failed,
            exit_code: Some(1),
            gpu_seconds: 1,
            start_epoch: None,
            end_epoch: None,
            error: None,
            artifacts: vec![],
            leases: vec![],
        }
    }

    #[test]
    fn a_reconciliation_has_a_frame_count_and_a_deadline() {
        let c = Controller::open_fixture(&Controller::scratch("fleet-bounds"), 1).unwrap();
        let mut frames: Vec<Msg> = (0..1000)
            .map(|_| Msg::Unknown { kind: "x".into() })
            .collect();
        frames.push(done());
        assert!(refetch(&c, frames).is_err(), "any number of frames");
        let store = Store::open(&c.dir);
        let late = refetch_and_finalize(
            &store,
            &c.effects,
            "w1",
            "a1",
            &mut state("a1"),
            &mut Frames(vec![done()].into_iter()),
            Instant::now() - Duration::from_secs(1),
        );
        assert!(late.is_err(), "no deadline");
    }

    #[test]
    fn failed_connections_cannot_flood_the_log() {
        let mut limiter = Limiter::default();
        let start = Instant::now();
        assert_eq!(limiter.allow(start), Some(0));
        for _ in 0..50 {
            assert_eq!(limiter.allow(start), None);
        }
        assert_eq!(limiter.allow(start + Duration::from_secs(11)), Some(50));
    }

    /// An authenticated connection of an outbound worker.
    fn sealed(
        c: &Controller,
        id: &str,
    ) -> Option<(transport::FrameReader, transport::FrameWriter)> {
        let mut stream = transport::connect_unix(&fleet_root(c).join("inbound.sock")).unwrap();
        let nonce = protocol::session_nonce();
        let token = "fixture-credential-private";
        transport::write_line(
            &mut stream,
            &Msg::Hello {
                protocol: protocol::PROTOCOL,
                worker: id.into(),
                proof: protocol::auth_proof(token, id, &nonce),
                nonce: nonce.clone(),
            },
        )
        .unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let line = transport::read_line(&mut stream).ok()??;
        let Ok(Msg::Ready { nonce: server }) = protocol::decode(&line) else {
            return None;
        };
        let keys = protocol::SessionKeys::derive(token, nonce.as_bytes(), server.as_bytes());
        Some((
            transport::FrameReader::sealed(Box::new(stream.try_clone().unwrap()), keys.clone()),
            transport::FrameWriter::sealed(Box::new(stream), keys),
        ))
    }

    fn ack(reader: &mut transport::FrameReader) -> Option<String> {
        match reader.recv() {
            Ok(Some(Msg::Ack { note })) => Some(note),
            _ => None,
        }
    }

    fn claim(attempt: &str, artifacts: Vec<ArtifactRef>) -> Msg {
        Msg::Reconcile {
            state: protocol::Reconciled {
                attempt: attempt.into(),
                phase: "terminal".into(),
                outcome: Some(Outcome::Failed),
                artifacts,
                ..Default::default()
            },
        }
    }

    /// A dispatch that takes the session of a reconnecting worker first fetches
    /// the result of an older attempt that the worker still holds.
    #[test]
    fn a_dispatch_does_not_hide_the_result_of_an_older_attempt() {
        let c = std::sync::Arc::new(listener("shadow", "shadow-w", None));
        register_worker(
            &c,
            &json!({"id":"shadow-w","kind":"outbound","queue":"/usr/bin/queue",
                "token":"fixture-credential-private","verifiers":{"loom":"a".repeat(64)}}),
        )
        .unwrap();
        let job = |id: &str| {
            json!({"id":id,"project":"p","card":"c","variant":"v","revision":"r","patch":"",
                "contract":{"worker":"shadow-w","workload":"w","baseline":"b","verifier":"loom",
                    "gpu_seconds":10,"deadline":now_epoch() + 600}})
        };
        let store = Store::open(&c.dir);
        store.save_job(&job("a1")).unwrap();
        let mut older = state("a1");
        older.worker = "shadow-w".into();
        std::fs::create_dir_all(store.attempt_dir("a1")).unwrap();
        store.save_attempt(&older).unwrap();

        let dispatched = |value: Value| {
            let c = c.clone();
            let thread = std::thread::spawn(move || dispatch(&c, &value, &mut || Ok(())));
            while !parked().lock().unwrap().contains_key("shadow-w") {
                assert!(!thread.is_finished(), "the dispatch did not park");
                std::thread::sleep(Duration::from_millis(10));
            }
            thread
        };
        let second = job("a2");
        let thread = dispatched(second.clone());
        let (mut reader, mut writer) = sealed(&c, "shadow-w").unwrap();
        writer.send(&claim("a1", vec![])).unwrap();
        assert_eq!(ack(&mut reader).as_deref(), Some("refetch"));
        writer.send(&done()).unwrap();
        let error = thread.join().unwrap().unwrap_err();
        assert!(error.contains("a1") && error.contains("again"), "{error}");
        assert!(store.load_attempt("a1").unwrap().unwrap().is_terminal());
        let unsent = store.load_attempt("a2").unwrap().unwrap();
        assert!(!unsent.started && !unsent.is_terminal(), "{}", unsent.phase);

        // The same attempt can be sent again, and now the bundle leaves.
        let thread = dispatched(second);
        let (mut reader, mut writer) = sealed(&c, "shadow-w").unwrap();
        writer
            .send(&Msg::Reconcile {
                state: Default::default(),
            })
            .unwrap();
        assert_eq!(ack(&mut reader).as_deref(), Some("done"));
        assert!(matches!(
            reader.recv(),
            Ok(Some(Msg::BundleFile { attempt, .. })) if attempt == "a2"
        ));
        drop((reader, writer));
        assert!(thread.join().unwrap().is_err());
    }

    #[test]
    fn a_terminal_claim_for_an_attempt_that_never_started_is_refused() {
        let c = listener("never", "never-w", None);
        let store = Store::open(&c.dir);
        let mut unstarted = state("a1");
        unstarted.worker = "never-w".into();
        unstarted.started = false;
        unstarted.phase = "dispatched".into();
        std::fs::create_dir_all(store.attempt_dir("a1")).unwrap();
        store.save_attempt(&unstarted).unwrap();
        let (mut reader, mut writer) = sealed(&c, "never-w").unwrap();
        writer.send(&claim("a1", vec![])).unwrap();
        assert_eq!(ack(&mut reader).as_deref(), Some("reject"));
    }

    #[test]
    fn the_first_sealed_frame_holds_a_full_reconciliation() {
        let c = listener("wide", "wide-w", None);
        let (mut reader, mut writer) = sealed(&c, "wide-w").unwrap();
        let files = (0..256)
            .map(|n| ArtifactRef {
                name: format!("{n:03}{}", "n".repeat(197)),
                sha256: "a".repeat(64),
                bytes: u64::MAX,
            })
            .collect();
        writer.send(&claim("unrecorded", files)).unwrap();
        assert_eq!(ack(&mut reader).as_deref(), Some("done"));
    }

    #[test]
    fn one_worker_cannot_hold_any_number_of_connections() {
        let c = listener("many", "many-w", None);
        let open = || {
            let (reader, mut writer) = sealed(&c, "many-w").unwrap();
            writer.send(&claim("unrecorded", vec![])).unwrap();
            (reader, writer)
        };
        let _first = open();
        let _second = open();
        let start = Instant::now();
        let mut third = open();
        assert_eq!(ack(&mut third.0), None, "a third connection is served");
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn another_protocol_version_is_refused() {
        let c = listener("ver", "ver-w", None);
        let mut stream = transport::connect_unix(&fleet_root(&c).join("inbound.sock")).unwrap();
        let nonce = protocol::session_nonce();
        transport::write_line(
            &mut stream,
            &Msg::Hello {
                protocol: protocol::PROTOCOL + 1,
                worker: "ver-w".into(),
                proof: protocol::auth_proof("fixture-credential-private", "ver-w", &nonce),
                nonce,
            },
        )
        .unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        let reply = transport::read_line(&mut stream).ok().flatten();
        assert!(
            !reply.is_some_and(|line| matches!(protocol::decode(&line), Ok(Msg::Ready { .. }))),
            "accepted"
        );
    }

    #[test]
    fn without_a_queue_a_started_attempt_blocks_the_next_dispatch() {
        let c = Controller::open_fixture(&Controller::scratch("fleet-overlap"), 1).unwrap();
        let project = c.board.create_project("GPU").unwrap();
        let owner = c
            .auth
            .setup_owner("owner", "fixture-pass")
            .unwrap()
            .unwrap();
        c.experiment_fleet(
            &owner.token,
            json!({"op":"register","project":project.id,"worker":{"id":"w1","kind":"outbound","queue":"none",
                "token":"fixture-credential-private","verifiers":{"loom":"a".repeat(64)}}}),
        )
        .unwrap();
        let store = Store::open(&c.dir);
        let mut running = state("a1");
        running.kind = "outbound".into();
        std::fs::create_dir_all(store.attempt_dir("a1")).unwrap();
        store.save_attempt(&running).unwrap();
        let job = json!({"id":"a2","project":"p","card":"c","variant":"v","revision":"r","patch":"",
            "contract":{"worker":"w1","workload":"w","baseline":"b","verifier":"loom",
                "gpu_seconds":1,"deadline":now_epoch() + 600}});
        let error = dispatch(&c, &job, &mut || Ok(())).unwrap_err();
        assert!(error.contains("a1"), "{error}");
    }

    #[test]
    fn registration_and_status_print_the_socket_path() {
        let c = listener(&"deep".repeat(30), "deep-w", None);
        let view = list_workers(&c).unwrap();
        assert_eq!(
            view[0]["endpoint"],
            format!("unix:{}", fleet_root(&c).join("inbound.sock").display()),
            "{view}"
        );
    }

    #[test]
    fn a_local_worker_that_stays_silent_does_not_hang_the_dispatch() {
        use std::os::unix::fs::PermissionsExt;
        let c = Controller::open_fixture(&Controller::scratch("fleet-mute"), 1).unwrap();
        let binary = c.dir.join("mute-worker");
        std::fs::write(
            &binary,
            "#!/usr/bin/env python3\nimport os, socket, sys, time\n\
             a = sys.argv\np = a[a.index('--endpoint') + 1][5:]\n\
             d = os.open(os.path.dirname(p), os.O_PATH)\ns = socket.socket(socket.AF_UNIX)\n\
             s.connect('/proc/self/fd/%d/%s' % (d, os.path.basename(p)))\ntime.sleep(60)\n",
        )
        .unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        register_worker(
            &c,
            &json!({"id":"mute","kind":"local","unconfined_local":true,"queue":"none",
                "token":"fixture-credential-private","binary":binary,
                "verifiers":{"loom":"a".repeat(64)}}),
        )
        .unwrap();
        let job = json!({"id":"a1","project":"p","card":"c","variant":"v","revision":"r","patch":"",
            "contract":{"worker":"mute","workload":"w","baseline":"b","verifier":"loom",
                "gpu_seconds":1,"deadline":now_epoch() + 600}});
        let dir = c.dir.clone();
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let _keep = dir;
            let _ = sender.send(dispatch(&c, &job, &mut || Ok(())).map(|_| ()));
        });
        let result = receiver
            .recv_timeout(Duration::from_secs(30))
            .expect("the dispatch hangs on the greeting");
        assert!(result.is_err());
    }
}
