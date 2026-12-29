//! Remote tool bridge for SSH card runs (t_4fe70d60).
//!
//! A card whose project is enrolled on an SSH remote has no local checkout:
//! the model loop, policy and permissions stay on the controller, but every
//! workspace tool must execute on the remote host through the helper protocol.
//! [`SshBridge`] is that translation layer. It owns one helper client (the
//! cached session for the project, so no competing channel is opened), routes
//! the supported workspace tools to the protocol, and fails closed for anything
//! it cannot run remotely. There is never a local fallback.
//!
//! ## Isolation
//!
//! The first remote operation ensures a per-card detached worktree by starting
//! one bootstrap job; the helper's job registry reuses that worktree for every
//! later job of the same card. File tools (`read`, `attributed_edit`) select
//! the worktree as their root, so edits land in the isolated worktree and never
//! touch the shared checkout. Command and test tools start jobs against the
//! project root, which the registry runs inside the same worktree.
//!
//! ## Effects and recovery
//!
//! Every started job records its effect key and job handle. A disconnect inside
//! the five-minute jobs grace is recovered by reconciling each pending effect:
//! an outcome that is still `running` after the helper restarted is unknown and
//! must block the card, never replay. Cancellation cancels the live job before
//! the run gives up.

use crate::remote_helper::jobs::{JobLaunch, JobOptions, JobState, JobStatus};
use crate::remote_helper::{Client, HelperError};
use crate::tools::{ToolError, ToolResult};
use crate::types::Revision;
use crate::workspace::Workspace;
use base64::Engine;
use serde_json::Value;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The typed helper client the bridge drives, matching the session manager's
/// channel type (`server/ssh_workspace.rs`).
pub(crate) type BridgeClient = Client<Box<dyn Read + Send>, Box<dyn Write + Send>>;

/// How long one command/test job may run before the bridge gives up on it.
const JOB_TIMEOUT: Duration = Duration::from_secs(300);
/// Poll interval while a job runs.
const POLL_INTERVAL: Duration = Duration::from_millis(50);
/// Largest output the bridge returns from one job (the helper already bounds its
/// tail; this mirrors that bound).
const MAX_OUTPUT: usize = 256 * 1024;

/// Map a sandbox confinement mode to its protocol string.
fn mode_str(mode: crate::sandbox::Mode) -> &'static str {
    match mode {
        crate::sandbox::Mode::Required => "required",
        crate::sandbox::Mode::BestEffort => "best_effort",
        crate::sandbox::Mode::Off => "off",
    }
}

/// Map a sandbox network policy to its protocol string.
fn network_str(network: crate::sandbox::Network) -> &'static str {
    match network {
        crate::sandbox::Network::Host => "host",
        crate::sandbox::Network::None => "none",
    }
}

fn io(err: HelperError) -> ToolError {
    ToolError::Io(err.to_string())
}

/// The remote tool bridge for one card run. Shared across the run's tool
/// threads; every protocol call serialises on the client mutex because the
/// helper serves one outstanding request per connection.
#[doc(hidden)]
pub struct SshBridge {
    client: Mutex<Option<BridgeClient>>,
    broken: AtomicBool,
    card: String,
    /// The enrolled remote checkout directory the project root is selected from.
    project_directory: String,
    /// Opaque handles from `root.select`, filled lazily.
    project_root: Mutex<Option<String>>,
    worktree: Mutex<Option<String>>,
    worktree_path: Mutex<Option<String>>,
    /// effect_key -> job handle, for reconciliation after a disconnect.
    effects: Mutex<HashMap<String, String>>,
    /// A unique suffix per command invocation so two legitimate runs of the same
    /// command are distinct effects and never replay one another.
    sequence: AtomicU64,
    mode: &'static str,
    network: &'static str,
    /// Attribution sink for remote edits; `None` in tests that only check the
    /// remote file state.
    workspace: Option<Arc<Workspace>>,
    card_id: String,
    owner: String,
    cancellation: Option<crate::subagents::Cancellation>,
    /// True once the bootstrap job has created and selected the worktree.
    ready: Mutex<bool>,
}

impl SshBridge {
    /// Build a bridge over an already-handshaken client for one card.
    pub(crate) fn new(
        client: BridgeClient,
        card: &str,
        project_directory: &str,
        settings: &crate::sandbox::ProjectSettings,
        workspace: Option<Arc<Workspace>>,
        card_id: &str,
        owner: &str,
        cancellation: Option<crate::subagents::Cancellation>,
    ) -> Self {
        Self {
            client: Mutex::new(Some(client)),
            broken: AtomicBool::new(false),
            card: card.to_string(),
            project_directory: project_directory.to_string(),
            project_root: Mutex::new(None),
            worktree: Mutex::new(None),
            worktree_path: Mutex::new(None),
            effects: Mutex::new(HashMap::new()),
            sequence: AtomicU64::new(0),
            mode: mode_str(settings.sandbox.mode),
            network: network_str(settings.sandbox.network),
            workspace,
            card_id: card_id.to_string(),
            owner: owner.to_string(),
            cancellation,
            ready: Mutex::new(false),
        }
    }

    fn note_helper_error(&self, err: HelperError) -> ToolError {
        if err.code == "io" {
            self.broken.store(true, Ordering::SeqCst);
        }
        io(err)
    }

    fn with_client<T>(
        &self,
        f: impl FnOnce(&mut BridgeClient) -> Result<T, HelperError>,
    ) -> Result<T, HelperError> {
        let mut guard = self.client.lock().unwrap_or_else(|err| err.into_inner());
        let client = guard.as_mut().ok_or_else(|| HelperError {
            code: "io".to_string(),
            message: "the SSH helper session has been closed".to_string(),
        })?;
        let outcome = f(client);
        if matches!(&outcome, Err(err) if err.code == "io") {
            self.broken.store(true, Ordering::SeqCst);
        }
        outcome
    }

    /// True when the underlying SSH channel experienced a transport I/O failure.
    pub(crate) fn is_broken(&self) -> bool {
        self.broken.load(Ordering::SeqCst)
    }

    /// Remote path of the per-card detached worktree, once bootstrapped.
    pub(crate) fn worktree_path(&self) -> Option<String> {
        self.worktree_path
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clone()
    }

    /// Reclaim the underlying helper client so the session cache can reuse it
    /// after the card run finishes.
    pub(crate) fn take_client(&self) -> Option<BridgeClient> {
        self.client
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .take()
    }

    /// True for every tool that touches the workspace and is therefore managed
    /// remotely when a bridge is present. Supported tools run; the rest are
    /// refused honestly instead of falling back to the local filesystem.
    pub(crate) fn handles(&self, tool: &str) -> bool {
        matches!(
            tool,
            "read"
                | "glob"
                | "grep"
                | "ast"
                | "symbol_navigation"
                | "repo_map"
                | "diagnostics"
                | "attributed_edit"
                | "managed_shell"
                | "resource_run"
                | "tests"
                | "git_status"
                | "git_diff"
                | "terminal"
        )
    }

    fn options(&self) -> JobOptions {
        JobOptions {
            timeout_ms: Some(JOB_TIMEOUT.as_millis() as u64),
            mode: Some(self.mode.to_string()),
            network: Some(self.network.to_string()),
            base: None,
        }
    }

    fn stopped(&self) -> Option<String> {
        self.cancellation
            .as_ref()
            .filter(|token| token.stopped())
            .and_then(|token| token.reason().map(str::to_owned))
    }

    /// Ensure the project root and the per-card worktree exist and are
    /// selected. Idempotent: later calls are cheap no-ops.
    fn ensure_ready(&self) -> Result<(), ToolError> {
        if *self.ready.lock().unwrap_or_else(|err| err.into_inner()) {
            return Ok(());
        }
        // Select the enrolled checkout once.
        let project_root = {
            let directory = self.project_directory.clone();
            let selection = self
                .with_client(|client| client.select_root(&directory))
                .map_err(|err| self.note_helper_error(err))?;
            if !selection.checkout {
                return Err(ToolError::Workspace(format!(
                    "the remote directory {directory} is not a git checkout"
                )));
            }
            selection.root
        };
        *self
            .project_root
            .lock()
            .unwrap_or_else(|err| err.into_inner()) = Some(project_root.clone());
        // One bootstrap job creates the per-card worktree; the helper reuses it
        // for every later job of this card.
        let launch = self.start_job("/bin/true", &[], false)?;
        let worktree_path = launch.worktree.ok_or_else(|| {
            ToolError::Workspace("the helper did not report a worktree".to_string())
        })?;
        let worktree = self
            .with_client(|client| client.select_root(&worktree_path))
            .map_err(|err| self.note_helper_error(err))?
            .root;
        *self
            .worktree_path
            .lock()
            .unwrap_or_else(|err| err.into_inner()) = Some(worktree_path);
        *self.worktree.lock().unwrap_or_else(|err| err.into_inner()) = Some(worktree);
        *self.ready.lock().unwrap_or_else(|err| err.into_inner()) = true;
        Ok(())
    }

    /// Start one job against the project root (the registry runs it inside the
    /// card worktree) and poll it to a terminal state, honouring cancellation.
    /// Returns the decoded bounded output and the terminal status.
    fn run_job(&self, program: &str, args: &[String]) -> Result<(JobStatus, String), ToolError> {
        self.ensure_ready()?;
        let launch = self.start_job(program, args, true)?;
        let job = launch
            .job
            .ok_or_else(|| ToolError::Workspace("the job is no longer live".to_string()))?;
        let project_root = self
            .project_root
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clone()
            .ok_or_else(|| ToolError::Workspace("no project root".to_string()))?;
        let deadline = Instant::now() + JOB_TIMEOUT;
        let mut status;
        loop {
            if let Some(reason) = self.stopped() {
                let _ = self.cancel_job(&job, &project_root);
                return Err(ToolError::Interrupted(Box::leak(reason.into_boxed_str())));
            }
            status = self
                .with_client(|client| client.job_status(&project_root, &job))
                .map_err(|err| self.note_helper_error(err))?;
            if status.state != JobState::Running {
                break;
            }
            if Instant::now() >= deadline {
                let _ = self.cancel_job(&job, &project_root);
                return Err(ToolError::Io(
                    "the remote job exceeded the wall-clock cap".to_string(),
                ));
            }
            std::thread::sleep(POLL_INTERVAL);
        }
        let output = decode_tail(&status.output, status.truncated);
        Ok((status, output))
    }

    fn start_job(
        &self,
        program: &str,
        args: &[String],
        record: bool,
    ) -> Result<JobLaunch, ToolError> {
        let project_root = self
            .project_root
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clone()
            .ok_or_else(|| ToolError::Workspace("no project root".to_string()))?;
        let options = self.options();
        let launch = self
            .with_client(|client| {
                client.job_start(&project_root, &self.card, program, args, &options)
            })
            .map_err(|err| self.note_helper_error(err))?;
        if record {
            self.effects
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .insert(
                    launch.effect_key.clone(),
                    launch.job.clone().unwrap_or_default(),
                );
        }
        Ok(launch)
    }

    fn cancel_job(&self, job: &str, project_root: &str) -> Result<(), HelperError> {
        self.with_client(|client| client.job_cancel(project_root, job))
    }

    /// Read one file from the worktree, returning its text and revision.
    fn read_remote(&self, path: &str) -> Result<(String, Revision), ToolError> {
        self.ensure_ready()?;
        let worktree = self
            .worktree
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clone()
            .ok_or_else(|| ToolError::Workspace("no worktree".to_string()))?;
        let read = self
            .with_client(|client| client.read_file(&worktree, path))
            .map_err(|err| self.note_helper_error(err))?;
        Ok((read.text, read.version))
    }

    /// Dispatch one workspace tool remotely. Supported tools run; anything else
    /// in the managed set is refused honestly (no local fallback).
    pub(crate) fn call(&self, tool: &str, args: &Value) -> Result<ToolResult, ToolError> {
        match tool {
            "read" => self.tool_read(args),
            "attributed_edit" => self.tool_edit(args),
            "managed_shell" | "tests" => self.tool_shell(args),
            "git_status" => self.tool_git_status(),
            "git_diff" => self.tool_git_diff(),
            other => Err(ToolError::Workspace(format!(
                "{other} is not available on an SSH remote; the controller runs it remotely or not at all"
            ))),
        }
    }

    fn tool_read(&self, args: &Value) -> Result<ToolResult, ToolError> {
        let path = arg_str(args, "path")?;
        let (text, _revision) = self.read_remote(path)?;
        // Bounded, line-numbered view matching the local read tool's shape.
        let total = text.lines().count();
        let offset = args["offset"].as_u64().unwrap_or(0) as usize;
        let limit = args["limit"]
            .as_u64()
            .map(|value| value.clamp(1, 2000) as usize)
            .unwrap_or(2000);
        let start = offset.min(total);
        let end = (start + limit).min(total);
        let mut out = String::new();
        for (index, line) in text.lines().enumerate().skip(start).take(end - start) {
            out.push_str(&format!("{:>6}\t{}\n", index + 1, line));
        }
        if out.is_empty() {
            out.push_str(&format!(
                "{path} has {total} lines; nothing at offset {start}\n"
            ));
        } else if end < total {
            out.push_str(&format!(
                "[{start}-{end} of {total} lines] continue with offset {end}\n"
            ));
        } else {
            out.push_str(&format!("[{start}-{end} of {total} lines] (end of file)\n"));
        }
        Ok(ToolResult {
            output: out,
            log_handle: None,
            revision: None,
        })
    }

    fn tool_edit(&self, args: &Value) -> Result<ToolResult, ToolError> {
        let path = arg_str(args, "path")?;
        let (current, base_revision) = self.read_remote(path)?;
        let edited = if let Some(old) = args["old_string"].as_str() {
            if old.is_empty() {
                return Err(ToolError::BadArguments(
                    "old_string must not be empty; use after to replace the entire file".into(),
                ));
            }
            let new = args["new_string"].as_str().ok_or_else(|| {
                ToolError::BadArguments("new_string is required when old_string is given".into())
            })?;
            let occurrences = current.matches(old).count();
            if occurrences == 0 {
                return Err(ToolError::Workspace(format!(
                    "old_string was not found in {path}"
                )));
            }
            if occurrences > 1 && !args["replace_all"].as_bool().unwrap_or(false) {
                return Err(ToolError::Workspace(format!(
                    "old_string matched {occurrences} times in {path}; give more context or replace_all"
                )));
            }
            if args["replace_all"].as_bool().unwrap_or(false) {
                current.replace(old, new)
            } else {
                current.replacen(old, new, 1)
            }
        } else if let Some(after) = args["after"].as_str() {
            after.to_string()
        } else {
            return Err(ToolError::BadArguments(
                "provide old_string/new_string or after".to_string(),
            ));
        };
        if edited == current {
            return Err(ToolError::Workspace("the edit changes nothing".to_string()));
        }
        // Save with the version guard, then record attribution in memory.
        {
            self.ensure_ready()?;
            let worktree = self
                .worktree
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .clone()
                .ok_or_else(|| ToolError::Workspace("no worktree".to_string()))?;
            self.with_client(|client| client.save_file(&worktree, path, &base_revision, &edited))
                .map_err(|err| {
                    if err.code == "io" {
                        self.broken.store(true, Ordering::SeqCst);
                    }
                    map_conflict(err)
                })?;
        }
        let mut result = ToolResult {
            output: format!("recorded remote edit of {path}"),
            log_handle: None,
            revision: None,
        };
        if let Some(workspace) = &self.workspace {
            match workspace.record_remote(&self.card_id, path, &self.owner, &edited, &base_revision)
            {
                Ok(delta) => {
                    result.output = format!(
                        "recorded {} at revision {}\n(remote worktree edit)",
                        delta.path, delta.result_revision
                    );
                    result.revision = Some(delta.result_revision);
                }
                Err(err) => return Err(ToolError::Workspace(err.to_string())),
            }
        }
        Ok(result)
    }

    fn tool_shell(&self, args: &Value) -> Result<ToolResult, ToolError> {
        let command = arg_str(args, "command")?;
        // A per-invocation no-op line keeps each run a distinct effect key.
        let seq = self.sequence.fetch_add(1, Ordering::Relaxed);
        let script = format!("{command}\n: entropy-remote-seq-{seq}");
        let (status, output) = self.run_job("/bin/sh", &["-c".to_string(), script])?;
        let mut out = output;
        if out.len() > MAX_OUTPUT {
            out.truncate(MAX_OUTPUT);
            out.push_str("\n[output truncated]");
        }
        let notice = match status.state {
            JobState::Succeeded => String::new(),
            JobState::Failed | JobState::TimedOut | JobState::Cancelled => format!(
                "\n[remote job {:?} exit {:?}]",
                status.state, status.exit_code
            ),
            JobState::Running => "\n[remote job still running]".to_string(),
        };
        Ok(ToolResult {
            output: format!("{out}{notice}"),
            log_handle: None,
            revision: None,
        })
    }

    fn tool_git_status(&self) -> Result<ToolResult, ToolError> {
        self.ensure_ready()?;
        let worktree = self
            .worktree
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clone()
            .ok_or_else(|| ToolError::Workspace("no worktree".to_string()))?;
        let status = self
            .with_client(|client| client.git_status(&worktree))
            .map_err(|err| self.note_helper_error(err))?;
        Ok(ToolResult {
            output: serde_json::to_string_pretty(&status).unwrap_or_default(),
            log_handle: None,
            revision: None,
        })
    }

    fn tool_git_diff(&self) -> Result<ToolResult, ToolError> {
        let (_status, output) = self.run_job("git", &["diff".to_string()])?;
        Ok(ToolResult {
            output: if output.trim().is_empty() {
                "(no changes)".to_string()
            } else {
                output
            },
            log_handle: None,
            revision: None,
        })
    }

    /// The effect keys started so far, for reconciliation after a disconnect.
    pub(crate) fn pending_effects(&self) -> Vec<String> {
        self.effects
            .lock()
            .map(|effects| effects.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// Run one verification command inside the card's remote worktree.
    pub(crate) fn run_verification(
        &self,
        command: &str,
    ) -> Result<(crate::verifier::CheckOutcome, String), ToolError> {
        let seq = self.sequence.fetch_add(1, Ordering::Relaxed);
        let script = format!("{command}\n: entropy-remote-verify-{seq}");
        let (status, output) = self.run_job("/bin/sh", &["-c".to_string(), script])?;
        let outcome = match status.state {
            JobState::Succeeded => crate::verifier::CheckOutcome::Passed,
            _ => crate::verifier::CheckOutcome::Failed,
        };
        Ok((outcome, output))
    }

    /// Reconcile every pending effect recorded during this run; returns any
    /// effect keys whose outcome is unknown (still running after a helper
    /// restart) so the caller blocks the card instead of replaying.
    pub(crate) fn reconcile_unknown_effects(&self) -> Result<Vec<String>, ToolError> {
        let mut unknown = Vec::new();
        for key in self.pending_effects() {
            if !self.reconcile(&key)? {
                unknown.push(key);
            }
        }
        Ok(unknown)
    }

    /// Reconcile one effect key against the helper's durable ledger. Returns
    /// `true` when the outcome is known (terminal) and `false` when it is
    /// unknown (still running after a restart), which must block the card.
    pub(crate) fn reconcile(&self, effect_key: &str) -> Result<bool, ToolError> {
        self.ensure_ready()?;
        let project_root = self
            .project_root
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clone()
            .ok_or_else(|| ToolError::Workspace("no project root".to_string()))?;
        let report = self
            .with_client(|client| client.job_reconcile(&project_root, effect_key))
            .map_err(|err| self.note_helper_error(err))?;
        if !report.found {
            // The effect never reached the helper: safe to treat as not run.
            return Ok(true);
        }
        match report.state {
            Some(JobState::Running) if !report.live => Ok(false),
            Some(_) => Ok(true),
            None => Ok(true),
        }
    }
}

fn arg_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, ToolError> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::BadArguments(format!("missing string '{key}'")))
}

/// A stale version guard is the model's mistake to correct: recoverable.
fn map_conflict(err: HelperError) -> ToolError {
    if err.code == "conflict" {
        ToolError::Workspace(format!(
            "the remote file changed since it was read; reload before saving: {}",
            err.message
        ))
    } else {
        ToolError::Io(err.to_string())
    }
}

fn decode_tail(encoded: &str, truncated: bool) -> String {
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .unwrap_or_default();
    let mut text = String::from_utf8_lossy(&decoded).into_owned();
    if truncated {
        text.push_str("\n[output truncated by the helper]");
    }
    text
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::remote_helper::HelperServer;
    use serde_json::json;
    use std::os::unix::net::UnixStream;
    use std::process::Command;

    fn connected_client(stream: UnixStream) -> BridgeClient {
        let mut client = BridgeClient::new(Box::new(stream.try_clone().unwrap()), Box::new(stream));
        client.hello().unwrap();
        client
    }

    fn git(dir: &std::path::Path, args: &[&str]) {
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

    /// A one-commit repository plus a connected helper server over a socket
    /// pair, so the bridge runs against real disposable fixtures.
    fn fixture(tag: &str) -> (SshBridge, std::path::PathBuf, std::thread::JoinHandle<()>) {
        let dir = std::env::temp_dir().join(format!("entropy-ssh-bridge-{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-b", "main", "."]);
        git(&dir, &["config", "user.name", "Entropy Test"]);
        git(&dir, &["config", "user.email", "test@example.com"]);
        std::fs::write(dir.join("app.txt"), "first\n").unwrap();
        git(&dir, &["add", "app.txt"]);
        git(&dir, &["commit", "-m", "first"]);

        let (client_side, mut server_side) = UnixStream::pair().unwrap();
        let handle = std::thread::spawn(move || {
            let mut reader = server_side.try_clone().unwrap();
            let mut server = HelperServer::new();
            server.serve(&mut reader, &mut server_side);
        });
        let client = connected_client(client_side);
        let settings = crate::sandbox::ProjectSettings::default();
        // Mode off: the test host need not have bwrap, and the bridge must not
        // depend on confinement to prove routing.
        let mut settings = settings;
        settings.sandbox.mode = crate::sandbox::Mode::Off;
        let bridge = SshBridge::new(
            client,
            "t_bridge01",
            dir.to_str().unwrap(),
            &settings,
            None,
            "t_bridge01",
            "worker",
            None,
        );
        (bridge, dir, handle)
    }

    #[test]
    fn the_bridge_runs_read_edit_and_shell_in_an_isolated_worktree() {
        let (bridge, dir, _server) = fixture("basic");
        // Read the committed file through the worktree.
        let read = bridge
            .call("read", &json!({"path": "app.txt"}))
            .expect("read works remotely");
        assert!(read.output.contains("first"), "{}", read.output);

        // Edit it remotely; the shared checkout must stay clean.
        let edit = bridge
            .call(
                "attributed_edit",
                &json!({
                    "path": "app.txt",
                    "old_string": "first",
                    "new_string": "second"
                }),
            )
            .expect("edit works remotely");
        assert!(edit.output.contains("recorded"), "{}", edit.output);
        let shared = String::from_utf8(
            Command::new("git")
                .args(["-C", dir.to_str().unwrap(), "show", "HEAD:app.txt"])
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap();
        assert_eq!(
            shared.trim(),
            "first",
            "the shared checkout must not change"
        );

        // Run a command remotely; it executes in the worktree.
        let shell = bridge
            .call("managed_shell", &json!({"command": "cat app.txt"}))
            .expect("shell works remotely");
        assert!(shell.output.contains("second"), "{}", shell.output);
    }

    #[test]
    fn unsupported_tools_fail_closed_without_a_local_fallback() {
        let (bridge, _dir, _server) = fixture("failclosed");
        let err = bridge
            .call("grep", &json!({"pattern": "x"}))
            .expect_err("grep must be refused on a remote");
        assert!(err.to_string().contains("not available"), "{err}");
    }

    /// A durable helper server: the ledger survives a "restart" because it is
    /// the persisted file the registry loads.
    fn durable_fixture(
        tag: &str,
        ledger: &str,
    ) -> (SshBridge, std::path::PathBuf, std::thread::JoinHandle<()>) {
        let dir = std::env::temp_dir().join(format!("entropy-ssh-bridge-{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("jobs-ledger.json"), ledger).unwrap();
        let repo = std::env::temp_dir().join(format!("entropy-ssh-bridge-{tag}-repo"));
        let _ = std::fs::remove_dir_all(&repo);
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-b", "main", "."]);
        git(&repo, &["config", "user.name", "Entropy Test"]);
        git(&repo, &["config", "user.email", "test@example.com"]);
        std::fs::write(repo.join("app.txt"), "first\n").unwrap();
        git(&repo, &["add", "app.txt"]);
        git(&repo, &["commit", "-m", "first"]);

        let registry = crate::remote_helper::jobs::Registry::open(&dir).unwrap();
        let (client_side, mut server_side) = UnixStream::pair().unwrap();
        let handle = std::thread::spawn(move || {
            let mut reader = server_side.try_clone().unwrap();
            let mut server = HelperServer::with_jobs(registry);
            server.serve(&mut reader, &mut server_side);
        });
        let client = connected_client(client_side);
        let mut settings = crate::sandbox::ProjectSettings::default();
        settings.sandbox.mode = crate::sandbox::Mode::Off;
        let bridge = SshBridge::new(
            client,
            "t_bridge01",
            repo.to_str().unwrap(),
            &settings,
            None,
            "t_bridge01",
            "worker",
            None,
        );
        (bridge, dir, handle)
    }

    #[test]
    fn an_unknown_effect_blocks_and_a_known_one_does_not() {
        let ledger = json!([{
            "effect_key": "unknown-effect",
            "card": "t_bridge01",
            "root": "/repo",
            "program": "/bin/true",
            "args": [],
            "mode": "off",
            "network": "none",
            "timeout_ms": 300000,
            "state": "running",
            "exit_code": null,
            "created_at": 1,
            "updated_at": 1,
        }])
        .to_string();
        let (bridge, _dir, _server) = durable_fixture("unknown-effect", &ledger);
        // A persisted running entry is unknown: it must block, never replay.
        assert!(!bridge.reconcile("unknown-effect").expect("reconcile works"));
        // A key the ledger never saw is known-not-run.
        assert!(bridge.reconcile("never-seen").expect("reconcile works"));
    }

    #[test]
    fn cancellation_cancels_the_live_job_and_interrupts_the_tool() {
        let (bridge_owned, _dir, _server) = {
            let (bridge, dir, handle) = fixture("cancel");
            (bridge, dir, handle)
        };
        // The fixture bridge has no cancellation; rebuild one with a controlled
        // token so the test can flip the stop flag while the job runs.
        let dir = std::env::temp_dir().join("entropy-ssh-bridge-cancel");
        let (client_side, mut server_side) = UnixStream::pair().unwrap();
        let server = std::thread::spawn(move || {
            let mut reader = server_side.try_clone().unwrap();
            let mut server = HelperServer::new();
            server.serve(&mut reader, &mut server_side);
        });
        let client = connected_client(client_side);
        let (token, signals) = crate::subagents::Cancellation::detached_controlled();
        let mut settings = crate::sandbox::ProjectSettings::default();
        settings.sandbox.mode = crate::sandbox::Mode::Off;
        let bridge = SshBridge::new(
            client,
            "t_bridge01",
            dir.to_str().unwrap(),
            &settings,
            None,
            "t_bridge01",
            "worker",
            Some(token),
        );
        let stopper = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            signals.stopped.store(true, Ordering::SeqCst);
        });
        let err = bridge
            .call("managed_shell", &json!({"command": "sleep 30"}))
            .expect_err("a stopped run must interrupt the tool");
        stopper.join().unwrap();
        drop(server);
        assert!(
            matches!(err, ToolError::Interrupted(_)),
            "expected an interruption, got {err:?}"
        );
        // Silence the unused fixture warning.
        drop(bridge_owned);
    }

    #[test]
    fn run_card_executes_an_ssh_project_remotely_and_returns_the_session() {
        use crate::agent::{InferenceRouter, ModelResponse, ScriptedModel, ToolCall};
        use crate::board::{CardStatus, SshLocation};
        use crate::card_run_lifecycle::{run_card, CardRunPolicy};
        use crate::controller::Controller;
        use crate::ssh_projects::provision::{
            save_installation, HelperArch, Installation, Session,
        };
        use crate::ssh_projects::{HostKeyPin, NewProfile};

        let remote_repo = std::env::temp_dir().join(format!(
            "entropy-ssh-card-run-repo-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&remote_repo).unwrap();
        git(&remote_repo, &["init", "-b", "main", "."]);
        git(&remote_repo, &["config", "user.name", "Entropy Test"]);
        git(&remote_repo, &["config", "user.email", "test@example.com"]);
        std::fs::write(remote_repo.join("app.txt"), "first\n").unwrap();
        git(&remote_repo, &["add", "app.txt"]);
        git(&remote_repo, &["commit", "-m", "initial"]);

        let state = Controller::scratch("ssh-card-run");
        let controller = Controller::open_fixture(&state, 1).unwrap();
        let project = controller.board.create_project("remote-proj").unwrap().id;
        let store = controller.ssh_store().unwrap();
        let generated = store.generate_key().unwrap();
        let mut profile = store
            .enroll(NewProfile {
                project_id: project.clone(),
                name: "Remote".into(),
                alias: "remote-box".into(),
                address: "127.0.0.1".into(),
                user: "tester".into(),
                port: 2222,
                key_refs: vec![generated.key_ref],
                agent_keys: Vec::new(),
                jump: None,
            })
            .unwrap();
        let pin = HostKeyPin {
            key: "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITestPinKey".into(),
            fingerprint: "SHA256:testpinfingerprint".into(),
        };
        profile.pin = Some(pin.clone());
        {
            let conn = rusqlite::Connection::open(controller.dir.join("ssh-projects.db")).unwrap();
            conn.execute(
                "UPDATE ssh_profiles SET data = ?1 WHERE id = ?2",
                rusqlite::params![serde_json::to_string(&profile).unwrap(), profile.id],
            )
            .unwrap();
        }
        let installation = Installation {
            project_id: project.clone(),
            profile_id: profile.id.clone(),
            host_fingerprint: pin.fingerprint.clone(),
            arch: HelperArch::X86_64,
            digest: "0".repeat(64),
            remote_path: "/fixture/entropy-ssh-helper".into(),
            installed_at: 1,
        };
        save_installation(&controller.dir, &installation).unwrap();
        controller
            .board
            .attach_ssh_location(
                &project,
                &SshLocation {
                    profile_id: profile.id.clone(),
                    directory: remote_repo.to_str().unwrap().to_string(),
                },
            )
            .unwrap();

        // Disable bwrap confinement in fixture settings and set a remote check.
        let mut proj_settings = controller.board.project_settings(&project).unwrap();
        proj_settings.sandbox.mode = crate::sandbox::Mode::Off;
        proj_settings.verification_command = Some("grep -q second app.txt".into());
        controller
            .board
            .set_project_settings(&project, &proj_settings)
            .unwrap();

        let (client_side, mut server_side) = UnixStream::pair().unwrap();
        let _server = std::thread::spawn(move || {
            let mut reader = server_side.try_clone().unwrap();
            let mut server = HelperServer::new();
            server.serve(&mut reader, &mut server_side);
        });
        let client = connected_client(client_side);
        controller.ssh_workspace.put(
            &project,
            &profile.id,
            installation.clone(),
            Some(Session::from_parts(client, None)),
        );

        let card = controller
            .board
            .create_card(
                &project,
                "Update app.txt remotely",
                "Change first to second in app.txt.",
                1,
                &[],
            )
            .unwrap();

        let policy = CardRunPolicy {
            router_builder: Some(Box::new(|| {
                InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
                    ModelResponse::ToolCalls(vec![ToolCall {
                        id: "c1".into(),
                        name: "read".into(),
                        arguments: json!({"path": "app.txt"}),
                    }]),
                    ModelResponse::ToolCalls(vec![ToolCall {
                        id: "c2".into(),
                        name: "attributed_edit".into(),
                        arguments: json!({
                            "path": "app.txt",
                            "old_string": "first",
                            "new_string": "second"
                        }),
                    }]),
                    ModelResponse::ToolCalls(vec![ToolCall {
                        id: "c3".into(),
                        name: "managed_shell".into(),
                        arguments: json!({"command": "cat app.txt"}),
                    }]),
                    ModelResponse::Text(
                        "IMPLEMENTED 1: Updated app.txt from first to second.\nCHECK: grep -q second app.txt".into(),
                    ),
                ]))])
            })),
            ..CardRunPolicy::default()
        };

        let outcome = run_card(&controller, &card.id, &policy).expect("SSH card run succeeds");
        assert_eq!(outcome.status, "review", "outcome={outcome:?}");
        assert_eq!(outcome.card_state, CardStatus::Review);
        assert_eq!(outcome.checks["workspace"], "ssh");
        assert_eq!(outcome.checks["regression"], "passed");
        assert!(outcome.checks["remote_worktree"].is_string());

        // The shared remote checkout must remain clean while the card edited
        // its isolated remote worktree.
        assert_eq!(
            std::fs::read_to_string(remote_repo.join("app.txt")).unwrap(),
            "first\n"
        );
        // The healthy helper session must be returned to the shared cache so
        // the next workspace request reuses the same connection.
        assert!(
            controller
                .ssh_workspace
                .take(&project, &profile.id, &installation)
                .is_some(),
            "healthy helper session must be returned to controller.ssh_workspace"
        );
        let _ = std::fs::remove_dir_all(&remote_repo);
        let _ = std::fs::remove_dir_all(&state);
    }
}
