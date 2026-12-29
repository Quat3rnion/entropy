//! Controller-side helper installation and the pinned session client for
//! SSH projects.
//!
//! `provision` installs the staged Linux helper binary on one profile's
//! host: it detects the remote platform with `uname`, verifies the trusted
//! local copy under `bin/ssh-helpers/<arch>/entropy-ssh-helper[.sha256]`
//! (canonical basename, sha256sum-format manifest), uploads the verified
//! bytes over the pinned channel with a bounded wall time into a private
//! 0700 staging directory, verifies the checksum on the remote side, and
//! atomically renames the file into its content-addressed immutable version
//! folder. No sudo, no shell metacharacters from the caller, and no network
//! service on the remote host. Only this explicit, admin-approved call
//! uploads; nothing else here transfers bytes.
//!
//! `connect` opens a guarded [`remote_helper::Client`] over the same pinned
//! transport: the mandatory hello handshake runs before the session is
//! handed back, and dropping the session finishes the channel, so no SSH
//! client can outlive the controller's interest.
//!
//! The returned [`Installation`] binds the profile and the host fingerprint
//! it was provisioned under, so a later pin change invalidates the record.
//! Persisting it is the caller's job; this module adds no store tables,
//! routes or lifecycle edits.

use crate::remote_helper::Client;
use crate::ssh_projects::{Channel, ProfileStore, RunOutput};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Lowercase hex encoding of a digest, without pulling in a hex crate.
fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}

/// The canonical helper binary name and its manifest name.
pub const HELPER_BINARY: &str = "entropy-ssh-helper";
/// Largest helper binary the controller accepts, same order as the key cap.
pub const MAX_HELPER_BYTES: u64 = 128 * 1024 * 1024;
/// Wall-clock budget for the remote platform detection probe.
const DETECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Wall-clock budget for one `connect` hello round trip.
const HELLO_TIMEOUT: Duration = Duration::from_secs(15);
/// A digest is 64 lowercase hexadecimal characters.
const DIGEST_LEN: usize = 64;

fn error(err: impl std::fmt::Display) -> String {
    err.to_string()
}

/// A Linux helper architecture: the two `uname -m` labels the staged
/// releases carry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum HelperArch {
    X86_64,
    Aarch64,
}

impl HelperArch {
    /// The `uname -m` label and the staged folder name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::X86_64 => "x86_64",
            Self::Aarch64 => "aarch64",
        }
    }
}

/// The durable record of one installed helper: which profile and project it
/// belongs to, the host fingerprint it was provisioned under, the verified
/// content digest and the immutable remote path. Serializes so the caller
/// can persist it; the store itself is never edited here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Installation {
    pub project_id: String,
    pub profile_id: String,
    /// The `SHA256:` host fingerprint pinned at provision time. A changed
    /// pin means the host identity changed and this record no longer
    /// binds.
    pub host_fingerprint: String,
    pub arch: HelperArch,
    /// Lowercase hex SHA256 of the exact bytes installed.
    pub digest: String,
    /// The immutable remote file path, always ending in the canonical
    /// basename under the version folder.
    pub remote_path: String,
    /// Unix seconds when the install completed.
    pub installed_at: u64,
}

impl Installation {
    /// True when the record still binds this profile under its current pin.
    pub fn matches(&self, project_id: &str, profile: &crate::ssh_projects::Profile) -> bool {
        self.project_id == project_id
            && self.profile_id == profile.id
            && profile
                .pin
                .as_ref()
                .is_some_and(|pin| pin.fingerprint == self.host_fingerprint)
    }
}

/// A live helper session: the handshaken typed client plus the guard that
/// owns the SSH channel. Dropping the session finishes the channel, which
/// kills the client on any failure path; call [`Session::finish`] for the
/// clean close with its exit status.
pub struct Session {
    /// The typed protocol client over the channel streams.
    pub client: Client<Box<dyn Read + Send>, Box<dyn Write + Send>>,
    channel: Option<Channel>,
}

impl Session {
    /// Close the session cleanly: close the helper's stdin, wait at most
    /// the bounded timeout for the remote process, kill it on expiry.
    pub fn finish(mut self, timeout: Duration) -> Result<crate::ssh_projects::Completion, String> {
        match self.channel.take() {
            Some(channel) => channel.finish(timeout),
            None => Err("The session channel is already finished.".into()),
        }
    }

    /// Split a session into its client and channel, so a card run can own the
    /// client for its duration and hand both back when it ends (t_4fe70d60).
    pub(crate) fn into_parts(
        mut self,
    ) -> (
        Client<Box<dyn Read + Send>, Box<dyn Write + Send>>,
        Option<Channel>,
    ) {
        let channel = self.channel.take();
        // Session implements Drop, so the client is moved out via a replace
        // against an inert placeholder; the placeholder never carries traffic.
        let placeholder = Client::new(
            Box::new(std::io::empty()) as Box<dyn Read + Send>,
            Box::new(std::io::sink()) as Box<dyn Write + Send>,
        );
        let client = std::mem::replace(&mut self.client, placeholder);
        drop(self);
        (client, channel)
    }

    /// Rebuild a session from parts taken by [`Session::into_parts`], so the
    /// session cache keeps serving the same channel after a card run ends.
    pub(crate) fn from_parts(
        client: Client<Box<dyn Read + Send>, Box<dyn Write + Send>>,
        channel: Option<Channel>,
    ) -> Self {
        Self { client, channel }
    }
}

/// One cached helper session bound to the exact profile and verified
/// installation it was opened for. A changed profile or installation evicts
/// it; a changed remote directory does not, because every call selects its
/// own root.
struct CachedSession {
    profile_id: String,
    installation: Installation,
    session: Option<Session>,
}

/// The per-project helper session cache and its serialization lanes. Shared
/// by HTTP workspace routes and SSH card runs so two callers can never race
/// the single-client helper socket.
#[derive(Default)]
pub(crate) struct SessionCache {
    lanes: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    sessions: Mutex<HashMap<String, CachedSession>>,
}

/// Bounded wait for a busy project lane before refusing with a conflict.
const LANE_WAIT: Duration = Duration::from_secs(2);

impl SessionCache {
    /// The lane of one project, created on first use and kept forever.
    pub(crate) fn lane(&self, project: &str) -> Arc<Mutex<()>> {
        let mut lanes = self.lanes.lock().unwrap_or_else(|err| err.into_inner());
        lanes
            .entry(project.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    /// Take the cached session when it binds the exact profile and the exact
    /// stashed installation; a changed profile or installation evicts the
    /// entry so its helper can enter the reconnect window.
    pub(crate) fn take(
        &self,
        project: &str,
        profile_id: &str,
        installation: &Installation,
    ) -> Option<Session> {
        let mut sessions = self.sessions.lock().unwrap_or_else(|err| err.into_inner());
        match sessions.get_mut(project) {
            Some(entry)
                if entry.profile_id == profile_id && &entry.installation == installation =>
            {
                entry.session.take()
            }
            Some(_) => {
                sessions.remove(project);
                None
            }
            None => None,
        }
    }

    /// Put one session back, or drop the entry entirely on a broken channel.
    pub(crate) fn put(
        &self,
        project: &str,
        profile_id: &str,
        installation: Installation,
        session: Option<Session>,
    ) {
        let mut sessions = self.sessions.lock().unwrap_or_else(|err| err.into_inner());
        if session.is_some() {
            sessions.insert(
                project.to_string(),
                CachedSession {
                    profile_id: profile_id.to_string(),
                    installation,
                    session,
                },
            );
        } else {
            sessions.remove(project);
        }
    }
}

/// Try to hold one project lane for a bounded wait; `None` means the lane is
/// busy and the caller must refuse rather than race the session.
pub(crate) fn lock_lane(lane: &Arc<Mutex<()>>) -> Option<MutexGuard<'_, ()>> {
    let deadline = Instant::now() + LANE_WAIT;
    loop {
        if let Ok(guard) = lane.try_lock() {
            return Some(guard);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A profile id that is safe as a file name in the installation store.
pub(crate) fn safe_profile_id(profile_id: &str) -> bool {
    !profile_id.is_empty()
        && profile_id.len() <= 128
        && !profile_id.starts_with('.')
        && profile_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn installation_dir(state: &Path) -> PathBuf {
    state.join("ssh-workspaces")
}

/// Load a persisted verified helper installation for one profile.
pub(crate) fn load_installation(
    state: &Path,
    profile_id: &str,
) -> Result<Option<Installation>, String> {
    if !safe_profile_id(profile_id) {
        return Err("SSH profile not found.".into());
    }
    let path = installation_dir(state).join(format!("{profile_id}.json"));
    match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .map_err(|err| format!("The stored helper installation is corrupt: {err}")),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.to_string()),
    }
}

/// Persist one verified installation atomically, owner-only.
pub(crate) fn save_installation(state: &Path, installation: &Installation) -> Result<(), String> {
    let dir = installation_dir(state);
    if let Err(err) = crate::owner_only::create_dir(&dir, true) {
        if !dir.is_dir() {
            return Err(err.to_string());
        }
    }
    let text = serde_json::to_string_pretty(installation).map_err(|err| err.to_string())?;
    let staging = dir.join(format!(".{}", uuid::Uuid::new_v4()));
    std::fs::write(&staging, text).map_err(|err| err.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&staging, std::fs::Permissions::from_mode(0o600))
            .map_err(|err| err.to_string())?;
    }
    std::fs::rename(
        &staging,
        dir.join(format!("{}.json", installation.profile_id)),
    )
    .map_err(|err| err.to_string())
}

impl Drop for Session {
    fn drop(&mut self) {
        // An unfinished channel kills and reaps its SSH client.
        drop(self.channel.take());
    }
}

/// Verify the trusted local copy for one architecture: the binary under
/// `bin_dir/ssh-helpers/<arch>/` with the canonical basename, and the
/// adjacent sha256sum-format manifest naming exactly that basename and
/// matching the bytes. Returns the verified bytes and their digest.
fn verify_trusted(bin_dir: &Path, arch: HelperArch) -> Result<(Vec<u8>, String), String> {
    let path = bin_dir
        .join("ssh-helpers")
        .join(arch.as_str())
        .join(HELPER_BINARY);
    if path.file_name().and_then(|name| name.to_str()) != Some(HELPER_BINARY) {
        return Err("The trusted helper path is not the canonical basename.".into());
    }
    let bytes = std::fs::read(&path).map_err(|_| "The trusted helper binary is not installed.")?;
    if bytes.is_empty() || bytes.len() as u64 > MAX_HELPER_BYTES {
        return Err("The trusted helper binary is empty or too large.".into());
    }
    let manifest = std::fs::read_to_string(format!("{}.sha256", path.display()))
        .map_err(|_| "The trusted helper checksum is not installed.")?;
    let mut lines = manifest.lines().filter(|line| !line.trim().is_empty());
    let line = lines
        .next()
        .ok_or("The trusted helper checksum file is empty.")?;
    if lines.next().is_some() {
        return Err("The trusted helper checksum file holds more than one entry.".into());
    }
    let (digest, name) = line
        .split_once("  ")
        .ok_or("Invalid trusted helper checksum line.")?;
    if name != HELPER_BINARY
        || digest.len() != DIGEST_LEN
        || !digest
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    {
        return Err(
            "The trusted helper checksum must name the canonical helper with a lowercase hex digest."
                .into(),
        );
    }
    let actual = hex(&Sha256::digest(&bytes));
    if actual != digest {
        return Err("The trusted helper binary does not match its checksum.".into());
    }
    Ok((bytes, actual))
}

/// Parse one `uname -sm` output line: the kernel must be Linux and the
/// machine one of the two supported labels.
fn parse_uname(stdout: &str) -> Result<HelperArch, String> {
    let mut fields = stdout.lines().next().unwrap_or("").split_whitespace();
    let kernel = fields.next().unwrap_or("");
    let machine = fields.next().unwrap_or("");
    if fields.next().is_some() || kernel != "Linux" {
        return Err("The remote host must run Linux.".into());
    }
    match machine {
        "x86_64" => Ok(HelperArch::X86_64),
        "aarch64" => Ok(HelperArch::Aarch64),
        _ => Err("The remote CPU architecture has no staged helper.".into()),
    }
}

/// The remote install script: stage the upload in the private directory,
/// verify the checksum remotely, then atomically rename into the
/// content-addressed version folder. No sudo, no caller-supplied shell
/// text; the only substitutions are the fixed digest and basename.
fn install_script(digest: &str) -> String {
    format!(
        "set -eu\n\
umask 077\n\
base=\"$HOME/.entropy/ssh-helper\"\n\
mkdir -p \"$base\"\n\
chmod 700 \"$base\"\n\
tmp=\"$base/.upload.$$\"\n\
cat > \"$tmp\"\n\
actual=$(sha256sum \"$tmp\" | cut -c1-{DIGEST_LEN})\n\
if [ \"$actual\" != \"{digest}\" ]; then rm -f \"$tmp\"; exit 3; fi\n\
version=\"$base/{digest}\"\n\
mkdir -p \"$version\"\n\
chmod 755 \"$tmp\"\n\
mv -f \"$tmp\" \"$version/{HELPER_BINARY}\"\n\
printf '%s\\n' \"$version/{HELPER_BINARY}\"\n"
    )
}

/// Wait for one message until the deadline; `None` means the deadline passed.
fn recv_until<T>(receiver: &mpsc::Receiver<T>, deadline: Instant) -> Option<T> {
    loop {
        match receiver.recv_timeout(Duration::from_millis(50)) {
            Ok(value) => return Some(value),
            Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() < deadline => {}
            Err(_) => return None,
        }
    }
}

/// Transfer the payload over an open channel and return the remote stdout
/// of the script. Bounded wall time: both pipes are drained on threads and
/// the channel is killed when the deadline passes, so a hung remote can
/// never outlive the budget.
fn transfer(mut channel: Channel, payload: Vec<u8>, timeout: Duration) -> Result<String, String> {
    let (mut stdout, mut stdin) = channel.take_streams()?;
    let deadline = Instant::now() + timeout;
    let (writer_tx, writer_rx) = mpsc::channel();
    let writer = std::thread::spawn(move || {
        // Dropping stdin at the end sends end-of-input to the remote.
        let result = stdin
            .write_all(&payload)
            .and_then(|()| stdin.flush())
            .map_err(error);
        drop(stdin);
        let _ = writer_tx.send(result);
    });
    let (reader_tx, reader_rx) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        let result = stdout.read_to_end(&mut out).map(|_| out).map_err(error);
        let _ = reader_tx.send(result);
    });
    recv_until(&writer_rx, deadline)
        .ok_or("The helper upload timed out.")?
        .map_err(error)?;
    let output = recv_until(&reader_rx, deadline)
        .ok_or("Reading the helper install result timed out.")?
        .map_err(error)?;
    let output = String::from_utf8(output).map_err(|_| "The install result is not UTF-8.")?;
    let completion = channel.finish(remaining(deadline))?;
    if !completion.success() {
        return Err(format!(
            "The remote helper install failed: code={:?} stderr={}",
            completion.code, completion.stderr
        ));
    }
    let _ = writer.join();
    let _ = reader.join();
    Ok(output)
}

fn remaining(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now())
}

/// The transport seam so the installer and client can be tested with local
/// fixtures instead of real SSH hosts.
trait Backend {
    /// One bounded one-shot probe command.
    fn probe(&self, argv: &[String], timeout: Duration) -> Result<RunOutput, String>;
    /// One upload: run `argv` remotely, feed the payload on stdin and return
    /// the remote stdout, bounded by `timeout`.
    fn upload(&self, argv: &[String], payload: &[u8], timeout: Duration) -> Result<String, String>;
    /// One interactive stream pair plus the channel guard for cleanup.
    fn stream(
        &self,
        argv: &[String],
    ) -> Result<(Box<dyn Read + Send>, Box<dyn Write + Send>, Option<Channel>), String>;
}

/// The store-backed transport: the real pinned SSH path.
struct StoreBackend<'a> {
    store: &'a ProfileStore,
    project_id: &'a str,
    profile_id: &'a str,
}

impl Backend for StoreBackend<'_> {
    fn probe(&self, argv: &[String], timeout: Duration) -> Result<RunOutput, String> {
        self.store
            .run(self.project_id, self.profile_id, argv, timeout)
    }

    fn upload(&self, argv: &[String], payload: &[u8], timeout: Duration) -> Result<String, String> {
        let channel = self
            .store
            .open_channel(self.project_id, self.profile_id, argv)?;
        transfer(channel, payload.to_vec(), timeout)
    }

    fn stream(
        &self,
        argv: &[String],
    ) -> Result<(Box<dyn Read + Send>, Box<dyn Write + Send>, Option<Channel>), String> {
        let mut channel = self
            .store
            .open_channel(self.project_id, self.profile_id, argv)?;
        let (stdout, stdin) = channel.take_streams()?;
        Ok((Box::new(stdout), Box::new(stdin), Some(channel)))
    }
}

/// Profiles with a provision in flight. A second update for the same
/// profile is refused until the first is idle.
fn active_key(project_id: &str, profile_id: &str) -> String {
    format!("{project_id}/{profile_id}")
}

static ACTIVE: std::sync::Mutex<Option<BTreeSet<String>>> = std::sync::Mutex::new(None);

fn with_active<T>(f: impl FnOnce(&mut BTreeSet<String>) -> T) -> T {
    let mut guard = ACTIVE.lock().unwrap_or_else(|err| err.into_inner());
    f(guard.get_or_insert_with(BTreeSet::new))
}

/// The core install, against any backend: detect, verify locally, upload,
/// verify remotely, rename. Returns the durable record.
fn install(
    backend: &dyn Backend,
    project_id: &str,
    profile: &crate::ssh_projects::Profile,
    bin_dir: &Path,
    transfer_timeout: Duration,
) -> Result<Installation, String> {
    let key = active_key(project_id, &profile.id);
    if with_active(|active| !active.insert(key.clone())) {
        return Err("A helper update is already running for this profile.".into());
    }
    let outcome = install_inner(backend, project_id, profile, bin_dir, transfer_timeout);
    with_active(|active| {
        active.remove(&key);
    });
    outcome
}

fn install_inner(
    backend: &dyn Backend,
    project_id: &str,
    profile: &crate::ssh_projects::Profile,
    bin_dir: &Path,
    transfer_timeout: Duration,
) -> Result<Installation, String> {
    let fingerprint = profile
        .pin
        .as_ref()
        .map(|pin| pin.fingerprint.clone())
        .ok_or("An operator must confirm the SSH host key.")?;
    let output = backend.probe(&["uname".into(), "-sm".into()], DETECT_TIMEOUT)?;
    if !output.success() || output.truncated {
        return Err("Could not detect the remote platform.".into());
    }
    let arch = parse_uname(&output.stdout)?;
    let (bytes, digest) = verify_trusted(bin_dir, arch)?;
    let argv: Vec<String> = ["sh".into(), "-c".into(), install_script(&digest)].to_vec();
    let stdout = backend.upload(&argv, &bytes, transfer_timeout)?;
    let remote_path = stdout.trim().to_string();
    let version = format!(".entropy/ssh-helper/{digest}/{HELPER_BINARY}");
    if !remote_path.ends_with(&format!("/{HELPER_BINARY}")) || !remote_path.ends_with(&version) {
        return Err("The remote install reported an unexpected path.".into());
    }
    let installed_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_secs())
        .unwrap_or(0);
    Ok(Installation {
        project_id: project_id.to_string(),
        profile_id: profile.id.clone(),
        host_fingerprint: fingerprint,
        arch,
        digest,
        remote_path,
        installed_at,
    })
}

/// Install the verified Linux helper on one profile's host and return its
/// durable record. Only this explicit call uploads; a second update for the
/// same profile is refused until the first is idle.
pub fn provision(
    store: &ProfileStore,
    project_id: &str,
    profile_id: &str,
    bin_dir: &Path,
    transfer_timeout: Duration,
) -> Result<Installation, String> {
    let profile = store.get(project_id, profile_id)?;
    let backend = StoreBackend {
        store,
        project_id,
        profile_id,
    };
    install(&backend, project_id, &profile, bin_dir, transfer_timeout)
}

/// The core connect, against any backend: run the installed helper, run the
/// mandatory hello handshake, and hand back the guarded session.
fn connect_inner(
    backend: &dyn Backend,
    profile: &crate::ssh_projects::Profile,
    installation: &Installation,
) -> Result<Session, String> {
    if !installation.matches(profile.project_id.as_str(), profile) {
        return Err("This installation no longer binds the profile's pinned host key.".into());
    }
    let argv: Vec<String> = [installation.remote_path.clone()].to_vec();
    let (reader, writer, mut channel) = backend.stream(&argv)?;
    let (sender, receiver) = mpsc::channel();
    // Run the hello handshake off-thread so a dead helper cannot wedge the
    // caller past the bounded budget; the client travels back with the
    // result so the session can hand it over.
    std::thread::spawn(move || {
        let mut client = Client::new(reader, writer);
        let result = client.hello().map_err(error);
        let _ = sender.send((result, client));
    });
    let (result, client) = match receiver.recv_timeout(HELLO_TIMEOUT) {
        Ok(pair) => pair,
        Err(_) => {
            // Kill the channel to break the streams, then collect the
            // handshake verdict with a short grace period.
            drop(channel.take());
            receiver
                .recv_timeout(Duration::from_secs(5))
                .map_err(|_| "The helper hello handshake timed out.")?
        }
    };
    result?;
    Ok(Session { client, channel })
}

/// Open a guarded helper session for one provisioned profile: the helper
/// runs over the pinned channel, the hello handshake is verified, and the
/// returned session finishes the channel when dropped.
pub fn connect(
    store: &ProfileStore,
    project_id: &str,
    profile_id: &str,
    installation: &Installation,
) -> Result<Session, String> {
    let profile = store.get(project_id, profile_id)?;
    let backend = StoreBackend {
        store,
        project_id,
        profile_id,
    };
    connect_inner(&backend, &profile, installation)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ssh_projects::{HostKeyPin, Profile};

    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("entropy-provision-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A profile record for the binding and core-logic tests.
    fn profile(id: &str, fingerprint: &str) -> Profile {
        Profile {
            id: id.into(),
            project_id: "proj-1".into(),
            name: "Test".into(),
            alias: "test".into(),
            address: "target.example".into(),
            user: "deploy".into(),
            port: 22,
            key_refs: vec![],
            agent_keys: vec![],
            jump: None,
            pin: Some(HostKeyPin {
                key: "ssh-ed25519 TEST".into(),
                fingerprint: fingerprint.into(),
            }),
            candidate: None,
        }
    }

    /// A trusted staged helper tree with a matching manifest.
    fn trusted_root(bin_dir: &Path, arch: HelperArch, bytes: &[u8]) -> String {
        let dir = bin_dir.join("ssh-helpers").join(arch.as_str());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(HELPER_BINARY), bytes).unwrap();
        let digest = hex(&Sha256::digest(bytes));
        std::fs::write(
            dir.join(format!("{HELPER_BINARY}.sha256")),
            format!("{digest}  {HELPER_BINARY}\n"),
        )
        .unwrap();
        digest
    }

    #[test]
    fn trusted_helper_verifies_against_its_manifest() {
        let root = scratch();
        let digest = trusted_root(&root, HelperArch::X86_64, b"helper-bytes");
        let (bytes, actual) = verify_trusted(&root, HelperArch::X86_64).unwrap();
        assert_eq!(bytes, b"helper-bytes");
        assert_eq!(actual, digest);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn trusted_helper_rejects_tampering_and_bad_manifests() {
        let root = scratch();
        trusted_root(&root, HelperArch::Aarch64, b"bytes");
        let manifest = root.join("ssh-helpers/aarch64/entropy-ssh-helper.sha256");
        // A tampered binary fails the checksum.
        std::fs::write(
            root.join("ssh-helpers/aarch64/entropy-ssh-helper"),
            b"tampered",
        )
        .unwrap();
        assert!(verify_trusted(&root, HelperArch::Aarch64).is_err());
        // Restoring the bytes but naming a foreign basename fails.
        std::fs::write(
            root.join("ssh-helpers/aarch64/entropy-ssh-helper"),
            b"bytes",
        )
        .unwrap();
        std::fs::write(
            &manifest,
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef  other\n",
        )
        .unwrap();
        assert!(verify_trusted(&root, HelperArch::Aarch64).is_err());
        // Uppercase and short digests are refused.
        std::fs::write(&manifest, "ABCDEF\n").unwrap();
        assert!(verify_trusted(&root, HelperArch::Aarch64).is_err());
        // More than one entry is refused.
        let digest = hex(&Sha256::digest(b"bytes"));
        std::fs::write(
            &manifest,
            format!("{digest}  {HELPER_BINARY}\n{digest}  {HELPER_BINARY}\n"),
        )
        .unwrap();
        assert!(verify_trusted(&root, HelperArch::Aarch64).is_err());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn uname_accepts_only_linux_on_a_supported_arch() {
        assert_eq!(parse_uname("Linux x86_64\n").unwrap(), HelperArch::X86_64);
        assert_eq!(parse_uname("Linux aarch64\n").unwrap(), HelperArch::Aarch64);
        assert!(parse_uname("Darwin x86_64\n").is_err());
        assert!(parse_uname("Linux riscv64\n").is_err());
        assert!(parse_uname("Linux x86_64 extra\n").is_err());
        assert!(parse_uname("").is_err());
    }

    #[test]
    fn installation_binding_requires_the_project_and_the_original_pin() {
        let installed = Installation {
            project_id: "proj-1".into(),
            profile_id: "sshprof-a".into(),
            host_fingerprint: "SHA256:original".into(),
            arch: HelperArch::X86_64,
            digest: "d".into(),
            remote_path: "/h/.entropy/ssh-helper/d/entropy-ssh-helper".into(),
            installed_at: 0,
        };
        assert!(installed.matches("proj-1", &profile("sshprof-a", "SHA256:original")));
        assert!(!installed.matches("proj-2", &profile("sshprof-a", "SHA256:original")));
        assert!(!installed.matches("proj-1", &profile("sshprof-b", "SHA256:original")));
        assert!(!installed.matches("proj-1", &profile("sshprof-a", "SHA256:rotated")));
    }

    #[test]
    fn installation_serializes_for_durable_storage() {
        let installed = Installation {
            project_id: "proj-1".into(),
            profile_id: "sshprof-a".into(),
            host_fingerprint: "SHA256:original".into(),
            arch: HelperArch::Aarch64,
            digest: "d".into(),
            remote_path: "/h".into(),
            installed_at: 7,
        };
        let text = serde_json::to_string(&installed).unwrap();
        let restored: Installation = serde_json::from_str(&text).unwrap();
        assert_eq!(restored, installed);
    }

    /// A local `sh` backend: the exact remote script runs on this host with
    /// a scratch HOME, so the whole install path is tested without SSH.
    #[cfg(unix)]
    struct LocalSh {
        home: PathBuf,
    }

    #[cfg(unix)]
    impl Backend for LocalSh {
        fn probe(&self, argv: &[String], _timeout: Duration) -> Result<RunOutput, String> {
            assert_eq!(argv, &["uname".to_string(), "-sm".to_string()]);
            Ok(RunOutput {
                code: Some(0),
                stdout: "Linux x86_64\n".into(),
                stderr: String::new(),
                truncated: false,
                timed_out: false,
            })
        }

        fn upload(
            &self,
            argv: &[String],
            payload: &[u8],
            _timeout: Duration,
        ) -> Result<String, String> {
            assert_eq!(argv[0], "sh");
            assert_eq!(argv[1], "-c");
            use std::process::Stdio;
            let mut child = std::process::Command::new("sh")
                .args(["-c", &argv[2]])
                .env("HOME", &self.home)
                .env("LC_ALL", "C")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(error)?;
            {
                let mut stdin = child.stdin.take().expect("piped stdin");
                stdin
                    .write_all(payload)
                    .and_then(|()| stdin.flush())
                    .map_err(error)?;
            }
            let output = child.wait_with_output().map_err(error)?;
            if !output.status.success() {
                return Err(format!(
                    "remote script failed: {}",
                    String::from_utf8_lossy(&output.stderr)
                ));
            }
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        }

        fn stream(
            &self,
            _argv: &[String],
        ) -> Result<(Box<dyn Read + Send>, Box<dyn Write + Send>, Option<Channel>), String>
        {
            let (client_side, server_side) =
                std::os::unix::net::UnixStream::pair().map_err(error)?;
            let mut server = crate::remote_helper::HelperServer::new();
            std::thread::spawn(move || {
                let mut reader = server_side.try_clone().unwrap();
                let mut writer = server_side;
                server.serve(&mut reader, &mut writer);
            });
            Ok((
                Box::new(client_side.try_clone().unwrap()),
                Box::new(client_side),
                None,
            ))
        }
    }

    #[cfg(unix)]
    #[test]
    fn install_uploads_only_verified_bytes_into_the_content_addressed_version() {
        let home = scratch();
        let root = scratch();
        let bytes = b"the verified helper".to_vec();
        let digest = trusted_root(&root, HelperArch::X86_64, &bytes);
        let backend = LocalSh { home: home.clone() };
        let profile = profile("sshprof-a", "SHA256:original");
        let installation =
            install(&backend, "proj-1", &profile, &root, Duration::from_secs(5)).unwrap();
        assert_eq!(installation.digest, digest);
        assert_eq!(installation.arch, HelperArch::X86_64);
        assert_eq!(installation.host_fingerprint, "SHA256:original");
        let installed = home
            .join(".entropy/ssh-helper")
            .join(&digest)
            .join(HELPER_BINARY);
        assert_eq!(std::fs::read(&installed).unwrap(), bytes);
        // The staging directory is private and no temp file survives.
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let base = home.join(".entropy/ssh-helper");
            assert_eq!(std::fs::symlink_metadata(&base).unwrap().mode() & 0o077, 0);
            let leftovers: Vec<_> = std::fs::read_dir(&base)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
                .filter(|name| name.starts_with(".upload."))
                .collect();
            assert!(leftovers.is_empty());
        }
        // The claimed key is dropped when the record is returned.
        assert!(!with_active(
            |active| active.remove(&active_key("proj-1", "sshprof-a"))
        ));
        std::fs::remove_dir_all(home).ok();
        std::fs::remove_dir_all(root).ok();
    }

    #[cfg(unix)]
    #[test]
    fn install_refuses_a_corrupt_manifest_before_uploading() {
        let home = scratch();
        let root = scratch();
        trusted_root(&root, HelperArch::X86_64, b"bytes");
        std::fs::write(
            root.join("ssh-helpers/x86_64/entropy-ssh-helper.sha256"),
            "0000000000000000000000000000000000000000000000000000000000000000  entropy-ssh-helper\n",
        )
        .unwrap();
        let backend = LocalSh { home };
        let err = install(
            &backend,
            "proj-1",
            &profile("sshprof-corrupt", "SHA256:x"),
            &root,
            Duration::from_secs(5),
        )
        .unwrap_err();
        assert!(err.contains("checksum"), "{err}");
        assert!(!with_active(
            |active| active.remove(&active_key("proj-1", "sshprof-corrupt"))
        ));
        std::fs::remove_dir_all(root).ok();
    }

    #[cfg(unix)]
    #[test]
    fn a_second_update_is_refused_until_the_first_is_idle() {
        let home = scratch();
        let root = scratch();
        trusted_root(&root, HelperArch::X86_64, b"bytes");
        let backend = LocalSh { home };
        let profile = profile("sshprof-busy", "SHA256:x");
        let key = active_key("proj-1", "sshprof-busy");
        with_active(|active| {
            active.insert(key.clone());
        });
        let err = install(&backend, "proj-1", &profile, &root, Duration::from_secs(5)).unwrap_err();
        assert!(err.contains("already running"), "{err}");
        // The refusal must not clear the claim held by the other run.
        assert!(with_active(|active| active.contains(&key)));
        with_active(|active| {
            active.remove(&key);
        });
        std::fs::remove_dir_all(root).ok();
    }

    #[cfg(unix)]
    #[test]
    fn connect_handshakes_and_returns_a_guarded_session() {
        let home = scratch();
        let backend = LocalSh { home };
        let installed_profile = profile("sshprof-a", "SHA256:original");
        let installation = Installation {
            project_id: "proj-1".into(),
            profile_id: "sshprof-a".into(),
            host_fingerprint: "SHA256:original".into(),
            arch: HelperArch::X86_64,
            digest: "d".into(),
            remote_path: "/h/.entropy/ssh-helper/d/entropy-ssh-helper".into(),
            installed_at: 0,
        };
        let mut session = connect_inner(&backend, &installed_profile, &installation).unwrap();
        // The hello handshake succeeded, so the file surface works.
        let dir = scratch();
        let root = session.client.select_root(dir.to_str().unwrap()).unwrap();
        let _ = root;
        drop(session);
        std::fs::remove_dir_all(dir).ok();
        // A rotated pin refuses the session.
        let rotated = profile("sshprof-a", "SHA256:rotated");
        assert!(connect_inner(&backend, &rotated, &installation).is_err());
    }
}
