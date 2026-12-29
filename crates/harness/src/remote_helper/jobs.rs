//! Typed remote agent jobs served by [`super::HelperServer`] over the
//! helper protocol: start, status, cancel and reconcile for bounded
//! command and test runs against one selected root.
//!
//! ## Isolation
//!
//! Every job runs in a per-card detached Git worktree of the selected
//! checkout, created lazily on the first job for that card and reused by
//! later jobs for the same card. The worktree lives under the remote
//! host's scratch root and is removed by the reaper once the card holds no
//! job records. The command itself is spawned through the crate's
//! [`crate::sandbox`] infrastructure with the project's sandbox mode and
//! network policy: a `required` mode whose confinement is unavailable is
//! refused, never downgraded to an unconfined run.
//!
//! ## Effect keys and replay
//!
//! Each start derives a stable effect key from its exact parameters (root,
//! card, program, args, timeout, mode, network) with
//! [`crate::effect::effect_key`]. A durable ledger records every key and
//! its outcome. Starting a key that already exists never runs the command
//! again: it returns the existing record (`replay: true`) so a retried
//! request after a dropped connection cannot duplicate the effect. A key
//! persisted as running when the helper restarted is reported honestly with
//! `live: false`; its outcome is unknown and must not be replayed.
//!
//! ## Bounds
//!
//! At most [`MAX_JOBS`] jobs run at once (`overloaded` beyond that). Each
//! job keeps at most [`MAX_JOB_OUTPUT`] bytes of stdout (the tail) and one
//! heartbeat updated while it drains output and polls. A wall-clock cap
//! kills the job. Terminal records and their worktrees are retained for
//! [`RETENTION`] so a late status poll can still read the outcome.
//!
//! ## Absent
//!
//! No HTTP route serves these methods and no model loop runs here: this is
//! the bounded execution surface the controller drives. Cancel and timeout
//! kill the direct child; a confined grandchild may outlive the kill.

use super::HelperError;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// How long the helper stays up for a reconnect while jobs are live: the
/// jobs grace, longer than the shell's [`super::RECONNECT_WINDOW`].
pub const DISCONNECT_GRACE: Duration = Duration::from_secs(300);
/// Tail bytes kept from one job's stdout; the rest is drained and dropped.
pub const MAX_JOB_OUTPUT: usize = 256 * 1024;
/// Concurrent jobs one helper serves.
pub const MAX_JOBS: usize = 4;
/// How long a terminal job record and its worktree are retained.
pub const RETENTION: Duration = Duration::from_secs(600);
const RETENTION_MS: u64 = RETENTION.as_millis() as u64;
const DEFAULT_TIMEOUT_MS: u64 = 300_000;
const MAX_TIMEOUT_MS: u64 = 3_600_000;
const LEDGER_CAP: usize = 512;
const MAX_CARD: usize = 200;
const MAX_PROGRAM: usize = 1024;
const MAX_ARGS: usize = 128;
const MAX_ARG: usize = 8192;
const MAX_BASE: usize = 256;
const SWEEP_INTERVAL: Duration = Duration::from_secs(60);

/// The lifecycle state of a job. `Running` until a terminal outcome; a
/// persisted `Running` entry seen after a helper restart carries an unknown
/// outcome and is reported with `live: false` by reconcile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Running,
    Succeeded,
    Failed,
    Cancelled,
    TimedOut,
}

impl JobState {
    fn is_terminal(self) -> bool {
        !matches!(self, Self::Running)
    }
}

/// The optional knobs of one start. Omitted values keep the fail-closed
/// defaults: `mode` `required` and `network` `none`, a five minute cap.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct JobOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
}

/// The reply of a start: either a fresh live job, or the existing record
/// of an effect key that already ran (`replay: true`, `job` may be `null`
/// when the record outlived the process that ran it).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobLaunch {
    pub job: Option<String>,
    pub effect_key: String,
    pub worktree: Option<String>,
    pub replay: bool,
    pub state: JobState,
}

/// One status poll. `output` is the bounded stdout tail, base64 on the
/// wire. `heartbeat` is the last time the job drained output or was polled
/// alive; a stale heartbeat means the runner stopped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobStatus {
    pub job: String,
    pub state: JobState,
    pub exit_code: Option<i32>,
    pub output: String,
    pub truncated: bool,
    pub started_at: u64,
    pub heartbeat: u64,
    pub worktree: String,
    /// The reason the run escapes confinement, when it does.
    pub unconfined: Option<String>,
}

/// The durable observed outcome of one effect key, for the controller's
/// no-replay check after a disconnect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReconcileReport {
    pub found: bool,
    pub effect_key: String,
    pub state: Option<JobState>,
    pub exit_code: Option<i32>,
    pub live: bool,
    pub updated_at: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartReq {
    #[allow(dead_code)]
    root: String,
    card: String,
    program: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    network: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    base: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JobRef {
    #[allow(dead_code)]
    root: String,
    job: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReconcileReq {
    #[allow(dead_code)]
    root: String,
    effect_key: String,
}

/// One durable ledger row: the effect key and the recorded outcome of the
/// command it named.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct LedgerEntry {
    effect_key: String,
    card: String,
    root: String,
    program: String,
    args: Vec<String>,
    mode: String,
    network: String,
    timeout_ms: u64,
    state: JobState,
    exit_code: Option<i32>,
    created_at: u64,
    updated_at: u64,
}

/// One tracked job in the live registry.
struct Job {
    effect_key: String,
    card: String,
    root: PathBuf,
    worktree: PathBuf,
    state: JobState,
    exit_code: Option<i32>,
    output: Vec<u8>,
    truncated: bool,
    started_at: u64,
    heartbeat: u64,
    stop: Arc<crate::sessions::SessionSignals>,
    terminal_at: Option<u64>,
    unconfined: Option<String>,
}

struct Inner {
    jobs: HashMap<String, Job>,
    cards: HashMap<(PathBuf, String), PathBuf>,
    ledger: HashMap<String, LedgerEntry>,
}

/// The job registry of one helper process: live jobs, per-card worktrees
/// and the durable effect ledger. An ephemeral registry keeps the ledger in
/// memory only; [`Registry::open`] persists it under a state directory so
/// outcomes survive a helper restart.
pub struct Registry {
    inner: Arc<Mutex<Inner>>,
    ledger_path: Option<PathBuf>,
    sweeper_started: AtomicBool,
}

impl Clone for Registry {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            ledger_path: self.ledger_path.clone(),
            sweeper_started: AtomicBool::new(false),
        }
    }
}

impl Registry {
    /// A registry with no durable ledger: deduplication lives in memory
    /// only. Used by unit tests and surfaces that do not persist.
    pub fn ephemeral() -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner {
                jobs: HashMap::new(),
                cards: HashMap::new(),
                ledger: HashMap::new(),
            })),
            ledger_path: None,
            sweeper_started: AtomicBool::new(false),
        }
    }

    /// Open the durable registry under `dir`, loading the existing ledger.
    /// A corrupt ledger is refused rather than silently dropped.
    pub fn open(dir: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(dir)
            .map_err(|err| format!("job ledger {}: {err}", dir.display()))?;
        let path = dir.join("jobs-ledger.json");
        let ledger = if path.exists() {
            let text =
                std::fs::read_to_string(&path).map_err(|err| format!("read job ledger: {err}"))?;
            let entries: Vec<LedgerEntry> =
                serde_json::from_str(&text).map_err(|err| format!("parse job ledger: {err}"))?;
            entries
                .into_iter()
                .map(|entry| (entry.effect_key.clone(), entry))
                .collect()
        } else {
            HashMap::new()
        };
        Ok(Self {
            inner: Arc::new(Mutex::new(Inner {
                jobs: HashMap::new(),
                cards: HashMap::new(),
                ledger,
            })),
            ledger_path: Some(path),
            sweeper_started: AtomicBool::new(false),
        })
    }

    /// The durable registry under the default state directory:
    /// `XDG_STATE_HOME` when set, else `$HOME/.local/state`.
    pub fn open_durable() -> Result<Self, String> {
        let dir =
            default_state_dir().ok_or("the job ledger needs XDG_STATE_HOME or HOME".to_string())?;
        Self::open(&dir.join("entropy-ssh-helper"))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|err| err.into_inner())
    }

    /// True while at least one job is running: the helper binary uses this
    /// to hold the reconnect window open for the jobs grace.
    pub fn any_running(&self) -> bool {
        self.lock()
            .jobs
            .values()
            .any(|job| job.state == JobState::Running)
    }

    /// Serve one `job.*` request against an already-resolved root.
    pub fn dispatch(
        &self,
        root: &Path,
        method: &str,
        params: &Value,
    ) -> Result<Value, HelperError> {
        self.sweep();
        match method {
            "job.start" => self.start(root, params),
            "job.status" => self.status(root, params),
            "job.cancel" => self.cancel(root, params),
            "job.reconcile" => self.reconcile(params),
            _ => Err(HelperError::new(
                "unknown_method",
                format!("the helper does not serve {method}"),
            )),
        }
    }

    fn start(&self, root: &Path, params: &Value) -> Result<Value, HelperError> {
        let input: StartReq =
            serde_json::from_value(params.clone()).map_err(|err| invalid(err.to_string()))?;
        validate_card(&input.card)?;
        validate_program(&input.program)?;
        if input.args.len() > MAX_ARGS {
            return Err(invalid(format!("at most {MAX_ARGS} args are accepted")));
        }
        for arg in &input.args {
            if arg.len() > MAX_ARG || arg.contains('\0') {
                return Err(invalid("one arg exceeds the cap or holds NUL"));
            }
        }
        let timeout_ms = input.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS);
        if !(1..=MAX_TIMEOUT_MS).contains(&timeout_ms) {
            return Err(invalid(format!(
                "timeout_ms must be between 1 and {MAX_TIMEOUT_MS}"
            )));
        }
        let mode = parse_mode(input.mode.as_deref())?;
        let network = parse_network(input.network.as_deref())?;
        let base = match input.base.as_deref() {
            Some(base) => {
                if base.is_empty()
                    || base.len() > MAX_BASE
                    || base.chars().any(|c| c.is_whitespace() || c.is_control())
                {
                    return Err(invalid("the base ref must be 1 to 256 plain bytes"));
                }
                base.to_string()
            }
            None => "HEAD".to_string(),
        };
        let key = crate::effect::effect_key(&[
            "remote-job",
            &root.to_string_lossy(),
            &input.card,
            &input.program,
            &input.args.join("\u{1}"),
            mode_str(mode),
            network_str(network),
            &timeout_ms.to_string(),
        ]);

        // An existing key never runs again: report the record.
        if let Some(reply) = self.replay_of(&key) {
            return Ok(reply);
        }
        if !root.join(".git").exists() {
            return Err(HelperError::new(
                "not_found",
                "the selected folder is not a git checkout",
            ));
        }
        {
            let inner = self.lock();
            if inner
                .jobs
                .values()
                .filter(|job| job.state == JobState::Running)
                .count()
                >= MAX_JOBS
            {
                return Err(HelperError::new(
                    "overloaded",
                    format!("at most {MAX_JOBS} jobs run at once; retry"),
                ));
            }
        }
        let worktree = ensure_worktree(self, root, &input.card, &base)?;

        // Reserve the key before spawning so a concurrent identical start
        // replays instead of racing to launch the same effect twice.
        let job_id = uuid::Uuid::new_v4().to_string();
        let (token, signals) = crate::subagents::Cancellation::detached_controlled();
        let started_at = now_ms();
        {
            let mut inner = self.lock();
            if let Some((id, job)) = inner.jobs.iter().find(|(_, job)| job.effect_key == key) {
                return Ok(launch_json(
                    &Some(id.clone()),
                    &key,
                    Some(&job.worktree),
                    true,
                    job.state,
                    None,
                ));
            }
            if let Some(entry) = inner.ledger.get(&key) {
                return Ok(launch_json(
                    &None,
                    &key,
                    None,
                    true,
                    entry.state,
                    entry.exit_code,
                ));
            }
            inner.jobs.insert(
                job_id.clone(),
                Job {
                    effect_key: key.clone(),
                    card: input.card.clone(),
                    root: root.to_path_buf(),
                    worktree: worktree.clone(),
                    state: JobState::Running,
                    exit_code: None,
                    output: Vec::new(),
                    truncated: false,
                    started_at,
                    heartbeat: started_at,
                    stop: signals.clone(),
                    terminal_at: None,
                    unconfined: None,
                },
            );
            inner.ledger.insert(
                key.clone(),
                LedgerEntry {
                    effect_key: key.clone(),
                    card: input.card.clone(),
                    root: root.to_string_lossy().into_owned(),
                    program: input.program.clone(),
                    args: input.args.clone(),
                    mode: mode_str(mode).to_string(),
                    network: network_str(network).to_string(),
                    timeout_ms,
                    state: JobState::Running,
                    exit_code: None,
                    created_at: started_at,
                    updated_at: started_at,
                },
            );
            self.persist(&mut inner);
        }

        // Spawn through the sandbox infrastructure: a required policy whose
        // confinement is unavailable is refused, never downgraded. The run
        // happens on the job thread through the interruptible run path, so
        // the exit code and a whole-tree kill are both available.
        let mut settings = crate::sandbox::ProjectSettings::default();
        settings.sandbox.mode = mode;
        settings.sandbox.network = network;
        let sandbox = crate::sandbox::Sandbox {
            settings,
            ..Default::default()
        };
        if let Err(err) = sandbox.admission(&worktree, &input.program, &input.args, &[]) {
            let mut inner = self.lock();
            inner.jobs.remove(&job_id);
            inner.ledger.remove(&key);
            self.persist(&mut inner);
            return Err(HelperError::new("forbidden", err.to_string()));
        }
        self.ensure_sweeper();
        let inner = self.inner.clone();
        let ledger_path = self.ledger_path.clone();
        let timeout = Duration::from_millis(timeout_ms);
        let thread_id = job_id.clone();
        // The reply names the worktree; the run thread owns the original.
        let worktree_reply = worktree.clone();
        std::thread::spawn(move || {
            run_job(
                inner,
                ledger_path,
                thread_id,
                sandbox,
                worktree,
                input.program,
                input.args,
                timeout,
                token,
                signals,
            );
        });
        Ok(launch_json(
            &Some(job_id),
            &key,
            Some(&worktree_reply),
            false,
            JobState::Running,
            None,
        ))
    }

    /// The reply for a key that already has a record, when one exists.
    fn replay_of(&self, key: &str) -> Option<Value> {
        let inner = self.lock();
        if let Some((id, job)) = inner.jobs.iter().find(|(_, job)| job.effect_key == key) {
            return Some(launch_json(
                &Some(id.clone()),
                key,
                Some(&job.worktree),
                true,
                job.state,
                None,
            ));
        }
        inner
            .ledger
            .get(key)
            .map(|entry| launch_json(&None, key, None, true, entry.state, entry.exit_code))
    }

    fn status(&self, root: &Path, params: &Value) -> Result<Value, HelperError> {
        let input: JobRef =
            serde_json::from_value(params.clone()).map_err(|err| invalid(err.to_string()))?;
        let inner = self.lock();
        let job = inner
            .jobs
            .get(&input.job)
            .filter(|job| job.root == root)
            .ok_or_else(|| not_found("the job is not tracked"))?;
        Ok(json!({
            "job": input.job,
            "state": job.state,
            "exit_code": job.exit_code,
            "output": base64::engine::general_purpose::STANDARD.encode(&job.output),
            "truncated": job.truncated,
            "started_at": job.started_at,
            "heartbeat": job.heartbeat,
            "worktree": job.worktree.to_string_lossy(),
            "unconfined": job.unconfined,
        }))
    }

    fn cancel(&self, root: &Path, params: &Value) -> Result<Value, HelperError> {
        let input: JobRef =
            serde_json::from_value(params.clone()).map_err(|err| invalid(err.to_string()))?;
        let mut inner = self.lock();
        let job = inner
            .jobs
            .get_mut(&input.job)
            .filter(|job| job.root == root)
            .ok_or_else(|| not_found("the job is not tracked"))?;
        if job.state.is_terminal() {
            return Err(HelperError::new(
                "conflict",
                "the job already finished; read its status",
            ));
        }
        job.stop.stopped.store(true, Ordering::Relaxed);
        Ok(json!({}))
    }

    fn reconcile(&self, params: &Value) -> Result<Value, HelperError> {
        let input: ReconcileReq =
            serde_json::from_value(params.clone()).map_err(|err| invalid(err.to_string()))?;
        let inner = self.lock();
        // A live job overlays the durable row with its current state.
        if let Some((id, job)) = inner
            .jobs
            .iter()
            .find(|(_, job)| job.effect_key == input.effect_key)
        {
            return Ok(json!({
                "found": true,
                "effect_key": id,
                "state": job.state,
                "exit_code": job.exit_code,
                "live": true,
                "updated_at": job.terminal_at.unwrap_or(job.heartbeat),
            }));
        }
        match inner.ledger.get(&input.effect_key) {
            Some(entry) => Ok(json!({
                "found": true,
                "effect_key": entry.effect_key,
                "state": entry.state,
                "exit_code": entry.exit_code,
                "live": false,
                "updated_at": entry.updated_at,
            })),
            None => Ok(json!({
                "found": false,
                "effect_key": input.effect_key,
                "state": Value::Null,
                "exit_code": Value::Null,
                "live": false,
                "updated_at": 0,
            })),
        }
    }

    /// Drop expired terminal records and the worktrees of cards that hold
    /// none, and bound the ledger.
    fn sweep(&self) {
        let now = now_ms();
        let mut inner = self.lock();
        let expired: Vec<String> = inner
            .jobs
            .iter()
            .filter(|(_, job)| {
                job.terminal_at
                    .is_some_and(|at| at.saturating_add(RETENTION_MS) <= now)
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in &expired {
            inner.jobs.remove(id);
        }
        let held: BTreeSet<(PathBuf, String)> = inner
            .jobs
            .values()
            .map(|job| (job.root.clone(), job.card.clone()))
            .collect();
        let stale: Vec<((PathBuf, String), PathBuf)> = inner
            .cards
            .iter()
            .filter(|(card, _)| !held.contains(*card))
            .map(|(card, path)| (card.clone(), path.clone()))
            .collect();
        for ((root, card), path) in stale {
            remove_worktree(&root, &path);
            inner.cards.remove(&(root, card));
        }
        if inner.ledger.len() > LEDGER_CAP {
            let live: BTreeSet<String> = inner
                .jobs
                .values()
                .map(|job| job.effect_key.clone())
                .collect();
            let mut order: Vec<(u64, String)> = inner
                .ledger
                .iter()
                .filter(|(key, _)| !live.contains(*key))
                .map(|(key, entry)| (entry.updated_at, key.clone()))
                .collect();
            order.sort();
            let mut overflow = inner.ledger.len() - LEDGER_CAP;
            for (_, key) in order {
                if overflow == 0 {
                    break;
                }
                inner.ledger.remove(&key);
                overflow -= 1;
            }
        }
    }

    fn ensure_sweeper(&self) {
        if self
            .sweeper_started
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let inner = self.inner.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(SWEEP_INTERVAL);
            let now = now_ms();
            reap(&inner, now);
        });
    }

    fn persist(&self, inner: &mut Inner) {
        let Some(path) = &self.ledger_path else {
            return;
        };
        let entries: Vec<LedgerEntry> = inner.ledger.values().cloned().collect();
        let bytes = match serde_json::to_vec_pretty(&entries) {
            Ok(bytes) => bytes,
            Err(_) => return,
        };
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, bytes).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }
}

/// Remove expired terminal records and unreferenced card worktrees. The
/// sweeper thread calls this on its interval; the registry's own dispatch
/// also sweeps before every request.
fn reap(inner: &Arc<Mutex<Inner>>, now: u64) {
    let mut inner = inner.lock().unwrap_or_else(|err| err.into_inner());
    let expired: Vec<String> = inner
        .jobs
        .iter()
        .filter(|(_, job)| {
            job.terminal_at
                .is_some_and(|at| at.saturating_add(RETENTION_MS) <= now)
        })
        .map(|(id, _)| id.clone())
        .collect();
    for id in &expired {
        inner.jobs.remove(id);
    }
    let held: BTreeSet<(PathBuf, String)> = inner
        .jobs
        .values()
        .map(|job| (job.root.clone(), job.card.clone()))
        .collect();
    let stale: Vec<((PathBuf, String), PathBuf)> = inner
        .cards
        .iter()
        .filter(|(card, _)| !held.contains(*card))
        .map(|(card, path)| (card.clone(), path.clone()))
        .collect();
    for ((root, card), path) in stale {
        remove_worktree(&root, &path);
        inner.cards.remove(&(root, card));
    }
}

fn launch_json(
    job: &Option<String>,
    key: &str,
    worktree: Option<&Path>,
    replay: bool,
    state: JobState,
    exit_code: Option<i32>,
) -> Value {
    json!({
        "job": job,
        "effect_key": key,
        "worktree": worktree.map(|path| path.to_string_lossy().to_string()),
        "replay": replay,
        "state": state,
        "exit_code": exit_code,
    })
}

fn default_state_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_STATE_HOME")
        .filter(|value| !value.is_empty())
        .map(|home| PathBuf::from(home))
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
        .map(|home| home.join(".local/state"))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

fn invalid(message: impl Into<String>) -> HelperError {
    HelperError::new("invalid_request", message)
}

fn not_found(message: impl Into<String>) -> HelperError {
    HelperError::new("not_found", message)
}

fn parse_mode(value: Option<&str>) -> Result<crate::sandbox::Mode, HelperError> {
    match value.unwrap_or("required") {
        "required" => Ok(crate::sandbox::Mode::Required),
        "best_effort" => Ok(crate::sandbox::Mode::BestEffort),
        "off" => Ok(crate::sandbox::Mode::Off),
        _ => Err(invalid("mode must be required, best_effort or off")),
    }
}

fn parse_network(value: Option<&str>) -> Result<crate::sandbox::Network, HelperError> {
    match value.unwrap_or("none") {
        "host" => Ok(crate::sandbox::Network::Host),
        "none" => Ok(crate::sandbox::Network::None),
        _ => Err(invalid("network must be host or none")),
    }
}

fn mode_str(mode: crate::sandbox::Mode) -> &'static str {
    match mode {
        crate::sandbox::Mode::Required => "required",
        crate::sandbox::Mode::BestEffort => "best_effort",
        crate::sandbox::Mode::Off => "off",
    }
}

fn network_str(network: crate::sandbox::Network) -> &'static str {
    match network {
        crate::sandbox::Network::Host => "host",
        crate::sandbox::Network::None => "none",
    }
}

fn validate_card(card: &str) -> Result<(), HelperError> {
    if card.is_empty()
        || card.len() > MAX_CARD
        || card == "."
        || card == ".."
        || card.starts_with('-')
        || card.contains('/')
        || card.contains('\\')
        || card.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(invalid(format!(
            "the card id must be one plain component of 1 to {MAX_CARD} bytes"
        )));
    }
    Ok(())
}

fn validate_program(program: &str) -> Result<(), HelperError> {
    if program.is_empty() || program.len() > MAX_PROGRAM || program.contains('\0') {
        return Err(invalid(format!(
            "the program must be 1 to {MAX_PROGRAM} bytes without NUL"
        )));
    }
    Ok(())
}

/// The worktree directory name for a card: the card slug plus a random
/// suffix, so two cards can never share a directory.
fn slug(card: &str) -> String {
    card.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// The per-card detached worktree of a selected checkout, created once and
/// reused by every later job for the same card.
fn ensure_worktree(
    registry: &Registry,
    root: &Path,
    card: &str,
    base: &str,
) -> Result<PathBuf, HelperError> {
    let key = (root.to_path_buf(), card.to_string());
    {
        let mut inner = registry.lock();
        if let Some(path) = inner.cards.get(&key) {
            if path.exists() {
                return Ok(path.clone());
            }
            inner.cards.remove(&key);
        }
    }
    let dir = crate::types::scratch_root().join(format!(
        "entropy-job-{}-{}",
        slug(card),
        uuid::Uuid::new_v4()
    ));
    let out = crate::execution::controller_git()
        .args(["worktree", "add", "--detach", "--"])
        .arg(&dir)
        .arg(base)
        .current_dir(root)
        .output()
        .map_err(|err| HelperError::new("io", err.to_string()))?;
    if !out.status.success() {
        let detail: String = String::from_utf8_lossy(&out.stderr)
            .trim()
            .chars()
            .take(400)
            .collect();
        let detail = if detail.is_empty() {
            "git worktree add failed".to_string()
        } else {
            detail
        };
        return Err(HelperError::new("io", detail));
    }
    let canonical =
        std::fs::canonicalize(&dir).map_err(|err| HelperError::new("io", err.to_string()))?;
    let mut inner = registry.lock();
    inner.cards.insert(key, canonical.clone());
    Ok(canonical)
}

/// Tear one card worktree down: unregister it from the checkout and drop
/// the directory. Failures are not reported; the reaper is best effort.
fn remove_worktree(root: &Path, path: &Path) {
    let _ = crate::execution::controller_git()
        .args(["worktree", "remove", "--force"])
        .arg(path)
        .current_dir(root)
        .output();
    let _ = std::fs::remove_dir_all(path);
}

/// The reason a wall-clock cap carries when it ends a job. The runner
/// recognises it to report `timed_out` instead of `cancelled`.
const JOB_TIMEOUT_REASON: &str = "job wall-clock cap reached";

/// The runner thread of one job. It drives the interruptible sandbox run:
/// a monitor thread keeps the heartbeat fresh while the job runs, the
/// wall-clock cap rides a cancellation deadline, and a manual cancel flips
/// the stop signal the run path honours by killing the whole process
/// group. The captured output is reduced to the bounded tail before it is
/// recorded in the registry and the durable ledger.
fn run_job(
    inner: Arc<Mutex<Inner>>,
    ledger_path: Option<PathBuf>,
    job_id: String,
    sandbox: crate::sandbox::Sandbox,
    worktree: PathBuf,
    program: String,
    args: Vec<String>,
    timeout: Duration,
    token: crate::subagents::Cancellation,
    signals: Arc<crate::sessions::SessionSignals>,
) {
    let monitor_inner = inner.clone();
    let monitor_id = job_id.clone();
    let monitor = std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(1));
        let mut inner = monitor_inner.lock().unwrap_or_else(|err| err.into_inner());
        match inner.jobs.get_mut(&monitor_id) {
            Some(job) if job.state == JobState::Running => {
                job.heartbeat = now_ms();
            }
            _ => break,
        }
    });
    let token = token.with_deadline(Some(crate::subagents::Deadline {
        at: Instant::now() + timeout,
        reason: JOB_TIMEOUT_REASON,
    }));
    let outcome = sandbox.run_interruptible(
        &worktree,
        &program,
        &args,
        &[],
        None,
        "target",
        Some(&token),
    );
    let mut state = JobState::Failed;
    let mut exit_code = None;
    let unconfined;
    let mut output = Vec::new();
    let mut truncated = false;
    match outcome {
        Ok(ran) => {
            exit_code = ran.output.status.code();
            state = if exit_code == Some(0) {
                JobState::Succeeded
            } else {
                JobState::Failed
            };
            if let Some(reason) = ran.interrupted {
                state = if reason == JOB_TIMEOUT_REASON {
                    JobState::TimedOut
                } else {
                    JobState::Cancelled
                };
            }
            unconfined = ran.unconfined;
            let mut tail = cap_tail(&ran.output.stdout, &mut truncated);
            if !ran.output.stderr.is_empty() {
                let mut err_tail = cap_tail(&ran.output.stderr, &mut truncated);
                if !tail.is_empty() {
                    tail.extend_from_slice(b"\n--- stderr ---\n");
                }
                tail.append(&mut err_tail);
            }
            output = tail;
        }
        Err(err) => {
            // Admission refused after the placeholder: record it honestly.
            unconfined = Some(err);
        }
    }
    let mut inner = inner.lock().unwrap_or_else(|err| err.into_inner());
    let mut key = String::new();
    if let Some(job) = inner.jobs.get_mut(&job_id) {
        key = job.effect_key.clone();
        job.state = state;
        job.exit_code = exit_code;
        job.output = output;
        job.truncated = truncated;
        job.unconfined = unconfined;
        job.terminal_at = Some(now_ms());
        job.heartbeat = now_ms();
    }
    if let Some(entry) = inner.ledger.get_mut(&key) {
        entry.state = state;
        entry.exit_code = exit_code;
        entry.updated_at = now_ms();
    }
    persist_locked(&mut inner, ledger_path.as_deref());
    drop(inner);
    // The monitor stops once the terminal state is recorded.
    let _ = monitor.join();
    let _ = signals;
}

/// Keep the tail of one captured stream within the cap: bytes beyond it are
/// dropped from the front and the overflow is flagged.
fn cap_tail(bytes: &[u8], truncated: &mut bool) -> Vec<u8> {
    if bytes.len() <= MAX_JOB_OUTPUT {
        return bytes.to_vec();
    }
    *truncated = true;
    bytes[bytes.len() - MAX_JOB_OUTPUT..].to_vec()
}

/// Write the ledger atomically: a temp file beside it, then a rename.
fn persist_locked(inner: &mut Inner, path: Option<&Path>) {
    let Some(path) = path else { return };
    let entries: Vec<LedgerEntry> = inner.ledger.values().cloned().collect();
    let Ok(bytes) = serde_json::to_vec_pretty(&entries) else {
        return;
    };
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, bytes).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cards_are_one_plain_component() {
        assert!(validate_card("t_12ab34cd").is_ok());
        for bad in ["", ".", "..", "-x", "a/b", "with space"] {
            assert!(validate_card(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_output_tail_stays_bounded_and_flags_overflow() {
        let mut truncated = false;
        let big = vec![b'x'; MAX_JOB_OUTPUT + 4096];
        let tail = cap_tail(&big, &mut truncated);
        assert_eq!(tail.len(), MAX_JOB_OUTPUT);
        assert!(truncated);
        assert!(tail.iter().all(|byte| *byte == b'x'));
        let mut exact = false;
        let small = cap_tail(b"bounded", &mut exact);
        assert_eq!(small, b"bounded");
        assert!(!exact);
    }

    #[test]
    fn the_slug_needs_no_path_safety() {
        assert_eq!(slug("t_12ab"), "t_12ab");
        assert_eq!(slug("a b/c"), "a_b_c");
    }
}
