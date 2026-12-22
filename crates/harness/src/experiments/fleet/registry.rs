//! Fleet worker registration and configuration (plan 4.3's interface for the
//! controller owner).
//!
//! A worker record names one specific machine that may run experiments and
//! says how the controller reaches it:
//!
//! - `local` runs on the controller host itself. Leases come from the
//!   controller's own resource guard, the real local queue.
//! - `ssh` is a pinned Entropy SSH host: address, login user, the controller
//!   key that may log in, a manually confirmed Ed25519 host-key fingerprint
//!   and the worker binary the controller deploys. Dispatch never supplies
//!   SSH options or shell text.
//! - `outbound` is a worker that dials the controller with a registered
//!   shared token. The controller never reaches in; it authenticates the
//!   caller and seals the session.
//!
//! Every record also advertises the verifier programs it can run, each
//! pinned to a SHA-256. A contract that names an unregistered verifier is
//! refused before any remote resource is allocated.
//!
//! Records live in one JSON file under the fleet root and are written
//! atomically with owner-only permissions. Re-registering an id replaces the
//! record; that is the owner's way to rotate a token or a pin.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// How the controller reaches one worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerKind {
    /// Runs on the controller host; leases use the controller resource guard.
    Local,
    /// A pinned Entropy SSH host reached by one fixed OpenSSH invocation.
    Ssh,
    /// A worker that dials the controller and authenticates with a token.
    Outbound,
}

/// One registered worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerRecord {
    pub id: String,
    pub kind: WorkerKind,
    /// Id of a registered, operator-confirmed pinned SSH profile. Required
    /// for `ssh`; the API never takes an address or a key path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Shared secret for an outbound worker (or a local child worker).
    /// Required for `outbound` and `local`; never returned by any view.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// Worker binary on the controller host. Required for `local` only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binary: Option<PathBuf>,
    /// Verifier programs this worker may run, pinned by SHA-256.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub verifiers: BTreeMap<String, String>,
    /// Advertised GPU device, for the machine profile in evidence.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpu: Option<String>,
    /// The Owner accepts that a local worker runs the verifier and the code
    /// it measures as the controller user, outside any sandbox.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unconfined_local: bool,
    /// The lease queue of this worker: `none`, `search`, or the absolute
    /// path of a `resource-queue` program on the worker host. Default: the
    /// fleet `queue_bin` setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue: Option<String>,
    /// Scratch directory on an SSH host. Default: below the remote user's
    /// home.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scratch: Option<PathBuf>,
    /// Other advertised capabilities (SDK, driver, queue).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub caps: BTreeMap<String, String>,
}

/// A fresh outbound token: 32 random bytes in URL-safe unpadded base64, so
/// it is safe in config files, argv and protocols everywhere.
pub fn generate_token() -> String {
    let bytes = crate::experiments::fleet::protocol::random_bytes(32);
    URL_SAFE_NO_PAD.encode(&bytes)
}

/// Validate one id: printable, URL- and path-safe, bounded.
pub fn valid_id(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 128
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Validate a verifier map: names safe, digests 64 lowercase hex.
pub fn valid_verifiers(map: &BTreeMap<String, String>) -> bool {
    map.len() <= 64
        && map.iter().all(|(name, digest)| {
            valid_id(name)
                && digest.len() == 64
                && digest
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        })
}

/// Parse and validate one registration spec. Unknown fields are refused.
pub fn parse_record(spec: &Value) -> Result<WorkerRecord, String> {
    let record: WorkerRecord =
        serde_json::from_value(spec.clone()).map_err(|e| format!("invalid worker record: {e}"))?;
    if !valid_id(&record.id) {
        return Err("Worker id must be 1 to 128 letters, digits, '.', '_' or '-'.".into());
    }
    if !valid_verifiers(&record.verifiers) {
        return Err("Verifier names must be safe and digests 64 lowercase hex.".into());
    }
    for map in [&record.caps] {
        if map.len() > 64
            || map
                .iter()
                .any(|(k, v)| k.is_empty() || k.len() > 128 || v.len() > 1024)
        {
            return Err("Capabilities must be at most 64 short entries.".into());
        }
    }
    if let Some(queue) = &record.queue {
        let path = queue.starts_with('/') && !queue.chars().any(char::is_control);
        if queue != "none" && queue != "search" && !path {
            return Err("queue is \"none\", \"search\" or an absolute path.".into());
        }
    }
    if record.unconfined_local && record.kind != WorkerKind::Local {
        return Err("Only a local worker takes unconfined_local.".into());
    }
    if let Some(scratch) = &record.scratch {
        if record.kind != WorkerKind::Ssh
            || !scratch.is_absolute()
            || scratch
                .to_str()
                .is_none_or(|s| s.chars().any(char::is_control))
        {
            return Err("Only an SSH worker takes a scratch path, and it is absolute.".into());
        }
    }
    match record.kind {
        WorkerKind::Local => {
            if !record.unconfined_local {
                return Err(
                    "A local worker runs the verifier and the code that it measures as the \
                    controller user, outside the sandbox, where they can read the controller's \
                    state. Set unconfined_local to true to accept this, or use an SSH or \
                    outbound worker under another account."
                        .into(),
                );
            }
            if record.host.is_some() {
                return Err("A local worker references no SSH profile.".into());
            }
            let token = record
                .token
                .as_deref()
                .filter(|t| {
                    (16..=256).contains(&t.len())
                        && t.bytes().all(|b| {
                            b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'=')
                        })
                })
                .ok_or("A local worker needs a 16 to 256 character token.")?;
            let _ = token;
            let binary = record
                .binary
                .as_ref()
                .filter(|p| p.is_absolute())
                .ok_or("A local worker needs an absolute worker-binary path.")?;
            if !binary.is_file() {
                return Err(format!(
                    "Worker binary {} does not exist.",
                    binary.display()
                ));
            }
        }
        WorkerKind::Ssh => {
            let host = record
                .host
                .as_deref()
                .filter(|h| valid_id(h))
                .ok_or("An SSH worker references a registered pinned host profile.")?;
            let _ = host;
            if record.token.is_some() || record.binary.is_some() {
                return Err(
                    "An SSH worker takes no token or binary path; the profile and fleet \
                     settings supply them."
                        .into(),
                );
            }
        }
        WorkerKind::Outbound => {
            if record.host.is_some() || record.binary.is_some() {
                return Err("An outbound worker references no profile or binary path.".into());
            }
            let token = record
                .token
                .as_deref()
                .filter(|t| {
                    (16..=256).contains(&t.len())
                        && t.bytes().all(|b| {
                            b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'=')
                        })
                })
                .ok_or("An outbound worker needs a 16 to 256 character token.")?;
            let _ = token;
        }
    }
    Ok(record)
}

/// Fleet settings with honest defaults. Every field is optional in the
/// configuration input; omitted fields keep their current value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    /// Override for the resource-queue CLI used by remote workers.
    pub queue_bin: Option<PathBuf>,
    /// Override for the OpenSSH client used for pinned hosts.
    pub ssh_bin: Option<PathBuf>,
    /// The worker binary the controller deploys to SSH hosts. Defaults to
    /// `<fleet root>/bin/entropy-experiment-worker`; an owner may point it
    /// elsewhere on the controller host.
    pub worker_binary: Option<PathBuf>,
    /// Serve the outbound listener on a private Unix socket.
    pub inbound_unix: bool,
    /// Also serve on this `host:port` for remote outbound workers.
    pub inbound_tcp: Option<String>,
    /// Worker beat interval in seconds.
    pub heartbeat_seconds: u64,
    /// How long dispatch waits for an outbound worker to connect.
    pub connect_timeout_seconds: u64,
    /// How long recovery waits for a reconnection before escalating.
    pub reconcile_probe_seconds: u64,
    /// Chunk size for file transfer, bytes.
    pub chunk_bytes: usize,
    /// Total artifact bytes one attempt may contribute.
    pub artifact_max_bytes: u64,
    /// One artifact's byte cap.
    pub file_max_bytes: u64,
    /// Bounded display tail kept per attempt, bytes.
    pub log_tail_bytes: u64,
    /// Lease wait cap for the GPU resource, seconds.
    pub gpu_wait_seconds: u64,
    /// Lease wait cap for the quiet build resource, seconds.
    pub quiet_wait_seconds: u64,
    /// Lease hold margin added to the GPU budget, seconds.
    pub hold_margin_seconds: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            queue_bin: None,
            ssh_bin: None,
            worker_binary: None,
            inbound_unix: true,
            inbound_tcp: None,
            heartbeat_seconds: 15,
            connect_timeout_seconds: 120,
            reconcile_probe_seconds: 5,
            chunk_bytes: 64 * 1024,
            artifact_max_bytes: 256 * 1024 * 1024,
            file_max_bytes: 64 * 1024 * 1024,
            log_tail_bytes: 256 * 1024,
            gpu_wait_seconds: 900,
            quiet_wait_seconds: 600,
            hold_margin_seconds: 600,
        }
    }
}

impl Settings {
    /// Validate every bound. Called before any setting is stored or used.
    pub fn validate(&self) -> Result<(), String> {
        let range = |name: &str, value: u64, low: u64, high: u64| -> Result<(), String> {
            if !(low..=high).contains(&value) {
                return Err(format!("{name} must be {low} to {high}."));
            }
            Ok(())
        };
        range("Heartbeat seconds", self.heartbeat_seconds, 5, 300)?;
        range(
            "Connect timeout seconds",
            self.connect_timeout_seconds,
            5,
            3600,
        )?;
        range(
            "Reconcile probe seconds",
            self.reconcile_probe_seconds,
            0,
            60,
        )?;
        if !(1024..=1024 * 1024).contains(&self.chunk_bytes) {
            return Err("Chunk bytes must be 1024 to 1048576.".into());
        }
        if self.file_max_bytes == 0 || self.file_max_bytes > 1024 * 1024 * 1024 {
            return Err("One artifact must be 1 byte to 1 GiB.".into());
        }
        if self.artifact_max_bytes < self.file_max_bytes
            || self.artifact_max_bytes > 16 * 1024 * 1024 * 1024
        {
            return Err("Artifact total must cover one file and stay under 16 GiB.".into());
        }
        if self.log_tail_bytes == 0 || self.log_tail_bytes > 16 * 1024 * 1024 {
            return Err("Log tail must be 1 byte to 16 MiB.".into());
        }
        range("GPU wait seconds", self.gpu_wait_seconds, 10, 86_400)?;
        range("Quiet wait seconds", self.quiet_wait_seconds, 10, 86_400)?;
        range("Hold margin seconds", self.hold_margin_seconds, 1, 86_400)?;
        if let Some(text) = &self.inbound_tcp {
            let (host, port) = text
                .rsplit_once(':')
                .ok_or("Inbound TCP must be host:port.")?;
            let port: u16 = port
                .parse()
                .map_err(|_| "Inbound TCP port is not a number.".to_string())?;
            if host.is_empty() || !(1..=65535).contains(&port) {
                return Err("Inbound TCP must be host:port with a real port.".into());
            }
        }
        for path in [&self.queue_bin, &self.ssh_bin].into_iter().flatten() {
            if !path.is_file() {
                return Err(format!("{} is not a file.", path.display()));
            }
        }
        Ok(())
    }
}

/// The workers file and settings file names under the fleet root.
pub const WORKERS_FILE: &str = "workers.json";
pub const SETTINGS_FILE: &str = "settings.json";
pub const KNOWN_HOSTS_FILE: &str = "known_hosts";

/// Load the registry, or an empty one when the file is absent.
pub fn load(root: &Path) -> Result<BTreeMap<String, WorkerRecord>, String> {
    let path = root.join(WORKERS_FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(err) => return Err(format!("worker registry: {err}")),
    };
    serde_json::from_str(&text).map_err(|e| format!("worker registry is corrupt: {e}"))
}

/// Store the whole registry atomically with owner-only permissions.
pub fn save(root: &Path, workers: &BTreeMap<String, WorkerRecord>) -> Result<(), String> {
    let text =
        serde_json::to_string_pretty(workers).map_err(|e| format!("worker registry: {e}"))?;
    write_owner_only(&root.join(WORKERS_FILE), text.as_bytes())
}

/// Load settings, or defaults when the file is absent.
pub fn load_settings(root: &Path) -> Result<Settings, String> {
    let path = root.join(SETTINGS_FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Settings::default()),
        Err(err) => return Err(format!("fleet settings: {err}")),
    };
    let settings: Settings =
        serde_json::from_str(&text).map_err(|e| format!("fleet settings are corrupt: {e}"))?;
    settings.validate()?;
    Ok(settings)
}

/// Store settings atomically with owner-only permissions.
pub fn save_settings(root: &Path, settings: &Settings) -> Result<(), String> {
    let text =
        serde_json::to_string_pretty(settings).map_err(|e| format!("fleet settings: {e}"))?;
    write_owner_only(&root.join(SETTINGS_FILE), text.as_bytes())
}

/// Write a file atomically: temp, fsync, rename; 0600 on Unix.
pub fn write_owner_only(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        crate::experiments::private::dir_all(parent)
            .map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let tmp = path.with_extension("tmp");
    // A leftover file would keep its old mode.
    let _ = std::fs::remove_file(&tmp);
    {
        use std::io::Write;
        let mut file = crate::experiments::private::create(&tmp)
            .map_err(|e| format!("{}: {e}", tmp.display()))?;
        file.write_all(bytes)
            .map_err(|e| format!("{}: {e}", tmp.display()))?;
        file.sync_all()
            .map_err(|e| format!("{}: {e}", tmp.display()))?;
    }
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(())
}

/// SHA-256 hex of a file, streaming. Used for digests of stored artifacts.
pub fn sha256_file(path: &Path) -> Result<String, String> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buf)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if read == 0 {
            break;
        }
        hash.update(&buf[..read]);
    }
    Ok(hex(&hash.finalize()))
}

/// Lowercase hex of a digest.
pub fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(char::from_digit(u32::from(byte >> 4), 16).expect("nibble"));
        out.push(char::from_digit(u32::from(byte & 0x0f), 16).expect("nibble"));
    }
    out
}

/// The queue that a worker uses. Its own choice goes before the fleet
/// setting. A worker with no choice does not run.
pub fn queue_choice(record: &WorkerRecord, settings: &Settings) -> Result<String, String> {
    record
        .queue
        .clone()
        .or_else(|| {
            settings
                .queue_bin
                .as_ref()
                .map(|path| path.display().to_string())
        })
        .ok_or_else(|| {
            format!(
                "Choose the lease queue of worker {}. Set \"queue\" to the absolute path of a \
                 resource-queue program (or \"search\" to find it on PATH and in ~/.local/bin), \
                 or set \"queue\":\"none\" to measure without external leases.",
                record.id
            )
        })
}

/// The registration view returned to the owner. Tokens and key material are
/// never returned: the view carries only what a management surface may show.
pub fn registration_view(root: &Path, record: &WorkerRecord) -> Value {
    let mut view = json!({
        "id": record.id,
        "kind": match record.kind {
            WorkerKind::Local => "local",
            WorkerKind::Ssh => "ssh",
            WorkerKind::Outbound => "outbound",
        },
        "token_registered": record.token.is_some(),
        "verifiers": record.verifiers,
    });
    if record.kind == WorkerKind::Local {
        view["unconfined_local"] = json!(record.unconfined_local);
    }
    if record.kind == WorkerKind::Outbound {
        view["endpoint"] = json!(super::transport::inbound_endpoint(root));
    }
    if let Some(scratch) = &record.scratch {
        view["scratch"] = json!(scratch);
    }
    view["queue"] = json!(load_settings(root)
        .ok()
        .and_then(|settings| queue_choice(record, &settings).ok()));
    if let (Some(host), Some(obj)) = (&record.host, view.as_object_mut()) {
        obj.insert("host".into(), json!(host));
    }
    if let (Some(gpu), Some(obj)) = (&record.gpu, view.as_object_mut()) {
        obj.insert("gpu".into(), json!(gpu));
    }
    if !record.caps.is_empty() {
        if let Some(obj) = view.as_object_mut() {
            obj.insert("caps".into(), json!(record.caps));
        }
    }
    if let Some(obj) = view.as_object_mut() {
        obj.insert(
            "stored_at".into(),
            json!(root.join(WORKERS_FILE).display().to_string()),
        );
    }
    view
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "entropy-fleet-registry-{name}-{}-{:?}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&root).expect("temp root");
        root
    }

    #[test]
    fn ssh_records_reference_a_profile_and_take_no_key_paths() {
        let record = parse_record(&json!({"id": "frame", "kind": "ssh", "host": "host-frame"}))
            .expect("valid");
        assert_eq!(record.kind, WorkerKind::Ssh);
        assert_eq!(record.host.as_deref(), Some("host-frame"));
        // The API cannot smuggle in an address, key path or fingerprint.
        for extra in ["address", "key", "fingerprint", "binary", "token"] {
            let mut spec = json!({"id": "frame", "kind": "ssh", "host": "host-frame"});
            spec[extra] = json!("x");
            assert!(parse_record(&spec).is_err(), "{extra} must be refused");
        }
        let mut spec = json!({"id": "frame", "kind": "ssh"});
        assert!(parse_record(&spec).is_err(), "host reference is required");
        let mut spec = json!({"id": "frame", "kind": "ssh", "host": "bad id!"});
        assert!(
            parse_record(&spec).is_err(),
            "unsafe host id must be refused"
        );
    }

    #[test]
    fn outbound_takes_a_token_and_nothing_else() {
        let record =
            parse_record(&json!({"id": "out", "kind": "outbound", "token": "t".repeat(32)}))
                .expect("valid outbound");
        assert_eq!(record.kind, WorkerKind::Outbound);
        let mut spec = json!({"id": "out", "kind": "outbound", "token": "t".repeat(32)});
        spec["host"] = json!("h");
        assert!(
            parse_record(&spec).is_err(),
            "profile field on outbound must be refused"
        );
        spec = json!({"id": "out", "kind": "outbound", "token": "short"});
        assert!(parse_record(&spec).is_err(), "short token must be refused");
    }

    #[test]
    fn local_takes_a_token_and_a_binary_only() {
        let root = temp_root("local");
        let binary = root.join("worker");
        std::fs::write(&binary, b"bin").unwrap();
        let record = parse_record(&json!({
            "id": "here", "kind": "local", "token": "t".repeat(32),
            "unconfined_local": true,
            "binary": binary.display().to_string()
        }))
        .expect("valid local");
        assert_eq!(record.kind, WorkerKind::Local);
        let mut spec = json!({
            "unconfined_local": true,
            "id": "here", "kind": "local", "token": "t".repeat(32),
            "binary": "/nonexistent/worker"
        });
        assert!(
            parse_record(&spec).is_err(),
            "missing binary must be refused"
        );
        assert!(
            parse_record(&json!({"id": "here", "kind": "local"})).is_err(),
            "token required"
        );
    }

    #[test]
    fn rejects_unknown_fields_and_bad_ids() {
        let mut spec = json!({"id": "frame", "kind": "ssh", "host": "host-frame"});
        spec["extra"] = json!(1);
        assert!(
            parse_record(&spec).is_err(),
            "unknown field must be refused"
        );
        let mut spec = json!({"id": "bad id;rm", "kind": "ssh", "host": "host-frame"});
        assert!(parse_record(&spec).is_err(), "unsafe id must be refused");
    }

    #[test]
    fn verifier_digests_must_be_lower_hex() {
        let mut spec = json!({"id": "frame", "kind": "ssh", "host": "h", "verifiers": {"loom": "A".repeat(64)}});
        assert!(
            parse_record(&spec).is_err(),
            "uppercase digest must be refused"
        );
        spec = json!({"id": "frame", "kind": "ssh", "host": "h", "verifiers": {"loom tool": "b".repeat(64)}});
        assert!(
            parse_record(&spec).is_err(),
            "unsafe verifier name must be refused"
        );
    }

    #[test]
    fn views_never_return_tokens_or_key_material() {
        let root = temp_root("view");
        let record =
            parse_record(&json!({"id": "out", "kind": "outbound", "token": "t".repeat(32)}))
                .expect("valid");
        let view = registration_view(&root, &record);
        let text = view.to_string();
        assert!(
            !text.contains(&"t".repeat(32)),
            "the view must not return the token: {text}"
        );
        assert!(text.contains("token_registered"), "{text}");
        let ssh = parse_record(&json!({"id": "frame", "kind": "ssh", "host": "host-frame"}))
            .expect("valid");
        let view = registration_view(&root, &ssh);
        assert!(view["id"] == json!("frame"));
        assert!(view["host"] == json!("host-frame"));
        assert!(view.get("token").is_none(), "no token field in any view");
    }

    #[test]
    fn registry_roundtrips_and_replaces() {
        let root = temp_root("roundtrip");
        let mut workers = BTreeMap::new();
        let record =
            parse_record(&json!({"id": "out", "kind": "outbound", "token": "u".repeat(32)}))
                .expect("valid");
        workers.insert(record.id.clone(), record);
        save(&root, &workers).expect("save");
        let loaded = load(&root).expect("load");
        assert_eq!(
            loaded.get("out").map(|r| r.kind),
            Some(WorkerKind::Outbound)
        );
        // Re-registration replaces the record (token rotation).
        let rotated =
            parse_record(&json!({"id": "out", "kind": "outbound", "token": "v".repeat(32)}))
                .expect("valid");
        workers.insert("out".into(), rotated);
        save(&root, &workers).expect("save 2");
        let loaded = load(&root).expect("load 2");
        assert_eq!(loaded.len(), 1);
        assert_ne!(
            loaded["out"].token.as_deref(),
            Some("u".repeat(32).as_str())
        );
    }

    #[test]
    fn settings_validate_ranges_and_roundtrip() {
        let root = temp_root("settings");
        let mut settings = Settings::default();
        settings.validate().expect("default must validate");
        settings.heartbeat_seconds = 1;
        assert!(
            settings.validate().is_err(),
            "too small a beat must be refused"
        );
        settings.heartbeat_seconds = 15;
        settings.chunk_bytes = 4096;
        settings.inbound_tcp = Some("127.0.0.1:7879".into());
        settings.validate().expect("custom must validate");
        save_settings(&root, &settings).expect("save settings");
        assert_eq!(load_settings(&root).expect("load"), settings);
        std::fs::write(root.join(SETTINGS_FILE), b"{").unwrap();
        assert!(load_settings(&root).is_err(), "corrupt settings must fail");
    }

    #[test]
    fn generated_tokens_are_distinct_and_safe() {
        let a = generate_token();
        let b = generate_token();
        assert_ne!(a, b);
        assert!((16..=256).contains(&a.len()));
        assert!(a
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.' | b'=')));
    }
}
