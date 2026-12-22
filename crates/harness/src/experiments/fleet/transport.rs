//! Transports for the fleet (plan 4.3): pinned SSH hosts and authenticated
//! outbound workers, one message set.
//!
//! The SSH transport reuses the existing pinned SSH profiles: a fleet SSH
//! worker references one registered host, and every connection fact —
//! address, login user, port, the controller-managed key and the confirmed
//! Ed25519 host-key pin — is resolved from that profile store. The API never
//! accepts an address or a key path from a caller. One fixed OpenSSH
//! invocation carries the run: strict host-key checking against a
//! controller-written known_hosts file, `IdentitiesOnly`, and a remote
//! command that is the deployed worker binary plus typed flags. SSH itself
//! authenticates and encrypts, so frames are plain NDJSON lines.
//!
//! The outbound transport is the reverse: the worker dials a controller
//! listener and proves its registered token with a SHA-256 proof (the token
//! never travels). After the handshake every frame is AES-256-GCM sealed
//! with a fresh per-session key; the direction byte and sequence number are
//! authenticated additional data, so a reflected, reordered or replayed
//! frame fails to open even over a plain TCP network.

use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::Duration;

use serde_json::Value;

use super::protocol::{self, Msg};
use super::registry::Settings;

/// POSIX shell single-quote escaping, valid for the remote login shell.
pub fn shquote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('\'');
    for c in text.chars() {
        if c == '\'' {
            out.push_str("'\"'\"'");
        } else {
            out.push(c);
        }
    }
    out.push('\'');
    out
}

/// Wrap a script for the remote login shell via an explicit POSIX shell.
pub fn bash_remote(script: &str) -> String {
    format!("/bin/sh -c {}", shquote(script))
}

/// The directory below the user's home for fleet work on a worker host.
pub const HOME_SCRATCH: &str = ".local/state/entropy-fleet";

/// The default scratch directory of a worker process.
pub fn scratch_root() -> Result<PathBuf, String> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
        .map(|home| home.join(HOME_SCRATCH))
        .ok_or_else(|| "Fleet work needs HOME or an explicit scratch directory.".into())
}

/// The controller's own scratch directory, inside its state directory. A
/// local worker finds its verifiers below it.
pub fn controller_scratch(state_dir: &Path) -> PathBuf {
    state_dir.join("experiments").join("scratch")
}

/// An SSH client with no controller environment.
pub fn ssh_command(args: &[String]) -> Command {
    let mut command = Command::new(&args[0]);
    command.args(&args[1..]).env_clear();
    for name in ["PATH", "HOME"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
}

/// A resolved pinned SSH profile from the existing host store. Fleet never
/// takes a connection fact from the API; it reads the operator-confirmed
/// profile and fails closed when the pin is missing.
pub struct SshProfile {
    pub host_id: String,
    pub address: String,
    pub user: String,
    pub port: u16,
    /// The controller-managed key file, resolved from the profile's key ref.
    pub key_path: PathBuf,
    /// The confirmed `SHA256:` host-key fingerprint.
    pub fingerprint: String,
    /// The confirmed key in known_hosts field form, `ssh-ed25519 <base64>`.
    pub host_key_line: String,
}

impl SshProfile {
    /// The SSH destination `user@address`.
    pub fn destination(&self) -> String {
        format!("{}@{}", self.user, self.address)
    }

    /// The known_hosts line for this profile: bracketed for non-22 ports.
    pub fn known_hosts_line(&self) -> String {
        if self.port == 22 {
            format!("{} {}", self.address, self.host_key_line)
        } else {
            format!("[{}]:{} {}", self.address, self.port, self.host_key_line)
        }
    }
}

fn text_field(value: &Value, key: &str) -> Result<String, String> {
    value[key]
        .as_str()
        .filter(|s| !s.is_empty() && !s.contains('\0'))
        .map(str::to_string)
        .ok_or_else(|| format!("The SSH profile has no {key}."))
}

/// Resolve one registered host profile from the existing pinned SSH store.
/// The profile must exist, carry a confirmed pin and an installed key; an
/// unconfirmed host fails closed exactly like the runbook hosts do.
pub fn resolve_ssh_profile(state_dir: &Path, host_id: &str) -> Result<SshProfile, String> {
    let db = rusqlite::Connection::open(state_dir.join("hosts.db"))
        .map_err(|e| format!("cannot open the host profile store: {e}"))?;
    db.execute_batch("PRAGMA busy_timeout=5000;").ok();
    let data: Option<String> = rusqlite::OptionalExtension::optional(db.query_row(
        "SELECT data FROM hosts WHERE id=?1",
        [host_id],
        |row| row.get(0),
    ))
    .map_err(|e| format!("host profile lookup failed: {e}"))?;
    let data = data.ok_or_else(|| format!("Host profile {host_id} not found."))?;
    let host: Value =
        serde_json::from_str(&data).map_err(|_| "The host profile record is corrupt.")?;
    let address = text_field(&host, "address")?;
    let user = text_field(&host, "user")?;
    // The host store checks these. An edited record must not become an option.
    for value in [&address, &user] {
        if value.starts_with('-') || value.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err("The SSH profile has an unsafe user or address.".into());
        }
    }
    let port = host["port"].as_u64().unwrap_or(22);
    if !(1..=65535).contains(&port) {
        return Err("The host profile port is out of range.".into());
    }
    let key_ref = text_field(&host, "key_ref")?;
    let pin = &host["pin"];
    let fingerprint = text_field(pin, "fingerprint")
        .map_err(|_| "An operator must confirm the SSH host key before a fleet run.".to_string())?;
    let host_key_line = text_field(pin, "key")?;
    if !host_key_line.starts_with("ssh-ed25519 ") {
        return Err("Fleet pins Ed25519 host keys only.".into());
    }
    let keys_dir = state_dir.join("ssh-keys");
    let key_path = keys_dir.join(&key_ref);
    let meta = std::fs::metadata(&key_path)
        .map_err(|_| format!("The profile key {key_ref} is not installed on the controller."))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if !meta.is_file() || meta.permissions().mode() & 0o077 != 0 {
            return Err("The profile key must be an owner-only regular file.".into());
        }
    }
    #[cfg(not(unix))]
    if !meta.is_file() {
        return Err("The profile key must be a regular file.".into());
    }
    Ok(SshProfile {
        host_id: host_id.to_string(),
        address,
        user,
        port: port as u16,
        key_path,
        fingerprint,
        host_key_line,
    })
}

/// Write the confirmed pin into the fleet's known_hosts file for one profile,
/// replacing any earlier line for the same host. Strict host-key checking
/// then holds for every fleet invocation.
pub fn write_known_hosts(known_hosts: &Path, profile: &SshProfile) -> Result<(), String> {
    let host_prefix = if profile.port == 22 {
        format!("{} ", profile.address)
    } else {
        format!("[{}]:{}", profile.address, profile.port)
    };
    let existing = std::fs::read_to_string(known_hosts).unwrap_or_default();
    let mut kept: Vec<String> = existing
        .lines()
        .filter(|l| !l.starts_with(&host_prefix))
        .map(str::to_string)
        .collect();
    kept.push(profile.known_hosts_line());
    super::registry::write_owner_only(known_hosts, kept.join("\n").as_bytes())
}

/// The fixed OpenSSH options every fleet invocation carries. No caller
/// option can join this list; that is the whole point.
pub fn ssh_base_options(known_hosts: &Path, key: &Path, port: u16) -> Vec<String> {
    let mut opts = vec![
        "-F".to_string(),
        "/dev/null".to_string(),
        "-o".to_string(),
        "GlobalKnownHostsFile=/dev/null".to_string(),
        "-o".to_string(),
        "IdentityAgent=none".to_string(),
        "-o".to_string(),
        "ForwardAgent=no".to_string(),
        "-o".to_string(),
        "ControlMaster=no".to_string(),
        "-o".to_string(),
        "HostKeyAlgorithms=ssh-ed25519".to_string(),
        "-o".to_string(),
        "UpdateHostKeys=no".to_string(),
        "-o".to_string(),
        "BatchMode=yes".to_string(),
        "-o".to_string(),
        "StrictHostKeyChecking=yes".to_string(),
        "-o".to_string(),
        format!("UserKnownHostsFile={}", known_hosts.display()),
        "-o".to_string(),
        "IdentitiesOnly=yes".to_string(),
        "-i".to_string(),
        key.display().to_string(),
        "-o".to_string(),
        "ConnectTimeout=10".to_string(),
        "-o".to_string(),
        "ServerAliveInterval=15".to_string(),
        "-o".to_string(),
        "ServerAliveCountMax=4".to_string(),
        "-T".to_string(),
    ];
    if port != 22 {
        opts.push("-p".to_string());
        opts.push(port.to_string());
    }
    opts
}

/// The OpenSSH client binary: an owner override or the fixed name on PATH.
pub fn ssh_binary(settings: &Settings) -> String {
    settings
        .ssh_bin
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "ssh".to_string())
}

/// The full SSH argv for one worker launch: fixed options, the profile
/// destination, typed remote command.
pub fn ssh_launch_args(
    profile: &SshProfile,
    settings: &Settings,
    known_hosts: &Path,
    remote_command: &str,
) -> Vec<String> {
    let mut args = vec![ssh_binary(settings)];
    args.extend(ssh_base_options(
        known_hosts,
        &profile.key_path,
        profile.port,
    ));
    args.push("--".to_string());
    args.push(profile.destination());
    args.push(remote_command.to_string());
    args
}

/// The remote command for one SSH launch: the deployed worker binary plus
/// typed flags only. Every value is single-quote escaped; there is no shell
/// text a caller can inject.
pub fn worker_launch_command(
    remote_binary: &str,
    attempt: &str,
    root: &str,
    queue_bin: Option<&Path>,
    digest: &str,
) -> String {
    let mut parts = vec![
        shquote(remote_binary),
        "--transport".into(),
        "ssh".into(),
        "--attempt".into(),
        shquote(attempt),
    ];
    // Empty: the worker uses its own default below the remote home.
    if !root.is_empty() {
        parts.push("--root".into());
        parts.push(shquote(root));
    }
    if let Some(queue) = queue_bin {
        parts.push("--queue".into());
        parts.push(shquote(&queue.display().to_string()));
    }
    // The check and the start run in one shell, so that no second session
    // can see another file.
    bash_remote(&format!(
        "[ \"$(sha256sum {} | cut -c1-64)\" = {} ] || exit 71; exec {}",
        shquote(remote_binary),
        shquote(digest),
        parts.join(" ")
    ))
}

/// Deploy one content-addressed worker binary to an SSH host, verifying the
/// digest on the far side. Returns only after the remote file matches.
pub fn deploy_worker(
    profile: &SshProfile,
    settings: &Settings,
    known_hosts: &Path,
    binary: &Path,
    digest: &str,
    remote_path: &str,
) -> Result<(), String> {
    let bytes = std::fs::read(binary).map_err(|e| format!("{}: {e}", binary.display()))?;
    let actual = super::artifacts::sha256_hex(&bytes);
    if actual != digest {
        return Err(format!(
            "the local worker binary does not match its registered digest ({actual} != {digest})"
        ));
    }
    let tmp = format!("{remote_path}.tmp");
    let script = format!(
        "umask 077; install -d -m 700 {} && [ -O {} ] && cat > {} && got=$(sha256sum {} | cut -c1-64) && [ \"$got\" = \"{}\" ] && chmod 700 {} && mv -f {} {} || {{ rm -f {}; exit 71; }}",
        shquote(&remote_parent(remote_path)),
        shquote(&remote_parent(remote_path)),
        shquote(&tmp),
        shquote(&tmp),
        digest,
        shquote(&tmp),
        shquote(&tmp),
        shquote(remote_path),
        shquote(&tmp),
    );
    let args = ssh_launch_args(profile, settings, known_hosts, &bash_remote(&script));
    let mut child = ssh_command(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not spawn ssh for deployment: {e}"))?;
    {
        let mut stdin = child
            .stdin
            .take()
            .ok_or("deployment stdin pipe missing".to_string())?;
        stdin
            .write_all(&bytes)
            .map_err(|e| format!("worker transfer write failed: {e}"))?;
        stdin
            .flush()
            .map_err(|e| format!("worker transfer flush failed: {e}"))?;
        // Dropping stdin closes it, signalling end of transfer.
    }
    let output = child
        .wait_with_output()
        .map_err(|e| format!("worker deployment wait failed: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "worker deployment failed or the digest mismatched (exit {:?}): {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

fn remote_parent(path: &str) -> String {
    match path.rfind('/') {
        Some(index) if index > 0 => path[..index].to_string(),
        _ => ".".to_string(),
    }
}

/// Whether a remote file already exists with the expected digest.
pub fn remote_has_digest(
    profile: &SshProfile,
    settings: &Settings,
    known_hosts: &Path,
    remote_path: &str,
    digest: &str,
) -> bool {
    let script = format!(
        "[ -O {} ] && [ -f {} ] && [ $(sha256sum {} | cut -c1-64) = \"{}\" ]",
        shquote(&remote_parent(remote_path)),
        shquote(remote_path),
        shquote(remote_path),
        digest
    );
    let args = ssh_launch_args(profile, settings, known_hosts, &bash_remote(&script));
    ssh_command(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

// ---------------------------------------------------------------- framing

/// Read one newline-delimited frame with a hard size cap. Returns None at
/// end of stream.
pub fn read_line<R: Read>(reader: &mut R) -> Result<Option<String>, String> {
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    let mut total = 0usize;
    loop {
        let read = reader
            .read(&mut byte)
            .map_err(|e| format!("fleet read failed: {e}"))?;
        if read == 0 {
            return Ok(if line.is_empty() {
                None
            } else {
                Some(String::from_utf8_lossy(&line).to_string())
            });
        }
        total += 1;
        if total > protocol::MAX_FRAME {
            return Err("fleet frame exceeds the size cap".into());
        }
        if byte[0] == b'\n' {
            return Ok(Some(String::from_utf8_lossy(&line).to_string()));
        }
        line.push(byte[0]);
    }
}

/// Write one message as a single line.
pub fn write_line<W: Write>(writer: &mut W, msg: &Msg) -> Result<(), String> {
    let line = protocol::encode(msg)?;
    writer.write_all(line.as_bytes()).map_err(map_write)?;
    writer.flush().map_err(map_write)
}

fn map_write(err: std::io::Error) -> String {
    if err.kind() == ErrorKind::BrokenPipe {
        "fleet transport closed by the peer".into()
    } else {
        format!("fleet write failed: {err}")
    }
}

/// A sealed outbound frame: 4-byte big-endian length, then the AES-GCM
/// sealed line. The length prefix lets the receiver frame a byte stream.
pub fn write_frame<W: Write>(writer: &mut W, sealed: &[u8]) -> Result<(), String> {
    writer
        .write_all(&(sealed.len() as u32).to_be_bytes())
        .map_err(map_write)?;
    writer.write_all(sealed).map_err(map_write)?;
    writer.flush().map_err(map_write)
}

/// Read one sealed frame, returning the sealed bytes. A clean end of
/// stream at a frame boundary is `None`; a partial header is a torn
/// frame and stays an error, because the peer died mid-write.
pub fn read_frame<R: Read>(reader: &mut R) -> Result<Option<Vec<u8>>, String> {
    let mut header = [0u8; 4];
    let mut filled = 0;
    while filled < 4 {
        match reader.read(&mut header[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(ref e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(format!("fleet read failed: {e}")),
        }
    }
    if filled == 0 {
        return Ok(None);
    }
    if filled < 4 {
        return Err("sealed fleet frame header is torn".into());
    }
    let len = u32::from_be_bytes(header) as usize;
    if len > protocol::MAX_FRAME {
        return Err("sealed fleet frame exceeds the size cap".into());
    }
    let mut body = vec![0u8; len];
    reader.read_exact(&mut body).map_err(|e| {
        if e.kind() == ErrorKind::UnexpectedEof {
            "sealed fleet frame truncated".into()
        } else {
            format!("fleet read failed: {e}")
        }
    })?;
    Ok(Some(body))
}

// ---------------------------------------------------------------- sessions

/// One controller-side SSH worker session: the launched child plus its pipes.
/// The controller drives it from one thread, so a single combined handle is
/// enough; the worker side splits the channel instead.
pub struct SshSession {
    child: Child,
    stdin: ChildStdin,
    stdout: std::io::BufReader<ChildStdout>,
}

impl SshSession {
    /// Spawn the fixed SSH invocation. The caller has already written the
    /// confirmed pin into the known_hosts file.
    pub fn spawn(
        profile: &SshProfile,
        settings: &Settings,
        known_hosts: &Path,
        remote_command: &str,
    ) -> Result<Self, String> {
        let args = ssh_launch_args(profile, settings, known_hosts, remote_command);
        let mut child = ssh_command(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("could not spawn ssh: {e}"))?;
        let stdin = child
            .stdin
            .take()
            .ok_or("ssh stdin pipe missing".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or("ssh stdout pipe missing".to_string())?;
        Ok(Self {
            child,
            stdin,
            stdout: std::io::BufReader::new(stdout),
        })
    }

    pub fn send(&mut self, msg: &Msg) -> Result<(), String> {
        write_line(&mut self.stdin, msg)
    }

    /// Next worker message, or None when the session ended.
    pub fn recv(&mut self) -> Result<Option<Msg>, String> {
        match read_line(&mut self.stdout)? {
            Some(line) => Ok(Some(protocol::decode(&line)?)),
            None => Ok(None),
        }
    }

    /// The child process id, for audit and cleanup.
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Kill the SSH client tree and wait for it. Used when the controller
    /// enforces a deadline or a cancellation the worker did not honour.
    pub fn kill(mut self) -> Option<i32> {
        let _ = self.child.kill();
        self.child.wait().ok().and_then(|s| s.code())
    }

    /// Drain stderr for audit after the session ends.
    pub fn stderr(&mut self) -> String {
        let mut text = String::new();
        if let Some(mut err) = self.child.stderr.take() {
            let _ = err.read_to_string(&mut text);
        }
        text
    }
}

/// A sealed outbound session on the controller side, after the handshake.
/// Both directions frame with per-direction sequence numbers bound into the
/// AES-GCM additional data, with the controller's direction byte on
/// controller traffic and the worker's on worker traffic.
pub struct SealedSession<S: Read + Write> {
    stream: S,
    keys: protocol::SessionKeys,
    seq_out: u64,
    seq_in: u64,
    /// A frame that was read to prove the peer, for the next `recv`.
    pending: Option<Msg>,
}

impl<S: Read + Write> SealedSession<S> {
    /// Read the first frame from `reader`, a second handle of the stream. Only
    /// a peer with the token for this session's nonces can seal it.
    pub fn prove(&mut self, reader: &mut impl Read) -> Result<(), String> {
        let frame = read_frame(reader)?.ok_or("The worker closed before its first frame.")?;
        let plain = self.keys.open(protocol::DIR_WORKER, self.seq_in, &frame)?;
        self.seq_in += 1;
        let line =
            String::from_utf8(plain).map_err(|_| "sealed fleet frame is not UTF-8".to_string())?;
        self.pending = Some(protocol::decode(&line)?);
        Ok(())
    }

    pub fn new(stream: S, keys: protocol::SessionKeys) -> Self {
        Self {
            stream,
            keys,
            pending: None,
            seq_out: 0,
            seq_in: 0,
        }
    }

    pub fn send(&mut self, msg: &Msg) -> Result<(), String> {
        let line = protocol::encode(msg)?;
        let sealed = self
            .keys
            .seal(protocol::DIR_CONTROLLER, self.seq_out, line.as_bytes())?;
        self.seq_out += 1;
        write_frame(&mut self.stream, &sealed)
    }

    pub fn recv(&mut self) -> Result<Option<Msg>, String> {
        if let Some(msg) = self.pending.take() {
            return Ok(Some(msg));
        }
        match read_frame(&mut self.stream)? {
            Some(frame) => {
                let plain = self.keys.open(protocol::DIR_WORKER, self.seq_in, &frame)?;
                self.seq_in += 1;
                let line = String::from_utf8(plain)
                    .map_err(|_| "sealed fleet frame is not UTF-8".to_string())?;
                Ok(Some(protocol::decode(&line)?))
            }
            None => Ok(None),
        }
    }
}

/// One direction of a worker's frame channel: reads and decodes frames.
/// With keys present the frames are sealed and opened as controller
/// traffic; without keys (SSH) they are plain lines, because SSH already
/// authenticates and encrypts.
pub struct FrameReader {
    reader: Box<dyn Read + Send>,
    keys: Option<protocol::SessionKeys>,
    seq: u64,
}

impl FrameReader {
    pub fn line(reader: Box<dyn Read + Send>) -> Self {
        Self {
            reader,
            keys: None,
            seq: 0,
        }
    }

    pub fn sealed(reader: Box<dyn Read + Send>, keys: protocol::SessionKeys) -> Self {
        Self {
            reader,
            keys: Some(keys),
            seq: 0,
        }
    }

    /// The next message, or None at end of stream.
    pub fn recv(&mut self) -> Result<Option<Msg>, String> {
        match &self.keys {
            None => match read_line(&mut self.reader)? {
                Some(line) => Ok(Some(protocol::decode(&line)?)),
                None => Ok(None),
            },
            Some(keys) => match read_frame(&mut self.reader)? {
                Some(frame) => {
                    let plain = keys.open(protocol::DIR_CONTROLLER, self.seq, &frame)?;
                    self.seq += 1;
                    let line = String::from_utf8(plain)
                        .map_err(|_| "sealed fleet frame is not UTF-8".to_string())?;
                    Ok(Some(protocol::decode(&line)?))
                }
                None => Ok(None),
            },
        }
    }
}

/// One direction of a worker's frame channel: encodes and sends frames.
/// Worker traffic is sealed with the worker direction byte.
pub struct FrameWriter {
    writer: Box<dyn Write + Send>,
    keys: Option<protocol::SessionKeys>,
    seq: u64,
}

impl FrameWriter {
    pub fn line(writer: Box<dyn Write + Send>) -> Self {
        Self {
            writer,
            keys: None,
            seq: 0,
        }
    }

    pub fn sealed(writer: Box<dyn Write + Send>, keys: protocol::SessionKeys) -> Self {
        Self {
            writer,
            keys: Some(keys),
            seq: 0,
        }
    }

    /// Send one message.
    pub fn send(&mut self, msg: &Msg) -> Result<(), String> {
        let line = protocol::encode(msg)?;
        match &self.keys {
            None => {
                self.writer.write_all(line.as_bytes()).map_err(map_write)?;
                self.writer.flush().map_err(map_write)
            }
            Some(keys) => {
                let sealed = keys.seal(protocol::DIR_WORKER, self.seq, line.as_bytes())?;
                self.seq += 1;
                write_frame(&mut self.writer, &sealed)
            }
        }
    }
}

// ---------------------------------------------------------------- inbound

/// The endpoint of the controller listener, for `--endpoint`. The path can be
/// longer than a socket address holds: the worker handles that.
pub fn inbound_endpoint(root: &Path) -> String {
    format!("unix:{}", root.join("inbound.sock").display())
}

/// Bind a Unix socket at a path of any length.
pub fn bind_unix(path: &Path) -> std::io::Result<std::os::unix::net::UnixListener> {
    crate::experiments::private::with_socket_path(path, |short| {
        std::os::unix::net::UnixListener::bind(short)
    })
}

/// Connect to a Unix socket at a path of any length.
pub fn connect_unix(path: &Path) -> std::io::Result<std::os::unix::net::UnixStream> {
    crate::experiments::private::with_socket_path(path, |short| {
        std::os::unix::net::UnixStream::connect(short)
    })
}

/// The controller's outbound listener: one private Unix socket, optionally
/// one TCP address for remote workers.
pub struct Inbound {
    listener: std::os::unix::net::UnixListener,
    tcp: Option<std::net::TcpListener>,
    /// The listener that the next `accept` polls first.
    tcp_first: std::sync::atomic::AtomicBool,
    pub unix_path: PathBuf,
}

impl Inbound {
    /// Bind the configured endpoints under the fleet root.
    pub fn bind(root: &Path, settings: &Settings) -> Result<Self, String> {
        let unix_path = root.join("inbound.sock");
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path, mode| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
                .map_err(|e| format!("{}: {e}", path.display()))
        };
        // The directory closes the socket before the socket has its own mode.
        crate::experiments::private::dir_all(root)
            .map_err(|e| format!("{}: {e}", root.display()))?;
        mode(root, 0o700)?;
        let _ = std::fs::remove_file(&unix_path);
        let listener = bind_unix(&unix_path)
            .map_err(|e| format!("cannot bind {}: {e}", unix_path.display()))?;
        mode(&unix_path, 0o600)?;
        let tcp = match &settings.inbound_tcp {
            Some(address) => {
                let listener = std::net::TcpListener::bind(address)
                    .map_err(|e| format!("cannot bind TCP {address}: {e}"))?;
                Some(listener)
            }
            None => None,
        };
        // With two listeners, `accept` polls both.
        if let Some(tcp) = &tcp {
            tcp.set_nonblocking(true)
                .and_then(|()| listener.set_nonblocking(true))
                .map_err(|e| format!("cannot poll the listeners: {e}"))?;
        }
        Ok(Self {
            listener,
            tcp,
            tcp_first: Default::default(),
            unix_path,
        })
    }

    /// The endpoint string an outbound worker must dial.
    pub fn endpoint(&self) -> String {
        format!("unix:{}", self.unix_path.display())
    }

    /// Accept one worker connection from either listener. Returns the stream
    /// and its endpoint label.
    pub fn accept(&self) -> Result<(InboundStream, String), String> {
        if self.tcp.is_none() {
            let (stream, _) = self
                .listener
                .accept()
                .map_err(|e| format!("inbound accept failed: {e}"))?;
            return Ok((InboundStream::Unix(stream), self.endpoint()));
        }
        // Take turns, so that one busy listener cannot starve the other.
        let mut tcp_first = !self
            .tcp_first
            .fetch_xor(true, std::sync::atomic::Ordering::Relaxed);
        loop {
            for _ in 0..2 {
                if tcp_first {
                    if let Some(tcp) = &self.tcp {
                        match tcp.accept() {
                            Ok((stream, addr)) => {
                                stream
                                    .set_nonblocking(false)
                                    .map_err(|e| format!("inbound TCP accept failed: {e}"))?;
                                return Ok((InboundStream::Tcp(stream), format!("tcp:{addr}")));
                            }
                            Err(err) if err.kind() == ErrorKind::WouldBlock => {}
                            Err(err) => return Err(format!("inbound TCP accept failed: {err}")),
                        }
                    }
                } else {
                    match self.listener.accept() {
                        Ok((stream, _)) => {
                            stream
                                .set_nonblocking(false)
                                .map_err(|e| format!("inbound accept failed: {e}"))?;
                            return Ok((InboundStream::Unix(stream), self.endpoint()));
                        }
                        Err(err) if err.kind() == ErrorKind::WouldBlock => {}
                        Err(err) => return Err(format!("inbound accept failed: {err}")),
                    }
                }
                tcp_first = !tcp_first;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}

/// Either inbound stream flavour, behind one read/write interface.
pub enum InboundStream {
    Unix(std::os::unix::net::UnixStream),
    Tcp(std::net::TcpStream),
}

impl Read for InboundStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Unix(s) => s.read(buf),
            Self::Tcp(s) => s.read(buf),
        }
    }
}

impl Write for InboundStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::Unix(s) => s.write(buf),
            Self::Tcp(s) => s.write(buf),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::Unix(s) => s.flush(),
            Self::Tcp(s) => s.flush(),
        }
    }
}

impl InboundStream {
    /// Close both directions. A blocked read returns.
    pub fn shutdown(&self) {
        let _ = match self {
            Self::Unix(s) => s.shutdown(std::net::Shutdown::Both),
            Self::Tcp(s) => s.shutdown(std::net::Shutdown::Both),
        };
    }

    pub fn set_write_timeout(&self, duration: Duration) -> std::io::Result<()> {
        match self {
            Self::Unix(s) => s.set_write_timeout(Some(duration)),
            Self::Tcp(s) => s.set_write_timeout(Some(duration)),
        }
    }
}

/// Set a read timeout so a driver can poll deadlines between frames.
pub trait SetReadTimeout {
    fn set_read_timeout(&mut self, duration: Duration) -> std::io::Result<()>;
}

impl SetReadTimeout for InboundStream {
    fn set_read_timeout(&mut self, duration: Duration) -> std::io::Result<()> {
        match self {
            Self::Unix(s) => s.set_read_timeout(Some(duration)),
            Self::Tcp(s) => s.set_read_timeout(Some(duration)),
        }
    }
}

impl<S: Read + Write> SetReadTimeout for SealedSession<S>
where
    S: SetReadTimeout,
{
    fn set_read_timeout(&mut self, duration: Duration) -> std::io::Result<()> {
        self.stream.set_read_timeout(duration)
    }
}

impl InboundStream {
    /// A duplicate of this stream, for splitting one connection into an
    /// independent reader and writer half.
    pub fn dup(&self) -> Result<InboundStream, String> {
        match self {
            Self::Unix(s) => s
                .try_clone()
                .map(InboundStream::Unix)
                .map_err(|e| format!("stream clone failed: {e}")),
            Self::Tcp(s) => s
                .try_clone()
                .map(InboundStream::Tcp)
                .map_err(|e| format!("stream clone failed: {e}")),
        }
    }
}

/// Connect to an outbound endpoint from the worker side: `unix:/path` or
/// `tcp://host:port`.
pub fn connect_endpoint(endpoint: &str) -> Result<InboundStream, String> {
    if let Some(path) = endpoint.strip_prefix("unix:") {
        let stream =
            connect_unix(Path::new(path)).map_err(|e| format!("cannot connect to {path}: {e}"))?;
        return Ok(InboundStream::Unix(stream));
    }
    if let Some(address) = endpoint.strip_prefix("tcp://") {
        let stream = std::net::TcpStream::connect(address)
            .map_err(|e| format!("cannot connect to {address}: {e}"))?;
        return Ok(InboundStream::Tcp(stream));
    }
    Err(format!("unknown endpoint {endpoint}"))
}

// ---------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tcp_connections_cannot_starve_the_unix_socket() {
        let root = crate::types::scratch_root().join(format!("fair-{}", uuid::Uuid::new_v4()));
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let settings = Settings {
            inbound_tcp: Some(format!("127.0.0.1:{port}")),
            ..Default::default()
        };
        let inbound = Inbound::bind(&root, &settings).unwrap();
        let _tcp: Vec<_> = (0..4)
            .map(|_| std::net::TcpStream::connect(("127.0.0.1", port)).unwrap())
            .collect();
        let _unix = connect_endpoint(&inbound.endpoint()).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        let labels: Vec<String> = (0..2).map(|_| inbound.accept().unwrap().1).collect();
        assert!(labels.iter().any(|l| l.starts_with("unix:")), "{labels:?}");
    }

    #[test]
    fn ssh_ends_its_options_before_the_destination() {
        let mut p = profile();
        p.user = "operator".into();
        let args = ssh_launch_args(&p, &Settings::default(), Path::new("/k"), "true");
        let destination = args.iter().position(|a| *a == p.destination()).unwrap();
        assert_eq!(args[destination - 1], "--", "{args:?}");
    }

    #[test]
    fn a_stored_profile_with_an_option_like_login_is_refused() {
        let dir = crate::types::scratch_root().join(format!("profile-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("ssh-keys")).unwrap();
        let key = dir.join("ssh-keys/k");
        std::fs::write(&key, "key").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
        let db = rusqlite::Connection::open(dir.join("hosts.db")).unwrap();
        db.execute_batch("CREATE TABLE hosts(id TEXT PRIMARY KEY, data TEXT)")
            .unwrap();
        for (user, address) in [
            ("-oProxyCommand=x", "host"),
            ("a b", "host"),
            ("u", "-v"),
            ("u", "h -v"),
        ] {
            let data = serde_json::json!({"address":address,"user":user,"key_ref":"k",
                "pin":{"fingerprint":"SHA256:x","key":"ssh-ed25519 AAAA"}});
            db.execute("REPLACE INTO hosts VALUES('h',?1)", [data.to_string()])
                .unwrap();
            assert!(resolve_ssh_profile(&dir, "h").is_err(), "{user} {address}");
        }
    }

    #[test]
    fn the_remote_digest_check_and_the_start_are_one_command() {
        let dir = crate::types::scratch_root().join(format!("launch-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let ran = dir.join("ran");
        let binary = dir.join("worker");
        std::fs::write(&binary, format!("#!/bin/sh\necho x > {}\n", ran.display())).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        let run = |digest: &str| {
            let command =
                worker_launch_command(&binary.display().to_string(), "a1", "", None, digest);
            Command::new("/bin/sh")
                .arg("-c")
                .arg(command)
                .status()
                .unwrap()
        };
        assert!(!run(&"0".repeat(64)).success());
        assert!(!ran.exists(), "a changed binary ran");
        let digest = super::super::artifacts::sha256_hex(&std::fs::read(&binary).unwrap());
        assert!(run(&digest).success());
        assert!(ran.exists());
    }

    fn profile() -> SshProfile {
        SshProfile {
            host_id: "host-1".into(),
            address: "192.168.50.177".into(),
            user: "quaternion".into(),
            port: 2222,
            key_path: PathBuf::from("/state/ssh-keys/frame-key"),
            fingerprint: "SHA256:".to_string() + &"A".repeat(43),
            host_key_line: "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI".into(),
        }
    }

    #[test]
    fn shquote_escapes_single_quotes() {
        assert_eq!(shquote("plain"), "'plain'");
        assert_eq!(shquote(""), "''");
        assert_eq!(shquote("a'b"), "'a'\"'\"'b'");
    }

    #[test]
    fn ssh_argv_is_fixed_and_never_takes_caller_options() {
        let settings = Settings::default();
        let args = ssh_launch_args(
            &profile(),
            &settings,
            Path::new("/state/fleet/known_hosts"),
            "'/opt/worker' --attempt a1",
        );
        assert_eq!(args[0], "ssh");
        let joined = args.join(" ");
        for required in [
            "-F /dev/null",
            "GlobalKnownHostsFile=/dev/null",
            "IdentityAgent=none",
            "ForwardAgent=no",
            "ControlMaster=no",
            "BatchMode=yes",
            "StrictHostKeyChecking=yes",
            "UserKnownHostsFile=/state/fleet/known_hosts",
            "IdentitiesOnly=yes",
            "ConnectTimeout=10",
            "ServerAliveInterval=15",
            "ServerAliveCountMax=4",
            "-T",
            "-p 2222",
            "-i /state/ssh-keys/frame-key",
            "quaternion@192.168.50.177",
        ] {
            assert!(
                joined.contains(required),
                "missing {required:?} in {joined}"
            );
        }
        // The remote command travels as exactly one argument, verbatim.
        assert_eq!(
            args.last().map(String::as_str),
            Some("'/opt/worker' --attempt a1")
        );
        assert!(!args.contains(&"bash".to_string()), "{args:?}");
    }

    #[test]
    fn default_port_omits_the_port_option() {
        let mut p = profile();
        p.port = 22;
        let args = ssh_launch_args(&p, &Settings::default(), Path::new("/known_hosts"), "cmd");
        assert!(!args.contains(&"-p".to_string()), "{args:?}");
    }

    #[test]
    fn known_hosts_lines_bracket_nonstandard_ports() {
        let mut p = profile();
        assert_eq!(
            p.known_hosts_line(),
            "[192.168.50.177]:2222 ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI"
        );
        p.port = 22;
        assert_eq!(
            p.known_hosts_line(),
            "192.168.50.177 ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI"
        );
    }

    #[test]
    fn launch_command_is_typed_flags_only() {
        let cmd = worker_launch_command(
            "/arboretum/entropy-fleet/workers/abc",
            "attempt-1",
            "/arboretum/entropy-fleet/attempt-1",
            None,
            "",
        );
        assert!(cmd.starts_with("/bin/sh -c '"), "{cmd}");
        assert!(cmd.contains("--transport ssh"), "{cmd}");
        assert!(cmd.contains("attempt-1"), "{cmd}");
    }

    #[test]
    fn the_worker_scratch_directory_is_below_home() {
        let home = std::env::var_os("HOME").expect("HOME");
        assert!(scratch_root().unwrap().starts_with(home));
    }

    #[test]
    fn sealed_frames_roundtrip_and_detect_reflection_and_replay() {
        let keys = protocol::SessionKeys::derive("token", b"client", b"server");
        let worker_frame = keys
            .seal(protocol::DIR_WORKER, 3, b"payload")
            .expect("seal");
        assert_eq!(
            keys.open(protocol::DIR_WORKER, 3, &worker_frame)
                .expect("open"),
            b"payload"
        );
        // Reflection: opening a worker frame as controller traffic fails.
        assert!(
            keys.open(protocol::DIR_CONTROLLER, 3, &worker_frame)
                .is_err(),
            "reflected frame must fail"
        );
        // Replay at a used or future sequence fails.
        assert!(keys.open(protocol::DIR_WORKER, 4, &worker_frame).is_err());
        assert!(keys.open(protocol::DIR_WORKER, 2, &worker_frame).is_err());
    }

    #[test]
    fn line_frames_are_capped_and_eof_is_clean() {
        let (a, b) = std::os::unix::net::UnixStream::pair().expect("pair");
        let (mut reader, mut writer) = (a, b.try_clone().expect("clone"));
        write_line(&mut writer, &Msg::Ack { note: "x".into() }).expect("write");
        match read_line(&mut reader).expect("read") {
            Some(_) => {}
            None => panic!("must deliver the frame"),
        }
        // EOF is observable only when every other handle to the socket is
        // closed; the original peer must go too.
        drop(writer);
        drop(b);
        assert!(read_line(&mut reader).expect("eof").is_none());
    }
}
