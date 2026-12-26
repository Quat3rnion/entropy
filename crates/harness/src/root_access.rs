//! Requests for root rights. An agent asks to run one exact script as root; an
//! Admin approves each one; the controller runs it. A password stays in memory
//! only, for one card (or chat session) and one machine.

mod run;

use crate::controller::Controller;
use crate::interactions::{Interaction, Kind, State};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

pub const TOOL: &str = "root_request";
/// The prompt line of a run that has the tool.
pub const RULE: &str = "If a command needs root, use root_request. For root this replaces `BLOCKED:`: do not end with `BLOCKED:` or \"an administrator must do it\", and do not search for a way around root. Ask for one complete, small step. Only if root_request itself refuses to run, tell the operator the step to do (a card run then ends with `BLOCKED: <action>`).";
pub const NOT_ENCRYPTED: &str = "This connection is not encrypted, so Entropy does not take a root password here. Open Entropy over HTTPS, or on the computer that runs it.";
pub const SIGN_IN_FIRST: &str =
    "Turn on sign-in in Control Center, Access, before an agent can ask for root.";
/// The cookie of the step-up token.
pub(crate) const STEPUP_COOKIE: &str = "entropy_stepup";
pub const UNAVAILABLE: &str =
    "Root requests are not available on a Windows controller or on Android.";
const HOLD: Duration = Duration::from_secs(30 * 60);
const MAX_SCRIPT: usize = 16 * 1024;
const MAX_FILES: usize = 10;
const MAX_FILE: u64 = 1024 * 1024;
const MAX_SHOWN: usize = 64 * 1024;
const CHECK_FIRST: &str =
    "The state of the machine is unknown. Check the machine before you repeat.";
const CHANGED: &str =
    "The stored request differs from its signed data. Nothing can run. Decline it.";
/// The first password and two new ones.
const MAX_PASSWORDS: u64 = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RootError {
    NotFound(String),
    Conflict(String),
    Invalid(String),
}

impl std::fmt::Display for RootError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(text) | Self::Conflict(text) | Self::Invalid(text) => f.write_str(text),
        }
    }
}

fn invalid(text: impl Into<String>) -> RootError {
    RootError::Invalid(text.into())
}

fn conflict(text: impl Into<String>) -> RootError {
    RootError::Conflict(text.into())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Target {
    ssh: bool,
    /// The login user. A local target records the user of the controller.
    user: String,
    host: String,
    port: u16,
    identity: Option<String>,
    /// The known host key lines that the run accepts.
    host_keys: Vec<String>,
    /// Their fingerprints.
    fingerprints: Vec<String>,
}

impl Target {
    fn root_login(&self) -> bool {
        self.user == "root"
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FileRef {
    path: String,
    name: String,
    sha256: String,
    size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Spec {
    target: Target,
    script: String,
    files: Vec<FileRef>,
    timeout_secs: u64,
}

impl Spec {
    fn digest(&self) -> String {
        sha(&serde_json::to_vec(self).expect("a plain structure serializes"))
    }
}

/// What the tool creates: the stored payload and the file texts for the view.
pub(crate) struct Prepared {
    pub payload: Value,
    contents: Vec<(String, Option<String>)>,
}

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Where `sudo` can be. It is never taken from PATH.
const SUDO_PATHS: [&str; 4] = [
    "/usr/bin/sudo",
    "/run/wrappers/bin/sudo",
    "/usr/local/bin/sudo",
    "/bin/sudo",
];

struct Programs {
    local_sudo: Vec<PathBuf>,
    remote_sudo: Vec<PathBuf>,
    /// Take only a `sudo` that root owns and that is setuid.
    trusted_only: bool,
    ssh: PathBuf,
    ssh_keygen: PathBuf,
    known_hosts: PathBuf,
}

impl Default for Programs {
    fn default() -> Self {
        let home = std::env::var_os("HOME").unwrap_or_default();
        Self {
            local_sudo: SUDO_PATHS.map(PathBuf::from).into(),
            remote_sudo: SUDO_PATHS.map(PathBuf::from).into(),
            trusted_only: true,
            ssh: "/usr/bin/ssh".into(),
            ssh_keygen: "/usr/bin/ssh-keygen".into(),
            known_hosts: Path::new(&home).join(".ssh/known_hosts"),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct HeldKey {
    /// `card:ID` or `session:ID`.
    scope: String,
    machine: String,
}

/// The signed-in operator of one call.
#[derive(Debug, Clone)]
pub(crate) struct Operator {
    pub name: String,
    pub role: crate::auth::Role,
    pub session: [u8; 32],
    /// The hash of the step-up token that the browser sent.
    pub stepup: Option<[u8; 32]>,
}

pub(crate) fn hash(text: &str) -> [u8; 32] {
    Sha256::digest(text.as_bytes()).into()
}

impl Held {
    /// Only the operator, sign-in and browser that typed it can use it.
    fn usable_by(&self, operator: &Operator) -> bool {
        self.by == operator.name
            && self.session == operator.session
            && operator.stepup == Some(self.token)
    }
}

struct Held {
    password: Zeroizing<String>,
    until: Instant,
    until_at: DateTime<Utc>,
    by: String,
    role: crate::auth::Role,
    session: [u8; 32],
    token: [u8; 32],
    card: Option<String>,
    attempt: Option<String>,
    chat: Option<String>,
}

#[derive(Default)]
pub struct RootAccess {
    programs: Mutex<Programs>,
    ttl: Mutex<Option<Duration>>,
    held: Mutex<HashMap<HeldKey, Held>>,
    running: Mutex<HashMap<String, run::StopFlag>>,
    create: Mutex<()>,
    reaping: AtomicBool,
    holding: AtomicBool,
    sign_in_forced: AtomicBool,
    /// Added to the wall clock by a test.
    clock: Mutex<Duration>,
}

impl Drop for RootAccess {
    fn drop(&mut self) {
        if self.holding.load(Ordering::SeqCst) {
            core_files(false);
        }
    }
}

/// Set the core file limit to zero for the first holder, and restore it after
/// the last one.
fn core_files(hold: bool) {
    #[cfg(target_os = "linux")]
    {
        static HOLDERS: Mutex<(usize, libc::rlim_t)> = Mutex::new((0, 0));
        let mut holders = lock(&HOLDERS);
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: both calls take a valid structure of this thread.
        unsafe {
            if libc::getrlimit(libc::RLIMIT_CORE, &mut limit) != 0 {
                return;
            }
            if hold {
                if holders.0 == 0 {
                    holders.1 = limit.rlim_cur;
                }
                holders.0 += 1;
                limit.rlim_cur = 0;
            } else {
                holders.0 = holders.0.saturating_sub(1);
                if holders.0 > 0 {
                    return;
                }
                limit.rlim_cur = holders.1.min(limit.rlim_max);
            }
            libc::setrlimit(libc::RLIMIT_CORE, &limit);
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = hold;
}

/// No other process of this user can read the memory or the environment of the
/// controller, and it writes no core file of its own. A child process is not
/// affected after it starts its program.
///
/// `ENTROPY_ALLOW_PROCESS_READ=1` turns this off, for a test that reads the
/// mappings of the process.
pub fn protect_process_memory() -> std::io::Result<()> {
    if std::env::var_os("ENTROPY_ALLOW_PROCESS_READ").is_some_and(|value| value == "1") {
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    // SAFETY: PR_SET_DUMPABLE takes integers only.
    if unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

impl RootAccess {
    /// The programs and the known hosts file of a test.
    #[doc(hidden)]
    pub fn use_programs(&self, sudo: &Path, ssh: &Path, known_hosts: &Path) {
        let mut programs = lock(&self.programs);
        programs.local_sudo = vec![sudo.into()];
        programs.remote_sudo = vec![sudo.into()];
        programs.trusted_only = false;
        programs.ssh = ssh.into();
        programs.known_hosts = known_hosts.into();
    }

    #[doc(hidden)]
    pub fn use_remote_sudo(&self, paths: &[&Path], trusted_only: bool) {
        let mut programs = lock(&self.programs);
        programs.remote_sudo = paths.iter().map(|path| path.to_path_buf()).collect();
        programs.trusted_only = trusted_only;
    }

    /// The server requires sign-in by its configuration.
    pub(crate) fn require_sign_in(&self) {
        self.sign_in_forced.store(true, Ordering::SeqCst);
    }

    #[doc(hidden)]
    pub fn advance_clock(&self, by: Duration) {
        *lock(&self.clock) += by;
    }

    /// Both clocks end a hold: the monotonic one stops while a computer sleeps.
    fn ended(&self, held: &Held) -> bool {
        Instant::now() >= held.until || Utc::now() + *lock(&self.clock) >= held.until_at
    }

    #[doc(hidden)]
    pub fn hold_for(&self, ttl: Duration) {
        *lock(&self.ttl) = Some(ttl);
    }

    /// Forget every password that this operator entered.
    pub(crate) fn forget_user(&self, name: &str) {
        self.change_held(|held| held.retain(|_, held| held.by != name));
    }

    /// Forget the passwords whose time, card run or chat session ended.
    fn purge(&self, controller: &Controller) {
        self.change_held(|held| {
            held.retain(|_, held| {
                if self.ended(held)
                    || !controller
                        .auth
                        .live_principal(&held.session)
                        .is_some_and(|now| now.name == held.by && now.role == held.role)
                {
                    return false;
                }
                if let Some(card) = &held.card {
                    if !controller
                        .board
                        .card(card)
                        .is_ok_and(|card| card.status == crate::board::CardStatus::Running)
                        || open_attempt(controller, card) != held.attempt
                    {
                        return false;
                    }
                }
                held.chat.as_ref().is_none_or(|session| {
                    matches!(controller.sessions.get(session), Ok(Some(_)))
                        && !controller.sessions.is_stopped(session)
                })
            })
        });
    }

    /// Change the held passwords. While one is held, no core file is written.
    fn change_held(&self, change: impl FnOnce(&mut HashMap<HeldKey, Held>)) {
        let mut held = lock(&self.held);
        change(&mut held);
        let holding = !held.is_empty();
        if holding != self.holding.swap(holding, Ordering::SeqCst) {
            core_files(holding);
        }
    }
}

fn open_attempt(controller: &Controller, card: &str) -> Option<String> {
    controller
        .board
        .attempts(card)
        .ok()?
        .into_iter()
        .find(|attempt| attempt.finished_at.is_none())
        .map(|attempt| attempt.id)
}

/// Remove a password as soon as its time, sign-in or card run ends, and the file
/// texts of a request that ended, not only at the next use.
pub(crate) fn watch(controller: &Arc<Controller>) {
    if controller.root.reaping.swap(true, Ordering::SeqCst) {
        return;
    }
    let weak = Arc::downgrade(controller);
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_millis(500));
        let Some(controller) = weak.upgrade() else {
            return;
        };
        controller.root.purge(&controller);
        sweep(&controller);
    });
}

fn sign_in_on(controller: &Controller) -> bool {
    controller.root.sign_in_forced.load(Ordering::SeqCst)
        || controller.auth.required().unwrap_or(false)
        || controller.hosts.enrolled().unwrap_or(false)
}

/// Remove the file texts of requests that nobody can approve any more.
fn sweep(controller: &Controller) {
    use crate::board::CardStatus;
    let Ok(entries) = std::fs::read_dir(controller.dir.join("root-requests")) else {
        return;
    };
    let _guard = lock(&controller.root.create);
    for path in entries.flatten().map(|entry| entry.path()) {
        if path.extension().is_none_or(|extension| extension != "json") {
            continue;
        }
        let Some(id) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        let open = match controller.interactions.get(id) {
            Ok(Some(item)) if item.state == State::Pending => match &item.card_id {
                Some(card) => controller.board.card(card).is_ok_and(|card| {
                    !matches!(
                        card.status,
                        CardStatus::Archived | CardStatus::Canceled | CardStatus::Done
                    )
                }),
                None => !item
                    .session_id
                    .as_deref()
                    .is_some_and(|session| controller.sessions.is_stopped(session)),
            },
            Ok(_) => false,
            Err(_) => true,
        };
        if !open {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn held_key(item: &Interaction, spec: &Spec) -> Option<HeldKey> {
    let scope = match (&item.card_id, &item.session_id) {
        (Some(card), _) => format!("card:{card}"),
        (None, Some(session)) => format!("session:{session}"),
        (None, None) => return None,
    };
    let target = &spec.target;
    Some(HeldKey {
        scope,
        machine: format!(
            "{}\0{}\0{}\0{}\0{}",
            target.ssh,
            target.user,
            target.host,
            target.port,
            target.fingerprints.join(",")
        ),
    })
}

// ---------- the request ----------

fn text_arg(args: &Value, name: &str, max: usize) -> Result<String, String> {
    args[name]
        .as_str()
        .filter(|text| !text.trim().is_empty() && text.len() <= max)
        .map(str::to_owned)
        .ok_or_else(|| format!("{name} must be text of 1 to {max} bytes"))
}

fn plain(text: &str, extra: &str) -> bool {
    !text.is_empty()
        && !text.starts_with('-')
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c) || extra.contains(c))
}

/// A path that can be one `ssh -o` value.
fn plain_path(text: &str) -> bool {
    text.starts_with('/')
        && text.len() <= 1024
        && !text
            .chars()
            .any(|c| c.is_control() || matches!(c, '"' | '\\' | '%' | '$'))
}

fn parse_target(controller: &Controller, args: &Value) -> Result<Target, String> {
    let text = text_arg(args, "target", 320)?;
    let port = match args.get("port") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_u64()
                .filter(|port| (1..=65535).contains(port))
                .ok_or("port must be 1 to 65535")? as u16,
        ),
    };
    let identity = match args.get("identity_file") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_str()
                .filter(|path| plain_path(path))
                .ok_or("identity_file must be an absolute path on the controller")?
                .to_owned(),
        ),
    };
    if text == "local" {
        if port.is_some() || identity.is_some() {
            return Err("A local target has no port and no identity file.".into());
        }
        return Ok(Target {
            ssh: false,
            user: local_user(),
            host: hostname(),
            port: 0,
            identity: None,
            host_keys: Vec::new(),
            fingerprints: Vec::new(),
        });
    }
    let (user, host) = text
        .split_once('@')
        .filter(|(user, host)| plain(user, "") && plain(host, ":"))
        .ok_or("target must be local or user@host")?;
    let port = port.unwrap_or(22);
    let (host_keys, fingerprints) = known_host(controller, host, port)?;
    Ok(Target {
        ssh: true,
        user: user.into(),
        host: host.into(),
        port,
        identity,
        host_keys,
        fingerprints,
    })
}

fn local_user() -> String {
    #[cfg(unix)]
    {
        let uid = std::fs::metadata("/proc/self").map(|meta| {
            use std::os::unix::fs::MetadataExt;
            meta.uid()
        });
        if matches!(uid, Ok(0)) {
            return "root".into();
        }
    }
    std::env::var("USER")
        .ok()
        .filter(|user| user != "root")
        .unwrap_or_else(|| "controller".into())
}

fn hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "this computer".into())
}

/// The lines of the known hosts file of the controller user for this host.
fn known_host(
    controller: &Controller,
    host: &str,
    port: u16,
) -> Result<(Vec<String>, Vec<String>), String> {
    let (program, file) = {
        let programs = lock(&controller.root.programs);
        (programs.ssh_keygen.clone(), programs.known_hosts.clone())
    };
    let name = if port == 22 {
        host.to_owned()
    } else {
        format!("[{host}]:{port}")
    };
    let unknown = || {
        format!(
            "The host key of {name} is not in {}. An operator must connect one time, check the fingerprint and add the key. Then ask again.",
            file.display()
        )
    };
    let output = Command::new(program)
        .env_clear()
        .arg("-F")
        .arg(&name)
        .arg("-f")
        .arg(&file)
        .stdin(Stdio::null())
        .output()
        .map_err(|_| "ssh-keygen is not available on the controller.")?;
    let mut lines = Vec::new();
    let mut fingerprints = Vec::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        if line.starts_with('#') || line.trim().is_empty() {
            continue;
        }
        let mut fields = line.split_ascii_whitespace();
        let first = fields.next().unwrap_or_default();
        let marked = first.starts_with('@');
        if marked {
            fields.next();
        }
        let (Some(kind), Some(key)) = (fields.next(), fields.next()) else {
            continue;
        };
        lines.push(line.to_owned());
        if !marked {
            use base64::Engine;
            let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(key) else {
                return Err(unknown());
            };
            fingerprints.push(format!(
                "{kind} SHA256:{}",
                base64::engine::general_purpose::STANDARD_NO_PAD.encode(Sha256::digest(raw))
            ));
        }
    }
    if fingerprints.is_empty() {
        return Err(unknown());
    }
    fingerprints.sort();
    Ok((lines, fingerprints))
}

/// The `ssh` options before the remote command.
fn ssh_args(target: &Target, known_hosts: &Path) -> Vec<String> {
    let mut options = vec![
        "BatchMode=yes".to_owned(),
        "StrictHostKeyChecking=yes".into(),
        format!("UserKnownHostsFile=\"{}\"", known_hosts.display()),
        "GlobalKnownHostsFile=/dev/null".into(),
        "UpdateHostKeys=no".into(),
        "IdentityAgent=none".into(),
        "ForwardAgent=no".into(),
        "ForwardX11=no".into(),
        "ClearAllForwardings=yes".into(),
        "PermitLocalCommand=no".into(),
        "ControlMaster=no".into(),
        "ControlPath=none".into(),
        "ConnectTimeout=10".into(),
        "ServerAliveInterval=5".into(),
        "ServerAliveCountMax=3".into(),
    ];
    if let Some(identity) = &target.identity {
        options.push(format!("IdentityFile=\"{identity}\""));
        options.push("IdentitiesOnly=yes".into());
    }
    let mut args = vec!["-F".to_owned(), "/dev/null".into(), "-T".into()];
    for option in options {
        args.extend(["-o".into(), option]);
    }
    args.extend([
        "-l".into(),
        target.user.clone(),
        "-p".into(),
        target.port.to_string(),
        "--".into(),
        target.host.clone(),
    ]);
    args
}

/// A private file that holds the accepted host keys during one SSH call.
struct PinnedHosts(PathBuf);

impl PinnedHosts {
    fn new(dir: &Path, lines: &[String]) -> Result<Self, String> {
        let dir = private_dir(dir)?;
        let path = dir.join(format!("known-{}", uuid::Uuid::new_v4().simple()));
        write_private(&path, format!("{}\n", lines.join("\n")).as_bytes())?;
        Ok(Self(path))
    }
}

impl Drop for PinnedHosts {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn private_dir(state: &Path) -> Result<PathBuf, String> {
    let dir = state.join("root-requests");
    match crate::owner_only::create_dir(&dir, false) {
        Ok(()) => Ok(dir),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(dir),
        Err(error) => Err(error.to_string()),
    }
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    let mut file =
        crate::owner_only::create_private(path, &mut options).map_err(|e| e.to_string())?;
    file.write_all(bytes).map_err(|e| e.to_string())
}

/// Read one file of the target as the login user.
fn read_target_file(
    controller: &Controller,
    target: &Target,
    path: &str,
) -> Result<Vec<u8>, String> {
    let unreadable = || {
        format!(
            "{path} is not a regular file that {} can read.",
            target.user
        )
    };
    let bytes = if target.ssh {
        let pinned = PinnedHosts::new(&controller.dir, &target.host_keys)?;
        let program = lock(&controller.root.programs).ssh.clone();
        let read = format!(
            r#"PATH=/usr/bin:/bin:/run/current-system/sw/bin; p=$(printf %s "$1" | base64 -d); test -f "$p" && exec head -c {} -- "$p""#,
            MAX_FILE + 1
        );
        let remote = run::shell_line(&["/bin/sh", "-c", &read, "entropy-read", &run::base64(path)])
            .ok_or_else(unreadable)?;
        let mut child = Command::new(program)
            .env_clear()
            .env("LC_ALL", "C")
            .args(ssh_args(target, &pinned.0))
            .arg(remote)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| "Could not start the controller SSH client.")?;
        let mut pipe = child.stdout.take().expect("piped");
        let reader = std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = (&mut pipe).take(MAX_FILE + 1).read_to_end(&mut bytes);
            bytes
        });
        let deadline = Instant::now() + Duration::from_secs(30);
        let status = loop {
            if let Ok(Some(status)) = child.try_wait() {
                break Some(status);
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let bytes = reader.join().map_err(|_| unreadable())?;
        if !status.is_some_and(|status| status.success()) {
            return Err(unreadable());
        }
        bytes
    } else {
        let real = std::fs::canonicalize(path).map_err(|_| unreadable())?;
        let state = std::fs::canonicalize(&controller.dir).map_err(|e| e.to_string())?;
        if real.starts_with(state) {
            return Err("A root request cannot use a file of the Entropy state folder.".into());
        }
        if !real.is_file() {
            return Err(unreadable());
        }
        let mut bytes = Vec::new();
        std::fs::File::open(real)
            .and_then(|file| file.take(MAX_FILE + 1).read_to_end(&mut bytes))
            .map_err(|_| unreadable())?;
        bytes
    };
    if bytes.len() as u64 > MAX_FILE {
        return Err(format!("{path} is larger than {MAX_FILE} bytes."));
    }
    Ok(bytes)
}

/// Check the arguments of the tool and read the files, before the operator
/// sees anything.
pub(crate) fn prepare(
    controller: &Controller,
    project: &str,
    args: &Value,
) -> Result<Prepared, String> {
    if cfg!(any(not(unix), target_os = "android")) || controller.on_phone() {
        return Err(UNAVAILABLE.into());
    }
    if !sign_in_on(controller) {
        return Err(SIGN_IN_FIRST.into());
    }
    let script = text_arg(args, "script", MAX_SCRIPT)?;
    if script.contains('\0') {
        return Err("script must not hold a NUL byte".into());
    }
    let reason = text_arg(args, "reason", 1000)?;
    let undo = text_arg(args, "undo", 2000)?;
    let timeout_secs = match args.get("timeout_secs") {
        None | Some(Value::Null) => 300,
        Some(value) => value
            .as_u64()
            .filter(|secs| (1..=3600).contains(secs))
            .ok_or("timeout_secs must be 1 to 3600")?,
    };
    let settings = controller
        .board
        .project_settings(project)
        .map_err(|error| error.to_string())?;
    let target = parse_target(controller, args).and_then(|target| {
        if target.ssh && settings.network_forbidden() {
            Err("The project does not allow network execution.".into())
        } else {
            Ok(target)
        }
    })?;
    let paths = match args.get("files") {
        None | Some(Value::Null) => Vec::new(),
        Some(value) => value
            .as_array()
            .filter(|paths| paths.len() <= MAX_FILES)
            .ok_or_else(|| format!("files must be a list of at most {MAX_FILES} paths"))?
            .clone(),
    };
    let mut files: Vec<FileRef> = Vec::new();
    let mut contents = Vec::new();
    for path in paths {
        let path = path
            .as_str()
            .filter(|path| {
                path.starts_with('/') && path.len() <= 1024 && !path.chars().any(char::is_control)
            })
            .ok_or("each file must be an absolute path")?;
        let name = Path::new(path)
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or("each file must have a name")?;
        if files.iter().any(|file| file.name == name) {
            return Err(format!("two files have the name {name}"));
        }
        let bytes = read_target_file(controller, &target, path)?;
        files.push(FileRef {
            path: path.into(),
            name: name.into(),
            sha256: sha(&bytes),
            size: bytes.len() as u64,
        });
        let shown = std::str::from_utf8(&bytes)
            .ok()
            .filter(|text| text.len() <= MAX_SHOWN && !text.contains('\0'));
        contents.push((path.to_owned(), shown.map(str::to_owned)));
    }
    let spec = Spec {
        target,
        script,
        files,
        timeout_secs,
    };
    let payload = json!({
        "title": format!("root on {}", spec.target.host),
        "machine": spec.target.host,
        "user": "root",
        "login": spec.target.user,
        "outside_sandbox": !spec.target.ssh
            && settings.sandbox.mode == crate::sandbox::Mode::Required,
        "reason": reason,
        "undo": undo,
        "digest": spec.digest(),
        "spec": spec,
    });
    Ok(Prepared { payload, contents })
}

/// Store the request. A card (or chat session) has at most one open request.
pub(crate) fn create(
    controller: &Controller,
    project: &str,
    card: Option<&str>,
    session: Option<&str>,
    agent: &str,
    prepared: Prepared,
) -> Result<Interaction, String> {
    let _guard = lock(&controller.root.create);
    let open = controller
        .interactions
        .list(crate::interactions::Filter {
            project: Some(project),
            state: Some(State::Pending),
            ..Default::default()
        })?
        .into_iter()
        .any(|item| {
            item.kind == Kind::Root
                && match card {
                    Some(card) => item.card_id.as_deref() == Some(card),
                    None => item.card_id.is_none() && item.session_id.as_deref() == session,
                }
        });
    if open {
        return Err(
            "A root request is already open. Wait for the answer. Do not ask again.".into(),
        );
    }
    let item = controller.interactions.create(
        Kind::Root,
        project,
        card,
        session,
        agent,
        prepared.payload,
    )?;
    let dir = private_dir(&controller.dir)?;
    write_private(
        &dir.join(format!("{}.json", item.id)),
        &serde_json::to_vec(&prepared.contents).map_err(|e| e.to_string())?,
    )?;
    let machine = signed_host(&item.payload);
    let _ = controller.notifications.append(
        crate::notifications::NotificationKind::Question,
        &format!("Agent asks for root on {machine}"),
        &format!("Waiting for you: root on {machine}"),
        card,
        session,
    );
    Ok(item)
}

// ---------- the operator ----------

fn find(controller: &Controller, id: &str) -> Result<(Interaction, Spec), RootError> {
    let item = controller
        .interactions
        .get(id)
        .map_err(invalid)?
        .filter(|item| item.kind == Kind::Root)
        .ok_or_else(|| RootError::NotFound("root request not found".into()))?;
    let spec = serde_json::from_value(item.payload["spec"].clone())
        .map_err(|_| invalid("the stored request is not valid"))?;
    Ok((item, spec))
}

/// The stored labels repeat the signed target. A request where they differ, or
/// whose digest is not that of its data, is not shown and does not run.
fn check_labels(item: &Interaction, spec: &Spec) -> Result<(), RootError> {
    let target = &spec.target;
    let labels = [
        ("title", format!("root on {}", target.host)),
        ("machine", target.host.clone()),
        ("user", "root".to_string()),
        ("login", target.user.clone()),
        ("digest", spec.digest()),
    ];
    if labels
        .iter()
        .all(|(name, value)| item.payload[*name].as_str() == Some(value))
    {
        Ok(())
    } else {
        Err(conflict(CHANGED))
    }
}

/// What the operator view needs beyond the stored row.
pub(crate) fn view(
    controller: &Controller,
    id: &str,
    operator: &Operator,
) -> Result<Value, RootError> {
    let (item, spec) = find(controller, id)?;
    check_labels(&item, &spec)?;
    // A request in creation has its file texts before its lock ends.
    drop(lock(&controller.root.create));
    controller.root.purge(controller);
    let held = held_key(&item, &spec).and_then(|key| {
        lock(&controller.root.held)
            .get(&key)
            .filter(|held| held.usable_by(operator))
            .map(|held| held.until_at)
    });
    let contents: Vec<(String, Option<String>)> = private_dir(&controller.dir)
        .ok()
        .and_then(|dir| std::fs::read(dir.join(format!("{}.json", item.id))).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    // A stored file text must be the one whose hash the digest holds.
    if contents.iter().any(|(path, content)| {
        content.as_ref().is_some_and(|text| {
            !spec
                .files
                .iter()
                .any(|file| file.path == *path && file.sha256 == sha(text.as_bytes()))
        })
    }) {
        return Err(conflict(CHANGED));
    }
    let card = item
        .card_id
        .as_deref()
        .and_then(|card| controller.board.card(card).ok())
        .map(|card| card.title);
    Ok(json!({
        "needs_password": !spec.target.root_login(),
        "held_until": held,
        "running": item.executing(),
        "card_title": card,
        "in_card": item.card_id.is_some(),
        "files": contents.iter().map(|(path, content)| json!({"path": path, "content": content})).collect::<Vec<_>>(),
    }))
}

fn audit(controller: &Controller, item: &Interaction, kind: &str, detail: String) {
    if let Some(card) = &item.card_id {
        if let Err(error) = controller.board.record_root(card, kind, &detail) {
            eprintln!("Could not record {kind} for card {card}: {error}");
        }
    }
}

/// True for the result of a script that ran and ended with exit code 0.
pub(crate) fn ran_well(output: &str) -> bool {
    let mut lines = output.lines();
    lines.next().is_some_and(|line| {
        line.starts_with("Root request for ") && line.contains(": the script ran.")
    }) && lines.next() == Some("Exit code: 0")
}

/// A goal or prompt without the output of root scripts, for a record that a
/// Viewer reads. The exit code and the digest stay.
pub(crate) fn without_output(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains("Root request for ") {
        return text.into();
    }
    match ["\nstdout:\n", "\nstderr:\n"]
        .iter()
        .filter_map(|mark| text.find(mark))
        .min()
    {
        Some(at) => format!("{}\n[output of the root script not recorded]", &text[..at]).into(),
        None => text.into(),
    }
}

/// The host of the signed target.
pub(crate) fn signed_host(payload: &Value) -> &str {
    payload["spec"]["target"]["host"]
        .as_str()
        .unwrap_or("a machine")
}

fn describe(item: &Interaction) -> String {
    format!(
        "{} on {}, digest {}",
        item.id,
        signed_host(&item.payload),
        item.payload["digest"].as_str().unwrap_or("?")
    )
}

/// A new step-up token: 256 random bits.
fn new_token() -> Result<String, RootError> {
    let mut bytes = [0u8; 32];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut bytes)
        .map_err(|_| invalid("The controller has no random numbers."))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Approve the exact request and start its one run. With a password, the answer
/// holds the step-up token for the browser.
pub(crate) fn approve(
    controller: &Arc<Controller>,
    id: &str,
    digest: &str,
    password: Option<Zeroizing<String>>,
    use_held: bool,
    operator: &Operator,
    cookie: Option<&str>,
) -> Result<(Interaction, Option<String>), RootError> {
    let actor = operator.name.as_str();
    if cfg!(any(not(unix), target_os = "android")) || controller.on_phone() {
        return Err(invalid(UNAVAILABLE));
    }
    if password
        .as_ref()
        .is_some_and(|password| password.len() > 1024 || password.contains(['\n', '\r', '\0']))
    {
        return Err(invalid("The password must be one line."));
    }
    let password = password.filter(|password| !password.is_empty());
    let (item, spec) = find(controller, id)?;
    check_labels(&item, &spec)?;
    if digest != spec.digest() {
        return Err(conflict(
            "The request on the screen is not the stored request. Read it again.",
        ));
    }
    if spec.target.ssh
        && controller
            .board
            .project_settings(&item.project_id)
            .map_err(|error| invalid(error.to_string()))?
            .network_forbidden()
    {
        return Err(invalid("The project does not allow network execution."));
    }
    let card_status = match &item.card_id {
        Some(card) => {
            use crate::board::CardStatus;
            let status = controller
                .board
                .card(card)
                .map_err(|error| conflict(error.to_string()))?
                .status;
            if !matches!(status, CardStatus::Running | CardStatus::Blocked) {
                return Err(conflict(
                    "The card moved on. Decline this request and start the card again.",
                ));
            }
            Some(status)
        }
        None => None,
    };
    controller.root.purge(controller);
    let key = held_key(&item, &spec);
    let held = if spec.target.root_login() || password.is_some() || !use_held {
        None
    } else {
        let held = key.as_ref().and_then(|key| {
            lock(&controller.root.held)
                .get(key)
                .filter(|held| held.usable_by(operator))
                .map(|held| Zeroizing::new(held.password.as_str().to_owned()))
        });
        Some(held.ok_or_else(|| conflict("The held password ended. Enter the password."))?)
    };
    let from_entry = password.is_some();
    let password = password.or(held).filter(|_| !spec.target.root_login());
    // One token for a sign-in, so that its other held passwords stay usable.
    let token = if from_entry && !spec.target.root_login() {
        let kept = cookie.filter(|_| {
            lock(&controller.root.held)
                .values()
                .any(|held| held.session == operator.session && operator.stepup == Some(held.token))
        });
        Some(match kept {
            Some(token) => token.to_owned(),
            None => new_token()?,
        })
    } else {
        None
    };
    let token_hash = token.as_deref().map(hash);
    let (by, role, session) = (operator.name.clone(), operator.role, operator.session);

    let flag: run::StopFlag = Arc::new(AtomicBool::new(false));
    let approved_at = Utc::now();
    let claimed = controller
        .interactions
        .resolve(
            id,
            State::Pending,
            None,
            Box::new(|item| {
                if item.executing() {
                    return Err("interaction is not pending".into());
                }
                let wrong = item
                    .answer
                    .as_ref()
                    .and_then(|answer| answer["wrong"].as_u64())
                    .unwrap_or(0);
                Ok(Some(json!({
                    "run": "running",
                    "approved_by": actor,
                    "approved_at": approved_at,
                    "digest": digest,
                    "wrong": wrong,
                })))
            }),
        )
        .map_err(|error| {
            if error == "interaction is not pending" {
                conflict("This request is not waiting for an approval.")
            } else {
                invalid(error)
            }
        })?;
    lock(&controller.root.running).insert(id.into(), flag.clone());
    audit(
        controller,
        &claimed,
        "root.approved",
        format!("{actor} approved {}", describe(&claimed)),
    );
    watch(controller);

    let worker = controller.clone();
    let item = claimed.clone();
    std::thread::spawn(move || {
        let stopped_before = item
            .session_id
            .as_deref()
            .is_some_and(|session| worker.sessions.is_stopped(session));
        let stopped = || {
            run::is_set(&flag)
                || item.card_id.as_deref().is_some_and(|card| {
                    worker.board.card(card).map(|card| card.status).ok() != card_status
                })
                || (!stopped_before
                    && item
                        .session_id
                        .as_deref()
                        .is_some_and(|session| worker.sessions.is_stopped(session)))
        };
        // Keep the password for the next request of this card run.
        let accepted = || {
            if !from_entry {
                return;
            }
            let (Some(key), Some(password), Some(token)) =
                (key.clone(), password.as_ref(), token_hash)
            else {
                return;
            };
            let attempt = item
                .card_id
                .as_deref()
                .and_then(|card| open_attempt(&worker, card));
            let ttl = lock(&worker.root.ttl).unwrap_or(HOLD).min(HOLD);
            let entry = Held {
                password: Zeroizing::new(password.as_str().to_owned()),
                until: Instant::now() + ttl,
                until_at: approved_at + ttl,
                by: by.clone(),
                role,
                session,
                token,
                card: item.card_id.clone(),
                attempt,
                chat: item
                    .card_id
                    .is_none()
                    .then(|| item.session_id.clone())
                    .flatten(),
            };
            worker.root.change_held(|held| {
                held.insert(key, entry);
            });
            worker.root.purge(&worker);
        };
        let outcome = execute(&worker, &spec, password.as_ref(), &stopped, &accepted);
        finish(&worker, &item, &spec, key.as_ref(), password, outcome);
        lock(&worker.root.running).remove(&item.id);
    });
    Ok((claimed, token))
}

/// A `sudo` that root owns and that is setuid.
fn trusted_sudo(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(path)
            .is_ok_and(|meta| meta.is_file() && meta.uid() == 0 && meta.mode() & 0o4000 != 0)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        false
    }
}

fn execute(
    controller: &Controller,
    spec: &Spec,
    password: Option<&Zeroizing<String>>,
    stopped: &dyn Fn() -> bool,
    accepted: &dyn Fn(),
) -> run::Outcome {
    let (local_sudo, remote_sudo, trusted_only, ssh) = {
        let programs = lock(&controller.root.programs);
        (
            programs.local_sudo.clone(),
            programs.remote_sudo.clone(),
            programs.trusted_only,
            programs.ssh.clone(),
        )
    };
    let pinned = if spec.target.ssh {
        match PinnedHosts::new(&controller.dir, &spec.target.host_keys) {
            Ok(pinned) => Some(pinned),
            Err(error) => return run::Outcome::NotStarted(error),
        }
    } else {
        None
    };
    let via = match &pinned {
        Some(pinned) => run::Via::Ssh {
            program: ssh,
            args: ssh_args(&spec.target, &pinned.0),
            sudo: remote_sudo,
            trusted_only,
        },
        None => {
            let sudo = local_sudo
                .into_iter()
                .find(|path| !trusted_only || trusted_sudo(path));
            match sudo {
                Some(sudo) => run::Via::Local { sudo },
                None if spec.target.root_login() => run::Via::Local {
                    sudo: PathBuf::new(),
                },
                None => {
                    return run::Outcome::NotStarted(
                        "There is no trusted sudo on this machine.".into(),
                    )
                }
            }
        }
    };
    let files: Vec<_> = spec
        .files
        .iter()
        .map(|file| (file.sha256.clone(), file.path.clone(), file.name.clone()))
        .collect();
    run::run(
        &run::Plan {
            via,
            sudo: !spec.target.root_login(),
            script: &spec.script,
            script_sha: &sha(spec.script.as_bytes()),
            files: &files,
            timeout: Duration::from_secs(spec.timeout_secs),
        },
        password,
        stopped,
        accepted,
    )
}

fn redact(text: &str, password: Option<&Zeroizing<String>>) -> String {
    let mut text = text.to_owned();
    if let Some(password) = password.filter(|password| password.len() >= 3) {
        text = text.replace(password.as_str(), "[secret]");
    }
    crate::hosts::redact_output(&text)
}

/// Record the result of the one run, or return the request to the operator.
fn finish(
    controller: &Controller,
    item: &Interaction,
    spec: &Spec,
    key: Option<&HeldKey>,
    password: Option<Zeroizing<String>>,
    outcome: run::Outcome,
) {
    let claim = item.answer.clone().unwrap_or_default();
    let mut answer = claim.clone();
    let wrong = claim["wrong"].as_u64().unwrap_or(0);
    let mut retry = false;
    match outcome {
        run::Outcome::NeedsPassword => {
            retry = true;
            answer = json!({"wrong": wrong, "notice": "sudo asks for a password on this machine."});
        }
        run::Outcome::WrongPassword => {
            if let Some(key) = key {
                controller.root.change_held(|held| {
                    held.remove(key);
                });
            }
            audit(
                controller,
                item,
                "root.password_refused",
                format!("sudo refused the password for {}", describe(item)),
            );
            if wrong + 1 < MAX_PASSWORDS {
                retry = true;
                let left = MAX_PASSWORDS - wrong - 1;
                answer = json!({"wrong": wrong + 1, "notice": format!("sudo refused the password. You can try {left} more time(s).")});
            } else {
                answer["run"] = json!("failed");
                answer["message"] = json!(format!(
                    "sudo refused the password {MAX_PASSWORDS} times. Nothing ran."
                ));
            }
        }
        run::Outcome::NotStarted(why) => {
            answer["run"] = json!("failed");
            answer["message"] = json!(redact(&why, password.as_ref()));
        }
        run::Outcome::Ran(output) => {
            // SSH exits with 255 when the connection is lost.
            let lost = spec.target.ssh && !output.ended && output.exit_code == Some(255);
            let unknown = output.exit_code.is_none() || output.stopped || output.timed_out || lost;
            answer["run"] = json!(if unknown { "unknown" } else { "done" });
            if unknown {
                let why = if output.stopped {
                    "The run was stopped."
                } else if output.timed_out {
                    "The time limit ended the run."
                } else if lost {
                    "The connection was lost."
                } else {
                    "The run ended without an exit code."
                };
                answer["message"] = json!(format!(
                    "{why} A process on {} can still run{}. {CHECK_FIRST}",
                    spec.target.host,
                    if spec.target.ssh {
                        format!(" for at most {} seconds", spec.timeout_secs)
                    } else {
                        String::new()
                    }
                ));
            }
            if output.background {
                let message = answer["message"].as_str().unwrap_or_default();
                answer["message"] = json!(format!("{message} A background process still runs.")
                    .trim_start()
                    .to_owned());
            }
            answer["exit_code"] = json!(output.exit_code);
            answer["stdout"] = json!(redact(&output.stdout, password.as_ref()));
            answer["stderr"] = json!(redact(&output.stderr, password.as_ref()));
            answer["truncated"] = json!(output.truncated);
            answer["timed_out"] = json!(output.timed_out);
            answer["stopped"] = json!(output.stopped);
        }
    }
    drop(password);
    let state = if retry {
        State::Pending
    } else {
        State::Answered
    };
    let result = answer.clone();
    let stored =
        controller
            .interactions
            .resolve(&item.id, state, None, Box::new(move |_| Ok(Some(result))));
    let stored = match stored {
        Ok(stored) => stored,
        Err(error) => {
            eprintln!("Could not record root request {}: {error}", item.id);
            return;
        }
    };
    if retry {
        return;
    }
    audit(
        controller,
        &stored,
        "root.finished",
        format!(
            "{}: {}, exit code {}",
            describe(&stored),
            answer["run"].as_str().unwrap_or("unknown"),
            answer["exit_code"]
                .as_i64()
                .map_or("none".into(), |code| code.to_string()),
        ),
    );
    forget_contents(controller, &stored.id);
    if let Err(error) = controller.resume_interaction(&stored) {
        eprintln!("Could not resume after root request {}: {error}", stored.id);
    }
}

fn forget_contents(controller: &Controller, id: &str) {
    if let Ok(dir) = private_dir(&controller.dir) {
        let _ = std::fs::remove_file(dir.join(format!("{id}.json")));
    }
}

pub fn decline(
    controller: &Controller,
    id: &str,
    note: Option<&str>,
    actor: &str,
) -> Result<Interaction, RootError> {
    find(controller, id)?;
    let note = note.map(str::trim).filter(|note| !note.is_empty());
    if note.is_some_and(|note| note.len() > 2000) {
        return Err(invalid("The note is too long."));
    }
    let item = controller
        .interactions
        .resolve(
            id,
            State::Declined,
            None,
            Box::new(|item| {
                if item.executing() {
                    return Err("interaction is not pending".into());
                }
                Ok(Some(json!({"note": note, "declined_by": actor})))
            }),
        )
        .map_err(|error| {
            if error == "interaction is not pending" {
                conflict("This request is not waiting for an answer.")
            } else {
                invalid(error)
            }
        })?;
    audit(
        controller,
        &item,
        "root.declined",
        format!("{actor} declined {}", describe(&item)),
    );
    forget_contents(controller, id);
    controller.resume_interaction(&item).map_err(invalid)?;
    Ok(item)
}

pub fn stop(controller: &Controller, id: &str) -> Result<Interaction, RootError> {
    let (item, _) = find(controller, id)?;
    match lock(&controller.root.running).get(id) {
        Some(flag) => flag.store(true, Ordering::SeqCst),
        None => return Err(conflict("This request does not run.")),
    }
    Ok(item)
}

pub fn forget(controller: &Controller, id: &str) -> Result<(), RootError> {
    let (item, spec) = find(controller, id)?;
    if let Some(key) = held_key(&item, &spec) {
        controller.root.change_held(|held| {
            held.remove(&key);
        });
    }
    Ok(())
}

/// Remove the output of root scripts from an answer for a caller who is not an
/// Operator: interaction rows and the texts that give a result to the agent.
pub(crate) fn hide_output(value: &mut Value) {
    const HIDDEN: &str = "[output hidden: the operator role is required]";
    match value {
        Value::Object(map) => {
            if map.get("kind").is_some_and(|kind| kind == "root") {
                if let Some(answer) = map.get_mut("answer").and_then(Value::as_object_mut) {
                    answer.remove("stdout");
                    answer.remove("stderr");
                }
            }
            map.values_mut().for_each(hide_output);
        }
        Value::Array(items) => items.iter_mut().for_each(hide_output),
        Value::String(text) if text.contains("Root request for ") => {
            if let Ok(mut inner @ (Value::Object(_) | Value::Array(_))) =
                serde_json::from_str::<Value>(text)
            {
                hide_output(&mut inner);
                *text = inner.to_string();
                return;
            }
            let at = ["\nstdout:\n", "\nstderr:\n"]
                .iter()
                .filter_map(|mark| text.find(mark))
                .min();
            if let Some(at) = at {
                text.truncate(at);
                text.push('\n');
                text.push_str(HIDDEN);
            }
        }
        _ => {}
    }
}

/// At start: a run that was in progress has an unknown result. It never runs
/// again.
pub(crate) fn recover(controller: &Controller) {
    // Host key copies of a run that the controller did not finish.
    if let Ok(entries) = std::fs::read_dir(controller.dir.join("root-requests")) {
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().starts_with("known-") {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    sweep(controller);
    let Ok(items) = controller.interactions.list(crate::interactions::Filter {
        state: Some(State::Pending),
        ..Default::default()
    }) else {
        return;
    };
    for item in items.into_iter().filter(Interaction::executing) {
        let mut answer = item.answer.clone().unwrap_or_default();
        answer["run"] = json!("unknown");
        answer["message"] = json!(format!(
            "The controller stopped while the script ran. {CHECK_FIRST}"
        ));
        // The run that waited is gone, so the next run gets the answer.
        if controller.interactions.defer(&item.id).is_err() {
            continue;
        }
        let Ok(item) = controller.interactions.resolve(
            &item.id,
            State::Answered,
            None,
            Box::new(move |_| Ok(Some(answer))),
        ) else {
            continue;
        };
        audit(
            controller,
            &item,
            "root.finished",
            format!("{}: unknown, the controller restarted", describe(&item)),
        );
        forget_contents(controller, &item.id);
        let _ = controller.resume_interaction(&item);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_title_comes_from_the_signed_target() {
        let dir = Controller::scratch("root-title");
        let controller = Controller::open_fixture(&dir, 1).unwrap();
        let project = controller.board.create_project("root").unwrap().id;
        let item = controller
            .interactions
            .create(
                Kind::Root,
                &project,
                None,
                None,
                "worker",
                json!({"title":"root on test-box","spec":{"target":{"host":"server"}}}),
            )
            .unwrap();
        assert_eq!(item.title(), "root on server");
        assert!(item
            .block_reason()
            .starts_with("Waiting for you: root on server ("));
    }

    #[test]
    fn a_restart_records_an_unknown_result_and_never_runs_again() {
        let dir = Controller::scratch("root-restart");
        let controller = Controller::open_fixture(&dir, 1).unwrap();
        let project = controller.board.create_project("root").unwrap().id;
        let item = controller
            .interactions
            .create(
                Kind::Root,
                &project,
                None,
                Some("ses-1"),
                "worker",
                json!({"title":"root on host","machine":"host","digest":"d"}),
            )
            .unwrap();
        controller
            .interactions
            .resolve(
                &item.id,
                State::Pending,
                None,
                Box::new(|_| Ok(Some(json!({"run":"running","approved_by":"boss"})))),
            )
            .unwrap();
        drop(controller);
        let controller = Controller::open_fixture(&dir, 1).unwrap();
        let item = controller.interactions.get(&item.id).unwrap().unwrap();
        assert_eq!(item.state, State::Answered);
        assert_eq!(item.answer.as_ref().unwrap()["run"], "unknown");
        assert!(item.output().contains("unknown"));
        // The next run of the session gets the answer.
        let deferred = controller
            .interactions
            .deferred_answers(&project, None, Some("ses-1"))
            .unwrap();
        assert_eq!(deferred.len(), 1);
    }
}
