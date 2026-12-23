//! The worker side of the fleet: one bounded, trusted run per attempt.
//!
//! The worker is the only thing that touches the GPU. It binds the job
//! bundle by digest, binds the verifier program by its registered digest,
//! takes the real local leases (exclusive `gpu`, then exclusive quiet
//! `build`), runs the verifier under a hard budget with its own process
//! group, and hands off terminally. Nothing here is an arbitrary shell: the
//! verifier is one typed program invocation with two positional arguments.
//!
//! Verifier contract (confirmed): the verifier is invoked as
//! `verifier JOB.json OUT_DIR`. JOB.json is the exact immutable job, with
//! the registered verifier digest in `contract.verifier_digest`; OUT_DIR is
//! a fresh, empty directory under /arboretum that the verifier fills with
//! `report.json` and its accompanying evidence. Exit code 0 means the
//! measurement completed and valid. The worker transfers the report and
//! every accompanying artifact in full — including after a failure — while
//! the display log tail stays capped and separate; evidence never is.
//!
//! Durability: the worker persists an attempt state file after every phase,
//! so a restarted worker reports what it honestly remembers (reconciliation
//! by stable attempt id) and never silently reruns a measurement whose
//! outcome is unknown.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine as _};
use serde::{Deserialize, Serialize};

use super::artifacts::{self, Reassembly};
use super::lease::{self, QueueLease};
use super::protocol::{self, ArtifactRef, LeaseRef, Msg, Outcome, Reconciled};
use super::registry;
use super::transport::{self, FrameReader, FrameWriter};

/// Exit codes, inherited from the proven standalone rig.
pub const EXIT_USAGE: i32 = 64;
pub const EXIT_INTERNAL: i32 = 70;
pub const EXIT_BINDING: i32 = 78;
pub const EXIT_ESCALATE: i32 = 79;
pub const EXIT_TIMEOUT: i32 = 124;
pub const EXIT_CANCELED: i32 = 130;

/// Lease wait caps in seconds, matching the documented queue usage patterns.
pub const GPU_WAIT_CAP: u64 = 900;
pub const BUILD_WAIT_CAP: u64 = 600;
/// Extra lease hold beyond the GPU budget, seconds.
pub const HOLD_MARGIN: u64 = 600;
/// Grace between TERM and KILL of the verifier process group.
pub const KILL_GRACE: Duration = Duration::from_secs(5);
/// One LogTail frame carries at most this many bytes of text.
pub const TAIL_FRAME: usize = 8 * 1024;
/// Artifact chunk size on the wire, bytes.
pub const CHUNK: usize = 64 * 1024;

/// How the worker reaches its controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportMode {
    /// Launched by the controller over one pinned SSH session; protocol on
    /// stdin/stdout.
    Ssh,
    /// Dials the controller listener and authenticates with a token.
    Outbound,
}

/// Validated worker options.
#[derive(Debug, Clone)]
pub struct Options {
    pub transport: TransportMode,
    pub endpoint: Option<String>,
    pub worker_id: Option<String>,
    /// The shared secret, read from the environment, never from argv.
    pub token: Option<String>,
    pub attempt: Option<String>,
    pub root: PathBuf,
    pub queue_bin: Option<PathBuf>,
    pub heartbeat_seconds: u64,
    /// After the terminal proof is durable, write the attempt id to this
    /// file. An operator (or a test) uses it to act on a proof that exists
    /// but has not been handed off.
    pub proof_marker: Option<PathBuf>,
}

/// The environment variable that carries an outbound worker's shared
/// secret. It is never passed in argv, and the worker removes it again
/// before spawning the verifier, so the secret never reaches the measured
/// program's environment.
pub const TOKEN_ENV: &str = "ENTROPY_FLEET_TOKEN";

/// Parse worker argv: typed flags only, no shell. The shared secret is
/// read from the environment, never from argv.
pub fn options_from_argv(argv: &[String]) -> Result<Options, String> {
    // The controller gives a local worker its secret on a pipe.
    let piped = argv
        .windows(2)
        .any(|pair| pair[0] == "--token-from" && pair[1] == "stdin")
        .then(|| {
            let mut line = String::new();
            // An unreadable pipe leaves an empty token, which is refused.
            let _ = std::io::stdin().read_line(&mut line);
            line.trim().to_string()
        });
    let options = options_from_argv_with_env(argv, |key| match &piped {
        Some(token) if key == TOKEN_ENV => Some(token.clone()),
        _ => std::env::var(key).ok(),
    });
    // No child of the worker sees the secret. The worker calls this before it
    // starts a thread.
    std::env::remove_var(TOKEN_ENV);
    options
}

fn default_root(env: &impl Fn(&str) -> Option<String>) -> Result<PathBuf, String> {
    env("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
        .map(|home| home.join(transport::HOME_SCRATCH))
        .ok_or_else(|| "Fleet work needs HOME or --root.".into())
}

/// The same parsing with an injectable environment lookup, so tests never
/// mutate process environment.
fn options_from_argv_with_env(
    argv: &[String],
    env: impl Fn(&str) -> Option<String>,
) -> Result<Options, String> {
    let mut transport = None;
    let mut endpoint = None;
    let mut worker_id = None;
    let mut attempt = None;
    let mut root = None;
    let mut queue_bin = None;
    let mut proof_marker = None;
    let mut heartbeat = 15u64;
    let mut iter = argv.iter();
    while let Some(flag) = iter.next() {
        let value = iter.next().ok_or_else(|| format!("{flag} needs a value"))?;
        match flag.as_str() {
            "--transport" => match value.as_str() {
                "ssh" => transport = Some(TransportMode::Ssh),
                "outbound" => transport = Some(TransportMode::Outbound),
                other => return Err(format!("unknown transport {other}")),
            },
            "--endpoint" => endpoint = Some(value.clone()),
            "--token-from" if value == "stdin" => {}
            "--token-from" => return Err("--token-from takes stdin".into()),
            "--worker-id" => worker_id = Some(value.clone()),
            "--attempt" => attempt = Some(value.clone()),
            "--root" => root = Some(PathBuf::from(value)),
            "--queue" => queue_bin = Some(PathBuf::from(value)),
            "--proof-marker" => proof_marker = Some(PathBuf::from(value)),
            "--heartbeat" => {
                heartbeat = value
                    .parse()
                    .map_err(|_| format!("--heartbeat must be a number, got {value:?}"))?;
                if !(5..=300).contains(&heartbeat) {
                    return Err(format!("--heartbeat must be 5 to 300, got {heartbeat}"));
                }
            }
            "--token" => {
                return Err(
                    "the secret never rides in argv: set ENTROPY_FLEET_TOKEN in the environment"
                        .into(),
                )
            }
            other => return Err(format!("unknown flag {other}")),
        }
    }
    let transport = transport.ok_or("--transport is required")?;
    match transport {
        TransportMode::Ssh => {
            let attempt = attempt
                .as_deref()
                .filter(|a| super::safe_id(a))
                .ok_or("--attempt is required and must be a safe id")?;
            if endpoint.is_some() || worker_id.is_some() {
                return Err("an SSH worker takes no endpoint or worker id".into());
            }
            let attempt = attempt.to_string();
            Ok(Options {
                transport,
                endpoint: None,
                worker_id: None,
                token: None,
                attempt: Some(attempt),
                root: match root {
                    Some(root) => root,
                    None => default_root(&env)?,
                },
                queue_bin,
                heartbeat_seconds: heartbeat,
                proof_marker,
            })
        }
        TransportMode::Outbound => {
            let endpoint = endpoint
                .as_deref()
                .filter(|e| e.starts_with("unix:") || e.starts_with("tcp://"))
                .ok_or("--endpoint must be unix:/path or tcp://host:port")?;
            let worker_id = worker_id
                .as_deref()
                .filter(|w| super::safe_id(w))
                .ok_or("--worker-id is required")?;
            // The secret comes from the environment only, so `ps` cannot
            // leak it. Registration already checked the character set;
            // here the length is validated.
            let token = env(TOKEN_ENV)
                .filter(|t| (16..=256).contains(&t.len()))
                .ok_or(format!(
                    "{TOKEN_ENV} must be set to a 16 to 256 character token"
                ))?;
            Ok(Options {
                transport,
                endpoint: Some(endpoint.to_string()),
                worker_id: Some(worker_id.to_string()),
                token: Some(token),
                attempt: None,
                root: match root {
                    Some(root) => root,
                    None => default_root(&env)?,
                },
                queue_bin,
                heartbeat_seconds: heartbeat,
                proof_marker,
            })
        }
    }
}

fn epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// What the worker durably remembers about one attempt.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerState {
    pub attempt: String,
    /// `connected`, `bundle`, `running`, `terminal`.
    pub phase: String,
    pub bundle_digest: Option<String>,
    pub verifier: Option<String>,
    pub verifier_digest: Option<String>,
    pub gpu_seconds_budget: Option<u64>,
    pub start_epoch: Option<u64>,
    pub end_epoch: Option<u64>,
    pub outcome: Option<String>,
    pub exit_code: Option<i32>,
    pub gpu_seconds: Option<u64>,
    pub error: Option<String>,
    pub artifacts: Vec<ArtifactRef>,
    /// Where each artifact lives under this worker's root, parallel to
    /// `artifacts`, so a refetch never has to guess the layout. States
    /// recorded before this field existed simply carry no paths.
    #[serde(default)]
    pub artifact_paths: Vec<String>,
    pub updated_at: u64,
}

impl WorkerState {
    fn path(root: &Path, attempt: &str) -> PathBuf {
        root.join(attempt).join("state.json")
    }

    fn load(root: &Path, attempt: &str) -> Option<WorkerState> {
        let text = std::fs::read_to_string(Self::path(root, attempt)).ok()?;
        // A state counts only under the name of its own attempt.
        serde_json::from_str::<WorkerState>(&text)
            .ok()
            .filter(|state| state.attempt == attempt && super::safe_id(attempt))
    }

    fn save(&self, root: &Path) -> Result<(), String> {
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        registry::write_owner_only(&Self::path(root, &self.attempt), text.as_bytes())
    }

    fn reconcile(&self) -> Reconciled {
        Reconciled {
            attempt: self.attempt.clone(),
            phase: self.phase.clone(),
            bundle_digest: self.bundle_digest.clone(),
            outcome: self.outcome.as_deref().map(|o| match o {
                "completed" => Outcome::Completed,
                "failed" => Outcome::Failed,
                "timeout" => Outcome::Timeout,
                _ => Outcome::Canceled,
            }),
            exit_code: self.exit_code,
            gpu_seconds: self.gpu_seconds,
            start_epoch: self.start_epoch,
            end_epoch: self.end_epoch,
            error: self.error.clone(),
            artifacts: self.artifacts.clone(),
        }
    }
}

/// Shared run state the watchdog threads observe.
#[derive(Default)]
struct RunFlags {
    canceled: AtomicBool,
    disconnected: AtomicBool,
    timed_out: AtomicBool,
    job_running: AtomicBool,
}

/// The worker entry point. Returns the process exit code.
pub fn run(options: Options) -> i32 {
    match run_inner(&options) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("entropy-experiment-worker: {err}");
            EXIT_INTERNAL
        }
    }
}

fn run_inner(options: &Options) -> Result<i32, String> {
    crate::experiments::private::owned_dir(&options.root)?;
    // 1. Connect and authenticate.
    let (mut reader, writer) = match options.transport {
        TransportMode::Ssh => (
            FrameReader::line(Box::new(std::io::stdin())),
            FrameWriter::line(Box::new(std::io::stdout())),
        ),
        TransportMode::Outbound => {
            let endpoint = options.endpoint.as_deref().expect("endpoint");
            let token = options.token.as_deref().expect("token");
            let worker = options.worker_id.as_deref().expect("worker id");
            // The controller may still be starting: retry within a minute.
            let mut stream = None;
            let mut last_err = None;
            for _ in 0..30 {
                match transport::connect_endpoint(endpoint) {
                    Ok(connected) => {
                        stream = Some(connected);
                        break;
                    }
                    Err(err) => {
                        last_err = Some(err);
                        std::thread::sleep(Duration::from_secs(1));
                    }
                }
            }
            let mut stream = stream.ok_or_else(|| {
                last_err.unwrap_or_else(|| "the controller listener is unreachable".into())
            })?;
            // Plaintext handshake: the token never travels, only its proof.
            let client_nonce = protocol::session_nonce();
            let proof = protocol::auth_proof(token, worker, &client_nonce);
            transport::write_line(
                &mut stream,
                &Msg::Hello {
                    protocol: protocol::PROTOCOL,
                    worker: worker.to_string(),
                    nonce: client_nonce.clone(),
                    proof,
                },
            )?;
            let ready = transport::read_line(&mut stream)?
                .ok_or("the controller closed during the handshake")?;
            let ready: Msg = protocol::decode(&ready)?;
            let server_nonce = match ready {
                Msg::Ready { nonce } => nonce,
                other => return Err(format!("handshake reply invalid: {other:?}")),
            };
            let keys = protocol::SessionKeys::derive(
                token,
                client_nonce.as_bytes(),
                server_nonce.as_bytes(),
            );
            let read_half = stream.dup()?;
            (
                FrameReader::sealed(Box::new(read_half), keys.clone()),
                FrameWriter::sealed(Box::new(stream), keys),
            )
        }
    };

    let writer = Arc::new(Mutex::new(writer));
    let mut state: Option<WorkerState> = None;
    let mut attempt: Option<String> = options.attempt.clone();
    let mut _beat: Option<BeatHandle> = None;

    // 2. Greet the controller before anything else. A restarted worker
    //    reports what it durably remembers; a worker with nothing to
    //    remember sends an empty report. The controller acknowledges, and
    //    only then does the bundle flow begin, so a bundle can never cross
    //    a reconciliation. SSH mode knows its attempt from launch;
    //    outbound mode reports the most recent durable state it has.
    let remembered = match options.transport {
        TransportMode::Ssh => options
            .attempt
            .as_deref()
            .and_then(|id| WorkerState::load(&options.root, id)),
        TransportMode::Outbound => latest_state(&options.root),
    };
    match reconcile_reply(&mut reader, &writer, remembered.as_ref())? {
        ReconcileOutcome::Fresh => {}
        ReconcileOutcome::Stop(code) => return Ok(code),
    }
    if let Some(id) = attempt.clone() {
        // SSH mode: the attempt id is known from launch, so the worker
        // beats from here on. Outbound workers beat once the bundle names
        // their attempt.
        _beat = Some(BeatHandle::spawn(
            Arc::clone(&writer),
            id.clone(),
            options.heartbeat_seconds,
        ));
    }

    // 3. Receive the bundle; the first BundleFile names the attempt.
    let mut reassembly: Option<(String, Reassembly)> = None;
    let mut bundle_files: BTreeMap<String, ArtifactRef> = BTreeMap::new();

    loop {
        let msg = match reader.recv()? {
            Some(msg) => msg,
            None => return Ok(EXIT_INTERNAL),
        };
        match msg {
            Msg::Hello { .. } | Msg::Reconcile { .. } => {
                // Never expected from the controller.
            }
            Msg::BundleFile {
                attempt: id,
                name,
                sha256,
                bytes,
                chunk,
                chunks,
                data,
            } => {
                if let Some(current) = &attempt {
                    if *current != id {
                        return Err(format!(
                            "bundle frame for {id} but this worker runs {current}"
                        ));
                    }
                } else {
                    // Outbound mode: the attempt id arrives here. Any
                    // reconciliation already happened before this loop.
                    // An unsafe id ("." or ".." among them) must never
                    // reach a path join.
                    if !super::safe_id(&id) {
                        return Err(format!("unsafe attempt id in bundle frame: {id:?}"));
                    }
                    attempt = Some(id.clone());
                    _beat = Some(BeatHandle::spawn(
                        Arc::clone(&writer),
                        id.clone(),
                        options.heartbeat_seconds,
                    ));
                }
                let id = attempt.clone().expect("attempt known");
                // A file must complete before the next one starts.
                if chunk == 0 {
                    if let Some((open, _)) = &reassembly {
                        return Err(format!("{} was still open when {name} started", open));
                    }
                    if bundle_files.contains_key(&name) {
                        return Err(format!("{name} was already transferred"));
                    }
                    let dir = options.root.join(&id).join("bundle");
                    let target = dir.join(&name);
                    let _ = std::fs::remove_file(&target);
                    reassembly = Some((
                        name.clone(),
                        Reassembly::create(target, &name, &sha256, bytes, chunks)
                            .map_err(|e| e.to_string())?,
                    ));
                }
                let (open, re) = reassembly
                    .as_mut()
                    .ok_or("bundle chunk without an open file")?;
                if *open != name {
                    return Err(format!("chunk for {name} while {open} is open"));
                }
                let payload = STANDARD_NO_PAD
                    .decode(&data)
                    .map_err(|e| format!("bundle chunk not base64: {e}"))?;
                re.push(chunk, &payload)?;
                if chunk + 1 == chunks {
                    let (name, re) = reassembly.take().expect("open file");
                    re.finish()?;
                    bundle_files.insert(
                        name.clone(),
                        ArtifactRef {
                            name,
                            sha256,
                            bytes,
                        },
                    );
                }
            }
            Msg::BundleDone {
                attempt: id,
                digest,
            } => {
                let current = attempt.clone().ok_or("BundleDone before any file")?;
                if current != id {
                    return Err(format!("BundleDone for {id} while running {current}"));
                }
                // The digest both sides must agree on, computed over the
                // received file list.
                let computed = artifacts::bundle_digest(&bundle_files);
                let verified = computed == digest;
                let digest_out = digest.clone();
                if !verified {
                    let _ = send(
                        &writer,
                        &Msg::Fault {
                            attempt: Some(id.clone()),
                            message: "the bundle digest does not match the transferred files"
                                .into(),
                        },
                    );
                    return Ok(EXIT_BINDING);
                }
                let mut state = state.take().unwrap_or_else(|| WorkerState {
                    attempt: id.clone(),
                    ..Default::default()
                });
                state.attempt = id.clone();
                state.phase = "bundle".into();
                state.bundle_digest = Some(digest_out.clone());
                state.updated_at = epoch();
                state.save(&options.root)?;
                send(
                    &writer,
                    &Msg::BundleVerified {
                        attempt: id,
                        digest: digest_out,
                    },
                )?;
            }
            Msg::Run {
                attempt: id,
                verifier,
                digest,
                workload,
                baseline,
                gpu_seconds,
                deadline,
                file_max,
                total_max,
            } => {
                let current = attempt.clone().ok_or("Run before any bundle")?;
                if current != id {
                    return Err(format!("Run for {id} while running {current}"));
                }
                let code = execute(
                    options,
                    reader,
                    &writer,
                    &id,
                    &verifier,
                    &digest,
                    &workload,
                    &baseline,
                    gpu_seconds,
                    deadline,
                    (file_max, total_max),
                )?;
                return Ok(code);
            }
            Msg::Cancel {
                attempt: id,
                reason,
            } => {
                let _ = send(
                    &writer,
                    &Msg::Done {
                        attempt: id,
                        outcome: Outcome::Canceled,
                        exit_code: None,
                        gpu_seconds: 0,
                        start_epoch: None,
                        end_epoch: None,
                        error: Some(format!("canceled before the run: {reason}")),
                        artifacts: vec![],
                        leases: vec![],
                    },
                );
                return Ok(EXIT_CANCELED);
            }
            Msg::Ack { note } => {
                if note == "escalate" {
                    return Ok(EXIT_ESCALATE);
                }
            }
            other => {
                return Err(format!("unexpected controller frame {other:?}"));
            }
        }
    }
}

/// Send one frame, treating a closed transport as an error.
fn send(writer: &Arc<Mutex<FrameWriter>>, msg: &Msg) -> Result<(), String> {
    writer
        .lock()
        .map_err(|_| "writer lock poisoned".to_string())?
        .send(msg)
}

/// Beat thread handle: keeps the controller informed while the worker lives.
struct BeatHandle {
    stop: Arc<AtomicBool>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl BeatHandle {
    fn spawn(writer: Arc<Mutex<FrameWriter>>, attempt: String, heartbeat_seconds: u64) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let join = std::thread::spawn(move || {
            let mut seq = 0u64;
            while !thread_stop.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_secs(heartbeat_seconds));
                if thread_stop.load(Ordering::SeqCst) {
                    break;
                }
                let msg = Msg::Beat {
                    attempt: attempt.clone(),
                    seq,
                    at: epoch(),
                };
                seq += 1;
                let sent: Result<(), ()> = writer
                    .lock()
                    .map_err(|_| ())
                    .and_then(|mut w| w.send(&msg).map_err(|_| ()));
                if sent.is_err() {
                    break;
                }
            }
        });
        Self {
            stop,
            join: Some(join),
        }
    }
}

impl Drop for BeatHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

/// What the controller's acknowledgement means for this worker.
enum ReconcileOutcome {
    /// Proceed: a fresh dispatch may follow, or simply wait for work.
    Fresh,
    /// Stop with this exit code.
    Stop(i32),
}

/// The most recently updated durable attempt state under the root, if any.
fn latest_state(root: &Path) -> Option<WorkerState> {
    let mut latest: Option<WorkerState> = None;
    let entries = std::fs::read_dir(root).ok()?;
    for entry in entries.flatten() {
        let Some(state) = WorkerState::load(root, &entry.file_name().to_string_lossy()) else {
            continue;
        };
        let better = match &latest {
            Some(current) => state.updated_at >= current.updated_at,
            None => true,
        };
        if better {
            latest = Some(state);
        }
    }
    latest
}

/// Report remembered state and act on the controller's acknowledgement.
/// Every reconciliation ends with exactly one acknowledgement:
/// `fresh` or `done` continue, `refetch` re-sends durable evidence and
/// stops, anything else escalates to a person. A worker with nothing to
/// remember sends an empty report, so the greeting is never ambiguous.
fn reconcile_reply(
    reader: &mut FrameReader,
    writer: &Arc<Mutex<FrameWriter>>,
    remembered: Option<&WorkerState>,
) -> Result<ReconcileOutcome, String> {
    let report = match remembered {
        Some(loaded) => loaded.reconcile(),
        None => Reconciled::default(),
    };
    send(writer, &Msg::Reconcile { state: report })?;
    let reply = loop {
        match reader.recv()? {
            Some(Msg::Ack { note }) => break note,
            Some(Msg::Done { .. }) => break "done".to_string(),
            Some(other) => {
                return Err(format!("unexpected frame during reconciliation: {other:?}"));
            }
            None => return Ok(ReconcileOutcome::Stop(EXIT_INTERNAL)),
        }
    };
    match reply.as_str() {
        "fresh" | "done" => Ok(ReconcileOutcome::Fresh),
        "refetch" => {
            let Some(loaded) = remembered else {
                // Nothing to refetch: the controller asked for evidence
                // this worker never kept.
                return Ok(ReconcileOutcome::Stop(EXIT_ESCALATE));
            };
            Ok(ReconcileOutcome::Stop(refetch(writer, loaded)?))
        }
        _ => Ok(ReconcileOutcome::Stop(EXIT_ESCALATE)),
    }
}

/// Re-transfer the durable artifacts of a terminal attempt and hand off
/// again, so the controller's evidence becomes complete after a disconnect.
fn refetch(writer: &Arc<Mutex<FrameWriter>>, state: &WorkerState) -> Result<i32, String> {
    if state.phase != "terminal" || state.outcome.is_none() {
        return Ok(EXIT_ESCALATE);
    }
    // A state recorded before artifact paths were stored cannot be
    // refetched honestly; escalate instead of guessing the layout.
    if state.artifact_paths.is_empty() && !state.artifacts.is_empty() {
        return Ok(EXIT_ESCALATE);
    }
    let mut transferred: Vec<ArtifactRef> = vec![];
    for (reference, path) in state.artifacts.iter().zip(&state.artifact_paths) {
        let path = PathBuf::from(path);
        if !path.is_file() {
            return Ok(EXIT_ESCALATE);
        }
        let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
        if artifacts::sha256_hex(&bytes) != reference.sha256 {
            return Ok(EXIT_ESCALATE);
        }
        let chunks = artifacts::chunk_payloads(&bytes, CHUNK);
        for (index, data) in chunks.iter().enumerate() {
            send(
                writer,
                &Msg::Artifact {
                    attempt: state.attempt.clone(),
                    name: reference.name.clone(),
                    sha256: reference.sha256.clone(),
                    bytes: reference.bytes,
                    chunk: index as u32,
                    chunks: chunks.len() as u32,
                    data: data.clone(),
                },
            )?;
        }
        transferred.push(reference.clone());
    }
    let outcome = match state.outcome.as_deref() {
        Some("completed") => Outcome::Completed,
        Some("timeout") => Outcome::Timeout,
        Some("canceled") => Outcome::Canceled,
        _ => Outcome::Failed,
    };
    let code = match outcome {
        Outcome::Completed => 0,
        Outcome::Timeout => EXIT_TIMEOUT,
        Outcome::Canceled => EXIT_CANCELED,
        Outcome::Failed => state.exit_code.unwrap_or(EXIT_INTERNAL),
    };
    send(
        writer,
        &Msg::Done {
            attempt: state.attempt.clone(),
            outcome,
            exit_code: state.exit_code,
            gpu_seconds: state.gpu_seconds.unwrap_or(0),
            start_epoch: state.start_epoch,
            end_epoch: state.end_epoch,
            error: state.error.clone(),
            artifacts: transferred,
            leases: vec![],
        },
    )?;
    Ok(code)
}

/// The measurement run itself: bind, lease, execute, transfer, hand off.
#[allow(clippy::too_many_arguments)]
fn execute(
    options: &Options,
    mut reader: FrameReader,
    writer: &Arc<Mutex<FrameWriter>>,
    attempt: &str,
    verifier: &str,
    digest: &str,
    workload: &str,
    _baseline: &str,
    gpu_seconds: u64,
    deadline: u64,
    // The controller's file and total limits.
    limits: (u64, u64),
) -> Result<i32, String> {
    let job_dir = options.root.join(attempt);
    let job_file = job_dir.join("bundle").join("JOB.json");
    if !job_file.is_file() {
        return Err("the job bundle has no JOB.json".into());
    }
    let payload: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&job_file).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    let identity = payload["contract"]["worker"]
        .as_str()
        .ok_or("Missing worker.")?;
    if payload["id"] != attempt
        || payload["contract"]["verifier_digest"] != digest
        || payload["contract"]["verifier"] != verifier
        || payload["contract"]["gpu_seconds"] != gpu_seconds
        || options
            .worker_id
            .as_deref()
            .is_some_and(|id| id != identity)
    {
        return Err("Run differs from its bound job.".into());
    }
    // OUT_DIR: fresh and empty.
    let out_dir = job_dir.join("out");
    std::fs::create_dir(&out_dir).map_err(|e| format!("Cannot create fresh evidence: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&out_dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| e.to_string())?;
    }

    // Bind the verifier program to its registered digest. Fail closed, with a
    // fault: nothing has run, so the attempt ends as failed.
    let verifiers = options.root.join("verifiers");
    let verifier_path = verifiers.join(verifier);
    if let Err(message) = bind_verifier(&verifiers, verifier, digest) {
        let _ = send(
            writer,
            &Msg::Fault {
                attempt: Some(attempt.into()),
                message,
            },
        );
        return Ok(EXIT_BINDING);
    }
    send(
        writer,
        &Msg::VerifierBound {
            attempt: attempt.into(),
            verifier: verifier.into(),
            digest: digest.into(),
        },
    )?;

    let mut state = WorkerState {
        attempt: attempt.into(),
        phase: "running".into(),
        bundle_digest: WorkerState::load(&options.root, attempt).and_then(|s| s.bundle_digest),
        verifier: Some(verifier.into()),
        verifier_digest: Some(digest.into()),
        gpu_seconds_budget: Some(gpu_seconds),
        updated_at: epoch(),
        ..Default::default()
    };
    state.save(&options.root)?;

    // The leases of the chosen queue: exclusive GPU, then the quiet build
    // ticket. `none` takes no lease; no choice is an error.
    let choice = options
        .queue_bin
        .as_deref()
        .ok_or("No lease queue was chosen: start the worker with --queue <program|search|none>.")?;
    let queue = match choice.to_str() {
        Some("none") => None,
        other => Some(
            QueueLease::locate((other != Some("search")).then_some(choice))
                .map_err(|e| e.to_string())?
                .with_holder(&format!("entropy-fleet-{attempt}")),
        ),
    };
    let flags = Arc::new(RunFlags::default());
    // The control channel is watched from before the first lease wait: a
    // cancel stops a wait or the job, and a lost controller is a disconnect.
    {
        let flags = Arc::clone(&flags);
        std::thread::spawn(move || loop {
            match reader.recv() {
                Ok(Some(Msg::Cancel { .. })) => {
                    flags.canceled.store(true, Ordering::SeqCst);
                }
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => {
                    flags.disconnected.store(true, Ordering::SeqCst);
                    return;
                }
            }
        });
    }
    let stop = {
        let flags = Arc::clone(&flags);
        move || {
            flags.disconnected.load(Ordering::SeqCst)
                || flags.canceled.load(Ordering::SeqCst)
                || epoch().saturating_add(gpu_seconds) > deadline
        }
    };
    let purpose = format!("experiment {attempt} for workload {workload}");
    let max_hold = gpu_seconds.saturating_add(HOLD_MARGIN);
    // The real queue resources, and the evidence label for each: the quiet
    // build ticket is recorded as `build-quiet`, matching the standalone
    // rig's evidence format the report verifier already reads.
    let leases_to_take = [
        ("gpu", "gpu", GPU_WAIT_CAP),
        ("build", "build-quiet", BUILD_WAIT_CAP),
    ];
    let mut held = Held {
        queue: queue.as_ref(),
        tickets: vec![],
    };
    for (resource, label, wait_cap) in leases_to_take {
        let Some(queue) = &queue else {
            break;
        };
        match queue.acquire(
            resource,
            true,
            &purpose,
            max_hold,
            wait_cap,
            &stop,
            |_position, _eta, _reason| {},
        ) {
            Ok(ticket) => {
                // Held before the report, so that a failed send releases it.
                let id = ticket.ticket.clone();
                held.tickets.push(lease::Ticket {
                    resource: label.into(),
                    ticket: ticket.ticket,
                });
                let sent = send(
                    writer,
                    &Msg::Lease {
                        attempt: attempt.into(),
                        resource: label.into(),
                        ticket: id,
                    },
                );
                if sent.is_err() {
                    flags.disconnected.store(true, Ordering::SeqCst);
                    break;
                }
            }
            Err(_) if stop() => break,
            Err(err) => {
                let _ = send(
                    writer,
                    &Msg::Fault {
                        attempt: Some(attempt.into()),
                        message: format!("the {label} lease failed: {err}"),
                    },
                );
                release_held(Some(queue), writer, &mut held.tickets, attempt);
                return Ok(EXIT_INTERNAL);
            }
        }
    }

    // START inside the lease, immediately before dispatch.
    if stop() {
        release_held(queue.as_ref(), writer, &mut held.tickets, attempt);
        let canceled = flags.canceled.load(Ordering::SeqCst);
        if !canceled && !flags.disconnected.load(Ordering::SeqCst) {
            let _ = send(
                writer,
                &Msg::Fault {
                    attempt: Some(attempt.into()),
                    message: "the approval expired during the lease wait".into(),
                },
            );
            return Ok(EXIT_INTERNAL);
        }
        // Nothing ran. Record that first, for a controller that is gone.
        let error = "canceled before the start".to_string();
        state.phase = "terminal".into();
        state.outcome = Some(Outcome::Canceled.as_str().into());
        state.gpu_seconds = Some(0);
        state.error = Some(error.clone());
        state.updated_at = epoch();
        state.save(&options.root)?;
        let _ = send(
            writer,
            &Msg::Done {
                attempt: attempt.into(),
                outcome: Outcome::Canceled,
                exit_code: None,
                gpu_seconds: 0,
                start_epoch: None,
                end_epoch: None,
                error: Some(error),
                artifacts: vec![],
                leases: vec![],
            },
        );
        return Ok(EXIT_CANCELED);
    }
    let start = epoch();
    state.start_epoch = Some(start);
    state.updated_at = start;
    state.save(&options.root)?;
    send(
        writer,
        &Msg::Start {
            attempt: attempt.into(),
            epoch: start,
        },
    )?;

    // Spawn the verifier: one typed invocation with two positional
    // arguments, own process group, dies with the worker. Stdout and stderr
    // are captured in full and streamed as a bounded tail.
    let mut command = std::process::Command::new(&verifier_path);
    command
        .arg(&job_file)
        .arg(&out_dir)
        .current_dir(&job_dir)
        // The measured program must not inherit the fleet secret.
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("TMPDIR", &job_dir)
        .env("HOME", &job_dir)
        .env("ENTROPY_LOOM_WORKER", identity)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    #[cfg(unix)]
    unsafe {
        use std::os::unix::process::CommandExt as _;
        command.pre_exec(|| {
            // Own process group so cancel and timeout stop the whole tree.
            libc::setpgid(0, 0);
            // Die with the worker, no matter how the worker dies.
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
    // The wait for a lease can be long: look at the file again before it runs.
    if let Err(message) = bind_verifier(&verifiers, verifier, digest) {
        release_held(queue.as_ref(), writer, &mut held.tickets, attempt);
        let _ = send(
            writer,
            &Msg::Fault {
                attempt: Some(attempt.into()),
                message,
            },
        );
        return Ok(EXIT_BINDING);
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("verifier spawn failed: {e}"))?;
    flags.job_running.store(true, Ordering::SeqCst);

    // Watchdog: enforce the budget and escalate cancel, timeout, disconnect.
    {
        let flags = Arc::clone(&flags);
        let pid = child.id() as i32;
        std::thread::spawn(move || {
            let deadline_at = Instant::now() + Duration::from_secs(gpu_seconds);
            let mut term_at: Option<Instant> = None;
            while flags.job_running.load(Ordering::SeqCst) {
                if Instant::now() >= deadline_at
                    && !flags.canceled.load(Ordering::SeqCst)
                    && !flags.disconnected.load(Ordering::SeqCst)
                {
                    flags.timed_out.store(true, Ordering::SeqCst);
                }
                let abort = flags.canceled.load(Ordering::SeqCst)
                    || flags.disconnected.load(Ordering::SeqCst)
                    || flags.timed_out.load(Ordering::SeqCst);
                if !abort {
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                }
                let now = Instant::now();
                if term_at.is_none() {
                    term_at = Some(now);
                    #[cfg(unix)]
                    unsafe {
                        libc::kill(-pid, libc::SIGTERM);
                    }
                    #[cfg(not(unix))]
                    let _ = pid;
                }
                if let Some(since) = term_at.map(|t| now.duration_since(t)) {
                    if since >= KILL_GRACE {
                        #[cfg(unix)]
                        unsafe {
                            libc::kill(-pid, libc::SIGKILL);
                        }
                        #[cfg(not(unix))]
                        let _ = pid;
                        break;
                    }
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        });
    }

    // Capture the verifier output in full; stream a bounded tail.
    let log_path = job_dir.join("verifier.log");
    let tail_writer = Arc::clone(writer);
    let tail_attempt = attempt.to_string();
    let tail_flags = Arc::clone(&flags);
    let stdout = child.stdout.take().expect("verifier stdout");
    let stderr = child.stderr.take().expect("verifier stderr");
    let log_path_for_capture = log_path.clone();
    let capture = std::thread::spawn(move || {
        let log = std::sync::Arc::new(std::sync::Mutex::new(
            crate::experiments::private::create(&log_path_for_capture)
                .map_err(|e| e.to_string())?,
        ));
        use std::io::Write;
        let mut tails: Vec<std::thread::JoinHandle<()>> = vec![];
        let pipes: [Box<dyn Read + Send>; 2] = [Box::new(stdout), Box::new(stderr)];
        for mut pipe in pipes {
            let log = Arc::clone(&log);
            let tail_writer = Arc::clone(&tail_writer);
            let tail_attempt = tail_attempt.clone();
            let tail_flags = Arc::clone(&tail_flags);
            tails.push(std::thread::spawn(move || {
                let mut buffer = vec![0u8; 8192];
                loop {
                    if tail_flags.disconnected.load(Ordering::SeqCst) {
                        break;
                    }
                    match pipe.read(&mut buffer) {
                        Ok(0) => break,
                        Ok(n) => {
                            if let Ok(mut file) = log.lock() {
                                let _ = file.write_all(&buffer[..n]);
                            }
                            let text = String::from_utf8_lossy(&buffer[..n]).to_string();
                            let frame = Msg::LogTail {
                                attempt: tail_attempt.clone(),
                                data: text.chars().take(TAIL_FRAME).collect(),
                            };
                            let _: Result<(), ()> = tail_writer
                                .lock()
                                .map_err(|_| ())
                                .and_then(|mut w| w.send(&frame).map_err(|_| ()));
                        }
                        Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
            }));
        }
        for tail in tails {
            let _ = tail.join();
        }
        if let Ok(file) = log.lock() {
            let _ = file.sync_all();
        }
        Ok::<(), String>(())
    });

    let status = child.wait();
    flags.job_running.store(false, Ordering::SeqCst);
    capture
        .join()
        .map_err(|_| "the output capture thread failed".to_string())??;

    let end = epoch();
    // Snapshot the control state right after the job ended: the handoff
    // must not depend on a race with the controller closing the channel.
    let mut disconnected = flags.disconnected.load(Ordering::SeqCst);
    let canceled = flags.canceled.load(Ordering::SeqCst);
    let timed_out = flags.timed_out.load(Ordering::SeqCst) || (deadline > 0 && end > deadline);
    state.end_epoch = Some(end);
    state.updated_at = end;
    state.save(&options.root)?;
    // A lost controller must not stop the lease release or the terminal proof.
    disconnected |= send(
        writer,
        &Msg::End {
            attempt: attempt.into(),
            epoch: end,
        },
    )
    .is_err();

    // Outcome classification: timeout and cancel win over the exit code.
    let exit_code = match &status {
        Ok(status) => status.code().unwrap_or_else(|| 128 + status_signal(status)),
        Err(err) => {
            let _ = send(
                writer,
                &Msg::Fault {
                    attempt: Some(attempt.into()),
                    message: format!("verifier wait failed: {err}"),
                },
            );
            release_held(queue.as_ref(), writer, &mut held.tickets, attempt);
            return Ok(EXIT_INTERNAL);
        }
    };
    let mut used = end.saturating_sub(start);
    if timed_out {
        used = gpu_seconds;
    }
    used = used.min(gpu_seconds);

    // Release the leases in reverse order before the handoff; record them.
    let lease_records: Vec<LeaseRef> = held
        .tickets
        .iter()
        .map(|t| LeaseRef {
            resource: t.resource.clone(),
            ticket: t.ticket.clone(),
        })
        .collect();
    release_held(queue.as_ref(), writer, &mut held.tickets, attempt);

    // Classify the outcome from what actually happened: the measurement's
    // truth is recorded even when the handoff cannot be delivered.
    let report_path = out_dir.join("report.json");
    let mut report_ok = false;
    if std::fs::symlink_metadata(&report_path)
        .is_ok_and(|m| m.is_file() && m.len() <= super::REPORT_MAX)
    {
        let bytes = std::fs::read(&report_path).map_err(|e| e.to_string())?;
        report_ok = serde_json::from_slice::<serde_json::Value>(&bytes).is_ok();
    }
    // Outputs that the controller would refuse end the attempt as failed
    // here: a refused upload would leave its outcome unknown.
    let (plan, refused) = match artifact_plan(&out_dir, &log_path, limits) {
        Ok(plan) => (plan, None),
        Err(reason) => (vec![], Some(reason)),
    };
    let (outcome, code) = if timed_out {
        (Outcome::Timeout, EXIT_TIMEOUT)
    } else if canceled {
        (Outcome::Canceled, EXIT_CANCELED)
    } else if exit_code == 0 && (!report_ok || refused.is_some()) {
        // A measurement without its report is incomplete evidence.
        (Outcome::Failed, EXIT_INTERNAL)
    } else if exit_code != 0 {
        (Outcome::Failed, exit_code)
    } else {
        (Outcome::Completed, 0)
    };

    // The terminal proof goes to disk before a single byte is sent: the
    // evidence survives a transport that dies mid-transfer, and a
    // restarted worker can refetch it by attempt id.
    state.phase = "terminal".into();
    state.outcome = Some(outcome.as_str().into());
    state.exit_code = Some(exit_code);
    state.gpu_seconds = Some(used);
    if outcome == Outcome::Failed && exit_code == 0 {
        state.error = Some("the verifier produced no valid report.json".into());
    }
    if refused.is_some() {
        state.error = refused;
    }
    if disconnected {
        state.error = Some("the controller disconnected before the handoff".into());
    }
    let references: Vec<ArtifactRef> = plan.iter().map(|(_, r)| r.clone()).collect();
    state.artifacts = references.clone();
    // Record where each artifact lives, parallel to the reference list.
    state.artifact_paths = plan
        .iter()
        .map(|(path, _)| path.to_string_lossy().to_string())
        .collect();
    state.updated_at = epoch();
    state.save(&options.root)?;
    if let Some(marker) = &options.proof_marker {
        // The proof is durable now; anyone watching for it may act.
        let _ = std::fs::write(marker, format!("{}\n", state.attempt));
    }
    if disconnected {
        // The controller is gone: no handoff is possible. The proof is
        // durable; a restarted worker reports it and refetches the
        // evidence instead of rerunning the measurement.
        return Ok(EXIT_INTERNAL);
    }

    // Transfer every artifact in full, then hand off. A transfer failure
    // does not erase the proof: it is already recorded above.
    for (path, reference) in &plan {
        transfer_file(writer, attempt, path, reference)?;
    }
    send(
        writer,
        &Msg::Done {
            attempt: attempt.into(),
            outcome,
            exit_code: Some(exit_code),
            gpu_seconds: used,
            start_epoch: Some(start),
            end_epoch: Some(end),
            error: state.error.clone(),
            artifacts: references,
            leases: lease_records,
        },
    )?;
    Ok(code)
}

/// The registered verifier: a regular executable file inside the verifiers
/// directory, with the registered digest.
fn bind_verifier(verifiers: &Path, verifier: &str, digest: &str) -> Result<(), String> {
    let missing = |_| format!("verifier {verifier} is not installed on this worker");
    let directory = verifiers.canonicalize().map_err(missing)?;
    let path = verifiers.join(verifier).canonicalize().map_err(missing)?;
    if !path.starts_with(&directory) {
        return Err(format!(
            "verifier {verifier} is outside the verifiers directory"
        ));
    }
    let meta = std::fs::metadata(&path).map_err(missing)?;
    if !meta.is_file() {
        return Err(format!("verifier {verifier} is not a regular file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return Err(format!("verifier {verifier} is not executable"));
        }
    }
    let actual = registry_sha256(&path)?;
    if actual != digest {
        return Err(format!(
            "verifier digest mismatch: expected {digest}, got {actual}"
        ));
    }
    Ok(())
}

/// The name of the captured stdout and stderr among the artifacts.
const CAPTURE: &str = "captured-output.log";

/// The durable evidence of one finished attempt, in transfer order: the
/// report first, then every accompanying file, then the captured log. It
/// applies the controller's limits, and each entry carries its digest, so the
/// terminal proof can be recorded before anything is sent.
fn artifact_plan(
    out_dir: &Path,
    log_path: &Path,
    (file_max, total_max): (u64, u64),
) -> Result<Vec<(PathBuf, ArtifactRef)>, String> {
    let report_path = out_dir.join("report.json");
    let mut files: Vec<(PathBuf, String)> = vec![];
    match std::fs::symlink_metadata(&report_path) {
        Ok(meta) if !meta.is_file() => return Err("report.json is not a regular file".into()),
        Ok(meta) if meta.len() > super::REPORT_MAX => {
            return Err("report.json exceeds 1 MiB".into())
        }
        Ok(_) => files.push((report_path.clone(), "report.json".into())),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(format!("report.json: {err}")),
    }
    let mut tree: Vec<PathBuf> = vec![];
    collect_files(out_dir, &mut tree)?;
    tree.sort();
    for path in tree {
        if path == report_path {
            continue; // already first
        }
        let name = path
            .strip_prefix(out_dir)
            .map_err(|e| e.to_string())?
            .to_string_lossy()
            // A name is one component: a nested file keeps its path in it.
            .replace(['\\', '/'], "__")
            .replace(char::is_control, "_");
        files.push((path, name));
    }
    if log_path.is_file() {
        files.push((log_path.to_path_buf(), CAPTURE.into()));
    }
    if files.len() > super::MAX_ARTIFACTS {
        return Err(format!(
            "the verifier left more than {} artifacts",
            super::MAX_ARTIFACTS
        ));
    }
    let mut names = std::collections::BTreeSet::new();
    let mut total = 0u64;
    let mut plan = vec![];
    for (path, name) in files {
        if !protocol::component(&name) {
            return Err(format!("an artifact name is longer than 200 bytes: {name}"));
        }
        if !names.insert(name.clone()) {
            return Err(format!("two outputs have the artifact name {name}"));
        }
        let meta = std::fs::symlink_metadata(&path).map_err(|e| format!("{name}: {e}"))?;
        if !meta.is_file() {
            return Err(format!("{name} is not a regular file"));
        }
        if meta.len() > file_max {
            return Err(format!("artifact {name} exceeds the file limit"));
        }
        total = total.saturating_add(meta.len());
        if total > total_max {
            return Err("the artifacts exceed the attempt limit".into());
        }
        let reference = ArtifactRef {
            sha256: registry_sha256(&path)?,
            bytes: meta.len(),
            name,
        };
        plan.push((path, reference));
    }
    Ok(plan)
}

#[cfg(unix)]
fn status_signal(status: &std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt as _;
    status.signal().map(|s| 128 + s).unwrap_or(1)
}

#[cfg(not(unix))]
fn status_signal(_status: &std::process::ExitStatus) -> i32 {
    1
}

/// The lease tickets of one run. A ticket that is still held when the run ends,
/// on any path, is released.
struct Held<'a> {
    queue: Option<&'a QueueLease>,
    tickets: Vec<lease::Ticket>,
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        while let Some(ticket) = self.tickets.pop() {
            if let Some(queue) = self.queue {
                let _ = queue.release(&ticket);
            }
        }
    }
}

fn release_held(
    queue: Option<&QueueLease>,
    writer: &Arc<Mutex<FrameWriter>>,
    held: &mut Vec<lease::Ticket>,
    attempt: &str,
) {
    while let Some(ticket) = held.pop() {
        if let Some(queue) = queue {
            let _ = queue.release(&ticket);
        }
        let _ = send(
            writer,
            &Msg::LeaseReleased {
                attempt: attempt.into(),
                resource: ticket.resource.clone(),
                ticket: ticket.ticket.clone(),
            },
        );
    }
}

/// Transfer one file in full, chunk by chunk, sealed by its digest.
fn transfer_file(
    writer: &Arc<Mutex<FrameWriter>>,
    attempt: &str,
    path: &Path,
    reference: &ArtifactRef,
) -> Result<(), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", reference.name))?;
    if bytes.len() as u64 != reference.bytes {
        return Err(format!(
            "{} changed size after its proof was recorded",
            reference.name
        ));
    }
    let chunks = artifacts::chunk_payloads(&bytes, CHUNK);
    for (index, data) in chunks.iter().enumerate() {
        send(
            writer,
            &Msg::Artifact {
                attempt: attempt.into(),
                name: reference.name.clone(),
                sha256: reference.sha256.clone(),
                bytes: reference.bytes,
                chunk: index as u32,
                chunks: chunks.len() as u32,
                data: data.clone(),
            },
        )?;
    }
    Ok(())
}

fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    if !dir.is_dir() {
        return Ok(());
    }
    for entry in std::fs::read_dir(dir).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(|e| e.to_string())?;
        if file_type.is_dir() {
            collect_files(&path, out)?;
        } else if file_type.is_file() {
            out.push(path);
        }
    }
    Ok(())
}

fn registry_sha256(path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(artifacts::sha256_hex(&bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_state_recorded_under_its_own_name_is_remembered() {
        let root = crate::types::scratch_root().join(format!("latest-{}", uuid::Uuid::new_v4()));
        for (dir, attempt, at) in [("a1", "a1", 1), ("workspace", "a2", 9)] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
            let state = WorkerState {
                attempt: attempt.into(),
                phase: "terminal".into(),
                updated_at: at,
                ..Default::default()
            };
            std::fs::write(
                root.join(dir).join("state.json"),
                serde_json::to_vec(&state).unwrap(),
            )
            .unwrap();
        }
        assert_eq!(latest_state(&root).unwrap().attempt, "a1");
    }

    #[test]
    fn an_explicit_root_needs_no_default() {
        let argv: Vec<String> = ["--transport", "ssh", "--attempt", "a1", "--root", "/x"]
            .map(String::from)
            .into();
        let options = options_from_argv_with_env(&argv, |_| None).unwrap();
        assert_eq!(options.root, PathBuf::from("/x"));
    }

    #[test]
    fn argv_parsing_is_typed_and_fail_closed() {
        let token = "t".repeat(32);
        let with_env_token = |key: &str| (key == TOKEN_ENV).then(|| token.clone());
        let outbound_argv: Vec<String> = vec![
            "--transport".into(),
            "outbound".into(),
            "--endpoint".into(),
            "unix:/run/entropy/inbound.sock".into(),
            "--worker-id".into(),
            "frame-out".into(),
            "--root".into(),
            "/arboretum/entropy-fleet".into(),
        ];

        // The secret comes from the environment, never from argv.
        let options = options_from_argv_with_env(&outbound_argv, with_env_token)
            .expect("valid outbound options");
        assert_eq!(options.transport, TransportMode::Outbound);
        assert!(
            options.attempt.is_none(),
            "outbound learns the attempt from frames"
        );
        assert_eq!(options.token.as_deref(), Some(token.as_str()));

        // --token is refused outright: the secret never rides in argv.
        let mut token_argv = outbound_argv.clone();
        token_argv.extend(["--token".into(), token.clone()]);
        assert!(
            options_from_argv_with_env(&token_argv, |_| None).is_err(),
            "--token must be refused"
        );
        // A missing or short environment secret fails closed.
        assert!(
            options_from_argv_with_env(&outbound_argv, |_| None).is_err(),
            "a missing environment secret must fail closed"
        );
        assert!(
            options_from_argv_with_env(&outbound_argv, |key: &str| (key == TOKEN_ENV)
                .then(|| "short".to_string()))
            .is_err(),
            "a short environment secret must fail closed"
        );

        let options = options_from_argv_with_env(
            &[
                "--transport".into(),
                "ssh".into(),
                "--attempt".into(),
                "attempt-1".into(),
                "--root".into(),
                "/arboretum/entropy-fleet/attempt-1".into(),
                "--proof-marker".into(),
                "/arboretum/entropy-fleet/proof-1".into(),
            ],
            |_| None,
        )
        .expect("valid ssh options");
        assert_eq!(options.transport, TransportMode::Ssh);
        assert_eq!(options.attempt.as_deref(), Some("attempt-1"));
        assert_eq!(
            options.proof_marker.as_deref(),
            Some(Path::new("/arboretum/entropy-fleet/proof-1"))
        );

        // Missing pieces and unsafe values fail closed. Unsafe attempt ids
        // (including "." and "..") are refused before any path is built.
        assert!(
            options_from_argv_with_env(&["--transport".into(), "ssh".into()], |_| None).is_err()
        );
        for bad_id in ["bad id;rm", ".", "..", "a/b", ""] {
            assert!(
                options_from_argv_with_env(
                    &[
                        "--transport".into(),
                        "ssh".into(),
                        "--attempt".into(),
                        bad_id.into()
                    ],
                    |_| None
                )
                .is_err(),
                "attempt id {bad_id:?} must be refused"
            );
        }
        let bad: Vec<String> = ["--transport", "ssh", "--attempt", "a1", "--heartbeat", "1"]
            .map(String::from)
            .to_vec();
        assert!(options_from_argv_with_env(&bad, |_| None).is_err());
        assert!(
            options_from_argv_with_env(&["--transport".into(), "carrier".into()], |_| None)
                .is_err()
        );
        assert!(options_from_argv_with_env(&["--surprise".into(), "x".into()], |_| None).is_err());
    }

    #[test]
    fn worker_state_roundtrips_for_reconciliation() {
        let dir = std::env::temp_dir().join(format!(
            "entropy-fleet-worker-{}-{:?}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(dir.join("a1")).expect("dir");
        let state = WorkerState {
            attempt: "a1".into(),
            phase: "terminal".into(),
            outcome: Some("completed".into()),
            exit_code: Some(0),
            gpu_seconds: Some(3),
            start_epoch: Some(100),
            end_epoch: Some(103),
            artifacts: vec![ArtifactRef {
                name: "report.json".into(),
                sha256: "a".repeat(64),
                bytes: 2,
            }],
            artifact_paths: vec![dir
                .join("a1")
                .join("out")
                .join("report.json")
                .to_string_lossy()
                .to_string()],
            updated_at: 104,
            ..Default::default()
        };
        state.save(&dir).expect("save");
        let loaded = WorkerState::load(&dir, "a1").expect("load");
        assert_eq!(loaded.attempt, "a1");
        assert_eq!(loaded.outcome.as_deref(), Some("completed"));
        assert_eq!(
            loaded.artifact_paths.len(),
            1,
            "refetch paths survive a restart"
        );
        let reconciled = loaded.reconcile();
        assert!(reconciled.is_terminal());
        assert_eq!(reconciled.gpu_seconds, Some(3));
        assert!(WorkerState::load(&dir, "missing").is_none());
    }
}
