//! Fixed OpenSSH invocation and bounded, redacted evidence. The destination
//! is a registered host, and a caller cannot supply SSH options or shell text.

use super::{error, Host};
#[cfg(unix)]
use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine};
use serde::Serialize;
#[cfg(unix)]
use sha2::{Digest, Sha256};
#[cfg(unix)]
use std::io::Read;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::{Command, Stdio};
#[cfg(unix)]
use std::time::{Duration, Instant};

#[cfg(unix)]
const LIMIT: usize = 32 * 1024;
#[cfg(unix)]
const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
#[cfg(unix)]
const OPERATION_TIMEOUT: Duration = Duration::from_secs(180);

#[derive(Debug, Serialize)]
pub(super) struct Output {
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

pub(super) fn key_file(dir: &Path, reference: &str) -> Result<PathBuf, String> {
    if !super::name_ok(reference) {
        return Err("Select a registered SSH key file name.".into());
    }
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
        && meta.len() <= 64 * 1024;
    #[cfg(windows)]
    let private = meta.is_file()
        && !meta.file_type().is_symlink()
        && crate::owner_only::is_owner_only(&path).map_err(error)?
        && meta.len() != 0
        && meta.len() <= 64 * 1024;
    if !private {
        return Err("SSH key must be a private controller-owned file, not a link.".into());
    }
    Ok(path)
}

#[cfg(unix)]
fn command(program: &str) -> Command {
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

#[cfg(unix)]
fn capture(
    command: &mut Command,
    timeout: Duration,
    heartbeat: &dyn Fn() -> Result<(), String>,
) -> Result<Output, String> {
    heartbeat()?;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| "Could not start the controller SSH client.")?;
    let deadline = Instant::now() + timeout;
    let mut next_beat = Instant::now() + Duration::from_secs(2);
    std::thread::scope(|scope| {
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
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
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
            if Instant::now() >= next_beat {
                if let Err(err) = heartbeat() {
                    let _ = child.kill();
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

pub(super) fn scan(host: &Host) -> Result<(String, String), String> {
    #[cfg(windows)]
    {
        let _ = host;
        return Err("SSH host scans are not available on Windows yet.".into());
    }
    #[cfg(unix)]
    {
        let output = capture(
            command("/usr/bin/ssh-keyscan").args([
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
        let mut lines = output.stdout.lines().filter(|line| !line.starts_with('#'));
        let key = lines.next().and_then(|line| {
            let mut parts = line.split_ascii_whitespace();
            parts.next()?;
            let kind = parts.next()?;
            let key = parts.next()?;
            (kind == "ssh-ed25519" && parts.next().is_none()).then_some(key)
        });
        if let Some(key) =
            key.filter(|_| output.success() && !output.truncated && lines.next().is_none())
        {
            let raw = base64::engine::general_purpose::STANDARD
                .decode(key)
                .map_err(|_| "Invalid SSH host key.")?;
            const HEADER: &[u8] = b"\0\0\0\x0bssh-ed25519\0\0\0\x20";
            if raw.len() == HEADER.len() + 32 && raw.starts_with(HEADER) {
                let fingerprint =
                    format!("SHA256:{}", STANDARD_NO_PAD.encode(Sha256::digest(&raw)));
                return Ok((format!("ssh-ed25519 {key}"), fingerprint));
            }
        }
        Err("Could not read one Ed25519 host key from the configured SSH address.".into())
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
    #[cfg(windows)]
    {
        let _ = (host, key, known_hosts, argv, mutating, heartbeat);
        return Err("SSH runs are not available on Windows yet.".into());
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
        // OpenSSH executes the remote command via the remote login shell. Quote
        // each argument as a literal; no agent input is used to construct argv.
        let remote = format!(
            "LC_ALL=C {}",
            shlex::try_join(argv.iter().map(String::as_str))
                .map_err(|_| "Invalid runbook argument.")?
        );
        capture(
            command("/usr/bin/ssh").args([
                "-F",
                "/dev/null",
                "-n",
                "-T",
                "-o",
                "BatchMode=yes",
                "-o",
                "StrictHostKeyChecking=yes",
                "-o",
                "GlobalKnownHostsFile=/dev/null",
                "-o",
                &format!("UserKnownHostsFile={}", config_path(known_hosts)?),
                "-o",
                &format!("IdentityFile={}", config_path(key)?),
                "-o",
                &format!("HostKeyAlias={}", host.id),
                "-o",
                "HostKeyAlgorithms=ssh-ed25519",
                "-o",
                "UpdateHostKeys=no",
                "-o",
                "IdentityAgent=none",
                "-o",
                "IdentitiesOnly=yes",
                "-o",
                "ForwardAgent=no",
                "-o",
                "ClearAllForwardings=yes",
                "-o",
                "ConnectTimeout=5",
                "-o",
                "ServerAliveInterval=5",
                "-o",
                "ServerAliveCountMax=2",
                "-l",
                &host.user,
                "-p",
                &host.port.to_string(),
                "--",
                &host.address,
                &remote,
            ]),
            if mutating {
                OPERATION_TIMEOUT
            } else {
                CONNECT_TIMEOUT
            },
            heartbeat,
        )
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
