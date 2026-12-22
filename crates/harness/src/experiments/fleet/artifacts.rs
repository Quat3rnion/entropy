//! The durable fleet store: immutable job records, chunked file reception
//! sealed by digest, content-addressed artifacts, an append-only event audit
//! and one replayable manifest per attempt (plan 4.2/4.3).
//!
//! Everything here is files under one root; the controller database stays the
//! parent's. A file transfer is complete or the attempt fails: chunks stream
//! through a SHA-256 as they arrive, the digest and byte count are checked
//! before an atomic commit, and a truncated or reordered transfer can never
//! look accepted. Log tails are display only and bounded; evidence is the
//! transferred artifact.

use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use super::protocol::{ArtifactRef, LeaseRef};
use crate::experiments::private;

/// One audit line and the whole audit of one attempt, bytes.
const EVENT_LINE_MAX: usize = 16 * 1024;
const EVENTS_MAX: u64 = 4 * 1024 * 1024;

/// Canonical bytes of a JSON value: object keys sorted, no whitespace.
/// serde_json's default map is already sorted, but this is written down so
/// digests never depend on a feature flag.
pub fn canonical(value: &Value) -> Result<Vec<u8>, String> {
    fn write(out: &mut Vec<u8>, value: &Value) -> Result<(), String> {
        match value {
            Value::Null => out.extend_from_slice(b"null"),
            Value::Bool(b) => out.extend_from_slice(if *b { b"true" } else { b"false" }),
            Value::Number(n) => {
                let text = n.to_string();
                out.extend_from_slice(text.as_bytes());
            }
            Value::String(s) => {
                let text = serde_json::to_string(s).map_err(|e| e.to_string())?;
                out.extend_from_slice(text.as_bytes());
            }
            Value::Array(items) => {
                out.push(b'[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push(b',');
                    }
                    write(out, item)?;
                }
                out.push(b']');
            }
            Value::Object(map) => {
                // Sorted keys make digests independent of insertion order.
                let mut entries: Vec<(&String, &Value)> = map.iter().collect();
                entries.sort_by(|a, b| a.0.cmp(b.0));
                out.push(b'{');
                for (index, (key, value)) in entries.iter().enumerate() {
                    if index > 0 {
                        out.push(b',');
                    }
                    let text = serde_json::to_string(*key).map_err(|e| e.to_string())?;
                    out.extend_from_slice(text.as_bytes());
                    out.push(b':');
                    write(out, value)?;
                }
                out.push(b'}');
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    write(&mut out, value)?;
    Ok(out)
}

/// Lowercase SHA-256 hex of bytes.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push(char::from_digit(u32::from(byte >> 4), 16).expect("nibble"));
        out.push(char::from_digit(u32::from(byte & 0x0f), 16).expect("nibble"));
    }
    out
}

/// The fleet's honest memory of one attempt. Written atomically on every
/// transition; the parent database keeps its own reservation row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttemptState {
    pub attempt: String,
    pub job_digest: String,
    pub worker: String,
    /// Registry kind at dispatch: `local`, `ssh` or `outbound`.
    pub kind: String,
    pub effect_key: String,
    /// `dispatched`, `bundle`, `running`, `terminal` or `unknown`.
    pub phase: String,
    /// True once the Run frame was delivered: the effect is real and an
    /// outcome may be unknown. False means a redispatch is safe.
    pub started: bool,
    pub created_at: u64,
    pub updated_at: u64,
    pub last_beat: Option<u64>,
    pub last_beat_seq: Option<u64>,
    pub bundle_digest: Option<String>,
    pub verifier: Option<String>,
    pub verifier_digest: Option<String>,
    pub gpu_seconds_budget: u64,
    pub gpu_seconds_used: Option<u64>,
    pub start_epoch: Option<u64>,
    pub end_epoch: Option<u64>,
    /// `completed`, `failed`, `timeout` or `canceled`.
    pub outcome: Option<String>,
    pub exit_code: Option<i32>,
    pub error: Option<String>,
    pub cancel_requested: Option<String>,
    pub leases: Vec<LeaseRef>,
    pub artifacts: Vec<ArtifactRef>,
    pub manifest_ref: Option<String>,
    pub reconciled: bool,
}

impl AttemptState {
    /// True only when a terminal handoff recorded a final outcome. An
    /// `unknown` attempt is deliberately not terminal: it blocks and must be
    /// reconciled by a person or by the worker's own durable record.
    pub fn is_terminal(&self) -> bool {
        self.phase == "terminal"
    }
}

/// Reassemble one chunked file transfer. Chunks must arrive in order, the
/// byte count must match exactly, and the digest is checked before an atomic
/// commit. A truncated stream fails here, never downstream.
pub struct Reassembly {
    target: PathBuf,
    tmp: PathBuf,
    file: std::fs::File,
    hash: Sha256,
    name: String,
    expected_sha256: String,
    expected_bytes: u64,
    expected_chunks: u32,
    received_bytes: u64,
    next_chunk: u32,
    finished: bool,
}

impl Reassembly {
    /// Start receiving one file into `target`, committed atomically from a
    /// temporary file next to it.
    pub fn create(
        target: PathBuf,
        name: &str,
        sha256: &str,
        bytes: u64,
        chunks: u32,
    ) -> Result<Self, String> {
        if chunks == 0 {
            return Err("file needs at least one chunk".into());
        }
        if sha256.len() != 64
            || !sha256
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Err(format!(
                "{name}: digest must be 64 lowercase hex characters"
            ));
        }
        if let Some(parent) = target.parent() {
            private::dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        let tmp = target.with_extension("part");
        let file = private::create(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
        Ok(Self {
            target,
            tmp,
            file,
            hash: Sha256::new(),
            name: name.to_string(),
            expected_sha256: sha256.to_string(),
            expected_bytes: bytes,
            expected_chunks: chunks,
            received_bytes: 0,
            next_chunk: 0,
            finished: false,
        })
    }

    /// Feed one chunk. `index` is its zero-based position. Order, count and
    /// size are all enforced; the digest is updated as bytes arrive.
    pub fn push(&mut self, index: u32, data: &[u8]) -> Result<(), String> {
        if self.finished {
            return Err(format!("{}: file already complete", self.name));
        }
        if index != self.next_chunk {
            return Err(format!(
                "{}: chunk {index} arrived out of order (expected {})",
                self.name, self.next_chunk
            ));
        }
        if self.received_bytes + data.len() as u64 > self.expected_bytes {
            return Err(format!("{}: transfer exceeds the declared size", self.name));
        }
        self.file
            .write_all(data)
            .map_err(|e| format!("{}: write failed: {e}", self.name))?;
        self.hash.update(data);
        self.received_bytes += data.len() as u64;
        self.next_chunk += 1;
        Ok(())
    }

    /// Finish the transfer: exact size, exact digest, then an atomic commit.
    /// Returns the committed path.
    pub fn finish(mut self) -> Result<PathBuf, String> {
        if self.finished {
            return Err(format!("{}: file already complete", self.name));
        }
        if self.next_chunk != self.expected_chunks {
            return Err(format!(
                "{}: transfer truncated ({} of {} chunks)",
                self.name, self.next_chunk, self.expected_chunks
            ));
        }
        if self.received_bytes != self.expected_bytes {
            return Err(format!(
                "{}: size mismatch (received {} of {} bytes)",
                self.name, self.received_bytes, self.expected_bytes
            ));
        }
        let digest = self.hash.finalize();
        let actual = {
            let mut out = String::with_capacity(64);
            for byte in digest {
                out.push(char::from_digit(u32::from(byte >> 4), 16).expect("nibble"));
                out.push(char::from_digit(u32::from(byte & 0x0f), 16).expect("nibble"));
            }
            out
        };
        if actual != self.expected_sha256 {
            return Err(format!(
                "{}: digest mismatch (expected {}, got {actual})",
                self.name, self.expected_sha256
            ));
        }
        self.file
            .sync_all()
            .map_err(|e| format!("{}: fsync failed: {e}", self.name))?;
        drop(self.file);
        std::fs::rename(&self.tmp, &self.target)
            .map_err(|e| format!("{}: commit failed: {e}", self.name))?;
        self.finished = true;
        Ok(self.target)
    }
}

/// The durable fleet store under one root directory.
pub struct Store {
    root: PathBuf,
}

impl Store {
    /// Open (creating) the fleet store under `dir`'s `experiments/fleet`.
    pub fn open(dir: &Path) -> Self {
        Self {
            root: dir.join("experiments").join("fleet"),
        }
    }

    /// The store root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn attempts_dir(&self) -> PathBuf {
        self.root.join("attempts")
    }

    pub fn attempt_dir(&self, attempt: &str) -> PathBuf {
        self.attempts_dir().join(attempt)
    }

    pub fn state_path(&self, attempt: &str) -> PathBuf {
        self.attempt_dir(attempt).join("state.json")
    }

    pub fn events_path(&self, attempt: &str) -> PathBuf {
        self.attempt_dir(attempt).join("events.jsonl")
    }

    pub fn blobs_dir(&self, attempt: &str) -> PathBuf {
        self.attempt_dir(attempt).join("blobs")
    }

    pub fn manifest_path(&self, attempt: &str) -> PathBuf {
        self.attempt_dir(attempt).join("manifest.json")
    }

    pub fn log_tail_path(&self, attempt: &str) -> PathBuf {
        self.attempt_dir(attempt).join("log-tail.txt")
    }

    pub fn jobs_dir(&self) -> PathBuf {
        self.root.join("jobs")
    }

    pub fn job_path(&self, job: &str) -> PathBuf {
        self.jobs_dir().join(format!("{job}.json"))
    }

    /// Record one job immutably. The same id with different bytes is a
    /// conflict; identical bytes are an idempotent no-op. Returns the stored
    /// canonical digest.
    pub fn save_job(&self, job: &Value) -> Result<String, String> {
        let id = job["id"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 128)
            .ok_or("job without an id")?;
        let bytes = canonical(job)?;
        let digest = sha256_hex(&bytes);
        let path = self.job_path(id);
        if path.exists() {
            let stored = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            if stored != bytes {
                return Err(format!(
                    "job {id} is immutable and a different job was offered for the same id"
                ));
            }
            return Ok(digest);
        }
        super::registry::write_owner_only(&path, &bytes)?;
        Ok(digest)
    }

    /// Load a stored job with its digest, when present.
    pub fn load_job(&self, job: &str) -> Result<Option<(Value, String)>, String> {
        let path = self.job_path(job);
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(format!("{}: {err}", path.display())),
        };
        let value: Value = serde_json::from_slice(&bytes)
            .map_err(|e| format!("stored job {job} is corrupt: {e}"))?;
        Ok(Some((value, sha256_hex(&bytes))))
    }

    /// Load an attempt state, when present.
    pub fn load_attempt(&self, attempt: &str) -> Result<Option<AttemptState>, String> {
        let path = self.state_path(attempt);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(format!("{}: {err}", path.display())),
        };
        serde_json::from_str(&text)
            .map_err(|e| format!("attempt state is corrupt: {e}"))
            .map(Some)
    }

    /// Store an attempt state atomically.
    pub fn save_attempt(&self, state: &AttemptState) -> Result<(), String> {
        let text =
            serde_json::to_string_pretty(state).map_err(|e| format!("attempt state: {e}"))?;
        super::registry::write_owner_only(&self.state_path(&state.attempt), text.as_bytes())
    }

    /// Append one audit event with its timestamp.
    pub fn event(&self, attempt: &str, kind: &str, detail: Value) -> Result<(), String> {
        let path = self.events_path(attempt);
        if let Some(parent) = path.parent() {
            private::dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        let entry = json!({
            "at": epoch_seconds(),
            "kind": kind,
            "detail": detail,
        });
        let mut line = serde_json::to_string(&entry).map_err(|e| e.to_string())?;
        if line.contains('\n') {
            // Keep the audit single-line: canonical output never does, but a
            // hand-built detail must not break the file.
            line = serde_json::to_string(
                &json!({"at": entry["at"], "kind": kind, "detail": "[unprintable]"}),
            )
            .map_err(|e| e.to_string())?;
        }
        if line.len() > EVENT_LINE_MAX {
            line = serde_json::to_string(
                &json!({"at": entry["at"], "kind": kind, "detail": "[too large]"}),
            )
            .map_err(|e| e.to_string())?;
        }
        line.push('\n');
        if std::fs::metadata(&path).is_ok_and(|m| m.len() + line.len() as u64 > EVENTS_MAX) {
            return Ok(());
        }
        let mut file = private::append(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        file.write_all(line.as_bytes())
            .map_err(|e| format!("{}: {e}", path.display()))?;
        file.sync_all()
            .map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(())
    }

    /// Append a bounded display tail. Only the last `cap_bytes` are kept;
    /// evidence never depends on this file.
    pub fn append_log_tail(&self, attempt: &str, data: &str, cap_bytes: u64) -> Result<(), String> {
        let path = self.log_tail_path(attempt);
        let mut existing = std::fs::read(&path).unwrap_or_default();
        existing.extend_from_slice(data.as_bytes());
        if existing.len() as u64 > cap_bytes {
            let start = existing.len() - cap_bytes as usize;
            // Cut at a line boundary when one is available nearby.
            let cut = existing[start..]
                .iter()
                .position(|b| *b == b'\n')
                .map(|p| start + p + 1)
                .unwrap_or(start);
            existing.drain(..cut);
        }
        super::registry::write_owner_only(&path, &existing)
    }

    /// Store the replayable manifest for an attempt.
    pub fn save_manifest(&self, attempt: &str, manifest: &Value) -> Result<(), String> {
        let text = serde_json::to_string_pretty(manifest).map_err(|e| format!("manifest: {e}"))?;
        super::registry::write_owner_only(&self.manifest_path(attempt), text.as_bytes())
    }

    /// Load a stored manifest, when present.
    pub fn load_manifest(&self, attempt: &str) -> Result<Option<Value>, String> {
        let path = self.manifest_path(attempt);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(format!("{}: {err}", path.display())),
        };
        serde_json::from_str(&text)
            .map_err(|e| format!("manifest is corrupt: {e}"))
            .map(Some)
    }

    /// Read one committed artifact blob by digest.
    pub fn load_blob(&self, attempt: &str, sha256: &str) -> Result<Vec<u8>, String> {
        std::fs::read(self.blobs_dir(attempt).join(sha256))
            .map_err(|e| format!("artifact blob {sha256}: {e}"))
    }
}

/// Current epoch seconds.
pub fn epoch_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Encode one transferable file's base64 payload (for the sender side).
pub fn encode_chunk(bytes: &[u8]) -> String {
    STANDARD_NO_PAD.encode(bytes)
}

/// Split bytes into chunk sizes of at most `chunk` bytes, returning base64
/// payloads. An empty file is one empty chunk so the receiver still sees a
/// complete, hashed transfer.
pub fn chunk_payloads(bytes: &[u8], chunk: usize) -> Vec<String> {
    if bytes.is_empty() {
        return vec![String::new()];
    }
    bytes.chunks(chunk.max(1)).map(encode_chunk).collect()
}

/// The sorted file list digest both sides of a bundle must agree on:
/// SHA-256 over canonical `{"files":[{"name":..,"sha256":..,"bytes":..}]}`.
pub fn bundle_digest(files: &BTreeMap<String, ArtifactRef>) -> String {
    let mut items: Vec<&ArtifactRef> = files.values().collect();
    items.sort_by(|a, b| a.name.cmp(&b.name));
    let value = json!({"files": items});
    sha256_hex(&canonical(&value).expect("canonical bundle list"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "entropy-fleet-store-{name}-{}-{}",
            std::process::id(),
            epoch_seconds()
        ));
        std::fs::create_dir_all(&root).expect("temp root");
        root
    }

    #[test]
    fn canonical_sorts_keys_and_is_stable() {
        let a = json!({"b": 1, "a": {"d": [1, 2], "c": true}});
        let b = json!({"a": {"c": true, "d": [1, 2]}, "b": 1});
        assert_eq!(
            canonical(&a).expect("canonical"),
            canonical(&b).expect("canonical")
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn jobs_are_immutable_by_digest() {
        let root = temp_root("jobs");
        let store = Store::open(&root);
        let job = json!({"id": "job-1", "patch": "x"});
        let digest = store.save_job(&job).expect("first save");
        // Identical bytes are an idempotent no-op.
        assert_eq!(store.save_job(&job).expect("repeat"), digest);
        // Different bytes under the same id are a conflict.
        let other = json!({"id": "job-1", "patch": "y"});
        assert!(store.save_job(&other).is_err(), "immutability must hold");
        let (loaded, loaded_digest) = store.load_job("job-1").expect("load").expect("present");
        assert_eq!(loaded, job);
        assert_eq!(loaded_digest, digest);
        assert!(store.load_job("missing").expect("load").is_none());
    }

    #[test]
    fn reassembly_verifies_digest_size_and_order() {
        let root = temp_root("reassembly");
        let target = root.join("blobs").join("blob");
        let content = b"complete artifact bytes".to_vec();
        let digest = sha256_hex(&content);
        let mut re = Reassembly::create(target.clone(), "blob", &digest, content.len() as u64, 1)
            .expect("create");
        re.push(0, &content).expect("push");
        re.finish().expect("finish");
        assert_eq!(std::fs::read(&target).expect("read"), content);
        assert!(!target.with_extension("part").exists(), "temp must be gone");

        // Truncation fails closed.
        let target2 = root.join("blobs").join("trunc");
        let mut re = Reassembly::create(target2.clone(), "trunc", &digest, content.len() as u64, 1)
            .expect("create");
        re.push(0, &content[..10]).expect("push");
        assert!(re.finish().is_err(), "truncated transfer must fail");

        // Wrong digest fails closed.
        let target3 = root.join("blobs").join("wrong");
        let mut re = Reassembly::create(
            target3.clone(),
            "wrong",
            &sha256_hex(b"other"),
            content.len() as u64,
            1,
        )
        .expect("create");
        re.push(0, &content).expect("push");
        assert!(re.finish().is_err(), "digest mismatch must fail");
    }

    #[test]
    fn reassembly_rejects_out_of_order_chunks() {
        let root = temp_root("order2");
        let target = root.join("blob");
        let content = b"aabbcc".to_vec();
        let mut re = Reassembly::create(target.clone(), "blob", &sha256_hex(&content), 6, 2)
            .expect("create");
        let err = re
            .push(1, &content[3..])
            .expect_err("out of order must fail");
        assert!(err.contains("out of order"), "{err}");
        re.push(0, &content[..3]).expect("chunk 0");
        re.push(1, &content[3..]).expect("chunk 1");
        re.finish().expect("finish");
        assert_eq!(std::fs::read(&target).expect("read"), content);
    }

    #[test]
    fn chunking_covers_empty_files_and_exact_sizes() {
        assert_eq!(chunk_payloads(b"", 4), vec![String::new()]);
        let parts = chunk_payloads(b"abcdef", 2);
        assert_eq!(parts.len(), 3);
        let mut joined: Vec<u8> = vec![];
        for part in &parts {
            joined.extend_from_slice(&STANDARD_NO_PAD.decode(part).expect("decode"));
        }
        assert_eq!(joined, b"abcdef".to_vec());
        // base64 of empty is empty; decoding must accept it.
        assert!(STANDARD_NO_PAD.decode("").expect("empty decode").is_empty());
    }

    #[test]
    fn attempt_state_roundtrips_and_is_terminal_only_when_final() {
        let root = temp_root("state");
        let store = Store::open(&root);
        let state = AttemptState {
            attempt: "a1".into(),
            job_digest: "d".into(),
            worker: "frame".into(),
            kind: "ssh".into(),
            effect_key: "k".into(),
            phase: "running".into(),
            started: true,
            created_at: 1,
            updated_at: 2,
            last_beat: None,
            last_beat_seq: None,
            bundle_digest: None,
            verifier: None,
            verifier_digest: None,
            gpu_seconds_budget: 10,
            gpu_seconds_used: None,
            start_epoch: None,
            end_epoch: None,
            outcome: None,
            exit_code: None,
            error: None,
            cancel_requested: None,
            leases: vec![],
            artifacts: vec![],
            manifest_ref: None,
            reconciled: false,
        };
        store.save_attempt(&state).expect("save");
        let loaded = store.load_attempt("a1").expect("load").expect("present");
        assert_eq!(loaded, state);
        assert!(!loaded.is_terminal());
        let mut done = loaded.clone();
        done.phase = "terminal".into();
        done.outcome = Some("completed".into());
        assert!(done.is_terminal());
        store.save_attempt(&done).expect("save 2");
        assert!(store
            .load_attempt("a1")
            .expect("load 2")
            .expect("present")
            .is_terminal());
        assert!(store.load_attempt("nope").expect("load 3").is_none());
    }

    #[test]
    fn events_append_and_log_tails_stay_bounded() {
        let root = temp_root("events");
        let store = Store::open(&root);
        for index in 0..5 {
            store
                .event("a1", "test", json!({"index": index}))
                .expect("event");
        }
        let text = std::fs::read_to_string(store.events_path("a1")).expect("read events");
        assert_eq!(text.lines().count(), 5);
        assert!(text
            .lines()
            .all(|l| serde_json::from_str::<Value>(l).is_ok()));

        store
            .append_log_tail("a1", "line one\nline two\n", 1024)
            .expect("tail");
        store
            .append_log_tail("a1", "line three\n", 12)
            .expect("tail bounded");
        let tail = std::fs::read_to_string(store.log_tail_path("a1")).expect("read tail");
        assert!(tail.len() <= 12, "tail must stay under the cap: {tail:?}");
        assert!(tail.ends_with("line three\n"));
    }

    #[test]
    fn bundle_digest_is_order_independent_over_files() {
        let mut a = BTreeMap::new();
        a.insert(
            "raw".to_string(),
            ArtifactRef {
                name: "raw".into(),
                sha256: "b".repeat(64),
                bytes: 2,
            },
        );
        let mut b = BTreeMap::new();
        b.insert(
            "job.json".to_string(),
            ArtifactRef {
                name: "job.json".into(),
                sha256: "a".repeat(64),
                bytes: 1,
            },
        );
        b.insert("raw".to_string(), a["raw"].clone());
        // Same file set, inserted in different order: same digest.
        let mut c = BTreeMap::new();
        c.insert("raw".to_string(), a["raw"].clone());
        c.insert(
            "job.json".to_string(),
            ArtifactRef {
                name: "job.json".into(),
                sha256: "a".repeat(64),
                bytes: 1,
            },
        );
        assert_eq!(bundle_digest(&b), bundle_digest(&c));
        assert_ne!(bundle_digest(&a), bundle_digest(&b));
    }
}
