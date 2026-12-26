//! Controller-owned SSH hosts and typed recipe runs.

mod probes;
mod runs;
mod ssh;
mod tasks;

/// Narrow seam for the Windows-only integration test
/// `tests/windows_dpapi.rs`; not part of the public API.
#[cfg(windows)]
#[doc(hidden)]
pub(crate) mod ssh_seam {
    pub use super::ssh::{capture_for_test, check_thread_owner, key_file, with_plain_key, Output};
}

pub(crate) use probes::{add_probe, fire_probe, run_probe};
pub(crate) use runs::{
    agent, apply, approve, get as get_run, prepare_rollback, progress, recover, rollback,
    start_recipe,
};
pub(crate) use tasks::Runbook;
use tasks::{Plan, Probe};

use crate::controller::Controller;
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use uuid::Uuid;

const DEFAULT_AGE: u32 = 30;

pub(crate) struct Store {
    db: Mutex<Connection>,
    keys: PathBuf,
    known_hosts: PathBuf,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewHost {
    project_id: String,
    name: String,
    address: String,
    user: String,
    port: u16,
    key_ref: String,
    #[serde(default)]
    tags: BTreeSet<String>,
    hypervisor_id: Option<String>,
    #[serde(default)]
    runbooks: BTreeSet<String>,
    #[serde(default = "default_age")]
    max_dry_run_minutes: u32,
}

#[derive(Clone, Serialize, Deserialize)]
struct Host {
    id: String,
    project_id: String,
    name: String,
    address: String,
    user: String,
    port: u16,
    key_ref: String,
    tags: BTreeSet<String>,
    hypervisor_id: Option<String>,
    runbooks: BTreeSet<String>,
    max_dry_run_minutes: u32,
    pin: Option<Trust>,
    candidate: Option<Trust>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Trust {
    key: String,
    fingerprint: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum State {
    Planning,
    AwaitingApproval,
    Approved,
    Applying,
    Passed,
    Stale,
    Failed,
    RollbackOffered,
    RollbackArmed,
    RollingBack,
    RolledBack,
    RollbackFailed,
    Unknown,
}

impl State {
    fn key(self) -> &'static str {
        match self {
            Self::Planning => "planning",
            Self::AwaitingApproval => "awaiting_approval",
            Self::Approved => "approved",
            Self::Applying => "applying",
            Self::Passed => "passed",
            Self::Stale => "stale",
            Self::Failed => "failed",
            Self::RollbackOffered => "rollback_offered",
            Self::RollbackArmed => "rollback_armed",
            Self::RollingBack => "rolling_back",
            Self::RolledBack => "rolled_back",
            Self::RollbackFailed => "rollback_failed",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Run {
    card_id: String,
    host_id: String,
    name: String,
    state: State,
    created_at: DateTime<Utc>,
    dry_run: Option<DryRun>,
    approval: Option<Approval>,
    steps: BTreeMap<String, Evidence>,
    reason: Option<String>,
    worker_id: Option<String>,
    rollback_challenge: Option<String>,
    effect: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
struct DryRun {
    plan: Plan,
    hash: String,
    fingerprint: String,
    expires_at: DateTime<Utc>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Approval {
    hash: String,
    fingerprint: String,
}

#[derive(Clone, Deserialize, Serialize)]
struct Evidence {
    state: String,
    output: Vec<StepOutput>,
    error: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
struct StepOutput {
    action: String,
    ok: bool,
    output: String,
    truncated: bool,
}

#[derive(Clone, Deserialize, Serialize)]
struct ProbeEntry {
    id: String,
    host_id: String,
    name: String,
    probe: Probe,
    schedule_id: String,
    last: Option<ProbeResult>,
}

#[derive(Clone, Deserialize, Serialize)]
struct ProbeResult {
    at: DateTime<Utc>,
    ok: bool,
    detail: String,
}

fn default_age() -> u32 {
    DEFAULT_AGE
}

fn error(err: impl std::fmt::Display) -> String {
    err.to_string()
}

fn encode<T: Serialize>(value: &T) -> Result<String, String> {
    serde_json::to_string(value).map_err(error)
}

fn parse<T: DeserializeOwned>(text: &str) -> Result<T, String> {
    serde_json::from_str(text).map_err(error)
}

fn name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn label_ok(label: &str) -> bool {
    !label.trim().is_empty() && label.chars().count() <= 80 && !label.chars().any(char::is_control)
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

pub(crate) fn create(c: &Controller, input: NewHost) -> Result<Value, String> {
    c.board.project(&input.project_id).map_err(error)?;
    if !label_ok(&input.name)
        || !address_ok(&input.address)
        || !name_ok(&input.user)
        || input.port == 0
        || input.tags.len() > 12
        || input.tags.iter().any(|tag| !name_ok(tag))
        || input.runbooks.len() > 32
        || !(1..=1440).contains(&input.max_dry_run_minutes)
    {
        return Err("Invalid host name, address, SSH user, port, tags or dry-run age.".into());
    }
    if let Some(id) = &input.hypervisor_id {
        if !input.tags.contains("vm") || c.hosts.host(id)?.project_id != input.project_id {
            return Err("Select a hypervisor in this project for a host tagged vm.".into());
        }
    }
    for recipe in &input.runbooks {
        crate::recipes::runbook_pin(c, &input.project_id, recipe, None)?;
    }
    ssh::key_file(&c.hosts.keys, &input.key_ref)?;
    let host = Host {
        id: format!("host-{}", Uuid::new_v4()),
        project_id: input.project_id,
        name: input.name,
        address: input.address,
        user: input.user,
        port: input.port,
        key_ref: input.key_ref,
        tags: input.tags,
        hypervisor_id: input.hypervisor_id,
        runbooks: input.runbooks,
        max_dry_run_minutes: input.max_dry_run_minutes,
        pin: None,
        candidate: None,
    };
    c.hosts.save_host(&host)?;
    view(c, &host)
}

pub(crate) fn list(c: &Controller) -> Result<Value, String> {
    let hosts = c.hosts.list_hosts(None)?;
    Ok(json!(hosts
        .iter()
        .map(|host| view(c, host))
        .collect::<Result<Vec<_>, _>>()?))
}

pub(crate) fn get(c: &Controller, id: &str) -> Result<Value, String> {
    view(c, &c.hosts.host(id)?)
}

fn view(c: &Controller, host: &Host) -> Result<Value, String> {
    let probes = c.hosts.probes(&host.id)?;
    let status = if host.pin.is_none() {
        "untrusted"
    } else if probes
        .iter()
        .any(|p| p.last.as_ref().is_some_and(|last| !last.ok))
    {
        "unhealthy"
    } else if !probes.is_empty() && probes.iter().all(|p| p.last.is_some()) {
        "healthy"
    } else {
        "not_run"
    };
    let last_probe = probes
        .iter()
        .filter_map(|probe| probe.last.as_ref())
        .map(|last| last.at)
        .max();
    let db = c.hosts.db()?;
    let mut query = db
        .prepare("SELECT data FROM host_runs WHERE host_id=?1 ORDER BY seq DESC LIMIT 12")
        .map_err(error)?;
    let recent = query
        .query_map([&host.id], |row| row.get::<_, String>(0))
        .map_err(error)?
        .map(|row| parse::<Run>(&row.map_err(error)?).map(|run| runs::summary(&run)))
        .collect::<Result<Vec<_>, _>>()?;
    let mut query = db
        .prepare(
            "SELECT data FROM host_runs WHERE host_id=?1
         AND state IN ('awaiting_approval','approved','rollback_offered','rollback_armed','unknown')
         ORDER BY seq DESC",
        )
        .map_err(error)?;
    let pending = query
        .query_map([&host.id], |row| row.get::<_, String>(0))
        .map_err(error)?
        .map(|row| parse::<Run>(&row.map_err(error)?).map(|run| runs::summary(&run)))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!({
        "id":host.id,"project_id":host.project_id,"name":host.name,"address":host.address,
        "user":host.user,"port":host.port,"tags":host.tags,"hypervisor_id":host.hypervisor_id,
        "key_fingerprint":host.pin.as_ref().map(|p| &p.fingerprint),
        "candidate_fingerprint":host.candidate.as_ref().map(|p| &p.fingerprint),
        "runbooks":host.runbooks,"max_dry_run_minutes":host.max_dry_run_minutes,
        "status":status,"last_probe":last_probe,"probes":probes,"runs":recent,"pending":pending,
    }))
}

pub(crate) fn keys(c: &Controller) -> Result<Value, String> {
    let dir = &c.hosts.keys;
    let mut refs = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(error)? {
        let entry = entry.map_err(error)?;
        if let Ok(name) = entry.file_name().into_string() {
            if ssh::key_file(dir, &name).is_ok() {
                refs.push(name);
            }
        }
    }
    refs.sort();
    Ok(json!(refs))
}

pub(crate) fn scan(c: &Controller, id: &str) -> Result<Value, String> {
    let _lock = c.hosts.lock_host(id)?;
    let mut host = c.hosts.host(id)?;
    let (key, fingerprint) = ssh::scan(&host)?;
    if let Some(pin) = &host.pin {
        if pin.key != key {
            return Err("The SSH host key changed. The existing pin was not replaced.".into());
        }
    } else {
        host.candidate = Some(Trust { key, fingerprint });
        c.hosts.save_host(&host)?;
    }
    view(c, &host)
}

pub(crate) fn confirm(c: &Controller, id: &str, fingerprint: &str) -> Result<Value, String> {
    let _lock = c.hosts.lock_host(id)?;
    let mut host = c.hosts.host(id)?;
    if host.pin.is_some() {
        return Err("This host already has a pinned key.".into());
    }
    let candidate = host
        .candidate
        .take()
        .filter(|p| p.fingerprint == fingerprint)
        .ok_or("Confirm the exact scanned SSH host fingerprint.")?;
    let (key, _) = ssh::scan(&host)?;
    if key != candidate.key {
        return Err("The SSH host key changed after the scan; scan again.".into());
    }
    host.pin = Some(candidate);
    c.hosts.save_host(&host)?;
    view(c, &host)
}

impl Store {
    pub(crate) fn enrolled(&self) -> Result<bool, String> {
        self.db()?
            .query_row("SELECT EXISTS(SELECT 1 FROM hosts)", [], |row| row.get(0))
            .map_err(error)
    }

    pub(crate) fn open(state: &Path) -> Result<Self, String> {
        let state = state.canonicalize().map_err(error)?;
        let keys = state.join("ssh-keys");
        let known_hosts = state.join("known-hosts");
        ssh::private_dir(&keys)?;
        ssh::private_dir(&known_hosts)?;
        let db = Connection::open(state.join("hosts.db")).map_err(error)?;
        db.execute_batch(
            "PRAGMA busy_timeout=5000; PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS hosts (id TEXT PRIMARY KEY, data TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS host_runs (
                 seq INTEGER PRIMARY KEY, card_id TEXT UNIQUE NOT NULL, host_id TEXT NOT NULL,
                 state TEXT NOT NULL, data TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS host_runs_recent ON host_runs(host_id, seq);
             CREATE TABLE IF NOT EXISTS host_mutations (
                 seq INTEGER PRIMARY KEY, host_id TEXT NOT NULL, effect TEXT UNIQUE NOT NULL
             );
             CREATE TABLE IF NOT EXISTS host_probes (
                 id TEXT PRIMARY KEY, host_id TEXT NOT NULL, data TEXT NOT NULL
             );",
        )
        .map_err(error)?;
        Ok(Self {
            db: Mutex::new(db),
            keys,
            known_hosts,
        })
    }

    fn db(&self) -> Result<MutexGuard<'_, Connection>, String> {
        self.db.lock().map_err(error)
    }

    fn host(&self, id: &str) -> Result<Host, String> {
        let data: String = self
            .db()?
            .query_row("SELECT data FROM hosts WHERE id=?1", [id], |r| r.get(0))
            .optional()
            .map_err(error)?
            .ok_or("Host not found.")?;
        parse(&data)
    }

    fn list_hosts(&self, project: Option<&str>) -> Result<Vec<Host>, String> {
        self.db()?
            .prepare("SELECT data FROM hosts WHERE (?1 IS NULL OR json_extract(data, '$.project_id')=?1) ORDER BY id")
            .map_err(error)?
            .query_map([project], |row| row.get::<_, String>(0))
            .map_err(error)?
            .map(|row| parse(&row.map_err(error)?))
            .collect()
    }

    fn save_host(&self, host: &Host) -> Result<(), String> {
        self.db()?.execute(
            "INSERT INTO hosts(id,data) VALUES (?1,?2) ON CONFLICT(id) DO UPDATE SET data=excluded.data",
            params![host.id, encode(host)?],
        ).map_err(error)?;
        Ok(())
    }

    fn lock_host(&self, id: &str) -> Result<File, String> {
        let Some(uuid) = id
            .strip_prefix("host-")
            .and_then(|id| Uuid::parse_str(id).ok())
        else {
            return Err("Host not found.".into());
        };
        let key = self.host(id)?.pin.map_or_else(
            || uuid.to_string(),
            |pin| crate::types::revision_of(pin.fingerprint.as_bytes()),
        );
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        let file = crate::owner_only::open_private(
            &self.known_hosts.join(format!("{key}.lock")),
            &mut options,
        )
        .map_err(error)?;
        file.try_lock()
            .map_err(|_| "Another operation is in progress for this host.")?;
        Ok(file)
    }

    fn ssh(
        &self,
        host: &Host,
        argv: &[String],
        mutating: bool,
        heartbeat: &dyn Fn() -> Result<(), String>,
    ) -> Result<ssh::Output, String> {
        use std::io::Write;
        let pin = host
            .pin
            .as_ref()
            .ok_or("An operator must confirm the SSH host key.")?;
        let key = ssh::key_file(&self.keys, &host.key_ref)?;
        let known_hosts = self.known_hosts.join(&host.id);
        let text = format!("{} {}\n", host.id, pin.key);
        if std::fs::read_to_string(&known_hosts).ok().as_deref() != Some(&text) {
            let staging = self.known_hosts.join(format!(".{}", Uuid::new_v4()));
            let result = (|| {
                let mut options = std::fs::OpenOptions::new();
                options.create_new(true).write(true);
                let mut file = crate::owner_only::create_private(&staging, &mut options)?;
                file.write_all(text.as_bytes())?;
                file.sync_all()?;
                std::fs::rename(&staging, &known_hosts)
            })();
            if result.is_err() {
                let _ = std::fs::remove_file(staging);
            }
            result.map_err(error)?;
        }
        let mut out = ssh::run(host, &key, &known_hosts, argv, mutating, heartbeat)?;
        if let Some(key) = key.to_str() {
            out.stdout = out.stdout.replace(key, "[SSH key file]");
            out.stderr = out.stderr.replace(key, "[SSH key file]");
        }
        Ok(out)
    }
}

pub(crate) fn has_local_keys(state: &Path) -> bool {
    match std::fs::read_dir(state.join("ssh-keys")) {
        Ok(mut entries) => entries.next().is_some(),
        Err(err) => err.kind() != std::io::ErrorKind::NotFound,
    }
}

/// The redaction of command output: private keys and known credential forms.
pub(crate) fn redact_output(output: &str) -> String {
    ssh::redact(output)
}
