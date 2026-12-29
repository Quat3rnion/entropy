//! Project-scoped SSH connection profiles and the pinned command transport.
//!
//! A profile is a controller-owned record of one SSH endpoint inside one
//! project: address, login user, port, the selected controller-managed key
//! inventory, the opt-in agent identities (verified by public key), an
//! optional pinned jump profile, and a manually confirmed Ed25519 host-key
//! pin. Profiles live in their own SQLite store (`ssh-projects.db`),
//! separate from runbook hosts, and never touch the operator's SSH files.
//!
//! Trust flow: `scan` records a candidate key (through the pinned jump when
//! the target is only reachable via one), an operator confirms the exact
//! `SHA256:` fingerprint with `confirm`, and only a confirmed pin lets the
//! transport connect. Every call takes an explicit `(project_id,
//! profile_id)` pair.
//!
//! Transport policy: one generated restrictive OpenSSH config per run. The
//! config carries the global strict policy (strict host-key checking
//! against a controller-written known_hosts file, Ed25519 host keys only,
//! no agent, no forwarding, no multiplexing) plus one `Host` block per
//! pinned hop with that hop's own address, user, port and `IdentityFile`
//! lines, and `ProxyJump` chaining between hops. Config options therefore
//! apply to every hop, which CLI `-o` options with `-F /dev/null` do not.
//!
//! Identities have two independent paths. A profile with `key_refs` offers
//! those installed private key files. A profile with `agent_keys` is
//! agent-only: each identity is keyed by the `SHA256:` fingerprint of its
//! public key, the transport compares selected fingerprints against the
//! trusted controller `SSH_AUTH_SOCK` agent, and the generated config names
//! explicit public-key files with `IdentitiesOnly` and the local agent — no
//! private key on disk, no forwarding. `ProfileStore::list_agent_keys()`
//! enumerates agent identities (fingerprint + public part) for the UI.

pub mod git_auth;
pub mod git_credentials;
pub mod provision;

use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// The largest plaintext key the controller accepts, same limit as the
/// runbook SSH key store.
const MAX_KEY_BYTES: u64 = 64 * 1024;
/// Scan budget for one `ssh-keyscan` capture.
const SCAN_TIMEOUT: Duration = Duration::from_secs(8);
/// Key generation budget.
const GENERATE_TIMEOUT: Duration = Duration::from_secs(15);
/// Longest jump chain the transport follows before rejecting the profile.
const MAX_CHAIN: usize = 4;
/// Bounded stderr a channel collects.
const STDERR_LIMIT: usize = 32 * 1024;

fn error(err: impl std::fmt::Display) -> String {
    err.to_string()
}

fn encode<T: Serialize>(value: &T) -> Result<String, String> {
    serde_json::to_string(value).map_err(error)
}

fn parse<T: DeserializeOwned>(text: &str) -> Result<T, String> {
    serde_json::from_str(text).map_err(error)
}

/// A confirmed or candidate Ed25519 host key: the wire key in `ssh-ed25519
/// <base64>` form and its `SHA256:` fingerprint.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct HostKeyPin {
    pub key: String,
    pub fingerprint: String,
}

/// One agent-only identity: `key_ref` is the `SHA256:` fingerprint of the
/// public key and `public_key` is the full public line. No private key is
/// required on disk: the transport matches selected fingerprints against
/// the trusted controller `SSH_AUTH_SOCK` agent and configures explicit
/// public-key files with `IdentitiesOnly`, with no forwarding.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct AgentKey {
    pub key_ref: String,
    pub public_key: String,
}

/// Operator input for enrolling one connection profile.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewProfile {
    pub project_id: String,
    /// Human-readable label shown in listings.
    pub name: String,
    /// Restricted alias, unique within the project.
    pub alias: String,
    pub address: String,
    pub user: String,
    pub port: u16,
    /// Selected controller-managed keys: installed private keys used as
    /// identities when `agent_keys` is empty. Deduplicated, all installed;
    /// may be empty when agent identities are selected.
    #[serde(default)]
    pub key_refs: Vec<String>,
    /// Optional agent-only identities, each keyed by its `SHA256:`
    /// fingerprint. When non-empty they replace `key_refs` as the identity
    /// set; no private key is required on disk. An installed key reference
    /// alone is never an agent identity.
    #[serde(default)]
    pub agent_keys: Vec<AgentKey>,
    /// Optional jump profile in the same project; it must carry its own
    /// confirmed pin before the transport will connect or scan.
    pub jump: Option<String>,
}

/// One enrolled connection profile as stored by the controller.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Profile {
    pub id: String,
    pub project_id: String,
    pub name: String,
    pub alias: String,
    pub address: String,
    pub user: String,
    pub port: u16,
    pub key_refs: Vec<String>,
    #[serde(default)]
    pub agent_keys: Vec<AgentKey>,
    pub jump: Option<String>,
    pub pin: Option<HostKeyPin>,
    pub candidate: Option<HostKeyPin>,
}

/// Result of generating a dedicated controller key pair.
#[derive(Clone, Debug, Serialize)]
pub struct GeneratedKey {
    /// Reference of the installed private key under the controller
    /// `ssh-keys` folder; enroll profiles with this value.
    pub key_ref: String,
    /// The public key line to install on the target host.
    pub public_key: String,
    /// `SHA256:` fingerprint of the generated public key.
    pub fingerprint: String,
}

/// The bounded result of one SSH command run.
#[derive(Debug, Serialize)]
pub struct RunOutput {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
    pub timed_out: bool,
}

impl RunOutput {
    pub fn success(&self) -> bool {
        self.code == Some(0) && !self.timed_out
    }

    /// OpenSSH reports 255 on connection loss, including loss after the
    /// remote process started; a killed client cannot attest to its outcome.
    pub fn uncertain(&self) -> bool {
        self.timed_out || matches!(self.code, None | Some(255))
    }
}

/// The outcome of a finished SSH channel: exit status plus the bounded,
/// captured stderr. stdout belonged to the caller.
#[derive(Debug)]
pub struct Completion {
    pub code: Option<i32>,
    pub stderr: String,
    pub stderr_truncated: bool,
    pub timed_out: bool,
}

impl Completion {
    pub fn success(&self) -> bool {
        self.code == Some(0) && !self.timed_out
    }

    /// Same rule as `RunOutput::uncertain`: a killed or disconnected client
    /// cannot attest to the remote outcome.
    pub fn uncertain(&self) -> bool {
        self.timed_out || matches!(self.code, None | Some(255))
    }
}

/// One alias imported from a restricted OpenSSH config parse: never executed,
/// never resolved through `ssh -G`; the operator reviews and enrolls.
#[derive(Clone, Debug, Serialize)]
pub struct ImportedAlias {
    pub alias: String,
    pub hostname: String,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub identity_files: Vec<String>,
}

/// A human-readable label: non-empty after trimming, at most 80
/// characters, no control characters.
fn label_ok(label: &str) -> bool {
    !label.trim().is_empty() && label.chars().count() <= 80 && !label.chars().any(char::is_control)
}

/// A label for listings and UI: non-empty, at most 64 characters, no
/// leading dash, letters/digits/`-`/`_` only.
fn name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// A restricted alias: the same character policy as names, bounded to 32
/// characters, and it must start and end with an alphanumeric character so
/// it can never be confused with an option or empty token.
fn alias_ok(alias: &str) -> bool {
    (1..=32).contains(&alias.len())
        && alias
            .as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        && alias
            .as_bytes()
            .last()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        && alias
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn address_ok(address: &str) -> bool {
    address.parse::<std::net::IpAddr>().is_ok()
        || (!address.is_empty()
            && address.len() <= 253
            && address.split('.').all(|part| {
                !part.is_empty()
                    && part.len() <= 63
                    && !part.starts_with('-')
                    && !part.ends_with('-')
                    && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            }))
}

/// The `SHA256:` fingerprint of an Ed25519 public-key blob in SSH wire
/// form, or `None` when the blob is not one. Same wire layout the runbook
/// host scanner verifies.
fn ed25519_fingerprint(raw: &[u8]) -> Option<String> {
    const HEADER: &[u8] = b"\0\0\0\x0bssh-ed25519\0\0\0\x20";
    if raw.len() != HEADER.len() + 32 || !raw.starts_with(HEADER) {
        return None;
    }
    Some(format!(
        "SHA256:{}",
        STANDARD_NO_PAD.encode(Sha256::digest(raw))
    ))
}

/// The one Ed25519 key a keyscan capture holds, or `None` when the capture
/// is ambiguous, malformed or holds a foreign key type.
fn single_host_key(stdout: &str) -> Option<&str> {
    let mut lines = stdout.lines().filter(|line| !line.starts_with('#'));
    let line = lines.next()?;
    if lines.next().is_some() {
        return None;
    }
    let mut parts = line.split_ascii_whitespace();
    parts.next()?;
    let kind = parts.next()?;
    let key = parts.next()?;
    (kind == "ssh-ed25519" && parts.next().is_none()).then_some(key)
}

/// Parse one `ssh-keyscan` capture into a host key pin.
fn parse_keyscan(stdout: &str) -> Result<HostKeyPin, String> {
    let key = single_host_key(stdout)
        .ok_or("Could not read one Ed25519 host key from the configured SSH address.")?;
    pin_from_base64(key)
}

/// Parse one OpenSSH public-key line (`ssh-ed25519 <base64> [comment]`)
/// into a pin. The comment is ignored; a foreign key type is rejected.
fn parse_public_key(line: &str) -> Result<HostKeyPin, String> {
    let mut parts = line.split_ascii_whitespace();
    let kind = parts.next().ok_or("Invalid SSH public key.")?;
    let key = parts.next().ok_or("Invalid SSH public key.")?;
    let _comment = parts.next();
    if kind != "ssh-ed25519" || parts.next().is_some() {
        return Err("Invalid SSH public key.".into());
    }
    pin_from_base64(key)
}

fn pin_from_base64(key: &str) -> Result<HostKeyPin, String> {
    let raw = base64::engine::general_purpose::STANDARD
        .decode(key)
        .map_err(|_| "Invalid SSH host key.")?;
    let fingerprint = ed25519_fingerprint(&raw).ok_or("Invalid SSH host key.")?;
    Ok(HostKeyPin {
        key: format!("ssh-ed25519 {key}"),
        fingerprint,
    })
}

/// Parse a restricted OpenSSH config without executing anything: only
/// `Host` blocks with exactly one literal (wildcard-free) name and the
/// `HostName`, `User`, `Port` and `IdentityFile` assignments inside them
/// are collected. `Include`, `Match` and everything else are skipped, so a
/// hostile config can never run a command or expand tokens. Entries without
/// a usable hostname or alias are dropped.
pub fn parse_ssh_config(text: &str) -> Vec<ImportedAlias> {
    let mut out: Vec<ImportedAlias> = Vec::new();
    let mut current: Option<ImportedAlias> = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut tokens = line.split_whitespace();
        let key = tokens.next().expect("one token");
        if key.eq_ignore_ascii_case("host") {
            // Close the previous block before starting a new one.
            if let Some(entry) = current.take() {
                if !entry.hostname.is_empty() && alias_ok(&entry.alias) {
                    out.push(entry);
                }
            }
            let names: Vec<&str> = tokens.collect();
            current = match names[..] {
                [name] if !name.contains(['*', '?', '!']) && alias_ok(name) => {
                    Some(ImportedAlias {
                        alias: name.to_string(),
                        hostname: String::new(),
                        user: None,
                        port: None,
                        identity_files: Vec::new(),
                    })
                }
                _ => None,
            };
            continue;
        }
        let Some(entry) = current.as_mut() else {
            continue;
        };
        let value = tokens.next();
        if key.eq_ignore_ascii_case("hostname") {
            if let Some(value) = value {
                entry.hostname = value.to_string();
            }
        } else if key.eq_ignore_ascii_case("user") {
            if let Some(value) = value.filter(|v| name_ok(v)) {
                entry.user = Some(value.to_string());
            }
        } else if key.eq_ignore_ascii_case("port") {
            match value.and_then(|v| v.parse::<u16>().ok()) {
                Some(port) if port != 0 => entry.port = Some(port),
                _ => current = None,
            }
        } else if key.eq_ignore_ascii_case("identityfile") {
            if let Some(value) = value {
                entry.identity_files.push(value.to_string());
            }
        }
    }
    if let Some(entry) = current {
        if !entry.hostname.is_empty() && alias_ok(&entry.alias) {
            out.push(entry);
        }
    }
    out
}

/// A path that is safe inside a generated config value: absolute and
/// quoted so spaces survive, free of characters the SSH parser acts on.
fn config_path(path: &Path) -> Result<String, String> {
    path.to_str()
        .filter(|path| {
            !path
                .bytes()
                .any(|b| matches!(b, b'"' | b'\\' | b'%' | b'$') || b.is_ascii_control())
        })
        .map(|path| format!("\"{path}\""))
        .ok_or_else(|| "Unsupported SSH state path.".into())
}

/// One hop of a prepared connection: the pinned profile plus its own
/// identity entries as config-quoted paths (private key files, or explicit
/// agent public-key files).
struct Hop<'a> {
    profile: &'a Profile,
    identity_files: Vec<String>,
}

/// The generated restrictive config for one run: global strict policy, then
/// one `Host` block per hop with that hop's own address, user, port and
/// identity keys, chained by `ProxyJump`. Pure so tests can assert the
/// policy without a host.
fn build_config(
    hops: &[Hop<'_>],
    known_hosts: &Path,
    agent_socket: Option<&str>,
) -> Result<String, String> {
    if hops.is_empty() {
        return Err("The connection chain is empty.".into());
    }
    let mut text = format!(
        "BatchMode yes\n\
         StrictHostKeyChecking yes\n\
         GlobalKnownHostsFile /dev/null\n\
         UserKnownHostsFile {}\n\
         HostKeyAlgorithms ssh-ed25519\n\
         UpdateHostKeys no\n\
         IdentitiesOnly yes\n\
         ForwardAgent no\n\
         ClearAllForwardings yes\n\
         ControlMaster no\n\
         ConnectTimeout 5\n\
         ServerAliveInterval 5\n\
         ServerAliveCountMax 2\n",
        config_path(known_hosts)?
    );
    for (index, hop) in hops.iter().enumerate() {
        text.push_str(&format!(
            "\nHost {}\n  HostName {}\n  Port {}\n  User {}\n",
            hop.profile.id, hop.profile.address, hop.profile.port, hop.profile.user
        ));
        for path in &hop.identity_files {
            text.push_str(&format!("  IdentityFile {path}\n"));
        }
        if index > 0 {
            text.push_str(&format!("  ProxyJump {}\n", hops[index - 1].profile.id));
        }
        text.push_str(&format!("  HostKeyAlias {}\n", hop.profile.id));
        let agent = if hop.profile.agent_keys.is_empty() {
            "none".to_owned()
        } else {
            config_path(Path::new(agent_socket.ok_or("SSH agent unavailable.")?))?
        };
        text.push_str(&format!("  IdentityAgent {agent}\n"));
    }
    Ok(text)
}

/// The remote command line: OpenSSH executes it via the remote login
/// shell, so every argument is quoted as a literal.
fn remote_command(argv: &[String]) -> Result<String, String> {
    Ok(format!(
        "LC_ALL=C {}",
        shlex::try_join(argv.iter().map(String::as_str))
            .map_err(|_| "Invalid command argument.")?
    ))
}

fn known_hosts_line(profile: &Profile) -> String {
    format!(
        "{} {}",
        profile.id,
        profile.pin.as_ref().expect("pinned profile").key
    )
}

/// Drain one pipe into a bounded string; reports when the cap cut data.
fn drain(mut pipe: impl Read) -> std::io::Result<(String, bool)> {
    let mut bytes = Vec::new();
    let mut chunk = [0; 8192];
    let mut truncated = false;
    loop {
        let n = pipe.read(&mut chunk)?;
        if n == 0 {
            return Ok((String::from_utf8_lossy(&bytes).into_owned(), truncated));
        }
        let keep = n.min(STDERR_LIMIT - bytes.len());
        bytes.extend_from_slice(&chunk[..keep]);
        truncated |= keep < n;
    }
}

/// Spawn a fixed command with null stdin, drain both pipes on helper
/// threads, and enforce a wall-clock deadline. A timed-out client is killed
/// and reported, never trusted as a completed outcome.
fn capture(program: &str, argv: &[String], timeout: Duration) -> Result<RunOutput, String> {
    let mut command = std::process::Command::new(program);
    command
        .env_clear()
        .env("LC_ALL", "C")
        .args(argv)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|_| "Could not start the controller SSH client.")?;
    let deadline = Instant::now() + timeout;
    std::thread::scope(|scope| {
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        let out = scope.spawn(move || drain(stdout));
        let err = scope.spawn(move || drain(stderr));
        let mut timed_out = false;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Ok(status),
                Ok(None) if Instant::now() < deadline => {}
                Ok(None) => {
                    timed_out = true;
                    let _ = child.kill();
                    break child.wait().map_err(error);
                }
                Err(err) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(error(err));
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }?;
        let (stdout, out_cut) = out
            .join()
            .map_err(|_| "SSH output reader failed")?
            .map_err(error)?;
        let (stderr, err_cut) = err
            .join()
            .map_err(|_| "SSH error reader failed")?
            .map_err(error)?;
        Ok(RunOutput {
            code: status.code(),
            stdout,
            stderr,
            truncated: out_cut || err_cut,
            timed_out,
        })
    })
}

/// A bidirectional SSH channel: the client's stdin, stdout and a bounded
/// stderr collector. Built for the approved JSON helper and binary
/// uploads/downloads.
///
/// Cleanup and timeouts:
/// - `write_stdin` / `read_stdout` fail once the peer is gone; a broken
///   pipe surfaces as an error, never as a silent drop.
/// - `finish(timeout)` closes stdin, waits at most `timeout`, kills the
///   client on expiry, joins the bounded stderr collector and returns a
///   `Completion`. A timed-out or 255 exit is `uncertain`, never success.
/// - Dropping a channel that was not finished kills it and reaps it, so no
///   SSH client can outlive the controller's interest.
pub struct Channel {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: Option<ChildStdout>,
    stderr: Option<JoinHandle<Result<(String, bool), String>>>,
    finished: bool,
}

impl Channel {
    fn spawn(program: &str, argv: &[String]) -> Result<Self, String> {
        let mut command = std::process::Command::new(program);
        command
            .env_clear()
            .env("LC_ALL", "C")
            .args(argv)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command
            .spawn()
            .map_err(|_| "Could not start the controller SSH client.")?;
        let stderr = child.stderr.take().expect("piped stderr");
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let handle = std::thread::spawn(move || drain(stderr).map_err(|err| error(err)));
        Ok(Self {
            child,
            stdin,
            stdout,
            stderr: Some(handle),
            finished: false,
        })
    }

    /// Write bytes to the client's stdin and flush. Fails when the channel
    /// stdin is already closed or the remote side exited.
    pub fn write_stdin(&mut self, data: &[u8]) -> Result<(), String> {
        let stdin = self
            .stdin
            .as_mut()
            .ok_or("The channel stdin is already closed.")?;
        stdin
            .write_all(data)
            .and_then(|()| stdin.flush())
            .map_err(|_| {
                "Could not write to the channel stdin; the remote side may have exited.".to_string()
            })
    }

    /// Close the client's stdin so the remote sees end-of-input. Reading
    /// stdout still works afterwards.
    pub fn close_stdin(&mut self) {
        self.stdin = None;
    }

    /// Transfer both pipes to the helper protocol. Retain the channel to
    /// supervise the SSH process and terminate it when the session ends.
    pub fn take_streams(&mut self) -> Result<(ChildStdout, ChildStdin), String> {
        match (self.stdout.take(), self.stdin.take()) {
            (Some(reader), Some(writer)) => Ok((reader, writer)),
            _ => Err("SSH channel streams are not available.".into()),
        }
    }

    /// Read stdout until end-of-input or `limit` bytes. Binary-safe. When
    /// the limit is reached the read stops and `truncated` is true; more
    /// data may exist and the caller must keep reading or finish the
    /// channel.
    pub fn read_stdout(&mut self, limit: usize) -> Result<(Vec<u8>, bool), String> {
        let stdout = self
            .stdout
            .as_mut()
            .ok_or("The channel stdout is already read.")?;
        let mut out = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            let n = stdout
                .read(&mut chunk)
                .map_err(|_| "Could not read the channel stdout.")?;
            if n == 0 {
                let at_limit = limit > 0 && out.len() >= limit;
                return Ok((out, at_limit));
            }
            let keep = n.min(limit - out.len());
            out.extend_from_slice(&chunk[..keep]);
            if out.len() >= limit {
                return Ok((out, true));
            }
        }
    }

    /// Close stdin, wait at most `timeout` for the client to exit, kill it
    /// on expiry, and join the bounded stderr collector.
    pub fn finish(mut self, timeout: Duration) -> Result<Completion, String> {
        self.close_stdin();
        let deadline = Instant::now() + timeout;
        let mut timed_out = false;
        let status = loop {
            match self.child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() < deadline => {}
                Ok(None) => {
                    timed_out = true;
                    let _ = self.child.kill();
                    break self.child.wait().map_err(error)?;
                }
                Err(err) => {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    return Err(error(err));
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let (stderr, stderr_truncated) = self
            .stderr
            .take()
            .expect("stderr collector")
            .join()
            .map_err(|_| "SSH stderr collector failed".to_string())
            .and_then(|result| result)?;
        self.finished = true;
        Ok(Completion {
            code: status.code(),
            stderr,
            stderr_truncated,
            timed_out,
        })
    }
}

impl Drop for Channel {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.child.kill();
            let _ = self.child.wait();
            if let Some(handle) = self.stderr.take() {
                let _ = handle.join();
            }
        }
    }
}

#[cfg(unix)]
fn uid() -> u32 {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata("/proc/self")
        .map(|meta| meta.uid())
        .unwrap_or(u32::MAX)
}

/// Validate one installed controller key file, same policy as the runbook
/// SSH key store: a private, single-link, controller-owned, non-empty file.
fn key_file(dir: &Path, reference: &str) -> Result<PathBuf, String> {
    if !name_ok(reference) {
        return Err("Select a registered SSH key file name.".into());
    }
    let path = dir.join(reference);
    let meta = path
        .symlink_metadata()
        .map_err(|_| "SSH key is not installed on the controller.")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let private = meta.is_file()
            && meta.mode() & 0o077 == 0
            && meta.uid() == uid()
            && meta.nlink() == 1
            && meta.len() != 0
            && meta.len() <= MAX_KEY_BYTES;
        if !private {
            return Err("SSH key must be a private controller-owned file, not a link.".into());
        }
    }
    #[cfg(not(unix))]
    {
        let private = meta.is_file()
            && !meta.file_type().is_symlink()
            && crate::owner_only::is_owner_only(&path).map_err(error)?
            && meta.len() != 0
            && meta.len() <= MAX_KEY_BYTES;
        if !private {
            return Err("SSH key must be a private controller-owned file, not a link.".into());
        }
    }
    Ok(path)
}

/// One prepared run: the config file and known_hosts already written, plus
/// the key paths whose material must be redacted from any output.
struct Prepared {
    target_id: String,
    config: PathBuf,
    key_paths: Vec<PathBuf>,
}

/// Project-scoped SSH connection profile store with its own SQLite file,
/// separate from runbook hosts. Open it once per controller state folder;
/// the folder layout matches the runbook SSH store (`ssh-keys` holds the
/// controller-managed key files both stores share).
pub struct ProfileStore {
    db: Mutex<Connection>,
    keys: PathBuf,
    state: PathBuf,
}

impl ProfileStore {
    /// Open (or create) the profile store under `state`. Creates the
    /// private `ssh-keys`, `ssh-projects` and known-hosts folders and the
    /// `ssh-projects.db` database if they do not exist.
    pub fn open(state: &Path) -> Result<Self, String> {
        let state = state.canonicalize().map_err(error)?;
        let keys = state.join("ssh-keys");
        let known_hosts = state.join("ssh-projects").join("known-hosts");
        for dir in [&keys, &known_hosts] {
            match crate::owner_only::create_dir(dir, true) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(err) => return Err(error(err)),
            }
        }
        let db = Connection::open(state.join("ssh-projects.db")).map_err(error)?;
        db.execute_batch(
            "PRAGMA busy_timeout=5000; PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS ssh_profiles (id TEXT PRIMARY KEY, data TEXT NOT NULL);",
        )
        .map_err(error)?;
        Ok(Self {
            db: Mutex::new(db),
            keys,
            state: known_hosts,
        })
    }

    fn db(&self) -> Result<MutexGuard<'_, Connection>, String> {
        self.db.lock().map_err(error)
    }

    fn row(&self, project_id: &str, id: &str) -> Result<Profile, String> {
        let data: String = self
            .db()?
            .query_row("SELECT data FROM ssh_profiles WHERE id=?1", [id], |row| {
                row.get(0)
            })
            .optional()
            .map_err(error)?
            .ok_or("Profile not found.")?;
        let profile: Profile = parse(&data)?;
        if profile.project_id != project_id {
            return Err("Profile not found in this project.".into());
        }
        Ok(profile)
    }

    fn save(&self, profile: &Profile) -> Result<(), String> {
        self.db()?
            .execute(
                "INSERT INTO ssh_profiles(id,data) VALUES (?1,?2)
             ON CONFLICT(id) DO UPDATE SET data=excluded.data",
                params![profile.id, encode(profile)?],
            )
            .map_err(error)?;
        Ok(())
    }

    fn all(&self, project_id: Option<&str>) -> Result<Vec<Profile>, String> {
        self.db()?
            .prepare(
                "SELECT data FROM ssh_profiles
                 WHERE (?1 IS NULL OR json_extract(data, '$.project_id')=?1) ORDER BY id",
            )
            .map_err(error)?
            .query_map([project_id], |row| row.get::<_, String>(0))
            .map_err(error)?
            .map(|row| parse(&row.map_err(error)?))
            .collect()
    }

    fn alias_taken(
        &self,
        project_id: &str,
        alias: &str,
        except: Option<&str>,
    ) -> Result<bool, String> {
        let taken: Option<String> = self
            .db()?
            .query_row(
                "SELECT id FROM ssh_profiles
                 WHERE json_extract(data, '$.project_id')=?1
                   AND json_extract(data, '$.alias')=?2",
                params![project_id, alias],
                |row| row.get(0),
            )
            .optional()
            .map_err(error)?;
        Ok(taken.is_some_and(|id| Some(id.as_str()) != except))
    }

    /// Validate the agent identity selection: optional; each identity must
    /// carry a parseable public key whose `SHA256:` fingerprint equals its
    /// `key_ref`. No private key is required on disk: agent identities are
    /// matched against the controller agent at connect time.
    fn validate_agent_keys(input: &NewProfile) -> Result<(), String> {
        if input.agent_keys.len() > 8 {
            return Err("At most eight agent identities.".into());
        }
        let seen = input
            .agent_keys
            .iter()
            .map(|key| key.key_ref.as_str())
            .collect::<std::collections::BTreeSet<_>>();
        if seen.len() != input.agent_keys.len() {
            return Err("Duplicate agent identity.".into());
        }
        for agent in &input.agent_keys {
            let presented = parse_public_key(agent.public_key.trim())
                .map_err(|_| "Invalid agent identity public key.")?;
            if agent.key_ref != presented.fingerprint {
                return Err(
                    "The agent identity key_ref must be the SHA256 fingerprint of its public key."
                        .into(),
                );
            }
        }
        Ok(())
    }

    /// Validate and enroll one profile. Never contacts the host: trust
    /// starts empty and only `scan`/`confirm` add keys.
    pub fn enroll(&self, input: NewProfile) -> Result<Profile, String> {
        if input.project_id.is_empty()
            || !label_ok(&input.name)
            || !alias_ok(&input.alias)
            || !address_ok(&input.address)
            || !name_ok(&input.user)
            || input.port == 0
            || (input.key_refs.is_empty() && input.agent_keys.is_empty())
            || input.key_refs.len() > 8
            || input
                .key_refs
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                != input.key_refs.len()
        {
            return Err(
                "Invalid project, profile name, alias, address, SSH user, port or key selection."
                    .into(),
            );
        }
        for reference in &input.key_refs {
            key_file(&self.keys, reference)?;
        }
        Self::validate_agent_keys(&input)?;
        if let Some(jump) = &input.jump {
            self.row(&input.project_id, jump)?;
        }
        if self.alias_taken(&input.project_id, &input.alias, None)? {
            return Err("This alias is already used in the project.".into());
        }
        let profile = Profile {
            id: format!("sshprof-{}", Uuid::new_v4()),
            project_id: input.project_id,
            name: input.name,
            alias: input.alias,
            address: input.address,
            user: input.user,
            port: input.port,
            key_refs: input.key_refs,
            agent_keys: input.agent_keys,
            jump: input.jump,
            pin: None,
            candidate: None,
        };
        self.save(&profile)?;
        Ok(profile)
    }

    /// List profiles, optionally scoped to one project.
    pub fn list(&self, project_id: Option<&str>) -> Result<Vec<Profile>, String> {
        self.all(project_id)
    }

    /// Every agent identity enrolled across all profiles, deduplicated and
    /// sorted by key reference. The management surface lists identity name
    /// and public key only; no private key material leaves the controller.
    pub fn enrolled_agent_keys(&self) -> Result<Vec<AgentKey>, String> {
        let mut seen = std::collections::BTreeSet::new();
        let mut keys = Vec::new();
        for profile in self.list(None)? {
            for agent in profile.agent_keys {
                if seen.insert((agent.key_ref.clone(), agent.public_key.clone())) {
                    keys.push(agent);
                }
            }
        }
        keys.sort_by(|left, right| left.key_ref.cmp(&right.key_ref));
        Ok(keys)
    }

    /// Load one profile, bound to the project it belongs to.
    pub fn get(&self, project_id: &str, profile_id: &str) -> Result<Profile, String> {
        self.row(project_id, profile_id)
    }

    /// Test seam: confirm a host-key pin on an enrolled profile without a
    /// host, so fixtures can exercise the trusted paths. Production code
    /// never calls this.
    #[doc(hidden)]
    pub fn pin_fixture(
        &self,
        project_id: &str,
        profile_id: &str,
        key: &str,
        fingerprint: &str,
    ) -> Result<(), String> {
        let mut profile = self.row(project_id, profile_id)?;
        profile.pin = Some(HostKeyPin {
            key: key.to_string(),
            fingerprint: fingerprint.to_string(),
        });
        profile.candidate = None;
        self.save(&profile)
    }

    /// The scan route for one profile: local `ssh-keyscan` for a directly
    /// reachable target; for a target reachable only via a jump, the scan
    /// runs `ssh-keyscan` on the pinned jump host through the transport, so
    /// the pin is established over the same route the run will use.
    fn keyscan_route(&self, project_id: &str, profile: &Profile) -> Result<HostKeyPin, String> {
        let Some(jump_id) = profile.jump.as_deref() else {
            return keyscan(&profile.address, profile.port);
        };
        let jump = self.row(project_id, jump_id)?;
        if jump.pin.is_none() {
            return Err("Confirm the pinned jump host key before scanning the target.".into());
        }
        let argv: Vec<String> = [
            "ssh-keyscan".to_string(),
            "-t".into(),
            "ed25519".into(),
            "-p".into(),
            profile.port.to_string(),
            profile.address.clone(),
        ]
        .to_vec();
        let output = self.run(project_id, jump_id, &argv, SCAN_TIMEOUT)?;
        if !output.success() || output.truncated {
            return Err(
                "Could not read one Ed25519 host key from the configured SSH address.".into(),
            );
        }
        parse_keyscan(&output.stdout)
    }

    /// Scan the target host key and record it as a candidate when the
    /// profile has no pin yet. With an existing pin, the scanned key must
    /// match exactly; the pin is never replaced silently. A target behind
    /// a jump is scanned through that pinned jump.
    pub fn scan(&self, project_id: &str, profile_id: &str) -> Result<Profile, String> {
        let profile = self.row(project_id, profile_id)?;
        self.scan_inner(&profile, || self.keyscan_route(project_id, &profile))
    }

    fn scan_inner(
        &self,
        profile: &Profile,
        keyscan: impl FnOnce() -> Result<HostKeyPin, String>,
    ) -> Result<Profile, String> {
        let scanned = keyscan()?;
        let mut profile = profile.clone();
        if let Some(pin) = &profile.pin {
            if pin.key != scanned.key {
                return Err("The SSH host key changed. The existing pin was not replaced.".into());
            }
            return Ok(profile);
        }
        profile.candidate = Some(scanned);
        self.save(&profile)?;
        Ok(profile)
    }

    /// Confirm the exact scanned fingerprint manually. The scan is repeated
    /// over the same route so a key that changed after the scan cannot be
    /// confirmed.
    pub fn confirm(
        &self,
        project_id: &str,
        profile_id: &str,
        fingerprint: &str,
    ) -> Result<Profile, String> {
        let profile = self.row(project_id, profile_id)?;
        self.confirm_inner(&profile, fingerprint, || {
            self.keyscan_route(project_id, &profile)
        })
    }

    fn confirm_inner(
        &self,
        profile: &Profile,
        fingerprint: &str,
        keyscan: impl FnOnce() -> Result<HostKeyPin, String>,
    ) -> Result<Profile, String> {
        if profile.pin.is_some() {
            return Err("This profile already has a pinned key.".into());
        }
        let candidate = profile
            .candidate
            .as_ref()
            .filter(|pin| pin.fingerprint == fingerprint)
            .cloned()
            .ok_or("Confirm the exact scanned SSH host fingerprint.")?;
        let scanned = keyscan()?;
        if scanned.key != candidate.key {
            return Err("The SSH host key changed after the scan; scan again.".into());
        }
        let mut profile = profile.clone();
        profile.pin = Some(candidate);
        profile.candidate = None;
        self.save(&profile)?;
        Ok(profile)
    }

    /// Generate one dedicated Ed25519 key pair for this controller and
    /// install the private key under the controller `ssh-keys` folder. The
    /// public key is returned for the operator to install on a target host;
    /// nothing is bound to a profile automatically.
    pub fn generate_key(&self) -> Result<GeneratedKey, String> {
        let reference = format!("key-{}", Uuid::new_v4().simple());
        let staging = self.state.join(format!(".gen-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&staging).map_err(error)?;
        let outcome = (|| -> Result<GeneratedKey, String> {
            let program = keygen_program();
            let file = staging.join("id");
            let argv: Vec<String> = [
                "-q".to_string(),
                "-t".into(),
                "ed25519".into(),
                "-N".into(),
                "".into(),
                "-C".into(),
                format!("entropy-{reference}"),
                "-f".into(),
                file.to_string_lossy().into_owned(),
            ]
            .to_vec();
            let output = capture(&program, &argv, GENERATE_TIMEOUT)?;
            if !output.success() {
                return Err("Could not generate the SSH key pair.".into());
            }
            let private = std::fs::read_to_string(&file).map_err(error)?;
            if !private.starts_with("-----BEGIN OPENSSH PRIVATE KEY-----") {
                return Err("Generated SSH private key is malformed.".into());
            }
            let public = std::fs::read_to_string(format!("{}.pub", file.display()))
                .map_err(|_| "Generated SSH public key is missing.")?;
            let pin = parse_public_key(public.trim())
                .map_err(|_| "Generated SSH public key is not one Ed25519 key.".to_string())?;
            let target = self.keys.join(&reference);
            let public_path = self.keys.join(format!("{reference}.pub"));
            std::fs::write(&target, private).map_err(error)?;
            std::fs::write(&public_path, format!("{public}\n")).map_err(error)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                for path in [&target, &public_path] {
                    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                        .map_err(error)?;
                }
            }
            Ok(GeneratedKey {
                key_ref: reference,
                public_key: public.trim().to_string(),
                fingerprint: pin.fingerprint,
            })
        })();
        let result = outcome;
        let _ = std::fs::remove_dir_all(&staging);
        result
    }

    /// Resolve and verify the full chain for one profile, writing the
    /// known_hosts and generated config files. Every hop carries its own
    /// confirmed pin and its own selected identity keys.
    fn prepare(&self, project_id: &str, profile_id: &str) -> Result<Prepared, String> {
        let profile = self.row(project_id, profile_id)?;
        let mut owned = vec![profile.clone()];
        let mut seen = std::collections::BTreeSet::new();
        seen.insert(owned[0].id.clone());
        while let Some(jump) = owned.last().and_then(|link| link.jump.as_deref()) {
            if !seen.insert(jump.to_string()) || owned.len() >= MAX_CHAIN {
                return Err("The jump chain cycles or is too long.".into());
            }
            let link = self.row(&owned[0].project_id, jump)?;
            if link.pin.is_none() {
                return Err("The jump host key is not pinned; confirm it first.".into());
            }
            owned.push(link);
        }
        owned.reverse();
        let target = owned.last().expect("one link");
        if target.pin.is_none() {
            return Err("An operator must confirm the SSH host key.".into());
        }
        let agent_socket = std::env::var("SSH_AUTH_SOCK")
            .ok()
            .filter(|sock| !sock.is_empty());
        let mut hops: Vec<Hop<'_>> = Vec::new();
        let mut key_paths = Vec::new();
        for link in &owned {
            let mut identity_files = Vec::new();
            for reference in &link.key_refs {
                let path = key_file(&self.keys, reference)?;
                identity_files.push(config_path(&path)?);
                key_paths.push(path);
            }
            if !link.agent_keys.is_empty() {
                let loaded = Self::list_agent_keys();
                for agent in &link.agent_keys {
                    if !loaded.iter().any(|key| {
                        key.key_ref == agent.key_ref && key.public_key == agent.public_key
                    }) {
                        return Err(
                            "The selected agent identity is not loaded in the controller SSH agent."
                                .into(),
                        );
                    }
                    let file = self.write_agent_public_key(agent)?;
                    identity_files.push(config_path(&file)?);
                }
            }
            if identity_files.is_empty() {
                return Err("This profile has no identity selection.".into());
            }
            hops.push(Hop {
                profile: link,
                identity_files,
            });
        }
        let known_hosts = self.state.join(&target.id);
        let text: String = owned
            .iter()
            .map(known_hosts_line)
            .map(|line| format!("{line}\n"))
            .collect();
        if std::fs::read_to_string(&known_hosts).ok().as_deref() != Some(text.as_str()) {
            let staging = self.state.join(format!(".{}", Uuid::new_v4()));
            std::fs::write(&staging, &text).map_err(error)?;
            std::fs::rename(&staging, &known_hosts).map_err(error)?;
        }
        let config_text = build_config(&hops, &known_hosts, agent_socket.as_deref())?;
        let config = self.state.join(format!("config-{}", target.id));
        if std::fs::read_to_string(&config).ok().as_deref() != Some(config_text.as_str()) {
            let staging = self.state.join(format!(".{}", Uuid::new_v4()));
            std::fs::write(&staging, &config_text).map_err(error)?;
            std::fs::rename(&staging, &config).map_err(error)?;
        }
        Ok(Prepared {
            target_id: target.id.clone(),
            config,
            key_paths,
        })
    }

    /// Enumerate the identities held by the trusted controller
    /// `SSH_AUTH_SOCK` agent, for the UI: only the public part and the
    /// `SHA256:` fingerprint as `key_ref`. Foreign key types, a missing
    /// agent and any client failure all yield an empty list.
    pub fn list_agent_keys() -> Vec<AgentKey> {
        let Ok(sock) = std::env::var("SSH_AUTH_SOCK") else {
            return Vec::new();
        };
        if sock.is_empty() {
            return Vec::new();
        }
        let mut command = std::process::Command::new(ssh_add_program());
        command
            .env_clear()
            .env("SSH_AUTH_SOCK", sock)
            .arg("-L")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let Ok(output) = command.output() else {
            return Vec::new();
        };
        if !output.status.success() {
            return Vec::new();
        }
        parse_agent_list(&String::from_utf8_lossy(&output.stdout))
    }

    /// Write one agent identity's public key to its own explicit file under
    /// the controller state folder and return the path. The transport only
    /// ever names public-key files; no private material is copied.
    fn write_agent_public_key(&self, agent: &AgentKey) -> Result<PathBuf, String> {
        let name = agent.key_ref.replace(':', "-");
        let path = self.state.join(format!("agent-{name}.pub"));
        let text = format!("{}\n", agent.public_key);
        if std::fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
            let staging = self.state.join(format!(".{}", Uuid::new_v4()));
            std::fs::write(&staging, &text).map_err(error)?;
            std::fs::rename(&staging, &path).map_err(error)?;
        }
        Ok(path)
    }

    /// The OpenSSH argv for one prepared run: the generated restrictive
    /// config, no PTY, the target alias and the quoted remote command.
    fn channel_arguments(prepared: &Prepared, remote: &str) -> Result<Vec<String>, String> {
        let config = prepared.config.to_str().ok_or("Invalid SSH config path.")?;
        Ok(vec![
            "-F".into(),
            config.to_owned(),
            "-T".into(),
            prepared.target_id.clone(),
            remote.to_string(),
        ])
    }

    /// Open one bidirectional SSH channel to the profile's host with the
    /// confirmed pin: the client's stdin is writable, stdout is readable and
    /// stderr is collected bounded. Use it for the approved helper
    /// protocol and binary transfers. The `(project_id, profile_id)` pair
    /// binds the call explicitly.
    ///
    /// Cleanup: dropping an unfinished channel kills and reaps the client.
    /// Finish it with `Channel::finish(timeout)` to close stdin, enforce
    /// the deadline, kill on expiry and collect stderr.
    pub fn open_channel(
        &self,
        project_id: &str,
        profile_id: &str,
        argv: &[String],
    ) -> Result<Channel, String> {
        let prepared = self.prepare(project_id, profile_id)?;
        let remote = remote_command(argv)?;
        let arguments = Self::channel_arguments(&prepared, &remote)?;
        let channel = Channel::spawn(ssh_program(), &arguments)?;
        Ok(channel)
    }

    /// Run one command on the profile's host with the confirmed pin and a
    /// wall-clock timeout, returning the bounded one-shot result. The
    /// `(project_id, profile_id)` pair binds the call explicitly; a
    /// profile from another project is never used. Every hop of the jump
    /// chain must carry its own confirmed pin and its own opted-in
    /// identities.
    pub fn run(
        &self,
        project_id: &str,
        profile_id: &str,
        argv: &[String],
        timeout: Duration,
    ) -> Result<RunOutput, String> {
        let prepared = self.prepare(project_id, profile_id)?;
        let remote = remote_command(argv)?;
        let arguments = Self::channel_arguments(&prepared, &remote)?;
        // One-shot commands take no input. Drain both pipes concurrently
        // while enforcing the deadline, not after a blocking stdout read.
        let mut output = capture(ssh_program(), &arguments, timeout)?;
        for path in &prepared.key_paths {
            if let Some(text) = path.to_str() {
                output.stdout = output.stdout.replace(text, "[SSH key file]");
                output.stderr = output.stderr.replace(text, "[SSH key file]");
            }
        }
        Ok(output)
    }
}

#[cfg(unix)]
fn ssh_program() -> &'static str {
    "/usr/bin/ssh"
}

#[cfg(not(unix))]
fn ssh_program() -> &'static str {
    "ssh"
}

#[cfg(unix)]
fn keygen_program() -> &'static str {
    "/usr/bin/ssh-keygen"
}

#[cfg(not(unix))]
fn keygen_program() -> &'static str {
    "ssh-keygen"
}

#[cfg(unix)]
fn keyscan_program() -> &'static str {
    "/usr/bin/ssh-keyscan"
}

#[cfg(not(unix))]
fn keyscan_program() -> &'static str {
    "ssh-keyscan"
}

#[cfg(unix)]
fn ssh_add_program() -> &'static str {
    "/usr/bin/ssh-add"
}

#[cfg(not(unix))]
fn ssh_add_program() -> &'static str {
    "ssh-add"
}

/// Parse `ssh-add -L` output into agent identities: only the public part
/// and the `SHA256:` fingerprint (as `key_ref`) survive; foreign key types,
/// comments and error lines are dropped. Pure so tests need no agent.
fn parse_agent_list(stdout: &str) -> Vec<AgentKey> {
    stdout
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_ascii_whitespace();
            let kind = parts.next()?;
            let key = parts.next()?;
            if kind != "ssh-ed25519" {
                return None;
            }
            let pin = pin_from_base64(key).ok()?;
            Some(AgentKey {
                key_ref: pin.fingerprint,
                public_key: format!("ssh-ed25519 {key}"),
            })
        })
        .collect()
}

fn keyscan(address: &str, port: u16) -> Result<HostKeyPin, String> {
    let argv: Vec<String> = [
        "-T".to_string(),
        "5".into(),
        "-t".into(),
        "ed25519".into(),
        "-p".into(),
        port.to_string(),
        address.into(),
    ]
    .to_vec();
    let output = capture(keyscan_program(), &argv, SCAN_TIMEOUT)?;
    if !output.success() || output.truncated {
        return Err("Could not read one Ed25519 host key from the configured SSH address.".into());
    }
    parse_keyscan(&output.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store() -> (ProfileStore, PathBuf) {
        let dir = std::env::temp_dir().join(format!("entropy-ssh-projects-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = ProfileStore::open(&dir).unwrap();
        (store, dir)
    }

    /// Install a dummy private key plus the fixture public half.
    fn install_key(store: &ProfileStore, reference: &str) {
        let path = store.keys.join(reference);
        std::fs::write(&path, b"dummy private key material\n").unwrap();
        std::fs::write(
            store.keys.join(format!("{reference}.pub")),
            format!("{public}\n", public = fixture_public()),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
    }

    fn new_profile(alias: &str, key_refs: Vec<String>) -> NewProfile {
        NewProfile {
            project_id: "proj-1".into(),
            name: "Test host".into(),
            alias: alias.into(),
            address: "target.example".into(),
            user: "deploy".into(),
            port: 22,
            key_refs,
            agent_keys: vec![],
            jump: None,
        }
    }

    fn fixture_agent_key() -> AgentKey {
        AgentKey {
            key_ref: ed25519_fingerprint(&fixture_raw()).unwrap(),
            public_key: fixture_public(),
        }
    }

    /// A valid Ed25519 wire blob for fixtures: header plus 32 fixed bytes.
    fn fixture_raw() -> Vec<u8> {
        let mut raw = vec![0, 0, 0, 0x0b];
        raw.extend_from_slice(b"ssh-ed25519");
        raw.extend_from_slice(&[0, 0, 0, 0x20]);
        raw.extend_from_slice(&[7u8; 32]);
        raw
    }

    fn fixture_public() -> String {
        format!(
            "ssh-ed25519 {}",
            base64::engine::general_purpose::STANDARD.encode(fixture_raw())
        )
    }

    fn keyscan_line() -> String {
        format!("target.example {}", fixture_public())
    }

    fn dummy_pin() -> HostKeyPin {
        HostKeyPin {
            key: fixture_public(),
            fingerprint: ed25519_fingerprint(&fixture_raw()).unwrap(),
        }
    }

    #[test]
    fn parse_keyscan_accepts_one_ed25519_key_and_ignores_comments() {
        let stdout = format!("# comment\n{}\n", keyscan_line());
        let pin = parse_keyscan(&stdout).unwrap();
        assert_eq!(pin.key, fixture_public());
        assert!(pin.fingerprint.starts_with("SHA256:"));
    }

    #[test]
    fn parse_keyscan_rejects_ambiguous_or_foreign_keys() {
        let line = keyscan_line();
        assert!(parse_keyscan(&format!("{line}\n{line}\n")).is_err());
        assert!(parse_keyscan("t ssh-rsa AAAAB3NzaC1yc2Efixture").is_err());
        assert!(parse_keyscan(&format!("{line} trailing")).is_err());
        assert!(parse_keyscan("").is_err());
        assert!(parse_keyscan("# only a comment\n").is_err());
    }

    #[test]
    fn parse_public_key_accepts_one_ed25519_line_with_optional_comment() {
        let public = fixture_public();
        let pin = parse_public_key(&public).unwrap();
        assert_eq!(pin.key, public);
        let commented = parse_public_key(&format!("{public} entropy-key-1")).unwrap();
        assert_eq!(commented.key, public);
        assert!(parse_public_key(&format!("ssh-rsa {public}")).is_err());
        assert!(parse_public_key("ssh-ed25519").is_err());
        assert!(parse_public_key(&format!("{public} extra fields here")).is_err());
    }

    #[test]
    fn fingerprint_matches_the_digest_of_the_wire_key() {
        let mut raw = vec![0, 0, 0, 0x0b];
        raw.extend_from_slice(b"ssh-ed25519");
        raw.extend_from_slice(&[0, 0, 0, 0x20]);
        raw.extend_from_slice(&[7u8; 32]);
        let expected = format!("SHA256:{}", STANDARD_NO_PAD.encode(Sha256::digest(&raw)));
        assert_eq!(
            ed25519_fingerprint(&raw).as_deref(),
            Some(expected.as_str())
        );
        assert_eq!(ed25519_fingerprint(&raw[..raw.len() - 1]), None);
        let mut foreign = raw.clone();
        foreign[4] = b'x';
        assert_eq!(ed25519_fingerprint(&foreign), None);
    }

    #[test]
    fn parse_ssh_config_imports_literal_hosts_only_and_never_executes() {
        let text = "\
# comment
Host web-1
  HostName web.example
  User deploy
  Port 2201
  IdentityFile /keys/a
  IdentityFile /keys/b
Host *.staging
  HostName wildcard.example
Host db-1
  HostName db.example
  Port not-a-port
Host ok-2
  HostName ok.example
Match host web-1
  User never
";
        let entries = parse_ssh_config(text);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].alias, "web-1");
        assert_eq!(entries[0].hostname, "web.example");
        assert_eq!(entries[0].user.as_deref(), Some("deploy"));
        assert_eq!(entries[0].port, Some(2201));
        assert_eq!(entries[0].identity_files, vec!["/keys/a", "/keys/b"]);
        assert_eq!(entries[1].alias, "ok-2");
    }

    #[test]
    fn alias_policy_is_restricted() {
        assert!(alias_ok("web-1"));
        assert!(!alias_ok(""));
        assert!(!alias_ok("-web"));
        assert!(!alias_ok("web-"));
        assert!(!alias_ok("Web"));
        assert!(!alias_ok("web_1"));
        assert!(!alias_ok(&"a".repeat(33)));
    }

    #[test]
    fn enroll_validates_inputs_and_key_selection() {
        let (store, dir) = temp_store();
        install_key(&store, "key-a");
        let mut input = new_profile("web-1", vec!["key-a".into()]);
        store.enroll(input.clone()).unwrap();
        // Duplicate key references are rejected.
        input.key_refs = vec!["key-a".into(), "key-a".into()];
        assert!(store.enroll(input.clone()).is_err());
        input.key_refs = vec!["missing-key".into()];
        assert!(store.enroll(input.clone()).is_err());
        // An empty selection is rejected.
        input.key_refs = vec![];
        assert!(store.enroll(input.clone()).is_err());
        // Bad aliases and addresses are rejected.
        input.key_refs = vec!["key-a".into()];
        input.alias = "Bad Alias".into();
        assert!(store.enroll(input.clone()).is_err());
        input.alias = "web-1".into();
        input.address = "bad host name!".into();
        assert!(store.enroll(input.clone()).is_err());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn agent_identities_are_optional_and_fingerprint_bound() {
        let (store, dir) = temp_store();
        install_key(&store, "key-a");
        // key_refs alone: the installed-keys path needs no agent identities.
        let profile = store
            .enroll(new_profile("web-1", vec!["key-a".into()]))
            .unwrap();
        assert!(profile.agent_keys.is_empty());
        // Agent-only path: no private key on disk required.
        let mut input = new_profile("agent-1", vec![]);
        input.agent_keys = vec![fixture_agent_key()];
        let profile = store.enroll(input.clone()).unwrap();
        assert!(profile.key_refs.is_empty());
        assert_eq!(profile.agent_keys.len(), 1);
        // key_ref must equal the SHA256 fingerprint of the public key.
        input.alias = "agent-2".into();
        input.agent_keys = vec![AgentKey {
            key_ref: "SHA256:wrong".into(),
            public_key: fixture_public(),
        }];
        assert!(store.enroll(input.clone()).is_err());
        // A malformed public key is rejected.
        input.agent_keys = vec![AgentKey {
            key_ref: fixture_agent_key().key_ref,
            public_key: "ssh-ed25519 not-base64".into(),
        }];
        assert!(store.enroll(input.clone()).is_err());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn parse_agent_list_keeps_ed25519_public_parts_and_fingerprints() {
        let stdout = format!(
            "# comment\n{} entropy@host\nssh-rsa AAAAB3NzaC1lZDI1NTE5AAAAIfake rsa@host\n",
            fixture_public()
        );
        let keys = parse_agent_list(&stdout);
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].public_key, fixture_public());
        assert_eq!(
            keys[0].key_ref,
            ed25519_fingerprint(&fixture_raw()).unwrap()
        );
        assert!(parse_agent_list("The agent has no identities.").is_empty());
        assert!(parse_agent_list("").is_empty());
    }

    #[test]
    fn aliases_are_unique_per_project_and_scoped_listing_works() {
        let (store, dir) = temp_store();
        install_key(&store, "key-a");
        store
            .enroll(new_profile("web-1", vec!["key-a".into()]))
            .unwrap();
        let mut clash = new_profile("web-1", vec!["key-a".into()]);
        assert!(store.enroll(clash.clone()).is_err());
        clash.project_id = "proj-2".into();
        store.enroll(clash).unwrap();
        assert_eq!(store.list(Some("proj-1")).unwrap().len(), 1);
        assert_eq!(store.list(Some("proj-2")).unwrap().len(), 1);
        assert_eq!(store.list(None).unwrap().len(), 2);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn get_is_bound_to_the_profile_project() {
        let (store, dir) = temp_store();
        install_key(&store, "key-a");
        let profile = store
            .enroll(new_profile("web-1", vec!["key-a".into()]))
            .unwrap();
        assert!(store.get("proj-1", &profile.id).is_ok());
        assert!(store.get("proj-2", &profile.id).is_err());
        assert!(store.get("proj-1", "sshprof-missing").is_err());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn jump_must_be_a_profile_in_the_same_project() {
        let (store, dir) = temp_store();
        install_key(&store, "key-a");
        let jump = store
            .enroll(new_profile("jump-1", vec!["key-a".into()]))
            .unwrap();
        let mut input = new_profile("web-1", vec!["key-a".into()]);
        input.jump = Some("sshprof-missing".into());
        assert!(store.enroll(input.clone()).is_err());
        input.jump = Some(jump.id.clone());
        input.project_id = "proj-2".into();
        assert!(store.enroll(input.clone()).is_err());
        input.project_id = "proj-1".into();
        let profile = store.enroll(input).unwrap();
        assert_eq!(profile.jump.as_deref(), Some(jump.id.as_str()));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn scan_records_a_candidate_and_never_replaces_a_pin() {
        let (store, dir) = temp_store();
        install_key(&store, "key-a");
        let profile = store
            .enroll(new_profile("web-1", vec!["key-a".into()]))
            .unwrap();
        let scanned = dummy_pin();
        let profile = store.scan_inner(&profile, || Ok(scanned.clone())).unwrap();
        assert_eq!(profile.candidate, Some(scanned.clone()));
        // A pin is never replaced silently by a differing scan.
        let mut pinned = profile.clone();
        pinned.pin = Some(scanned.clone());
        let other = HostKeyPin {
            key: "ssh-ed25519 OTHER".into(),
            fingerprint: "SHA256:other".into(),
        };
        let result = store.scan_inner(&pinned, || Ok(other));
        assert!(result.is_err());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn scan_through_an_unpinned_jump_is_refused() {
        let (store, dir) = temp_store();
        install_key(&store, "key-a");
        let jump = store
            .enroll(new_profile("jump-1", vec!["key-a".into()]))
            .unwrap();
        let mut input = new_profile("web-1", vec!["key-a".into()]);
        input.jump = Some(jump.id.clone());
        let target = store.enroll(input).unwrap();
        let err = store.keyscan_route("proj-1", &target).unwrap_err();
        assert!(err.contains("jump"), "{err}");
        assert!(jump.pin.is_none());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn confirm_requires_the_exact_candidate_fingerprint_and_a_repeated_scan() {
        let (store, dir) = temp_store();
        install_key(&store, "key-a");
        let profile = store
            .enroll(new_profile("web-1", vec!["key-a".into()]))
            .unwrap();
        // No candidate: nothing can be confirmed.
        assert!(store
            .confirm_inner(&profile, "SHA256:any", || Ok(dummy_pin()))
            .is_err());
        let scanned = dummy_pin();
        let profile = store.scan_inner(&profile, || Ok(scanned.clone())).unwrap();
        // Wrong fingerprint is rejected.
        assert!(store
            .confirm_inner(&profile, "SHA256:wrong", || Ok(scanned.clone()))
            .is_err());
        // The scan repeated at confirm time must still match.
        let changed = HostKeyPin {
            key: "ssh-ed25519 CHANGED".into(),
            fingerprint: "SHA256:changed".into(),
        };
        assert!(store
            .confirm_inner(&profile, &scanned.fingerprint, || Ok(changed))
            .is_err());
        let confirmed = store
            .confirm_inner(&profile, &scanned.fingerprint, || Ok(scanned.clone()))
            .unwrap();
        assert_eq!(confirmed.pin, Some(scanned.clone()));
        assert_eq!(confirmed.candidate, None);
        // A second confirm is refused.
        let fp = scanned.fingerprint.clone();
        assert!(store
            .confirm_inner(&confirmed, &fp, || Ok(scanned.clone()))
            .is_err());
        std::fs::remove_dir_all(dir).ok();
    }

    fn hop(id: &str, address: &str, port: u16, keys: &[&str]) -> Hop<'static> {
        let profile = Profile {
            id: id.into(),
            project_id: "proj-1".into(),
            name: "Test".into(),
            alias: "test".into(),
            address: address.into(),
            user: "deploy".into(),
            port,
            key_refs: keys.iter().map(|k| k.to_string()).collect(),
            agent_keys: vec![],
            jump: None,
            pin: Some(dummy_pin()),
            candidate: None,
        };
        Hop {
            profile: Box::leak(Box::new(profile)),
            identity_files: keys.iter().map(|k| format!("\"{k}\"")).collect(),
        }
    }

    #[test]
    fn generated_config_pins_every_hop_with_its_own_keys_and_chain() {
        let known = Path::new("/state/ssh-projects/known-hosts/sshprof-t");
        let jump = hop("sshprof-jump", "jump.example", 22, &["key-jump"]);
        let target = hop("sshprof-target", "target.example", 2222, &["key-target"]);
        let config = build_config(&[jump, target], known, None).unwrap();
        // Global strict policy applies to every hop.
        assert!(config.contains("StrictHostKeyChecking yes"));
        assert!(config.contains("HostKeyAlgorithms ssh-ed25519"));
        assert!(config.contains("IdentitiesOnly yes"));
        assert!(config.contains("ForwardAgent no"));
        assert!(config.contains("ClearAllForwardings yes"));
        assert!(config.contains("ControlMaster no"));
        assert!(config.contains("IdentityAgent none"));
        assert!(config.contains("UserKnownHostsFile \"/state/ssh-projects/known-hosts/sshprof-t\""));
        // Each hop carries its own address, user, port and identity keys.
        assert!(config.contains("Host sshprof-jump\n  HostName jump.example\n  Port 22\n  User deploy\n  IdentityFile \"key-jump\""));
        assert!(config.contains("Host sshprof-target\n  HostName target.example\n  Port 2222\n  User deploy\n  IdentityFile \"key-target\""));
        // The chain is explicit and ordered; the first hop has no ProxyJump.
        let jump_block = config.split("Host sshprof-target").next().unwrap();
        assert!(jump_block.contains("HostKeyAlias sshprof-jump"));
        assert!(config.contains("HostKeyAlias sshprof-target"));
        assert!(!jump_block.contains("ProxyJump"));
        assert!(config.contains("Host sshprof-target\n  HostName target.example\n  Port 2222\n  User deploy\n  IdentityFile \"key-target\"\n  ProxyJump sshprof-jump"));
        // No forwarding or agent in any hop block.
        assert!(!config.contains("ForwardAgent yes"));
        assert!(!config.contains("RemoteForward"));
        assert!(!config.contains("LocalForward"));
        // With a controller agent socket, the config points IdentityAgent at it.
        let mut socketed_hop = hop("sshprof-socket", "socket.example", 22, &["key-socket"]);
        let mut profile = socketed_hop.profile.clone();
        profile.agent_keys.push(fixture_agent_key());
        socketed_hop.profile = &profile;
        let socketed =
            build_config(&[socketed_hop], known, Some("/run/user/1000/agent.sock")).unwrap();
        assert!(socketed.contains("IdentityAgent \"/run/user/1000/agent.sock\""));
    }

    #[test]
    fn channel_arguments_use_the_generated_config_and_target_alias() {
        let prepared = Prepared {
            target_id: "sshprof-target".into(),
            config: PathBuf::from("/state/ssh-projects/known-hosts/config-sshprof-target"),
            key_paths: vec![],
        };
        let arguments = ProfileStore::channel_arguments(&prepared, "LC_ALL=C whoami").unwrap();
        assert_eq!(
            arguments,
            vec![
                "-F".to_string(),
                "/state/ssh-projects/known-hosts/config-sshprof-target".into(),
                "-T".to_string(),
                "sshprof-target".into(),
                "LC_ALL=C whoami".into(),
            ]
        );
    }

    #[test]
    fn remote_command_quotes_arguments_and_rejects_nul() {
        let argv: Vec<String> = ["echo".into(), "hello world".into(), "a'b".into()]
            .into_iter()
            .collect();
        let joined = shlex::try_join(argv.iter().map(String::as_str)).unwrap();
        assert_eq!(remote_command(&argv).unwrap(), format!("LC_ALL=C {joined}"));
        let nul: Vec<String> = ["bad\0arg".into()].into_iter().collect();
        assert!(remote_command(&nul).is_err());
    }

    #[test]
    fn run_requires_a_confirmed_pin_and_project_binding() {
        let (store, dir) = temp_store();
        install_key(&store, "key-a");
        let profile = store
            .enroll(new_profile("web-1", vec!["key-a".into()]))
            .unwrap();
        let err = store
            .run(
                "proj-1",
                &profile.id,
                &["whoami".to_string()],
                Duration::from_secs(1),
            )
            .unwrap_err();
        assert!(err.contains("confirm"), "{err}");
        assert!(store
            .run(
                "proj-2",
                &profile.id,
                &["whoami".to_string()],
                Duration::from_secs(1)
            )
            .is_err());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn generate_key_installs_a_dedicated_ed25519_pair() {
        let (store, dir) = temp_store();
        if !Path::new(keygen_program()).exists() {
            std::fs::remove_dir_all(dir).ok();
            return;
        }
        let generated = store.generate_key().unwrap();
        assert!(generated.key_ref.starts_with("key-"));
        assert!(name_ok(&generated.key_ref));
        assert!(generated.public_key.starts_with("ssh-ed25519 "));
        assert!(generated.fingerprint.starts_with("SHA256:"));
        let installed = key_file(&store.keys, &generated.key_ref).unwrap();
        assert!(installed.starts_with(&store.keys));
        let public =
            std::fs::read_to_string(store.keys.join(format!("{}.pub", generated.key_ref))).unwrap();
        assert_eq!(public.trim(), generated.public_key);
        // The generated key can also be enrolled agent-only: key_ref is the
        // SHA256 fingerprint and no private key selection is required.
        let mut input = new_profile("gen-1", vec![]);
        input.agent_keys = vec![AgentKey {
            key_ref: generated.fingerprint.clone(),
            public_key: generated.public_key.clone(),
        }];
        let profile = store.enroll(input).unwrap();
        assert!(profile.key_refs.is_empty());
        assert_eq!(profile.agent_keys[0].key_ref, generated.fingerprint);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn channel_echoes_binary_payloads_and_reports_exit_codes() {
        let mut channel = Channel::spawn("/bin/cat", &[]).expect("cat must start");
        channel.write_stdin(b"\x00\x01binary\x02").unwrap();
        channel.close_stdin();
        let (stdout, truncated) = channel.read_stdout(64).unwrap();
        assert_eq!(stdout, b"\x00\x01binary\x02");
        assert!(!truncated);
        let completion = channel.finish(Duration::from_secs(5)).unwrap();
        assert_eq!(completion.code, Some(0));
        assert!(completion.success());
        assert!(!completion.uncertain());
    }

    #[test]
    fn channel_collects_bounded_stderr_and_flags_timeouts() {
        let channel = Channel::spawn(
            "/bin/sh",
            &["-c".to_string(), "echo oops >&2; exit 3".to_string()],
        )
        .expect("sh must start");
        let completion = channel.finish(Duration::from_secs(5)).unwrap();
        assert_eq!(completion.code, Some(3));
        assert_eq!(completion.stderr.trim(), "oops");
        assert!(!completion.success());
        // A slow child is killed at the deadline and reported uncertain.
        let channel = Channel::spawn("/bin/sleep", &["30".to_string()]).expect("sleep must start");
        let completion = channel.finish(Duration::from_millis(100)).unwrap();
        assert!(completion.timed_out);
        assert!(completion.uncertain());
    }

    #[test]
    fn dropping_an_unfinished_channel_kills_the_client() {
        let channel = Channel::spawn("/bin/sleep", &["30".to_string()]).expect("sleep must start");
        let pid = channel.child.id();
        drop(channel);
        // The killed client must be gone quickly; reaping is best effort.
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let alive = std::fs::metadata(format!("/proc/{pid}")).is_ok();
            if !alive {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("the dropped channel left a live client");
    }

    #[test]
    fn store_open_is_idempotent_and_private() {
        let dir = std::env::temp_dir().join(format!("entropy-ssh-projects-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let first = ProfileStore::open(&dir).unwrap();
        install_key(&first, "key-a");
        let second = ProfileStore::open(&dir).unwrap();
        assert_eq!(second.list(None).unwrap().len(), 0);
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let meta = std::fs::symlink_metadata(dir.join("ssh-keys")).unwrap();
            assert_eq!(meta.mode() & 0o077, 0);
        }
        std::fs::remove_dir_all(dir).ok();
    }
}
