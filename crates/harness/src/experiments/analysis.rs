//! M7.5–7.7: the read-only evidence analysis behind the Loom panels.
//!
//! `view` answers one question: what does this committed attempt or attached
//! import actually prove? It accepts only the id of a committed native attempt
//! of the named card, or an import attached to that card, and it rechecks
//! card and project ownership itself — the caller has already authorized
//! membership and must drop the board write lock before calling: the import
//! path re-hashes the whole bundle through `evidence::replay`, which is heavy
//! filesystem work. Nothing is executed.
//!
//! Every figure is backed by validated bounded evidence. An import is rebuilt
//! from the sealed record: the file map digest pins every file and the replay
//! recomputes every verdict, so a view is only as true as the recomputation.
//! A native attempt is bound the same way from the other side: every artifact
//! blob is re-read under its recorded digest and the committed result must
//! agree with the immutable job record it was dispatched from.
//!
//! Sorted summary trials never imply pairing. Paired ratios and trial order
//! are reconstructed only from the real raw records, which carry the declared
//! order and both arms of every pair; where raw is absent they stay null.
//! Extended facts (device time, logits, throughput, telemetry, compiler, ISA,
//! resources) come only from an optional verified `loom-analysis.json`
//! payload, which is typed-validated and carries its own provenance: each
//! section says `measured` or `estimated`, and absent facts stay null.
use super::{field, DENIED};
use crate::controller::Controller;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

/// The rig's predeclared target shape; every other measured shape is a guard.
const TARGET_SHAPE: &str = "1x2304";

/// Samples per arm in one trial, and calibration records per session.
const SAMPLES: usize = 501;
const CALIBRATION_RECORDS: usize = 8;
/// Paired trials per shape in a full session.
const TRIALS_PER_SHAPE: usize = 8;
/// Upper bounds so a hostile payload cannot inflate a view without limit.
const MAX_TRIALS: usize = 256;
const MAX_TOKENS: usize = 65_536;
const MAX_TELEMETRY: usize = 65_536;

mod native;
#[cfg(test)]
mod tests;
mod types;

use self::native::{native_verifier, verify_job_binding};
use self::types::{
    calibration_value, import_blob, is_digest, load_import_blob, median_ns, pairing_of,
    parse_loom_analysis, parse_raw, provenance, sha256_hex, AnalysisDispatch, CalibrationRecord,
    CompilerEvidence, Pairing, RawEvidence,
};
/// The entry point. `conn` is read-only: the caller has authorized membership
/// and should have dropped the board write lock already, because the import
/// path replays the whole bundle from storage. Card and project ownership is
/// rechecked here; the id must name a committed native attempt of this card
/// or an import attached to it.
/// The SQL facts of one evidence id, gathered once and owned, so the board
/// mutex can be dropped before `render` does the heavy filesystem work.
pub(super) enum Source {
    /// An import attached to the card; its bundle is replayed from storage.
    Import {
        project: String,
        card: String,
        id: String,
    },
    /// A committed native attempt of the card, with its stored job and result.
    Attempt {
        project: String,
        card: String,
        id: String,
        job: Value,
        state: String,
        result: Value,
    },
}

/// The cheap, read-only half: ownership, attachment and the committed rows.
/// Nothing here touches the artifact store, so the caller may hold the board
/// mutex through it and must drop it before `render`.
pub(super) fn lookup(
    conn: &Connection,
    project: &str,
    card: &str,
    id: &str,
) -> Result<Source, String> {
    let request = json!({"id": id});
    let id = field(&request, "id")?.to_string();
    // This recheck also proves the card belongs to the project.
    let experiment = super::read(conn, project, card)?.ok_or("Missing hypothesis.")?;
    if id.starts_with("imp-") {
        if !experiment.imports.iter().any(|s| s == &id) {
            return Err(DENIED.into());
        }
        return Ok(Source::Import {
            project: project.to_string(),
            card: card.to_string(),
            id,
        });
    }
    let row: Option<(String, String, String)> = conn
        .query_row(
            "SELECT job,state,result FROM experiment_attempts
             WHERE id=?1 AND card=?2 AND result IS NOT NULL",
            params![id, card],
            |r| -> Result<_, rusqlite::Error> { Ok((r.get(0)?, r.get(1)?, r.get(2)?)) },
        )
        .optional()
        .map_err(|e| format!("attempt lookup: {e}"))?;
    let Some((job_raw, state, result_raw)) = row else {
        return Err("Attempt evidence not found.".into());
    };
    if !matches!(state.as_str(), "completed" | "cancelled") {
        return Err("Attempt evidence not found.".into());
    }
    let job: Value = serde_json::from_str(&job_raw).map_err(|_| "attempt job is corrupt")?;
    let result: Value =
        serde_json::from_str(&result_raw).map_err(|_| "attempt result is corrupt")?;
    // The committed evidence must name this card and project, and the result
    // must agree with the immutable job it was dispatched from.
    if result["card"].as_str() != Some(card) || result["project"].as_str() != Some(project) {
        return Err("Attempt evidence does not belong to this card.".into());
    }
    if result["attempt_id"].as_str() != Some(id.as_str())
        || result["job_id"].as_str() != Some(id.as_str())
    {
        return Err("Attempt result does not match its job record.".into());
    }
    if result["variant"].as_str().is_none() || result["variant"] != job["variant"] {
        return Err("Attempt result does not match its job record.".into());
    }
    if result["revision"].as_str().is_none() || result["revision"] != job["revision"] {
        return Err("Attempt result does not match its job record.".into());
    }
    if result["worker"].as_str().is_none() || result["worker"] != job["contract"]["worker"] {
        return Err("Attempt result does not match its job record.".into());
    }
    Ok(Source::Attempt {
        project: project.to_string(),
        card: card.to_string(),
        id,
        job,
        state,
        result,
    })
}

/// The heavy half: every artifact blob is re-read and re-verified under its
/// recorded digest, and the import path replays the whole bundle. No database
/// is touched, so this is safe to call after dropping the board mutex.
pub(super) fn render(c: &Controller, source: Source) -> Result<Value, String> {
    match source {
        Source::Import { project, card, id } => imported(c, &project, &card, &id),
        Source::Attempt {
            project,
            card,
            id,
            job,
            state,
            result,
        } => Ok(json!({
            "id": id,
            "card": card,
            "project": project,
            "replay_only": false,
            "runs": [native(c, &id, job, state, result)?],
        })),
    }
}

/// The full read path in one call. This is the pre-split surface: it exists
/// for the module's own tests and must not grow callers — the parent
/// integrates `lookup` and `render` directly so the board mutex is dropped
/// before the heavy filesystem work.
#[cfg(test)]
pub(super) fn view(
    c: &Controller,
    conn: &Connection,
    project: &str,
    card: &str,
    id: &str,
) -> Result<Value, String> {
    render(c, lookup(conn, project, card, id)?)
}

/// One attempt of an attached import, rebuilt from the verified replay.
fn imported(c: &Controller, project: &str, card: &str, id: &str) -> Result<Value, String> {
    let root = c.artifact_root();
    // The digest-bound recompute: every file is re-hashed and every verdict
    // is rebuilt before any figure below is read.
    let replayed = super::evidence::replay(&root, id)?;
    let record: Value = serde_json::from_slice(
        &fs::read(root.join("imports").join(format!("{id}.json")))
            .map_err(|_| format!("import {id}: record is missing"))?,
    )
    .map_err(|_| format!("import {id}: record is corrupt"))?;
    let files = record_files(&record)?;
    // The rig revision pin, when the bundle ships one.
    let pin = match files.get("rig/src/revision.txt") {
        Some(digest) => Some(load_import_blob(&root, "rig/src/revision.txt", digest)?),
        None => None,
    };
    let mut runs = Vec::new();
    for entry in replayed["attempts"]
        .as_array()
        .ok_or("replay has no attempts")?
    {
        let name = entry["name"].as_str().ok_or("attempt has no name")?;
        let attempt_files = files_with_prefix(&files, name)?;
        let mut artifacts = Vec::new();
        for (bare, digest) in &attempt_files {
            let bytes = fs::metadata(import_blob(&root, digest))
                .map_err(|_| format!("{name}/{bare}: blob is missing"))?
                .len();
            artifacts.push(json!({"name": bare, "sha256": digest, "bytes": bytes}));
        }
        match entry["status"].as_str().ok_or("attempt has no status")? {
            "replayed" => {
                let report = &entry["report"];
                runs.push(replayed_run(
                    &root,
                    name,
                    report,
                    entry["session_pass"].as_bool(),
                    &attempt_files,
                    &artifacts,
                )?);
            }
            "failed" => {
                let reason = entry["reason"]
                    .as_str()
                    .ok_or("failed attempt has no reason")?;
                runs.push(failed_run(
                    &root,
                    name,
                    reason,
                    &attempt_files,
                    &pin,
                    &artifacts,
                )?);
            }
            other => return Err(format!("attempt {name}: unknown status '{other}'")),
        }
    }
    Ok(json!({
        "id": id, "card": card, "project": project, "replay_only": true, "runs": runs,
    }))
}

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

fn files_with_prefix(
    files: &BTreeMap<String, String>,
    name: &str,
) -> Result<BTreeMap<String, String>, String> {
    let prefix = format!("{name}/");
    let mut out = BTreeMap::new();
    for (rel, digest) in files {
        if let Some(bare) = rel.strip_prefix(&prefix) {
            if bare.is_empty() || bare.contains('/') {
                return Err(format!("invalid attempt file {rel}"));
            }
            out.insert(bare.to_string(), digest.clone());
        }
    }
    if out.is_empty() {
        return Err(format!("attempt {name} has no files"));
    }
    Ok(out)
}

/// The rig revision or, without a pin, the first line of the source listing.
fn run_revision(
    root: &Path,
    attempt_files: &BTreeMap<String, String>,
    pin: &Option<Vec<u8>>,
) -> Result<Option<String>, String> {
    if let Some(bytes) = pin {
        return Ok(Some(String::from_utf8_lossy(bytes).trim().to_string()));
    }
    first_line(root, attempt_files)
}

/// The baseline the candidate was measured against: the pinned revision the
/// source listing was taken from.
fn run_baseline(
    root: &Path,
    attempt_files: &BTreeMap<String, String>,
) -> Result<Option<String>, String> {
    first_line(root, attempt_files)
}

fn first_line(
    root: &Path,
    attempt_files: &BTreeMap<String, String>,
) -> Result<Option<String>, String> {
    match attempt_files.get("source.txt") {
        Some(digest) => {
            let bytes = load_import_blob(root, "source.txt", digest)?;
            Ok(String::from_utf8_lossy(&bytes)
                .lines()
                .next()
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.trim().to_string()))
        }
        None => Ok(None),
    }
}

/// A replayed import attempt: every figure recomputed by the replay, pairing
/// reconstructed from real raw records only.
fn replayed_run(
    root: &Path,
    name: &str,
    report: &Value,
    session_pass: Option<bool>,
    attempt_files: &BTreeMap<String, String>,
    artifacts: &[Value],
) -> Result<Value, String> {
    let session_pass = session_pass.ok_or("replayed attempt has no session verdict")?;
    let revision = report["revision"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.to_string());
    let baseline = run_baseline(root, attempt_files)?;
    let worker = report["machine"]["host"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.to_string());
    let control = report["control"]
        .as_bool()
        .ok_or("replay has no control flag")?;
    let shapes = report["shapes"].as_object().ok_or("replay has no shapes")?;
    // Real raw records are the only honest source of pairing.
    let raw = match attempt_files.get("raw") {
        Some(digest) => {
            let bytes = load_import_blob(&root, "raw", digest)?;
            Some((parse_raw(&bytes)?, digest.clone()))
        }
        None => None,
    };
    let calibration = raw.as_ref().map(|(raw, _)| calibration_value(raw));
    let analysis = match attempt_files.get("loom-analysis.json") {
        Some(digest) => {
            let bytes = load_import_blob(root, "loom-analysis.json", digest)?;
            let known: Vec<String> = shapes.keys().cloned().collect();
            Some((parse_loom_analysis(&bytes, Some(&known))?, digest.clone()))
        }
        None => None,
    };
    let mut dispatches = Vec::new();
    for (shape, entry) in shapes {
        let host = host_from_summary(shape, entry)?;
        let pairing = match &raw {
            Some((raw, _)) => pairing_of(raw, shape)?,
            None => None,
        };
        // Every figure in this dispatch must name the file it came from.
        let mut evidence = Vec::new();
        if let Some((_, digest)) = &raw {
            let bytes = fs::metadata(import_blob(root, digest))
                .map_err(|_| "raw blob is missing")?
                .len();
            evidence.push(json!({"name": format!("{name}/raw"), "sha256": digest, "bytes": bytes}));
        }
        if let Some((_, digest)) = &analysis {
            if analysis_has_shape(&analysis, shape) {
                let bytes = fs::metadata(import_blob(root, digest))
                    .map_err(|_| "analysis blob is missing")?
                    .len();
                evidence
                    .push(json!({"name": "loom-analysis.json", "sha256": digest, "bytes": bytes}));
            }
        }
        let mut dispatch = dispatch_skeleton(
            &format!("{name}/{shape}"),
            None,
            shape,
            if shape == TARGET_SHAPE {
                "target"
            } else {
                "guard"
            },
            &evidence,
        );
        dispatch["host"] = host_with_pairing(host, pairing.as_ref());
        // The harness's own bitwise verdict comes from the real trial records;
        // the payload may only add a mismatch count, never replace the flag.
        let mismatches = analysis
            .as_ref()
            .and_then(|(map, _)| map.get(shape))
            .and_then(|entry| entry.correctness.as_ref())
            .and_then(|correctness| correctness.mismatches);
        dispatch["correctness"] = json!({
            "bitwise": pairing.as_ref().map(|p| p.exact),
            "mismatches": mismatches,
        });
        merge_analysis(&mut dispatch, analysis.as_ref().map(|(map, _)| map), shape);
        dispatches.push(dispatch);
    }
    let checks = import_checks(control, shapes, &raw);
    Ok(json!({
        "id": name,
        "variant": Value::Null,
        "revision": revision,
        "baseline": baseline,
        "worker": worker,
        "state": "replayed",
        "qualifying": session_pass,
        "checks": checks,
        "calibration": calibration,
        "artifacts": artifacts,
        "dispatches": dispatches,
        "reason": Value::Null,
    }))
}

fn analysis_has_shape(
    analysis: &Option<(BTreeMap<String, AnalysisDispatch>, String)>,
    shape: &str,
) -> bool {
    analysis
        .as_ref()
        .is_some_and(|(map, _)| map.contains_key(shape))
}

/// A failed import attempt: the failure is preserved with its recorded reason,
/// and only the check it names is marked failed. Everything else is not_run.
fn failed_run(
    root: &Path,
    name: &str,
    reason: &str,
    attempt_files: &BTreeMap<String, String>,
    pin: &Option<Vec<u8>>,
    artifacts: &[Value],
) -> Result<Value, String> {
    let mut checks = not_run_checks();
    if reason == "GPU contention" {
        checks["contention"] = json!("failed");
    } else if matches!(reason, "expired calibration" | "unstable clock") {
        checks["calibration"] = json!("failed");
    } else if reason == "wrong output or configuration" {
        checks["correctness"] = json!("failed");
    } else if reason.starts_with("unstable A/A") {
        checks["stability"] = json!("failed");
    }
    let revision = run_revision(root, attempt_files, pin)?;
    let baseline = run_baseline(root, attempt_files)?;
    let calibration = match attempt_files.get("raw") {
        Some(digest) => match parse_raw(&load_import_blob(root, "raw", digest)?) {
            Ok(raw) => calibration_value(&raw),
            Err(_) => Value::Null,
        },
        None => Value::Null,
    };
    Ok(json!({
        "id": name,
        "variant": Value::Null,
        "revision": revision,
        "baseline": baseline,
        "worker": Value::Null,
        "state": "failed",
        "qualifying": Value::Null,
        "checks": checks,
        "calibration": calibration,
        "artifacts": artifacts,
        "dispatches": [],
        "reason": reason,
    }))
}

// ----------------------------------------------------------- native attempt

/// The predeclared measured shapes of the fixed rmsnorm workload, in the
/// verifier's own order: the first is the target, the rest are guards.
const NATIVE_SHAPES: [&str; 4] = ["1x2304", "1x37", "2x2304", "3x2304"];

/// The verifier's stage checks, in the order verify.py declares them.
const STAGES: [&str; 6] = [
    "admission",
    "build",
    "quiet",
    "calibration",
    "exactness",
    "timing",
];

/// A committed native attempt of this card. `lookup` has already proved card
/// and project ownership and that the result matches its job record; here
/// every artifact blob is re-read under its recorded digest, and the
/// verifier's report is rebuilt from the real evidence it names.
fn native(
    c: &Controller,
    id: &str,
    job: Value,
    state: String,
    result: Value,
) -> Result<Value, String> {
    verify_job_binding(c, &job, &result)?;
    // Digest binding: every artifact is re-read under its recorded digest.
    let mut refs: BTreeMap<String, Value> = BTreeMap::new();
    let mut artifacts = Vec::new();
    let mut report = None;
    let mut companions: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut analysis_bytes = None;
    for entry in result["artifacts"]
        .as_array()
        .ok_or("result has no artifact list")?
    {
        let name = field(entry, "name")?.to_string();
        let digest = field(entry, "sha256")?;
        let bytes = entry["bytes"]
            .as_u64()
            .ok_or("artifact bytes is not a count")?;
        if !is_digest(digest) {
            return Err(format!(
                "artifact {name}: digest must be 64 lowercase hex characters"
            ));
        }
        let blob = fs::read(
            c.dir
                .join("experiments/fleet/attempts")
                .join(id)
                .join("blobs")
                .join(digest),
        )
        .map_err(|_| format!("artifact {name}: blob is missing"))?;
        if blob.len() as u64 != bytes || sha256_hex(&blob) != digest {
            return Err(format!("artifact {name}: failed its integrity check"));
        }
        match name.as_str() {
            "report.json" => {
                report = Some(
                    serde_json::from_slice::<Value>(&blob)
                        .map_err(|_| "report.json is not valid JSON".to_string())?,
                )
            }
            "samples.jsonl" | "comparisons.jsonl" | "calibration.jsonl" | "provenance.json"
            | "exactness.json" => {
                companions.insert(name.clone(), blob);
            }
            "loom-analysis.json" => analysis_bytes = Some(blob),
            _ => {}
        }
        let reference = json!({"name": name, "sha256": digest, "bytes": bytes});
        refs.insert(name, reference.clone());
        artifacts.push(reference);
    }
    // The verifier's own verdicts are evidence too, but only when the sealed
    // report carries them; a committed copy that disagrees fails closed.
    let verdict = |key: &str| -> Result<Option<bool>, String> {
        let from_report = report.as_ref().and_then(|r| r[key].as_bool());
        let from_result = result[key].as_bool();
        if let (Some(report_value), Some(result_value)) = (from_report, from_result) {
            if report_value != result_value {
                return Err(format!(
                    "committed result does not match its evidence ({key})"
                ));
            }
        }
        Ok(from_report.or(from_result))
    };
    let session_pass = verdict("session_pass")?;
    // The native verifier format: report.json in the verifier's own schema.
    // A run that failed before the timing stage carries no timings, but it
    // still carries its stage checks and companions.
    if let Some(report) = &report {
        if report["checks"].is_object() {
            return native_verifier(
                id,
                &job,
                &state,
                &result,
                report,
                session_pass,
                &companions,
                analysis_bytes,
                &refs,
                &artifacts,
            );
        }
    }
    // No timing evidence in this format: only the declared verdicts and any
    // typed analysis payload render.
    let mut checks = not_run_checks();
    if let Some(valid) = verdict("valid")? {
        checks["validity"] = json!(if valid { "passed" } else { "failed" });
    }
    let analysis = match &analysis_bytes {
        Some(bytes) => Some(parse_loom_analysis(bytes, None)?),
        None => None,
    };
    let workload = job["contract"]["workload"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.to_string());
    let mut correctness_seen = false;
    let mut correctness_ok = true;
    let mut dispatches = Vec::new();
    if let Some(map) = &analysis {
        for (shape, entry) in map {
            let mut evidence = Vec::new();
            if let Some(reference) = refs.get("loom-analysis.json") {
                evidence.push(reference.clone());
            }
            let mut dispatch = dispatch_skeleton(
                &format!("{id}/{shape}"),
                workload.as_deref(),
                shape,
                &entry.kind,
                &evidence,
            );
            if let Some(correctness) = &entry.correctness {
                // There is no harness record here: the payload is the only
                // source, and it must say `bitwise` outright.
                dispatch["correctness"] = json!({
                    "bitwise": correctness.bitwise,
                    "mismatches": correctness.mismatches,
                });
                correctness_seen = true;
                correctness_ok &= correctness.bitwise;
            }
            merge_analysis(&mut dispatch, Some(map), shape);
            dispatches.push(dispatch);
        }
    }
    if correctness_seen {
        checks["correctness"] = json!(if correctness_ok { "passed" } else { "failed" });
    }
    let baseline = job["contract"]["baseline"].as_str().map(|s| s.to_string());
    Ok(json!({
        "id": id,
        "variant": result["variant"].clone(),
        "revision": result["revision"].clone(),
        "baseline": baseline,
        "worker": result["worker"].clone(),
        "state": state,
        "qualifying": session_pass,
        "checks": checks,
        "calibration": Value::Null,
        "artifacts": artifacts,
        "dispatches": dispatches,
        "reason": result["error"].as_str().map(|s| s.to_string()),
    }))
}

// ------------------------------------------------------------ shared parts

fn not_run_checks() -> serde_json::Map<String, Value> {
    let mut checks = serde_json::Map::new();
    for name in [
        "validity",
        "correctness",
        "calibration",
        "contention",
        "stability",
        "separation",
        "threshold",
        "guards",
    ] {
        checks.insert(name.to_string(), json!("not_run"));
    }
    checks
}

fn dispatch_skeleton(
    id: &str,
    workload: Option<&str>,
    shape: &str,
    kind: &str,
    evidence: &[Value],
) -> Value {
    json!({
        "id": id,
        "workload": workload,
        "shape": shape,
        "kind": kind,
        "evidence": evidence,
        "host": Value::Null,
        "device": Value::Null,
        "correctness": Value::Null,
        "logits": Value::Null,
        "throughput": Value::Null,
        "telemetry": Value::Null,
        "compiler": Value::Null,
        "isa": Value::Null,
        "resources": Value::Null,
    })
}

/// One validated host summary of the rig's shape report. The report's own
/// summary is the source; sorted trials alone never imply pairing.
fn host_from_summary(shape: &str, entry: &Value) -> Result<Value, String> {
    let arm = |key: &str| -> Result<Value, String> {
        let summary = entry[key]
            .as_object()
            .ok_or_else(|| format!("shape {shape}: {key} summary is missing"))?;
        let median = summary["median"]
            .as_f64()
            .filter(|m| m.is_finite() && *m > 0.0)
            .ok_or_else(|| format!("shape {shape}: {key} median is invalid"))?;
        let range = summary["range"]
            .as_array()
            .filter(|r| r.len() == 2)
            .and_then(|r| Some([r[0].as_u64()?, r[1].as_u64()?]))
            .filter(|[low, high]| low <= high)
            .map(|[low, high]| json!([low, high]))
            .ok_or_else(|| format!("shape {shape}: {key} range is invalid"))?;
        let iqr = summary["iqr"]
            .as_u64()
            .ok_or_else(|| format!("shape {shape}: {key} iqr is invalid"))?;
        let trials = summary["trials"]
            .as_array()
            .filter(|t| t.len() == TRIALS_PER_SHAPE)
            .and_then(|t| t.iter().map(Value::as_u64).collect::<Option<Vec<u64>>>())
            .ok_or_else(|| format!("shape {shape}: {key} trials are invalid"))?;
        Ok(json!({"median_ns": median, "range_ns": range, "iqr_ns": iqr, "trials_ns": trials}))
    };
    let ratio = entry["ratio"]
        .as_f64()
        .filter(|r| r.is_finite() && *r > 0.0)
        .ok_or_else(|| format!("shape {shape}: ratio is invalid"))?;
    Ok(json!({
        "baseline": arm("baseline")?,
        "candidate": arm("candidate")?,
        "ratio": ratio,
        "order": Value::Null,
        "paired_ratios": Value::Null,
    }))
}

/// Add the reconstructed pairing, and only that. The sorted summary trials
/// lose the pairing, so when real records exist both `trials_ns` series are
/// REPLACED with the actual same-order raw medians: row i of each series and
/// `paired_ratios[i]` then describe one and the same pair. The UI labels the
/// unpaired summaries; the raw medians are the same figures the sealed
/// summary is computed from, in the order the rig recorded them.
fn host_with_pairing(mut host: Value, pairing: Option<&Pairing>) -> Value {
    if let (Some(pairing), Some(object)) = (pairing, host.as_object_mut()) {
        object.insert("order".into(), json!(pairing.order));
        object.insert("paired_ratios".into(), json!(pairing.paired_ratios));
        if let Some(baseline) = object.get_mut("baseline").and_then(Value::as_object_mut) {
            baseline.insert("trials_ns".into(), json!(pairing.baseline_medians));
        }
        if let Some(candidate) = object.get_mut("candidate").and_then(Value::as_object_mut) {
            candidate.insert("trials_ns".into(), json!(pairing.candidate_medians));
        }
    }
    host
}

/// Fill the optional extended sections of one dispatch from a verified
/// `loom-analysis.json`, when the payload carries this shape. Correctness is
/// not merged here: each path states its own source for that section.
fn merge_analysis(
    dispatch: &mut Value,
    analysis: Option<&BTreeMap<String, AnalysisDispatch>>,
    shape: &str,
) {
    let Some(map) = analysis else { return };
    let Some(entry) = map.get(shape) else { return };
    let object = dispatch.as_object_mut().expect("dispatch object");
    if let Some(device) = &entry.device {
        object.insert(
            "device".into(),
            json!({
                "source": provenance(&device.source).unwrap_or("measured"),
                "baseline_ns": device.baseline_ns,
                "candidate_ns": device.candidate_ns,
                "kernel": device.kernel,
                "critical_path": device.critical_path,
            }),
        );
    }
    if let Some(logits) = &entry.logits {
        object.insert(
            "logits".into(),
            json!({
                "tokens": logits.tokens.iter().map(|token| json!({
                    "step": token.step,
                    "token": token.token,
                    "baseline": token.baseline,
                    "candidate": token.candidate,
                    "baseline_rank": token.baseline_rank,
                    "candidate_rank": token.candidate_rank,
                })).collect::<Vec<_>>(),
                "first_divergence": logits.first_divergence.as_ref().map(|d| json!({
                    "step": d.step, "token": d.token,
                })),
            }),
        );
    }
    if let Some(throughput) = &entry.throughput {
        object.insert("throughput".into(), json!({
            "source": provenance(&throughput.source).unwrap_or("measured"),
            "prefill": {"baseline": throughput.prefill.baseline, "candidate": throughput.prefill.candidate},
            "decode": {"baseline": throughput.decode.baseline, "candidate": throughput.decode.candidate},
        }));
    }
    if let Some(telemetry) = &entry.telemetry {
        object.insert(
            "telemetry".into(),
            json!(telemetry
                .iter()
                .map(|sample| json!({
                    "time_ns": sample.time_ns,
                    "utilization_pct": sample.utilization_pct,
                    "clock_mhz": sample.clock_mhz,
                    "power_w": sample.power_w,
                    "temp_c": sample.temp_c,
                    "memory_bytes": sample.memory_bytes,
                    "bandwidth_gbs": sample.bandwidth_gbs,
                    "kind": provenance(&sample.kind).unwrap_or("measured"),
                }))
                .collect::<Vec<_>>()),
        );
    }
    let versioned = |evidence: &CompilerEvidence| {
        json!({
            "source": provenance(&evidence.source).unwrap_or("measured"),
            "baseline": evidence.baseline,
            "candidate": evidence.candidate,
        })
    };
    if let Some(compiler) = &entry.compiler {
        object.insert("compiler".into(), versioned(compiler));
    }
    if let Some(isa) = &entry.isa {
        object.insert(
            "isa".into(),
            json!({
                "source": provenance(&isa.source).unwrap_or("measured"),
                "baseline": isa.baseline,
                "candidate": isa.candidate,
            }),
        );
    }
    if let Some(resources) = &entry.resources {
        object.insert(
            "resources".into(),
            json!({
                "source": provenance(&resources.source).unwrap_or("measured"),
                "vgpr": resources.vgpr,
                "sgpr": resources.sgpr,
                "lds_bytes": resources.lds_bytes,
                "spills": resources.spills,
                "occupancy": resources.occupancy,
            }),
        );
    }
}

/// The gate checks of a replayed import, derived from the recomputed report
/// and the real paired records. A check that cannot be evidenced is not_run.
fn import_checks(
    control: bool,
    shapes: &serde_json::Map<String, Value>,
    raw: &Option<(RawEvidence, String)>,
) -> Value {
    let mut checks = not_run_checks();
    // The replay recomputed every verdict from verified bytes: that is what
    // validity, calibration and the contention check mean here.
    checks["validity"] = json!("passed");
    checks["calibration"] = json!("passed");
    checks["contention"] = json!("passed");
    let exact = match raw {
        Some((raw, _)) => raw.trials.iter().all(|t| t.exact),
        // A replayed attempt always carries its raw records; the replay
        // itself refuses any attempt that does not.
        None => true,
    };
    checks["correctness"] = json!(if exact { "passed" } else { "failed" });
    if control {
        // The rig sealed a control only when every identical pair agreed.
        checks["stability"] = json!("passed");
        return json!(checks);
    }
    if let (Some(target), Some(pairing)) = (
        shapes.get(TARGET_SHAPE),
        raw.as_ref()
            .and_then(|(raw, _)| pairing_of(raw, TARGET_SHAPE).ok())
            .flatten(),
    ) {
        // These are the report's own sealed summaries: `range` is the pair
        // of trial-medians endpoints the rig recorded.
        let separated = target["candidate"]["range"][1]
            .as_u64()
            .is_some_and(|high| {
                target["baseline"]["range"][0]
                    .as_u64()
                    .is_some_and(|low| high < low)
            });
        checks["separation"] = json!(if separated { "passed" } else { "failed" });
        let below = pairing.paired_ratios.iter().all(|ratio| *ratio < 0.97);
        let within = target["ratio"].as_f64().is_some_and(|ratio| ratio <= 0.97);
        checks["threshold"] = json!(if below && within && separated {
            "passed"
        } else {
            "failed"
        });
    }
    let mut guards_seen = false;
    let mut guards_ok = true;
    for (shape, entry) in shapes {
        if shape == TARGET_SHAPE {
            continue;
        }
        guards_seen = true;
        if !entry["ratio"].as_f64().is_some_and(|ratio| ratio <= 1.03) {
            guards_ok = false;
        }
    }
    if guards_seen {
        checks["guards"] = json!(if guards_ok { "passed" } else { "failed" });
    }
    json!(checks)
}
