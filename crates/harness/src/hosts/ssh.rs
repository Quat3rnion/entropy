//! Fixed OpenSSH invocation and bounded, redacted evidence. The destination
//! is a registered host, and a caller cannot supply SSH options or shell text.

use super::{error, Host};
use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::io::Read;
#[cfg(windows)]
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
#[cfg(windows)]
use std::os::windows::io::AsRawHandle;
#[cfg(windows)]
use std::os::windows::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
#[cfg(windows)]
use uuid::Uuid;
#[cfg(windows)]
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_NO_MORE_FILES, INVALID_HANDLE_VALUE},
    System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
    },
    System::Threading::{
        GetProcessIdOfThread, OpenThread, ResumeThread, THREAD_QUERY_LIMITED_INFORMATION,
        THREAD_SUSPEND_RESUME,
    },
};

const LIMIT: usize = 32 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
const OPERATION_TIMEOUT: Duration = Duration::from_secs(180);
/// Package upgrades and image pulls can take a long time. The heartbeat still
/// stops the client when the run loses its worker.
const APT_TIMEOUT: Duration = Duration::from_secs(60 * 60);
const COMPOSE_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// The largest plaintext key the controller accepts.
const MAX_KEY_BYTES: u64 = 64 * 1024;
/// Slack for the tag and DPAPI overhead a wrapped managed key adds.
#[cfg(windows)]
const WRAPPED_SLACK: u64 = 4096;
/// Spawn flag: the client's primary thread exists but does not run until
/// resumed, so the Job object can contain it before any code executes.
#[cfg(windows)]
const CREATE_SUSPENDED: u32 = 0x00000004;
/// Exit code a bounded Windows SSH run reports after the Job object killed
/// the client tree. OpenSSH uses 255 for a lost connection, and
/// `Output::uncertain` already treats it as an outcome the client cannot
/// attest to, which is exactly what a kill means.
#[cfg(windows)]
const KILLED_EXIT_CODE: u32 = 255;
/// The named pipe the Windows OpenSSH Authentication Agent listens on. The
/// runner points `IdentityAgent` at it explicitly so the client's agent
/// access is deterministic instead of relying on the default probe.
#[cfg(windows)]
const AGENT_PIPE: &str = r"\\.\pipe\openssh-ssh-agent";

/// The captured result of one SSH client run. Public only so the Windows
/// integration-test seam can name it; the `hosts::ssh` module stays private.
#[derive(Debug, Serialize)]
pub struct Output {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
    pub timed_out: bool,
}

impl Output {
    pub fn success(&self) -> bool {
        self.code == Some(0) && !self.timed_out
    }

    /// OpenSSH reports 255 on connection loss, including loss after the
    /// remote process started. A killed client cannot attest to its outcome.
    pub fn uncertain(&self) -> bool {
        self.timed_out || matches!(self.code, None | Some(255))
    }
}

pub(super) fn private_dir(path: &Path) -> Result<(), String> {
    match crate::owner_only::create_dir(path, false) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(err) => return Err(error(err)),
    }
    let meta = path.symlink_metadata().map_err(error)?;
    #[cfg(unix)]
    let private = meta.is_dir() && meta.mode() & 0o077 == 0 && meta.uid() == uid();
    #[cfg(windows)]
    let private = meta.is_dir()
        && !meta.file_type().is_symlink()
        && crate::owner_only::is_owner_only(path).map_err(error)?;
    if !private {
        return Err(
            "SSH state folders must be private, owned by the controller, and not symlinks.".into(),
        );
    }
    Ok(())
}

#[cfg(unix)]
fn uid() -> u32 {
    // This application supports its SSH runner on Unix hosts.
    std::fs::metadata("/proc/self")
        .map(|meta| meta.uid())
        .unwrap_or(u32::MAX)
}

pub fn key_file(dir: &Path, reference: &str) -> Result<PathBuf, String> {
    if !super::name_ok(reference) {
        return Err("Select a registered SSH key file name.".into());
    }
    // W5: every key in the state folder is an Entropy-managed copy. On
    // Windows a managed copy is sealed with DPAPI for the current user; a
    // pre-W5 plaintext copy is upgraded in place when the key is validated
    // for use. Keys outside the state folder (the operator's own files) are
    // never touched. The Windows OpenSSH client reads a real key file, so
    // `with_plain_key` materialises the plaintext only for the duration of a
    // run; no plaintext copy persists.
    let path = dir.join(reference);
    let meta = path
        .symlink_metadata()
        .map_err(|_| "SSH key is not installed on the controller.")?;
    #[cfg(unix)]
    let private = meta.is_file()
        && meta.mode() & 0o077 == 0
        && meta.uid() == uid()
        && meta.nlink() == 1
        && meta.len() != 0
        && meta.len() <= MAX_KEY_BYTES;
    #[cfg(windows)]
    let private = meta.is_file()
        && !meta.file_type().is_symlink()
        && crate::owner_only::is_owner_only(&path).map_err(error)?
        && meta.len() != 0
        && meta.len() <= MAX_KEY_BYTES + WRAPPED_SLACK;
    if !private {
        return Err("SSH key must be a private controller-owned file, not a link.".into());
    }
    #[cfg(windows)]
    migrate_managed_key(&path);
    Ok(path)
}

/// Seal a pre-W5 plaintext managed key in place. The bytes are the ones this
/// read already parsed, so there is no second unbounded read. Before renaming,
/// the target is re-checked to still hold exactly those bytes: a key changed
/// under us belongs to whoever changed it and is left alone. A failure is
/// surfaced on stderr and the plaintext key keeps working; the next
/// validation retries.
#[cfg(windows)]
fn migrate_managed_key(path: &Path) {
    let mut bytes = Vec::new();
    let opened = std::fs::File::open(path).and_then(|file| {
        file.take(MAX_KEY_BYTES + WRAPPED_SLACK + 1)
            .read_to_end(&mut bytes)
    });
    if let Err(err) = opened {
        eprintln!(
            "Cannot read SSH key {}; skipping the DPAPI upgrade: {err}",
            path.display()
        );
        return;
    }
    // The tag, not the length, decides which form the file holds; anything
    // larger than a plaintext key is already wrapped or out of range.
    if bytes.starts_with(crate::dpapi::KEY_FILE_TAG) || bytes.len() > MAX_KEY_BYTES as usize {
        return;
    }
    let payload = match crate::dpapi::wrap(&bytes) {
        Ok(payload) => payload,
        Err(err) => {
            eprintln!(
                "Cannot DPAPI-protect SSH key {}; keeping the plaintext key: {err}",
                path.display()
            );
            return;
        }
    };
    let dir = match path.parent() {
        Some(dir) => dir,
        None => return,
    };
    let staging = dir.join(format!(".key.{}", Uuid::new_v4()));
    let outcome = (|| -> std::io::Result<bool> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        let mut staged = crate::owner_only::create_private(&staging, &mut options)?;
        staged.write_all(&payload)?;
        staged.sync_all()?;
        drop(staged);
        let mut current = Vec::new();
        std::fs::File::open(path)?
            .take(MAX_KEY_BYTES + WRAPPED_SLACK + 1)
            .read_to_end(&mut current)?;
        if current != bytes {
            return Ok(false);
        }
        std::fs::rename(&staging, path)?;
        Ok(true)
    })();
    match outcome {
        Ok(true) => {}
        Ok(false) => {
            let _ = std::fs::remove_file(staging);
        }
        Err(err) => {
            let _ = std::fs::remove_file(&staging);
            eprintln!(
                "Cannot DPAPI-protect SSH key {}; keeping the plaintext key: {err}",
                path.display()
            );
        }
    }
}

/// Removes the plaintext copy of a managed key when the run ends — including
/// when the run unwinds — so neither an error path nor a panic can leave key
/// material on disk. A deletion failure is reported on stderr because a copy
/// that survives is a leak; a staging file that was never created is
/// expected and stays silent.
#[cfg_attr(not(windows), allow(dead_code))]
struct PlainKeyCopy<'a>(&'a Path);

impl Drop for PlainKeyCopy<'_> {
    fn drop(&mut self) {
        if let Err(err) = std::fs::remove_file(self.0) {
            if err.kind() != std::io::ErrorKind::NotFound {
                eprintln!(
                    "Cannot remove the plaintext SSH key copy {}; it holds key material: {err}",
                    self.0.display()
                );
            }
        }
    }
}

/// Hand the key to `f` as a real file for the OpenSSH client without leaving
/// a plaintext copy behind: a DPAPI-managed key is unwrapped into a private
/// temp file inside the same owner-only folder and removed after `f`
/// returns; a plaintext (not yet upgraded) key is passed through. Unix
/// always passes the managed file through.
pub fn with_plain_key<R>(path: &Path, f: impl FnOnce(&Path) -> R) -> Result<R, String> {
    #[cfg(not(windows))]
    {
        let _ = path;
        Ok(f(path))
    }
    #[cfg(windows)]
    {
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .and_then(|file| {
                file.take(MAX_KEY_BYTES + WRAPPED_SLACK + 1)
                    .read_to_end(&mut bytes)
            })
            .map_err(error)?;
        let Some(body) = bytes.strip_prefix(crate::dpapi::KEY_FILE_TAG) else {
            return Ok(f(path));
        };
        let plain = crate::dpapi::unprotect(body).map_err(error)?;
        let dir = path.parent().ok_or("The SSH key path has no directory.")?;
        let staging = dir.join(format!(".key.{}", Uuid::new_v4()));
        let written = (|| -> std::io::Result<()> {
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            let mut staged = crate::owner_only::create_private(&staging, &mut options)?;
            staged.write_all(&plain)?;
            staged.sync_all()
        })();
        // The guard covers every exit: a failed write, a run that returns an
        // error, and a run that unwinds.
        let guard = PlainKeyCopy(&staging);
        if let Err(err) = written {
            drop(guard);
            return Err(error(err));
        }
        let out = f(&staging);
        drop(guard);
        Ok(out)
    }
}

/// Narrow seam for the Windows-only integration test
/// `tests/windows_ssh.rs`: run `capture` against a caller-built command
/// with a permissive heartbeat, so the bounded execution path is exercised
/// against a local dummy child without network or sshd.
#[cfg(windows)]
pub fn capture_for_test(command: &mut Command, timeout: Duration) -> Result<Output, String> {
    capture(command, timeout, &|| Ok(()))
}

#[cfg(unix)]
fn command(program: &Path) -> Command {
    let mut command = Command::new(program);
    command.env_clear().env("LC_ALL", "C");
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        let parent = std::process::id() as libc::pid_t;
        // Do not leave an authenticated local SSH client running if the
        // controller dies. The remote effect may still have happened.
        unsafe {
            command.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::getppid() != parent {
                    return Err(std::io::Error::other("controller exited"));
                }
                Ok(())
            });
        }
    }
    command
}

/// The Windows OpenSSH client location: the system install under
/// `%SystemRoot%\System32\OpenSSH`, then PATH for non-standard installs.
/// Resolved per call; the controller never downloads or bundles a client.
#[cfg(windows)]
fn ssh_program(name: &str) -> Result<PathBuf, String> {
    let file = format!("{name}.exe");
    if let Some(root) = std::env::var_os("SystemRoot") {
        let candidate = PathBuf::from(root)
            .join("System32")
            .join("OpenSSH")
            .join(&file);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
        let candidate = dir.join(&file);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err("The Windows OpenSSH client is not installed on the controller.".into())
}

#[cfg(windows)]
fn command(program: &Path) -> Command {
    let mut command = Command::new(program);
    command.env_clear();
    // Windows OpenSSH exits 255 before connecting without ProgramData.
    for name in ["SystemRoot", "ProgramData"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
}

fn drain(mut pipe: impl Read) -> std::io::Result<(String, bool)> {
    let mut bytes = Vec::new();
    let mut chunk = [0; 8192];
    let mut truncated = false;
    loop {
        let n = pipe.read(&mut chunk)?;
        if n == 0 {
            return Ok((String::from_utf8_lossy(&bytes).into_owned(), truncated));
        }
        let keep = n.min(LIMIT - bytes.len());
        bytes.extend_from_slice(&chunk[..keep]);
        truncated |= keep < n;
    }
}

/// Resume the primary thread of a client spawned with `CREATE_SUSPENDED`.
///
/// A suspended client has not executed any code yet, so the primary thread
/// is the only thread in the process; the Toolhelp snapshot finds it by
/// owner PID and `OpenThread` opens it with the resume right. `ResumeThread`
/// must report the previous suspend count — exactly 1 for a child spawned
/// suspended — and drive it to 0. Anything else (0 = never suspended,
/// greater than 1 = still suspended, `(DWORD)-1` = failure) is an anomaly:
/// the caller reaps the client and fails. `std`'s own
/// `ChildExt::main_thread_handle` is still unstable (rust issue #96723) and
/// `ResumeThread` on a process handle always fails, so the thread handle is
/// discovered here with supported Win32 APIs only.
#[cfg(windows)]
fn resume_main_thread(child: &std::process::Child) -> std::io::Result<()> {
    let pid = child.id();
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error());
    }
    let outcome = (|| -> std::io::Result<()> {
        let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
        entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
        if unsafe { Thread32First(snapshot, &mut entry) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut threads = 0u32;
        let mut primary = 0u32;
        loop {
            if entry.th32OwnerProcessID == pid {
                threads += 1;
                primary = entry.th32ThreadID;
            }
            if unsafe { Thread32Next(snapshot, &mut entry) } == 0 {
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() != Some(ERROR_NO_MORE_FILES as i32) {
                    return Err(error);
                }
                break;
            }
        }
        if threads != 1 {
            return Err(std::io::Error::other(format!(
                "the suspended SSH client has {threads} threads; expected only its primary thread"
            )));
        }
        let thread = owned_thread(primary, pid)?;
        let previous = unsafe { ResumeThread(thread.as_raw_handle()) };
        if previous != 1 {
            return Err(std::io::Error::other(format!(
                "unexpected primary-thread suspend count {previous} when resuming the SSH client"
            )));
        }
        Ok(())
    })();
    unsafe {
        CloseHandle(snapshot);
    }
    outcome
}

#[cfg(windows)]
fn owned_thread(id: u32, pid: u32) -> std::io::Result<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    let handle = unsafe {
        OpenThread(
            THREAD_SUSPEND_RESUME | THREAD_QUERY_LIMITED_INFORMATION,
            0,
            id,
        )
    };
    if handle.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    let thread = unsafe { OwnedHandle::from_raw_handle(handle) };
    // The numeric thread ID may have been reused since the snapshot.
    let owner = unsafe { GetProcessIdOfThread(thread.as_raw_handle()) };
    if owner == 0 || owner != pid {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "SSH thread owner mismatch",
        ));
    }
    Ok(thread)
}

#[cfg(windows)]
pub fn check_thread_owner(id: u32, pid: u32) -> std::io::Result<()> {
    owned_thread(id, pid).map(drop)
}

fn capture(
    command: &mut Command,
    timeout: Duration,
    heartbeat: &dyn Fn() -> Result<(), String>,
) -> Result<Output, String> {
    heartbeat()?;
    // Containment precedes execution: the job exists before the client
    // spawns, and the client starts suspended inside it. A job-creation
    // failure therefore leaves no client running, and no descendant can
    // start outside the job.
    #[cfg(windows)]
    let job = crate::windows_exec::Job::create()
        .map_err(|_| "Could not confine the controller SSH client.")?;
    #[cfg(windows)]
    command.creation_flags(CREATE_SUSPENDED);
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| "Could not start the controller SSH client.")?;
    #[cfg(windows)]
    {
        if job.assign(AsRawHandle::as_raw_handle(&child)).is_err() {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Could not confine the controller SSH client.".into());
        }
        // Resume the primary thread: from this moment the job contains
        // everything the client can start. An anomaly reaps the client.
        if let Err(err) = resume_main_thread(&child) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error(err));
        }
    }
    let deadline = Instant::now() + timeout;
    let mut next_beat = Instant::now() + Duration::from_secs(2);
    std::thread::scope(|scope| {
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let out = scope.spawn(move || drain(stdout));
        let err = scope.spawn(move || drain(stderr));
        let mut timed_out = false;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    // The leader is gone; anything still in the job can only
                    // be a stray holder of the inherited output pipes. End
                    // it before joining the readers so the join is bounded
                    // by the job, never by a pipe that never reaches EOF.
                    #[cfg(windows)]
                    job.terminate(KILLED_EXIT_CODE);
                    break Ok(status);
                }
                Ok(None) if Instant::now() < deadline => {}
                Ok(None) => {
                    timed_out = true;
                    #[cfg(windows)]
                    kill(&mut child, &job);
                    #[cfg(unix)]
                    kill(&mut child);
                    break child.wait().map_err(error);
                }
                Err(err) => {
                    #[cfg(windows)]
                    kill(&mut child, &job);
                    #[cfg(unix)]
                    kill(&mut child);
                    let _ = child.wait();
                    break Err(error(err));
                }
            }
            if Instant::now() >= next_beat {
                if let Err(err) = heartbeat() {
                    #[cfg(windows)]
                    kill(&mut child, &job);
                    #[cfg(unix)]
                    kill(&mut child);
                    let _ = child.wait();
                    break Err(err);
                }
                next_beat = Instant::now() + Duration::from_secs(2);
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
        Ok(Output {
            code: status.code(),
            stdout,
            stderr,
            truncated: out_cut || err_cut,
            timed_out,
        })
    })
}

/// End a timed-out or unhealthy SSH client. Unix kills the client process;
/// the controller-death case is already covered by the parent-death signal
/// set at spawn. Windows terminates the whole job tree with the exit code
/// OpenSSH reserves for a lost connection.
#[cfg(unix)]
fn kill(child: &mut std::process::Child) {
    let _ = child.kill();
}

#[cfg(windows)]
fn kill(child: &mut std::process::Child, job: &crate::windows_exec::Job) {
    job.terminate(KILLED_EXIT_CODE);
    let _ = child.kill();
}

/// The one Ed25519 host key a keyscan capture holds, or `None` when the
/// capture is ambiguous, malformed or holds a foreign key type. Comment
/// lines are ignored; anything else must be exactly one record.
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

/// The `SHA256:...` fingerprint of an Ed25519 public-key blob in SSH wire
/// form, or `None` when the blob is not one.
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

/// The remote command line: OpenSSH executes it via the remote login shell,
/// so every argument is quoted as a literal. No agent input is used to
/// construct argv.
fn remote_command(argv: &[String]) -> Result<String, String> {
    Ok(format!(
        "LC_ALL=C {}",
        shlex::try_join(argv.iter().map(String::as_str))
            .map_err(|_| "Invalid runbook argument.")?
    ))
}

/// The strict SSH option pairs both platforms share. `global_known_hosts`
/// and `identity_agent` are the only platform-shaped values: Unix uses
/// `/dev/null` and no agent, Windows uses `NUL` and the named-pipe agent.
/// Callers prepend `-o` to each pair and may append platform extras such as
/// `ControlMaster=no`.
fn strict_options(
    host_id: &str,
    key: &str,
    known_hosts: &str,
    global_known_hosts: &str,
    identity_agent: &str,
) -> Vec<String> {
    vec![
        "BatchMode=yes".into(),
        "StrictHostKeyChecking=yes".into(),
        format!("GlobalKnownHostsFile={global_known_hosts}"),
        format!("UserKnownHostsFile={known_hosts}"),
        format!("IdentityFile={key}"),
        format!("HostKeyAlias={host_id}"),
        "HostKeyAlgorithms=ssh-ed25519".into(),
        "UpdateHostKeys=no".into(),
        format!("IdentityAgent={identity_agent}"),
        "IdentitiesOnly=yes".into(),
        "ForwardAgent=no".into(),
        "ClearAllForwardings=yes".into(),
        "ConnectTimeout=5".into(),
        "ServerAliveInterval=5".into(),
        "ServerAliveCountMax=2".into(),
    ]
}

/// A path that is safe inside an `-o key=value` argument: absolute and
/// normalized, quoted so spaces and backslashes survive the parser, and
/// free of the characters the parser would act on. Verified offline with
/// `ssh -G`: quotes are stripped and spaces survive, but `%h`-style tokens
/// expand even inside quotes in `UserKnownHostsFile`, so a `%` in the path
/// must be rejected; a `"` would end the value early, `$` matches the Unix
/// rejection policy, and control characters break the argument.
#[cfg(windows)]
fn windows_config_path(path: &Path) -> Result<String, String> {
    let text = path.to_str().ok_or("Unsupported SSH state path.")?;
    if !path.is_absolute() {
        return Err("Unsupported SSH state path.".into());
    }
    if text.contains(['"', '%', '$']) || text.bytes().any(|b| b.is_ascii_control()) {
        return Err("Unsupported SSH state path.".into());
    }
    Ok(format!("\"{text}\""))
}

pub(super) fn scan(host: &Host) -> Result<(String, String), String> {
    #[cfg(windows)]
    let program = ssh_program("ssh-keyscan")?;
    #[cfg(unix)]
    let program = PathBuf::from("/usr/bin/ssh-keyscan");
    let output = capture(
        command(&program).args([
            "-T",
            "5",
            "-t",
            "ed25519",
            "-p",
            &host.port.to_string(),
            &host.address,
        ]),
        CONNECT_TIMEOUT,
        &|| Ok(()),
    )?;
    let key = single_host_key(&output.stdout).filter(|_| output.success() && !output.truncated);
    if let Some(key) = key {
        let raw = base64::engine::general_purpose::STANDARD
            .decode(key)
            .map_err(|_| "Invalid SSH host key.")?;
        if let Some(fingerprint) = ed25519_fingerprint(&raw) {
            return Ok((format!("ssh-ed25519 {key}"), fingerprint));
        }
    }
    Err("Could not read one Ed25519 host key from the configured SSH address.".into())
}

fn operation_timeout(argv: &[String], mutating: bool) -> Duration {
    if !mutating {
        CONNECT_TIMEOUT
    } else if argv.iter().any(|arg| arg == "apt-get") {
        APT_TIMEOUT
    } else if argv.len() > 1 && argv[0] == "docker" && argv[1] == "compose" {
        COMPOSE_TIMEOUT
    } else {
        OPERATION_TIMEOUT
    }
}

pub(super) fn run(
    host: &Host,
    key: &Path,
    known_hosts: &Path,
    argv: &[String],
    mutating: bool,
    heartbeat: &dyn Fn() -> Result<(), String>,
) -> Result<Output, String> {
    let remote = remote_command(argv)?;
    let port = host.port.to_string();
    let timeout = operation_timeout(argv, mutating);
    #[cfg(windows)]
    {
        let program = ssh_program("ssh")?;
        // A managed key may be a DPAPI blob the client cannot read; hand the
        // client a materialised plaintext file for the duration of the run
        // and remove the copy afterwards, including when the run fails.
        let outcome = with_plain_key(key, |plain| -> Result<Output, String> {
            let key_path = windows_config_path(plain)?;
            let known = windows_config_path(known_hosts)?;
            let mut options = strict_options(&host.id, &key_path, &known, "NUL", AGENT_PIPE);
            // Windows OpenSSH has no connection multiplexing; say so
            // explicitly so no config can re-enable it.
            options.push("ControlMaster=no".into());
            let mut command = command(&program);
            command.args(["-F", "NUL", "-n", "-T"]);
            for option in &options {
                command.arg("-o").arg(option);
            }
            command.args(["-l", &host.user, "-p", &port, "--", &host.address, &remote]);
            capture(&mut command, timeout, heartbeat)
        })?;
        outcome
    }
    #[cfg(unix)]
    {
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
        let program = PathBuf::from("/usr/bin/ssh");
        let options = strict_options(
            &host.id,
            &config_path(key)?,
            &config_path(known_hosts)?,
            "/dev/null",
            "none",
        );
        let mut command = command(&program);
        command.args(["-F", "/dev/null", "-n", "-T"]);
        for option in &options {
            command.arg("-o").arg(option);
        }
        command.args(["-l", &host.user, "-p", &port, "--", &host.address, &remote]);
        capture(&mut command, timeout, heartbeat)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    #[ignore = "requires a disposable loopback sshd and ENTROPY_SSH_FIXTURE directory"]
    fn windows_loopback_requires_the_pinned_host_key() {
        let dir = PathBuf::from(std::env::var_os("ENTROPY_SSH_FIXTURE").unwrap());
        let host = Host {
            id: "entropy-fixture".into(),
            address: "127.0.0.1".into(),
            port: 22414,
            user: "entropytest".into(),
            name: "fixture".into(),
            project_id: "fixture".into(),
            key_ref: "client".into(),
            tags: Default::default(),
            hypervisor_id: None,
            runbooks: Default::default(),
            max_dry_run_minutes: 1,
            pin: None,
            candidate: None,
        };
        let public = |file: &str| {
            std::fs::read_to_string(dir.join(file))
                .unwrap()
                .split_whitespace()
                .take(2)
                .collect::<Vec<_>>()
                .join(" ")
        };
        let expected = public("host.pub");
        assert_eq!(scan(&host).unwrap().0, expected);
        let key = key_file(&dir, &host.key_ref).unwrap();
        assert!(std::fs::read(&key)
            .unwrap()
            .starts_with(crate::dpapi::KEY_FILE_TAG));
        let known = dir.join("known_hosts");
        let connect = |pin: &str| {
            std::fs::write(&known, format!("{} {pin}\n", host.id)).unwrap();
            run(&host, &key, &known, &["whoami".into()], false, &|| Ok(())).unwrap()
        };
        let accepted = connect(&expected);
        assert!(accepted.success(), "{}", accepted.stderr);
        assert_eq!(accepted.stdout.trim(), host.user);
        let rejected = connect(&public("client.pub"));
        assert_eq!(rejected.code, Some(255));
        assert!(rejected.stderr.contains("Host key verification failed"));
    }

    fn keyscan_line() -> &'static str {
        "target.example ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFixtureFixtureFixtureFixtureFixture1"
    }

    #[test]
    fn scan_accepts_one_ed25519_key_and_ignores_comments() {
        let stdout = format!("# comment\n{}\n", keyscan_line());
        assert_eq!(
            single_host_key(&stdout),
            Some("AAAAC3NzaC1lZDI1NTE5AAAAIFixtureFixtureFixtureFixtureFixture1")
        );
    }

    #[test]
    fn scan_rejects_ambiguous_or_foreign_keys() {
        // Two entries: the pin must be unambiguous.
        assert_eq!(
            single_host_key(&format!("{}\n{}\n", keyscan_line(), keyscan_line())),
            None
        );
        // A foreign key type is never accepted.
        let rsa = "target.example ssh-rsa AAAAB3NzaC1yc2EAAAABIwAAAQEAfixture";
        assert_eq!(single_host_key(rsa), None);
        // A trailing field means the line is not a clean keyscan record.
        assert_eq!(
            single_host_key(&format!("{} trailing", keyscan_line())),
            None
        );
        // Missing fields and empty output are rejected.
        assert_eq!(single_host_key("target.example ssh-ed25519"), None);
        assert_eq!(single_host_key(""), None);
        assert_eq!(single_host_key("# only a comment\n"), None);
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
        // Short blobs and foreign headers are rejected.
        assert_eq!(ed25519_fingerprint(&raw[..raw.len() - 1]), None);
        let mut foreign = raw.clone();
        foreign[4] = b'x';
        assert_eq!(ed25519_fingerprint(&foreign), None);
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
    fn upgrade_and_compose_operations_get_a_long_limit() {
        let argv = |text: &str| -> Vec<String> { text.split(' ').map(str::to_owned).collect() };
        let minutes = |n: u64| Duration::from_secs(n * 60);
        let apt = argv("sudo -n env DEBIAN_FRONTEND=noninteractive apt-get -y install -- a=1");
        assert_eq!(operation_timeout(&apt, true), minutes(60));
        for tail in ["pull -- web", "up -d --no-deps -- web"] {
            let compose = argv(&format!("docker compose --project-directory /srv {tail}"));
            assert_eq!(operation_timeout(&compose, true), minutes(30));
        }
        assert_eq!(
            operation_timeout(&argv("docker image tag a b"), true),
            minutes(3)
        );
        assert_eq!(operation_timeout(&apt, false), CONNECT_TIMEOUT);
    }

    #[test]
    fn unix_options_keep_the_strict_policy() {
        let options = strict_options("host-1", "\"/k\"", "\"/kh\"", "/dev/null", "none");
        assert_eq!(
            options,
            vec![
                "BatchMode=yes",
                "StrictHostKeyChecking=yes",
                "GlobalKnownHostsFile=/dev/null",
                "UserKnownHostsFile=\"/kh\"",
                "IdentityFile=\"/k\"",
                "HostKeyAlias=host-1",
                "HostKeyAlgorithms=ssh-ed25519",
                "UpdateHostKeys=no",
                "IdentityAgent=none",
                "IdentitiesOnly=yes",
                "ForwardAgent=no",
                "ClearAllForwardings=yes",
                "ConnectTimeout=5",
                "ServerAliveInterval=5",
                "ServerAliveCountMax=2",
            ]
        );
    }

    #[test]
    fn windows_options_use_the_named_pipe_agent_and_disable_multiplexing() {
        let mut options = strict_options(
            "host-1",
            r"C:\k",
            r"C:\kh",
            "NUL",
            r"\\.\pipe\openssh-ssh-agent",
        );
        options.push("ControlMaster=no".into());
        assert!(options.contains(&"GlobalKnownHostsFile=NUL".to_string()));
        assert!(options.contains(&r"IdentityAgent=\\.\pipe\openssh-ssh-agent".to_string()));
        assert!(options.contains(&"ControlMaster=no".to_string()));
        assert!(options.contains(&"StrictHostKeyChecking=yes".to_string()));
        assert!(options.contains(&"IdentitiesOnly=yes".to_string()));
    }

    fn guard_file(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("entropy-ssh-guard-{name}-{}", std::process::id()))
    }

    #[test]
    fn plain_key_copy_is_removed_after_the_run() {
        let path = guard_file("normal");
        std::fs::write(&path, b"key material").unwrap();
        {
            let _guard = PlainKeyCopy(&path);
        }
        assert!(!path.exists(), "the plaintext copy must not persist");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn plain_key_copy_is_removed_when_the_run_unwinds() {
        let path = guard_file("unwind");
        std::fs::write(&path, b"key material").unwrap();
        let outcome = std::panic::catch_unwind(|| {
            let _guard = PlainKeyCopy(&path);
            panic!("the run failed");
        });
        assert!(outcome.is_err(), "the panic must propagate");
        assert!(
            !path.exists(),
            "unwinding must not leave the plaintext copy behind"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn plain_key_copy_reports_a_failed_deletion_without_panicking() {
        // A directory cannot be removed by `remove_file`: the failure stays
        // observable on stderr and the guard does not turn it into a panic.
        let path = guard_file("failure");
        std::fs::create_dir_all(&path).unwrap();
        {
            let _guard = PlainKeyCopy(&path);
        }
        assert!(
            path.exists(),
            "the unremovable copy must remain, not vanish silently"
        );
        let _ = std::fs::remove_dir_all(&path);
    }

    #[cfg(windows)]
    #[test]
    fn windows_config_paths_quote_and_reject_parser_metacharacters() {
        // Spaces and backslashes survive inside the quotes.
        let spaced = windows_config_path(Path::new(r"C:\Users\a b\known-hosts")).unwrap();
        assert_eq!(spaced, r#""C:\Users\a b\known-hosts""#);
        // `%` starts token expansion even inside quotes; `"` ends the value;
        // `$` matches the Unix policy and stays rejected.
        assert!(windows_config_path(Path::new(r"C:\a%hb\kh")).is_err());
        assert!(windows_config_path(Path::new(r"C:\a$hb\kh")).is_err());
        assert!(windows_config_path(Path::new("C:\\a\"b\\kh")).is_err());
        // Control characters and relative paths are not normalized state paths.
        assert!(windows_config_path(Path::new("C:\x07\nb")).is_err());
        assert!(windows_config_path(Path::new("relative\\kh")).is_err());
    }
}

pub(super) fn redact(output: &str) -> String {
    // Never persist PEM private-key blocks, including an unterminated block
    // in a truncated capture. Also apply the normal trace redactor.
    let mut text = String::new();
    let mut private = false;
    for line in output.lines() {
        if line.contains("-----BEGIN") && line.contains("PRIVATE KEY-----") {
            private = true;
            text.push_str("[private key redacted]\n");
        }
        if !private {
            text.push_str(line);
            text.push('\n');
        }
        if line.contains("-----END") && line.contains("PRIVATE KEY-----") {
            private = false;
        }
    }
    crate::traces::TraceStore::redact(text.trim_end())
}
