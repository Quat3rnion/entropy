//! Gate 4.2: replay-only evidence from the standalone Tailor rig.
//!
//! The module imports a standalone proof bundle into a versioned, immutable,
//! content-addressed artifact store and recomputes every sealed report from
//! the stored bytes. Imported files are never executed. The measurement
//! validation is ported from the standalone rig (`tailor seal|replay`) so a
//! sealed manifest either recomputes byte for byte or the import fails closed.
//!
//! Storage contract under `root` (controller.dir/experiments/artifacts):
//! - `blobs/<2-hex>/<sha256-hex>` immutable content-addressed files.
//! - `imports/<id>.json` one record per import, `id = imp-<content digest>`.
//! - `quota` optional decimal byte cap; absent means unconfigured (no cap).
//!   On Linux the real filesystem capacity is always checked as well.

use crate::experiments::private;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

/// Storage format version written into every record.
const FORMAT: u64 = 1;

/// The measured shapes, in the predeclared order of the standalone rig.
const SHAPES: [&str; 4] = ["1x2304", "1x37", "2x2304", "3x2304"];

/// Lowercase hex of a SHA-256 digest. sha2 0.11 exposes no hex formatter, so
/// follow the registry_index.rs convention and encode byte by byte.
fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(64), |mut out, byte| {
            out.push_str(&format!("{byte:02x}"));
            out
        })
}

/// Recompute every attempt of an import from stored bytes.
pub fn replay(root: &Path, id: &str) -> Result<Value, String> {
    let record = load_record(root, id)?;
    let files = record_files(&record)?;
    // The id must stay recomputable from the file map: this catches edited,
    // added or removed file entries before any blob is read.
    let recomputed = format!("imp-{}", sha256_hex(&canonical_map(&files)?));
    if recomputed != id {
        return Err("record id does not match its file map".into());
    }
    // The recorded attempts must exactly equal the attempt set the file map
    // produces: no omission, no invention, no duplication.
    let expected: BTreeSet<String> = attempt_names(&files).into_iter().collect();
    let mut recorded: BTreeSet<String> = BTreeSet::new();
    for entry in record["attempts"]
        .as_array()
        .ok_or("record has no attempts list")?
    {
        let name = attempt_name(entry)?;
        if !recorded.insert(name.to_string()) {
            return Err(format!("record lists attempt {name} twice"));
        }
    }
    if recorded != expected {
        return Err("record attempts do not match the bundle file set".into());
    }
    // Real replay: re-hash every stored file and recompute every verdict.
    for (rel, hash) in &files {
        let bytes = load_blob(root, hash)?;
        if sha256_hex(&bytes) != *hash {
            return Err(format!("{rel}: stored content does not match its digest"));
        }
    }
    let revision = revision_pin(&files, root)?;
    let mut attempts = Vec::new();
    for entry in record["attempts"]
        .as_array()
        .ok_or("record has no attempts list")?
    {
        let name = attempt_name(entry)?;
        let status = entry["status"].as_str().ok_or("attempt has no status")?;
        let attempt = attempt_files(&files, root, name)?;
        match status {
            "sealed" | "unsealed" => {
                let report = report(&attempt, revision.as_deref())
                    .map_err(|e| format!("attempt {name}: {e}"))?;
                if status == "sealed" {
                    let manifest = attempt
                        .get("manifest.json")
                        .ok_or("sealed attempt lost its manifest")?;
                    if canonical(&report)? != *manifest {
                        return Err(format!(
                            "attempt {name}: replay does not match the sealed manifest"
                        ));
                    }
                }
                attempts.push(json!({
                    "name": name,
                    "status": "replayed",
                    "session_pass": report["session_pass"],
                    "report": report,
                }));
            }
            "failed" => {
                let reason = entry["reason"]
                    .as_str()
                    .ok_or("failed attempt has no reason")?;
                match report(&attempt, revision.as_deref()) {
                    Ok(_) => {
                        return Err(format!(
                            "attempt {name}: recorded failure no longer reproduces"
                        ))
                    }
                    Err(now) if now == reason => {
                        attempts.push(json!({"name": name, "status": "failed", "reason": now}));
                    }
                    Err(now) => {
                        return Err(format!(
                            "attempt {name}: failure changed from '{reason}' to '{now}'"
                        ))
                    }
                }
            }
            other => return Err(format!("attempt {name}: unknown status '{other}'")),
        }
    }
    Ok(json!({"id": id, "replay_only": true, "attempts": attempts}))
}

/// Mark an import archived. Archived imports stay replayable.
pub fn archive(root: &Path, id: &str) -> Result<(), String> {
    let mut record = load_record(root, id)?;
    if record["archived"] == json!(true) {
        return Ok(());
    }
    record["archived"] = json!(true);
    record["archived_at"] = json!(epoch_seconds());
    write_atomic(&record_path(root, id)?, &canonical_record(&record)?)
}

/// Fail when the write does not fit: stored usage plus `required` bytes over
/// the optional `quota` file, or — on Linux — over the real filesystem's free
/// capacity. An absent quota file means unconfigured storage, which never
/// blocks a run by itself.
pub fn available(root: &Path, required: u64) -> Result<(), String> {
    let quota = match fs::read_to_string(root.join("quota")) {
        Ok(text) => Some(
            text.trim()
                .parse::<u64>()
                .map_err(|_| "artifact quota is not a decimal byte count")?,
        ),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => return Err(format!("artifact quota: {err}")),
    };
    if let Some(quota) = quota {
        let usage = tree_size(root)?;
        if usage.saturating_add(required) > quota {
            return Err(format!(
                "artifact storage full: {usage} stored + {required} needed > {quota} byte quota"
            ));
        }
    }
    if let Some(free) = free_bytes(root)? {
        if free < required {
            return Err(format!(
                "filesystem full: {free} bytes free < {required} needed"
            ));
        }
    }
    Ok(())
}

/// Bytes the filesystem holding `path` can still allocate for this user.
/// Walks up to the deepest existing ancestor, because the store may not exist
/// yet. None only when no ancestor can be stat'ed.
#[cfg(target_os = "linux")]
fn free_bytes(path: &Path) -> Result<Option<u64>, String> {
    let mut current = path.to_path_buf();
    loop {
        let c_path = std::ffi::CString::new(current.as_os_str().as_encoded_bytes())
            .map_err(|_| format!("path with interior NUL: {}", current.display()))?;
        let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(c_path.as_ptr(), &mut stats) } == 0 {
            return Ok(Some(
                (stats.f_bavail as u64).saturating_mul(stats.f_frsize as u64),
            ));
        }
        if !current.pop() {
            return Ok(None);
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn free_bytes(_path: &Path) -> Result<Option<u64>, String> {
    Ok(None)
}

/// Import every verified bundle file as replay-only evidence. The bundle must
/// carry a SHA256SUMS manifest; every listed file is verified and stored by
/// content. Members must be real regular files with real ancestor directories
/// (no symlinks, no FIFOs). Attempts are the top-level bundle directories that
/// hold both `worker.log` and `raw`. A sealed attempt must recompute byte for
/// byte or the import fails closed. Failures are preserved, never dropped.
pub fn import(root: &Path, bundle: &Path) -> Result<Value, String> {
    let sums_path = bundle.join("SHA256SUMS");
    check_regular(&sums_path, "SHA256SUMS")?;
    let manifest = fs::read_to_string(&sums_path).map_err(|e| format!("SHA256SUMS: {e}"))?;
    let mut files: BTreeMap<String, String> = BTreeMap::new();
    for (number, line) in manifest.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let (hash, rel) = line.split_once("  ").ok_or_else(|| {
            format!(
                "SHA256SUMS line {}: expected '<sha256>  <path>'",
                number + 1
            )
        })?;
        if hash.len() != 64
            || !hash
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Err(format!("SHA256SUMS line {}: invalid digest", number + 1));
        }
        let rel = normalize_rel(rel)?;
        if files.contains_key(&rel) {
            return Err(format!("SHA256SUMS lists {rel} twice"));
        }
        files.insert(rel, hash.to_string());
    }
    if files.is_empty() {
        return Err("SHA256SUMS lists no files".into());
    }
    let mut blobs: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut checked: BTreeSet<PathBuf> = BTreeSet::new();
    for (rel, hash) in &files {
        // Structural check first: a symlink or FIFO must be rejected before
        // anything reads through it.
        check_member(bundle, rel, &mut checked)?;
        let bytes = fs::read(bundle.join(rel)).map_err(|e| format!("{rel}: {e}"))?;
        if sha256_hex(&bytes) != *hash {
            return Err(format!("{rel} does not match SHA256SUMS"));
        }
        blobs.insert(rel.clone(), bytes);
    }
    let id = format!("imp-{}", sha256_hex(&canonical_map(&files)?));
    let record_path = record_path(root, &id)?;
    if record_path.exists() {
        // Content-addressed idempotency: the same bundle was already imported.
        let stored = load_record(root, &id)?;
        if record_files(&stored)? != files {
            return Err("stored record does not match the bundle".into());
        }
        return Ok(stored);
    }
    let revision = revision_pin_from(&blobs);
    let mut attempts = Vec::new();
    for name in attempt_names(&blobs) {
        let attempt = attempt_files_from(&blobs, &name);
        match report(&attempt, revision.as_deref()) {
            Ok(recomputed) => {
                let sealed = attempt.get("manifest.json").is_some();
                if sealed {
                    if canonical(&recomputed)? != attempt["manifest.json"] {
                        return Err(format!(
                            "attempt {name}: recomputed report does not match the sealed manifest"
                        ));
                    }
                }
                let mut entry = json!({
                    "name": name,
                    "status": if sealed { "sealed" } else { "unsealed" },
                    "session_pass": recomputed["session_pass"],
                });
                if sealed {
                    entry["manifest_sha256"] = json!(files[&format!("{name}/manifest.json")]);
                }
                attempts.push(entry);
            }
            Err(reason) => {
                // A failure that never sealed is preserved as evidence. A
                // sealed attempt that no longer reproduces contradicts its
                // own manifest: fail the import closed instead.
                if attempt.contains_key("manifest.json") {
                    return Err(format!(
                        "attempt {name}: sealed manifest does not reproduce: {reason}"
                    ));
                }
                attempts.push(json!({"name": name, "status": "failed", "reason": reason}));
            }
        }
    }
    let mut costs: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    if let Some(bytes) = blobs.get("budget.jsonl") {
        let text = String::from_utf8(bytes.clone())
            .map_err(|_| "budget.jsonl is not UTF-8".to_string())?;
        for (number, line) in text.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let entry: Value = serde_json::from_str(line)
                .map_err(|e| format!("budget.jsonl line {}: {e}", number + 1))?;
            let run = entry["run"]
                .as_str()
                .ok_or_else(|| format!("budget.jsonl line {}: missing run", number + 1))?
                .to_string();
            costs.entry(run).or_default().push(entry);
        }
    }
    let record = json!({
        "format": FORMAT,
        "id": id,
        "imported_at": epoch_seconds(),
        "replay_only": true,
        "source_bundle": bundle.display().to_string(),
        "files": files,
        "attempts": attempts,
        "costs": costs,
        "archived": false,
    });
    let record_bytes = canonical_record(&record)?;
    // Capacity is checked before anything is written; identical content that
    // is already stored needs no space. The record counts too.
    let mut needed: u64 = record_bytes.len() as u64;
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut to_write: Vec<(String, Vec<u8>)> = Vec::new();
    for (rel, bytes) in &blobs {
        let hash = sha256_hex(bytes);
        debug_assert_eq!(&hash, &files[rel]);
        if seen.insert(hash.clone()) && !blob_path(root, &hash).exists() {
            needed = needed.saturating_add(bytes.len() as u64);
            to_write.push((hash, bytes.clone()));
        }
    }
    available(root, needed)?;
    for (hash, bytes) in &to_write {
        store_blob(root, hash, bytes)?;
    }
    write_atomic(&record_path, &record_bytes)?;
    Ok(record)
}

/// The record's verified file map.
fn record_files(record: &Value) -> Result<BTreeMap<String, String>, String> {
    let files = record["files"]
        .as_object()
        .ok_or("record has no file list")?;
    let mut out = BTreeMap::new();
    for (rel, hash) in files {
        out.insert(
            rel.clone(),
            hash.as_str()
                .ok_or("file digest is not a string")?
                .to_string(),
        );
    }
    Ok(out)
}

/// Attempt names: top-level bundle directories holding both worker.log and raw.
fn attempt_names<V>(files: &BTreeMap<String, V>) -> Vec<String> {
    let mut tops: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for rel in files.keys() {
        if let Some((dir, rest)) = rel.split_once('/') {
            if !rest.contains('/') {
                tops.entry(dir).or_default().push(rest);
            }
        }
    }
    let mut names: Vec<String> = tops
        .iter()
        .filter(|(_, list)| {
            list.iter().any(|f| *f == "worker.log") && list.iter().any(|f| *f == "raw")
        })
        .map(|(dir, _)| (*dir).to_string())
        .collect();
    names.sort();
    names
}

/// The files of one attempt, keyed by bare name, loaded from the store.
fn attempt_files(
    files: &BTreeMap<String, String>,
    root: &Path,
    name: &str,
) -> Result<BTreeMap<String, Vec<u8>>, String> {
    let prefix = format!("{name}/");
    let mut out = BTreeMap::new();
    for (rel, hash) in files {
        if let Some(rest) = rel.strip_prefix(&prefix) {
            if !rest.contains('/') {
                out.insert(rest.to_string(), load_blob(root, hash)?);
            }
        }
    }
    Ok(out)
}

/// The same, straight from verified bundle bytes during import.
fn attempt_files_from(blobs: &BTreeMap<String, Vec<u8>>, name: &str) -> BTreeMap<String, Vec<u8>> {
    let prefix = format!("{name}/");
    blobs
        .iter()
        .filter(|(rel, _)| rel.starts_with(&prefix) && !rel[prefix.len()..].contains('/'))
        .map(|(rel, bytes)| (rel[prefix.len()..].to_string(), bytes.clone()))
        .collect()
}

/// The pinned rig revision shipped with the bundle, when present.
fn revision_pin_from(blobs: &BTreeMap<String, Vec<u8>>) -> Option<String> {
    blobs
        .get("rig/src/revision.txt")
        .map(|bytes| String::from_utf8_lossy(bytes).trim().to_string())
}

fn revision_pin(files: &BTreeMap<String, String>, root: &Path) -> Result<Option<String>, String> {
    match files.get("rig/src/revision.txt") {
        Some(hash) => {
            let bytes = load_blob(root, hash)?;
            Ok(Some(String::from_utf8_lossy(&bytes).trim().to_string()))
        }
        None => Ok(None),
    }
}

fn attempt_name(entry: &Value) -> Result<&str, String> {
    let name = entry["name"].as_str().ok_or("attempt has no valid name")?;
    if name.is_empty() || name.contains('/') || name == "." || name == ".." {
        return Err("attempt has no valid name".into());
    }
    Ok(name)
}

/// Canonical bytes of a record for storage: compact and key-sorted.
fn canonical_record(record: &Value) -> Result<Vec<u8>, String> {
    serde_json::to_vec(record).map_err(|e| e.to_string())
}

/// The exact seal bytes of a recomputed report, matching `tailor seal`.
fn canonical(report: &Value) -> Result<Vec<u8>, String> {
    serde_json::to_string_pretty(report)
        .map_err(|e| e.to_string())
        .map(String::into_bytes)
}

fn canonical_map(map: &BTreeMap<String, String>) -> Result<Vec<u8>, String> {
    serde_json::to_vec(map).map_err(|e| e.to_string())
}

fn normalize_rel(rel: &str) -> Result<String, String> {
    let rel = rel.strip_prefix("./").unwrap_or(rel);
    if rel.is_empty()
        || rel.starts_with('/')
        || rel.contains('\\')
        || rel.contains('\0')
        || rel.split('/').any(|part| matches!(part, "" | "." | ".."))
    {
        return Err(format!("invalid bundle path '{rel}'"));
    }
    Ok(rel.to_string())
}

/// A bundle member must be a real regular file inside the bundle tree: no
/// symlinks among members or their ancestor directories (the bundle root
/// included), and no non-regular files. `checked` caches validated ancestor
/// directories across members.
fn check_member(bundle: &Path, rel: &str, checked: &mut BTreeSet<PathBuf>) -> Result<(), String> {
    fn directory(path: PathBuf, checked: &mut BTreeSet<PathBuf>) -> Result<(), String> {
        if checked.insert(path.clone()) {
            let meta =
                fs::symlink_metadata(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "{}: symlinked path is not accepted",
                    path.display()
                ));
            }
            if !meta.is_dir() {
                return Err(format!("{}: not a directory", path.display()));
            }
        }
        Ok(())
    }
    let mut current = bundle.to_path_buf();
    directory(current.clone(), checked)?;
    let parts: Vec<&str> = rel.split('/').collect();
    for (index, part) in parts.iter().enumerate() {
        current = current.join(part);
        if index + 1 == parts.len() {
            check_regular(&current, rel)?;
        } else {
            directory(current.clone(), checked)?;
        }
    }
    Ok(())
}

/// Reject symlinks and non-regular files (FIFOs, devices) before any read.
fn check_regular(path: &Path, what: &str) -> Result<(), String> {
    let meta = fs::symlink_metadata(path).map_err(|e| format!("{what}: {e}"))?;
    if meta.file_type().is_symlink() {
        return Err(format!("{what}: symlink members are not accepted"));
    }
    if !meta.is_file() {
        return Err(format!("{what}: not a regular file"));
    }
    Ok(())
}

fn blob_path(root: &Path, hash: &str) -> PathBuf {
    root.join("blobs")
        .join(hash.get(..2).unwrap_or("__"))
        .join(hash)
}

fn record_path(root: &Path, id: &str) -> Result<PathBuf, String> {
    if !id.starts_with("imp-")
        || id.len() != 68
        || !id[4..]
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err("not an import id".into());
    }
    Ok(root.join("imports").join(format!("{id}.json")))
}

fn load_record(root: &Path, id: &str) -> Result<Value, String> {
    let path = record_path(root, id)?;
    let text = fs::read_to_string(&path).map_err(|e| format!("import {id}: {e}"))?;
    let record: Value = serde_json::from_str(&text).map_err(|e| format!("import {id}: {e}"))?;
    if record["format"].as_u64() != Some(FORMAT) {
        return Err(format!("import {id}: unsupported record format"));
    }
    if record["id"].as_str() != Some(id) {
        return Err(format!("import {id}: record id mismatch"));
    }
    Ok(record)
}

fn load_blob(root: &Path, hash: &str) -> Result<Vec<u8>, String> {
    if hash.len() != 64
        || !hash
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err("not a content digest".into());
    }
    fs::read(blob_path(root, hash)).map_err(|e| format!("blob {hash}: {e}"))
}

static WRITE_SEQ: AtomicU64 = AtomicU64::new(0);

/// A unique temporary name in the target's directory. Fixed names collide
/// when two writers target the same destination at once: one rename consumes
/// the name and the other fails, or interleaved writes corrupt the file.
fn unique_tmp(path: &Path) -> PathBuf {
    let seq = WRITE_SEQ.fetch_add(1, Ordering::SeqCst);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    path.with_file_name(format!(".tmp-{}-{nanos}-{seq}", std::process::id()))
}

fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    private::create(path)?.write_all(bytes)
}

fn store_blob(root: &Path, hash: &str, bytes: &[u8]) -> Result<(), String> {
    let path = blob_path(root, hash);
    private::dir_all(path.parent().ok_or("blob path has no parent")?).map_err(io_error)?;
    let tmp = unique_tmp(&path);
    if let Err(err) = write_private(&tmp, bytes).and_then(|_| fs::rename(&tmp, &path)) {
        let _ = fs::remove_file(&tmp);
        return Err(io_error(err));
    }
    Ok(())
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        private::dir_all(parent).map_err(io_error)?;
    }
    let tmp = unique_tmp(path);
    if let Err(err) = write_private(&tmp, bytes).and_then(|_| fs::rename(&tmp, path)) {
        let _ = fs::remove_file(&tmp);
        return Err(io_error(err));
    }
    Ok(())
}

fn tree_size(root: &Path) -> Result<u64, String> {
    let mut total: u64 = 0;
    let mut stack = vec![PathBuf::from(root)];
    while let Some(dir) = stack.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(format!("artifact storage: {err}")),
        };
        for entry in entries {
            let entry = entry.map_err(io_error)?;
            let path = entry.path();
            let meta = entry.metadata().map_err(io_error)?;
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() {
                total = total.saturating_add(meta.len());
            }
        }
    }
    Ok(total)
}

fn epoch_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn io_error(err: std::io::Error) -> String {
    format!("artifact storage: {err}")
}

/// Ported validation and recompute of one attempt directory. Files are keyed
/// by bare name: source.txt, job, job.sha256, candidate.patch, worker.log,
/// raw and optionally manifest.json. `revision` is the rig revision pin from
/// the bundle; without a pin the source listing's first line stands in.
fn report(files: &BTreeMap<String, Vec<u8>>, revision: Option<&str>) -> Result<Value, String> {
    let mut hashes: BTreeMap<String, String> = BTreeMap::new();
    let mut load = |name: &str| -> Result<String, String> {
        let bytes = files.get(name).ok_or_else(|| format!("missing {name}"))?;
        let text = String::from_utf8(bytes.clone()).map_err(|_| format!("{name} is not UTF-8"))?;
        hashes.insert(name.to_string(), sha256_hex(bytes));
        Ok(text)
    };
    let source = load("source.txt")?;
    let revision = match revision {
        Some(pin) => pin,
        None => source.lines().next().ok_or("missing revision")?,
    };
    if source.lines().next() != Some(revision) {
        return Err("revision mismatch".into());
    }
    let job = load("job.sha256")?;
    let job_bytes = files.get("job").ok_or("missing job")?;
    if job.trim() != sha256_hex(job_bytes) {
        return Err("job digest mismatch".into());
    }
    let patch = load("candidate.patch")?;
    let control = patch.is_empty();
    let log = load("worker.log")?;
    if log.contains("CONTENTION") {
        return Err("GPU contention".into());
    }
    let timestamp = |prefix: &str| -> Result<u64, String> {
        let mut lines = log.lines().filter_map(|x| x.strip_prefix(prefix));
        let value: u64 = lines
            .next()
            .ok_or("missing lease timestamp")?
            .parse()
            .map_err(|_| "invalid lease timestamp")?;
        if lines.next().is_some() {
            return Err("duplicate lease timestamp".into());
        }
        Ok(value)
    };
    let (start, end) = (timestamp("START ")?, timestamp("END ")?);
    let (before, rest) = log
        .split_once(&format!("\nSTART {start}\n"))
        .ok_or("missing start")?;
    let (_, after) = rest
        .split_once(&format!("END {end}\nJOB-EXIT 0\n"))
        .ok_or("failed or incomplete job")?;
    if !before
        .lines()
        .any(|l| l.starts_with(&format!("DIAG digest verified {} for ", job.trim())))
        || !before.lines().any(|l| l == "CAP host=frame")
        || log.lines().any(|l| l.starts_with("ERROR "))
    {
        return Err("missing verified Frame job".into());
    }
    for resource in ["gpu", "build-quiet"] {
        let prefix = format!("LEASE {resource} ");
        let mut tickets = before.lines().filter_map(|l| l.strip_prefix(&prefix));
        let ticket = tickets.next().ok_or("missing lease")?;
        if ticket.is_empty()
            || tickets.next().is_some()
            || !after
                .lines()
                .any(|l| l == format!("LEASE-RELEASED {resource} {ticket}"))
        {
            return Err(format!("unmatched {resource} lease"));
        }
    }
    // Calibration is valid only within this lease, not for later measurements.
    if !(end >= start && end - start <= 120) {
        return Err("expired calibration".into());
    }
    let raw = load("raw")?;
    let mut lines = raw.lines();
    let header: Value = serde_json::from_str(lines.next().ok_or("missing machine profile")?)
        .map_err(|e| format!("machine profile: {e}"))?;
    let patch_hash = hashes
        .get("candidate.patch")
        .ok_or("missing candidate.patch")?;
    let source_hash = hashes.get("source.txt").ok_or("missing source.txt")?;
    if header["gpu"] != json!("gfx1151")
        || header["host"] != json!("frame")
        || header["clock"] != json!("tsc")
        || header["patch"] != json!(patch_hash)
        || header["source"] != json!(source_hash)
        || !header["boot"].as_str().is_some_and(|s| !s.is_empty())
    {
        return Err("unverified inputs".into());
    }
    for i in 0..8 {
        check_clock(lines.next().ok_or("missing calibration")?, i)?;
    }
    let mut groups: BTreeMap<String, Vec<(u64, u64)>> = BTreeMap::new();
    if lines.next_back() != Some("EXCLUSIVE") {
        return Err("missing contention check".into());
    }
    for line in lines {
        let mut t: Trial = serde_json::from_str(line).map_err(|e| format!("trial record: {e}"))?;
        if !t.exact || t.seed != 42 || !SHAPES.contains(&t.shape.as_str()) {
            return Err("wrong output or configuration".into());
        }
        let pairs = groups.entry(t.shape.clone()).or_default();
        if t.trial != pairs.len()
            || t.order
                != if t.trial.is_multiple_of(2) {
                    "AB"
                } else {
                    "BA"
                }
        {
            return Err("invalid trial order".into());
        }
        pairs.push((median(&mut t.a)?, median(&mut t.b)?));
    }
    let mut shapes: BTreeMap<&str, Value> = BTreeMap::new();
    let mut qualifies = !control;
    for shape in SHAPES {
        let pairs = groups.get(shape).ok_or("missing shape")?;
        if pairs.len() != 8 {
            return Err("missing shape".into());
        }
        let a = summary(pairs.iter().map(|p| p.0).collect());
        let b = summary(pairs.iter().map(|p| p.1).collect());
        let ratio = b["median"].as_f64().ok_or("invalid median")?
            / a["median"].as_f64().ok_or("invalid median")?;
        if control {
            if !pairs
                .iter()
                .all(|&(x, y)| u128::from(x.abs_diff(y)) * 100 <= u128::from(x) * 3)
            {
                return Err(format!("unstable A/A: {shape}"));
            }
        } else if shape == SHAPES[0] {
            qualifies &= pairs
                .iter()
                .all(|&(x, y)| u128::from(y) * 100 < u128::from(x) * 97)
                && b["range"][1].as_u64().ok_or("invalid range")?
                    < a["range"][0].as_u64().ok_or("invalid range")?
                && ratio <= 0.97;
        } else {
            qualifies &= ratio <= 1.03;
        }
        shapes.insert(
            shape,
            json!({"baseline": a, "candidate": b, "ratio": ratio}),
        );
    }
    // Keys are inserted alphabetically (see summary) so the seal bytes match
    // the standalone rig's sorted manifest under either serde_json feature set.
    Ok(
        json!({"control": control, "end": end, "job": job.trim(), "machine": header,
        "revision": revision, "samples": 501, "seed": 42, "session_pass": qualifies,
        "sha256": hashes, "shapes": shapes, "start": start, "unit": "ns",
        "version": 1, "warmup": 100}),
    )
}

fn median(v: &mut [u64]) -> Result<u64, String> {
    if v.len() != 501 || v.contains(&0) {
        return Err("invalid samples".into());
    }
    Ok(*v.select_nth_unstable(250).1)
}

fn check_clock(line: &str, index: usize) -> Result<(), String> {
    let (id, arrays) = line.split_once(' ').ok_or("clock record")?;
    if id != index.to_string() {
        return Err("clock record".into());
    }
    let mut stream = serde_json::Deserializer::from_str(arrays).into_iter::<Vec<u64>>();
    let mut next = || -> Result<u64, String> {
        let values = stream.next().ok_or("missing control")?;
        let mut values = values.map_err(|e| e.to_string())?;
        median(&mut values)
    };
    let (read, a, b) = (next()?, next()?, next()?);
    if stream.next().is_some() {
        return Err("clock record".into());
    }
    if !(u128::from(read) * 100 < u128::from(a)
        && u128::from(a.abs_diff(b)) * 100 <= u128::from(a) * 3)
    {
        return Err("unstable clock".into());
    }
    Ok(())
}

fn summary(mut times: Vec<u64>) -> Value {
    times.sort_unstable();
    // Keys are inserted in alphabetical order on purpose: the workspace builds
    // serde_json with preserve_order, so insertion order decides byte order.
    // Sorted insertion keeps the seal byte-identical under either configuration.
    json!({"iqr": times[5] - times[2],
        "median": (times[3] as f64 + times[4] as f64) / 2.,
        "range": [times[0], times[7]],
        "trials": times})
}

#[derive(Deserialize)]
struct Trial {
    shape: String,
    order: String,
    trial: usize,
    a: Vec<u64>,
    b: Vec<u64>,
    exact: bool,
    seed: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "evidence-{name}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    const REVISION: &str = "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef";

    fn samples(value: u64) -> Vec<u64> {
        vec![value; 501]
    }

    fn fixture_bundle(dir: &Path) -> PathBuf {
        fixture_bundle_in(dir, false)
    }

    /// Build a minimal standalone-style bundle. By default it holds one sealed
    /// passing attempt named "ok"; with `contention` it holds one attempt
    /// named "bad" that fails closed the way the rig's contention rejections
    /// did, with no manifest.
    fn fixture_bundle_in(dir: &Path, contention: bool) -> PathBuf {
        let name = if contention { "bad" } else { "ok" };
        let bundle = dir.join("bundle");
        fs::create_dir_all(bundle.join(name)).unwrap();
        fs::create_dir_all(bundle.join("rig/src")).unwrap();
        let job = b"fixture job".to_vec();
        let job_hash = sha256_hex(&job);
        let patch = "diff --git a/rms.loom b/rms.loom\n--- a/rms.loom\n+++ b/rms.loom\n@@ -1 +1 @@\n-a\n+b\n";
        let source = format!("{REVISION}\n M DESIGN.md\n");
        let log = if contention {
            format!(
                "tailor-transport: run f000000000000000 job=/arboretum/fixture/session digest={job_hash} timeout=120 target=quaternion@frame\ntailor-transport: worker connected for run f000000000000000\nDIAG digest verified {job_hash} for /arboretum/fixture/session/job\nCAP host=frame\nCAP kernel=7.3.4-arch1-2\nLEASE gpu gpu-fixture01\nLEASE build-quiet build-fixture1\nSTART 1797472000\nError: CONTENTION: KFD process 1234\nEND 1797472001\nJOB-EXIT 1\nLEASE-RELEASED build-quiet build-fixture1\nLEASE-RELEASED gpu gpu-fixture01\n"
            )
        } else {
            format!(
                "tailor-transport: run f000000000000000 job=/arboretum/fixture/session digest={job_hash} timeout=120 target=quaternion@frame\ntailor-transport: worker connected for run f000000000000000\nDIAG digest verified {job_hash} for /arboretum/fixture/session/job\nCAP host=frame\nCAP kernel=7.3.4-arch1-2\nLEASE gpu gpu-fixture01\nLEASE build-quiet build-fixture1\nSTART 1797472000\nEND 1797472010\nJOB-EXIT 0\nLEASE-RELEASED build-quiet build-fixture1\nLEASE-RELEASED gpu gpu-fixture01\n"
            )
        };
        let mut raw = format!(
            "{}\n",
            json!({
                "boot": "fixture-boot",
                "calibration": "c".repeat(64),
                "clock": "tsc",
                "driver": "FIXTUREDRIVER",
                "firmware": "fixture-fw",
                "gpu": "gfx1151",
                "gpu_id": "30758",
                "harness": "h".repeat(64),
                "host": "frame",
                "patch": sha256_hex(patch.as_bytes()),
                "runtime": "r".repeat(64),
                "source": sha256_hex(source.as_bytes()),
            })
        );
        for i in 0..8 {
            raw.push_str(&format!(
                "{i} {} {} {}\n",
                json!(samples(10)),
                json!(samples(5000)),
                json!(samples(5000))
            ));
        }
        for shape in SHAPES {
            for trial in 0..8usize {
                raw.push_str(&format!(
                    "{}\n",
                    json!({
                        "shape": shape,
                        "order": if trial.is_multiple_of(2) { "AB" } else { "BA" },
                        "trial": trial,
                        "a": samples(2000),
                        "b": samples(1800),
                        "exact": true,
                        "seed": 42,
                    })
                ));
            }
        }
        raw.push_str("EXCLUSIVE\n");
        let files = BTreeMap::from([
            ("candidate.patch".to_string(), patch.to_string()),
            ("job".to_string(), String::from_utf8(job.clone()).unwrap()),
            ("job.sha256".to_string(), format!("{job_hash}\n")),
            ("raw".to_string(), raw),
            ("source.txt".to_string(), source.clone()),
            ("worker.log".to_string(), log),
        ]);
        let bytes: BTreeMap<String, Vec<u8>> = files
            .iter()
            .map(|(name, text)| (name.clone(), text.clone().into_bytes()))
            .collect();
        let manifest = if contention {
            None
        } else {
            let report = report(&bytes, Some(REVISION)).expect("fixture seal");
            Some(serde_json::to_string_pretty(&report).expect("fixture seal"))
        };
        let mut listed = Vec::new();
        let mut write = |rel: &str, text: &str| {
            let path = bundle.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
            listed.push(rel.to_string());
        };
        write("rig/src/revision.txt", &format!("{REVISION}\n"));
        write("source.txt", &source);
        write(&format!("{name}/source.txt"), &source);
        write(&format!("{name}/job"), &String::from_utf8(job).unwrap());
        write(&format!("{name}/job.sha256"), &format!("{job_hash}\n"));
        write(&format!("{name}/candidate.patch"), patch);
        write(&format!("{name}/worker.log"), &files["worker.log"]);
        write(&format!("{name}/raw"), &files["raw"]);
        if let Some(manifest) = &manifest {
            write(&format!("{name}/manifest.json"), manifest);
        }
        listed.sort();
        let mut sums = String::new();
        for rel in &listed {
            let bytes = fs::read(bundle.join(rel)).unwrap();
            sums.push_str(&format!("{}  ./{rel}\n", sha256_hex(&bytes)));
        }
        fs::write(bundle.join("SHA256SUMS"), sums).unwrap();
        bundle
    }

    #[test]
    fn import_and_replay_a_sealed_passing_attempt() {
        let dir = temp("happy");
        let bundle = fixture_bundle(&dir);
        let root = dir.join("artifacts");
        let imported = import(&root, &bundle).expect("import must succeed");
        let id = imported["id"].as_str().expect("id must be a string");
        assert!(id.starts_with("imp-"), "id must be namespaced: {id}");
        let attempts = imported["attempts"].as_array().expect("attempts");
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0]["name"], "ok");
        assert_eq!(attempts[0]["status"], "sealed");
        assert_eq!(attempts[0]["session_pass"], true);
        let replayed = replay(&root, id).expect("replay must succeed");
        assert_eq!(replayed["replay_only"], true);
        let entry = &replayed["attempts"][0];
        assert_eq!(entry["status"], "replayed");
        let report = &entry["report"];
        // Decisions recomputed from fixture inputs, checked independently here.
        assert_eq!(report["session_pass"], true);
        assert_eq!(report["revision"], REVISION);
        assert_eq!(report["shapes"]["1x2304"]["ratio"], 0.9);
        assert_eq!(report["shapes"]["1x2304"]["baseline"]["median"], 2000.0);
        assert_eq!(report["shapes"]["1x2304"]["candidate"]["median"], 1800.0);
    }

    /// The shipped proof bundle, sealed by the original standalone rig. This
    /// is the fidelity check: sealed manifests must recompute byte for byte,
    /// failed attempts must keep their recorded verdict, and the recomputed
    /// confirm-02 medians must equal the numbers published in REPORT.md.
    #[test]
    #[ignore = "requires the extracted proof directory in ENTROPY_TAILOR_PROOF"]
    fn real_bundle_replays_byte_identical() {
        let path = std::env::var_os("ENTROPY_TAILOR_PROOF").expect("set ENTROPY_TAILOR_PROOF");
        let bundle = Path::new(&path);
        let dir = temp("real");
        let root = dir.join("artifacts");
        let imported = import(&root, bundle).expect("real bundle import");
        let id = imported["id"].as_str().expect("id");
        let attempts = imported["attempts"].as_array().expect("attempts");
        let names: Vec<&str> = attempts
            .iter()
            .map(|a| a["name"].as_str().expect("name"))
            .collect();
        assert_eq!(
            names,
            [
                "aa1",
                "aa2",
                "aa3",
                "confirm-02",
                "confirm-03",
                "refusal",
                "screen-01"
            ]
        );
        let verdict = |name: &str| {
            let entry = attempts
                .iter()
                .find(|a| a["name"] == name)
                .expect("attempt");
            (
                entry["status"].as_str().expect("status"),
                entry.get("session_pass").and_then(Value::as_bool),
            )
        };
        for name in ["aa1", "aa2", "refusal"] {
            assert_eq!(
                verdict(name),
                ("failed", None),
                "{name} must stay a failure"
            );
        }
        assert_eq!(verdict("aa3"), ("sealed", Some(false)));
        for name in ["confirm-02", "confirm-03", "screen-01"] {
            assert_eq!(
                verdict(name),
                ("sealed", Some(true)),
                "{name} must stay sealed"
            );
        }
        for name in ["screen-01", "confirm-02", "confirm-03"] {
            assert!(
                imported["costs"][name]
                    .as_array()
                    .map_or(false, |v| !v.is_empty()),
                "{name} costs must be preserved"
            );
        }
        let replayed = replay(&root, id).expect("real bundle replay");
        let entries = replayed["attempts"].as_array().expect("attempts");
        assert_eq!(entries.len(), 7);
        for entry in entries {
            match entry["status"].as_str().expect("status") {
                "replayed" => {
                    assert!(entry["report"]["shapes"]["1x2304"].is_object());
                }
                "failed" => {
                    assert!(entry["reason"].as_str().is_some_and(|r| !r.is_empty()));
                }
                other => panic!("unexpected status '{other}'"),
            }
        }
        // Ground truth published in the bundle's REPORT.md for confirm-02.
        let confirm = entries
            .iter()
            .find(|e| e["name"] == "confirm-02")
            .expect("confirm-02");
        let shape = &confirm["report"]["shapes"]["1x2304"];
        assert_eq!(shape["baseline"]["median"], 7759.5);
        assert_eq!(shape["candidate"]["median"], 5795.5);
        assert_eq!(shape["baseline"]["range"], json!([7735, 7775]));
        assert_eq!(shape["candidate"]["range"], json!([5780, 5801]));
    }

    #[test]
    fn a_contention_attempt_is_preserved_as_a_failure() {
        let dir = temp("contention");
        let bundle = fixture_bundle_in(&dir, true);
        let root = dir.join("artifacts");
        let imported = import(&root, &bundle).expect("import of a failing attempt");
        let attempts = imported["attempts"].as_array().expect("attempts");
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0]["name"], "bad");
        assert_eq!(attempts[0]["status"], "failed");
        assert_eq!(attempts[0]["reason"], "GPU contention");
        assert!(attempts[0].get("session_pass").is_none());
        // The failure is preserved, and replay reproduces the same verdict.
        let id = imported["id"].as_str().expect("id");
        let replayed = replay(&root, id).expect("replay of a failed attempt");
        let entry = &replayed["attempts"][0];
        assert_eq!(entry["status"], "failed");
        assert_eq!(entry["reason"], "GPU contention");
        assert!(entry.get("report").is_none());
    }

    #[test]
    fn replay_detects_corrupted_and_missing_storage() {
        let dir = temp("tamper");
        let bundle = fixture_bundle(&dir);
        let root = dir.join("artifacts");
        let imported = import(&root, &bundle).expect("import");
        let id = imported["id"].as_str().expect("id").to_string();
        let files = imported["files"].as_object().expect("files");
        let raw_rel = files.keys().find(|k| k.ends_with("/raw")).expect("raw");
        let hash = files[raw_rel].as_str().expect("digest");
        let blob = root.join("blobs").join(&hash[..2]).join(hash);
        assert!(blob.exists(), "content-addressed blob must exist");
        // Corrupt the stored bytes under the same content address.
        fs::write(&blob, b"corrupted").unwrap();
        let err = replay(&root, &id).expect_err("corruption must fail replay");
        assert!(err.contains("does not match its digest"), "{err}");
        // Remove the blob entirely.
        fs::remove_file(&blob).unwrap();
        let err = replay(&root, &id).expect_err("missing blob must fail replay");
        assert!(err.contains("blob"), "{err}");
    }

    #[test]
    fn replay_refuses_a_record_that_no_longer_matches() {
        let dir = temp("drift");
        let bundle = fixture_bundle_in(&dir, true);
        let root = dir.join("artifacts");
        let imported = import(&root, &bundle).expect("import");
        let id = imported["id"].as_str().expect("id");
        let record_path = root.join("imports").join(format!("{id}.json"));
        let mut record: Value =
            serde_json::from_str(&fs::read_to_string(&record_path).unwrap()).unwrap();
        record["attempts"][0]["reason"] = json!("some other failure");
        fs::write(&record_path, serde_json::to_vec(&record).unwrap()).unwrap();
        let err = replay(&root, id).expect_err("a rewritten verdict must fail replay");
        assert!(err.contains("failure changed"), "{err}");
    }

    #[test]
    fn archive_is_explicit_and_keeps_replay_working() {
        let dir = temp("archive");
        let bundle = fixture_bundle(&dir);
        let root = dir.join("artifacts");
        let imported = import(&root, &bundle).expect("import");
        let id = imported["id"].as_str().expect("id").to_string();
        assert_eq!(imported["archived"], false);
        assert!(replay(&root, &id).is_ok(), "replay works before archive");
        archive(&root, &id).unwrap();
        let record: Value = serde_json::from_str(
            &fs::read_to_string(root.join("imports").join(format!("{id}.json"))).unwrap(),
        )
        .unwrap();
        assert_eq!(record["archived"], true);
        assert!(record["archived_at"].as_u64().is_some());
        // Archived imports remain replayable.
        let replayed = replay(&root, &id).expect("archived replay");
        assert_eq!(replayed["attempts"][0]["status"], "replayed");
        // Archiving twice is fine; unknown ids fail everywhere.
        archive(&root, &id).unwrap();
        let missing = "imp-0000000000000000000000000000000000000000000000000000000000000000";
        assert!(archive(&root, missing).is_err());
        assert!(replay(&root, missing).is_err());
    }

    #[test]
    fn importing_the_same_bundle_twice_is_idempotent() {
        let dir = temp("idem");
        let bundle = fixture_bundle(&dir);
        let root = dir.join("artifacts");
        let first = import(&root, &bundle).expect("first import");
        let id = first["id"].as_str().expect("id").to_string();
        let usage = tree_size(&root).unwrap();
        let second = import(&root, &bundle).expect("second import");
        assert_eq!(second["id"], first["id"]);
        assert_eq!(tree_size(&root).unwrap(), usage, "no bytes written twice");
        // An archived import stays archived when re-imported.
        archive(&root, &id).unwrap();
        let third = import(&root, &bundle).expect("re-import after archive");
        assert_eq!(third["id"], id);
        assert_eq!(third["archived"], true);
    }

    fn dir_bytes(dir: &Path) -> u64 {
        let mut total = 0;
        let mut stack = vec![dir.to_path_buf()];
        while let Some(current) = stack.pop() {
            for entry in fs::read_dir(current).unwrap() {
                let entry = entry.unwrap();
                let meta = entry.metadata().unwrap();
                if meta.is_dir() {
                    stack.push(entry.path());
                } else {
                    total += meta.len();
                }
            }
        }
        total
    }

    #[test]
    fn quota_blocks_import_and_run_reservations() {
        let dir = temp("quota");
        let bundle = fixture_bundle(&dir);
        let root = dir.join("artifacts");
        // Unconfigured quota never blocks a run by itself, but the real
        // filesystem must still be able to hold the write.
        assert!(available(&root, 4096).is_ok());
        // A quota too small for the bundle blocks the import before any write.
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("quota"), "16\n").unwrap();
        let err = import(&root, &bundle).expect_err("quota must block the import");
        assert!(err.contains("full"), "{err}");
        assert!(!root.join("imports").exists(), "no record without storage");
        assert!(!root.join("blobs").exists(), "no blobs without storage");
        // With room for the whole bundle plus the record, import succeeds.
        let need = dir_bytes(&bundle) + 4096;
        fs::write(root.join("quota"), format!("{need}\n")).unwrap();
        let imported = import(&root, &bundle).expect("import within quota");
        assert!(imported["id"].as_str().is_some());
        // Boundary: usage exactly at the quota is not full; one byte over is.
        let bare = temp("quota-boundary");
        fs::create_dir_all(bare.join("blobs/aa")).unwrap();
        fs::write(bare.join("blobs/aa/x"), vec![0u8; 96]).unwrap();
        fs::write(bare.join("quota"), "100\n").unwrap();
        assert!(available(&bare, 0).is_ok(), "exactly full is allowed");
        let err = available(&bare, 1).expect_err("one byte over must block");
        assert!(err.contains("full"), "{err}");
    }

    #[test]
    fn a_sealed_attempt_that_cannot_reproduce_fails_the_import() {
        let dir = temp("sealed-drift");
        let bundle = fixture_bundle(&dir);
        // Corrupt raw but re-sign SHA256SUMS: the bundle stays self-consistent,
        // yet the sealed manifest no longer recomputes.
        let raw_path = bundle.join("ok/raw");
        let raw = fs::read_to_string(&raw_path).unwrap();
        fs::write(&raw_path, raw.replacen("EXCLUSIVE", "EXCLUSIVE!", 1)).unwrap();
        let sums = fs::read_to_string(bundle.join("SHA256SUMS"))
            .unwrap()
            .lines()
            .map(|line| {
                if line.ends_with("./ok/raw") {
                    format!("{}  ./ok/raw", sha256_hex(&fs::read(&raw_path).unwrap()))
                } else {
                    line.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(bundle.join("SHA256SUMS"), format!("{sums}\n")).unwrap();
        let root = dir.join("artifacts");
        let err = import(&root, &bundle).expect_err("corrupt sealed evidence must fail import");
        assert!(err.contains("does not reproduce"), "{err}");
        assert!(!root.join("imports").exists(), "nothing stored on failure");
    }

    #[test]
    fn import_rejects_bundles_that_do_not_verify() {
        let dir = temp("reject");
        // Missing SHA256SUMS.
        let empty = dir.join("empty");
        fs::create_dir_all(&empty).unwrap();
        assert!(import(&dir.join("r1"), &empty).is_err());
        // A listed file whose content no longer matches its digest.
        let bundle = fixture_bundle(&dir.join("b1"));
        fs::write(bundle.join("ok/raw"), b"tampered\n").unwrap();
        assert!(import(&dir.join("r2"), &bundle).is_err());
        // A malformed digest line.
        let bundle2 = fixture_bundle(&dir.join("b2"));
        let sums = fs::read_to_string(bundle2.join("SHA256SUMS")).unwrap();
        let first = sums.lines().next().unwrap().to_string();
        fs::write(
            bundle2.join("SHA256SUMS"),
            sums.replace(&first, "ZZ not a digest  ./ok/raw"),
        )
        .unwrap();
        assert!(import(&dir.join("r3"), &bundle2).is_err());
        // A traversal path.
        let bundle3 = fixture_bundle(&dir.join("b3"));
        let sums = fs::read_to_string(bundle3.join("SHA256SUMS")).unwrap();
        fs::write(
            bundle3.join("SHA256SUMS"),
            sums.replace("./ok/raw", "../escape"),
        )
        .unwrap();
        assert!(import(&dir.join("r4"), &bundle3).is_err());
    }

    #[test]
    fn replay_rejects_tampered_records() {
        let dir = temp("tamper-record");
        let bundle = fixture_bundle(&dir);
        let root = dir.join("artifacts");
        let imported = import(&root, &bundle).expect("import");
        let id = imported["id"].as_str().expect("id");
        let record_file = root.join("imports").join(format!("{id}.json"));
        let original = fs::read_to_string(&record_file).unwrap();
        let restore = || fs::write(&record_file, &original).unwrap();
        let mutate = |f: fn(&mut Value)| {
            let mut record: Value = serde_json::from_str(&original).unwrap();
            f(&mut record);
            fs::write(&record_file, serde_json::to_vec(&record).unwrap()).unwrap();
        };
        // An edited file map breaks the id recomputable from it.
        mutate(|record: &mut Value| record["files"]["ok/raw"] = json!("0".repeat(64)));
        let err = replay(&root, id).expect_err("an edited file map must be rejected");
        assert!(err.contains("does not match its file map"), "{err}");
        restore();
        // An omitted attempt must be rejected, not silently skipped.
        mutate(|record| record["attempts"] = json!([]));
        let err = replay(&root, id).expect_err("an omitted attempt must be rejected");
        assert!(err.contains("do not match the bundle file set"), "{err}");
        restore();
        // An attempt the file set cannot produce must be rejected.
        mutate(|record| {
            record["attempts"].as_array_mut().unwrap().push(json!({
                "name": "ghost", "status": "failed", "reason": "x"
            }))
        });
        let err = replay(&root, id).expect_err("an invented attempt must be rejected");
        assert!(err.contains("do not match the bundle file set"), "{err}");
        restore();
        // A duplicated attempt entry must be rejected too.
        mutate(|record| {
            let entry = record["attempts"][0].clone();
            record["attempts"].as_array_mut().unwrap().push(entry);
        });
        let err = replay(&root, id).expect_err("a duplicated attempt must be rejected");
        assert!(err.contains("twice"), "{err}");
        restore();
        // An intact record still replays after all of this.
        assert!(replay(&root, id).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn import_rejects_symlinked_members_and_ancestors() {
        // A symlinked member whose content still matches SHA256SUMS.
        let dir = temp("sym-member");
        let bundle = fixture_bundle(&dir);
        fs::rename(bundle.join("ok/raw"), dir.join("raw-outside")).unwrap();
        std::os::unix::fs::symlink(dir.join("raw-outside"), bundle.join("ok/raw")).unwrap();
        let err =
            import(&dir.join("artifacts"), &bundle).expect_err("symlinked member must be rejected");
        assert!(err.contains("symlink"), "{err}");
        // A symlinked ancestor directory of a member.
        let dir = temp("sym-ancestor");
        let bundle = fixture_bundle(&dir);
        fs::rename(bundle.join("ok"), dir.join("ok-real")).unwrap();
        std::os::unix::fs::symlink(dir.join("ok-real"), bundle.join("ok")).unwrap();
        let err = import(&dir.join("artifacts"), &bundle)
            .expect_err("symlinked ancestor must be rejected");
        assert!(err.contains("symlink"), "{err}");
        // A symlinked SHA256SUMS.
        let dir = temp("sym-sums");
        let bundle = fixture_bundle(&dir);
        fs::rename(bundle.join("SHA256SUMS"), dir.join("sums-real")).unwrap();
        std::os::unix::fs::symlink(dir.join("sums-real"), bundle.join("SHA256SUMS")).unwrap();
        let err = import(&dir.join("artifacts"), &bundle)
            .expect_err("symlinked SHA256SUMS must be rejected");
        assert!(err.contains("symlink"), "{err}");
        // A symlinked bundle root.
        let dir = temp("sym-root");
        let _bundle = fixture_bundle(&dir);
        std::os::unix::fs::symlink("bundle", dir.join("bundle-link")).unwrap();
        let err = import(&dir.join("artifacts"), &dir.join("bundle-link"))
            .expect_err("symlinked bundle root must be rejected");
        assert!(err.contains("symlink"), "{err}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn import_rejects_non_regular_members() {
        let dir = temp("fifo");
        let bundle = fixture_bundle(&dir);
        let fifo = bundle.join("ok/job.sha256");
        fs::remove_file(&fifo).unwrap();
        let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let err = import(&dir.join("artifacts"), &bundle)
            .expect_err("FIFO member must be rejected before any read");
        assert!(err.contains("regular"), "{err}");
    }

    #[test]
    fn concurrent_imports_of_one_bundle_never_collide() {
        let dir = temp("concurrent");
        let bundle = fixture_bundle(&dir);
        let root = dir.join("artifacts");
        let mut handles = Vec::new();
        for _ in 0..8 {
            let bundle = bundle.clone();
            let root = root.clone();
            handles.push(std::thread::spawn(move || import(&root, &bundle)));
        }
        let mut id = None;
        for handle in handles {
            let imported = handle
                .join()
                .expect("thread panicked")
                .expect("concurrent import");
            let thread_id = imported["id"].as_str().expect("id").to_string();
            match &id {
                Some(existing) => assert_eq!(existing, &thread_id),
                None => id = Some(thread_id),
            }
        }
        let id = id.expect("an id");
        assert!(
            replay(&root, &id).is_ok(),
            "the winning import must stay replayable"
        );
        // No fixed-name temporary file may survive a run.
        let mut leftover = Vec::new();
        let mut stack = vec![root.clone()];
        while let Some(current) = stack.pop() {
            if let Ok(entries) = fs::read_dir(&current) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        stack.push(path);
                    } else if path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.ends_with(".tmp"))
                    {
                        leftover.push(path);
                    }
                }
            }
        }
        assert!(
            leftover.is_empty(),
            "temporary files left behind: {leftover:?}"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn available_checks_real_filesystem_capacity() {
        // A missing root walks up to the deepest existing ancestor; the real
        // filesystem must still be able to hold the write.
        let missing = std::env::temp_dir().join("evidence-no-such-store-xyz/blobs");
        let err = available(&missing, u64::MAX / 2)
            .expect_err("a filesystem must not claim capacity it lacks");
        assert!(err.contains("filesystem"), "{err}");
        // An unrestricted quota does not override a full filesystem.
        let dir = temp("fs-quota");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("quota"), format!("{}\n", u64::MAX)).unwrap();
        let err =
            available(&dir, u64::MAX / 2).expect_err("quota must not override the filesystem");
        assert!(err.contains("filesystem"), "{err}");
        // A realistic request on a normal store still passes.
        assert!(available(&dir, 4096).is_ok());
    }
}
