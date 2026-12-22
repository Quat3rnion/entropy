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

/// Lowercase hex of a SHA-256 digest, byte by byte (the registry convention;
/// sha2 exposes no hex formatter).
fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(64), |mut out, byte| {
            out.push_str(&format!("{byte:02x}"));
            out
        })
}

fn is_digest(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// The content-addressed path of one stored import blob.
fn import_blob(root: &Path, digest: &str) -> PathBuf {
    root.join("blobs")
        .join(digest.get(..2).unwrap_or("__"))
        .join(digest)
}

/// Load one import blob and re-verify it under its recorded digest. The
/// record map was already verified by the replay that precedes every view;
/// this closes the window between that verification and this read.
fn load_import_blob(root: &Path, rel: &str, digest: &str) -> Result<Vec<u8>, String> {
    if !is_digest(digest) {
        return Err(format!("{rel}: not a content digest"));
    }
    let bytes =
        fs::read(import_blob(root, digest)).map_err(|_| format!("{rel}: blob is missing"))?;
    if sha256_hex(&bytes) != digest {
        return Err(format!("{rel}: stored content does not match its digest"));
    }
    Ok(bytes)
}

// ------------------------------------------------------------- raw evidence

/// One raw calibration record: the timing read cost and the two identical-work
/// controls, each reduced to its median nanoseconds.
#[derive(Debug)]
struct CalibrationRecord {
    read_ns: u64,
    control_a_ns: u64,
    control_b_ns: u64,
}

/// One raw paired trial record, exactly as the rig wrote it.
#[derive(Debug)]
struct RawTrial {
    shape: String,
    order: String,
    trial: usize,
    a: Vec<u64>,
    b: Vec<u64>,
    exact: bool,
}

/// The whole raw file of one attempt, structurally parsed and bounded. Gate
/// decisions belong to the replay; this parser only refuses records it cannot
/// read honestly, except the calibration gate, which it enforces so a native
/// `raw` artifact earns the same verdict an imported one does.
#[derive(Debug)]
struct RawEvidence {
    clock: Option<String>,
    calibration: Vec<CalibrationRecord>,
    trials: Vec<RawTrial>,
}

#[derive(Deserialize)]
struct Trial {
    shape: String,
    order: String,
    trial: usize,
    a: Vec<u64>,
    b: Vec<u64>,
    exact: bool,
}

fn median_ns(samples: &[u64]) -> Result<u64, String> {
    if samples.len() != SAMPLES {
        return Err(format!("expected {SAMPLES} samples, got {}", samples.len()));
    }
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    Ok(sorted[SAMPLES / 2])
}

/// Parse one raw file. The layout is the rig's: a machine profile header,
/// exactly eight calibration records, paired trial records, and a final
/// `EXCLUSIVE` line.
fn parse_raw(bytes: &[u8]) -> Result<RawEvidence, String> {
    let text = String::from_utf8(bytes.to_vec()).map_err(|_| "raw is not UTF-8".to_string())?;
    let mut lines = text.lines().filter(|l| !l.trim().is_empty());
    let header: Value = serde_json::from_str(lines.next().ok_or("missing machine profile")?)
        .map_err(|e| format!("machine profile: {e}"))?;
    let header_object = header
        .as_object()
        .ok_or("machine profile is not an object")?;
    let string_field = |key: &str| -> Option<String> {
        header_object
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.to_string())
    };
    let mut calibration = Vec::new();
    for index in 0..CALIBRATION_RECORDS {
        let line = lines.next().ok_or("missing calibration")?;
        let (id, rest) = line.split_once(' ').ok_or("calibration record")?;
        if id != index.to_string() {
            return Err("calibration record".into());
        }
        let mut stream = serde_json::Deserializer::from_str(rest).into_iter::<Vec<u64>>();
        let mut next = || -> Result<u64, String> {
            let values = stream.next().ok_or("missing control")?;
            let values = values.map_err(|e| e.to_string())?;
            median_ns(&values)
        };
        let (read, a, b) = (next()?, next()?, next()?);
        if stream.next().is_some() {
            return Err("calibration record".into());
        }
        // The rig's bounded calibration gate: the read cost must be negligible
        // against the controls, and the two controls must agree within 3%.
        if !(u128::from(read) * 100 < u128::from(a)
            && u128::from(a.abs_diff(b)) * 100 <= u128::from(a) * 3)
        {
            return Err("unstable calibration".into());
        }
        calibration.push(CalibrationRecord {
            read_ns: read,
            control_a_ns: a,
            control_b_ns: b,
        });
    }
    let mut trials: Vec<RawTrial> = Vec::new();
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    loop {
        let line = lines.next().ok_or("missing contention check")?;
        if line == "EXCLUSIVE" {
            if lines.next().is_some() {
                return Err("trailing record after EXCLUSIVE".into());
            }
            break;
        }
        if trials.len() >= MAX_TRIALS {
            return Err("too many trial records".into());
        }
        let record: Trial = serde_json::from_str(line).map_err(|e| format!("trial record: {e}"))?;
        if !matches!(record.order.as_str(), "AB" | "BA")
            || record.order
                != if record.trial.is_multiple_of(2) {
                    "AB"
                } else {
                    "BA"
                }
            || record.shape.is_empty()
            || record.shape.len() > 32
            || record.trial != *seen.get(&record.shape).unwrap_or(&0)
        {
            return Err("invalid trial record".into());
        }
        *seen.entry(record.shape.clone()).or_insert(0) += 1;
        if record.a.len() != SAMPLES || record.b.len() != SAMPLES {
            return Err("invalid samples".into());
        }
        trials.push(RawTrial {
            shape: record.shape,
            order: record.order,
            trial: record.trial,
            a: record.a,
            b: record.b,
            exact: record.exact,
        });
    }
    Ok(RawEvidence {
        clock: string_field("clock"),
        calibration,
        trials,
    })
}

/// The paired facts of one shape, reconstructed from real raw records only.
struct Pairing {
    order: Vec<String>,
    /// Per-trial medians of both arms, in the same real order as `order` and
    /// `paired_ratios`: row i of a series and `paired_ratios[i]` describe one
    /// pair. Sorted summaries never enter here.
    baseline_medians: Vec<u64>,
    candidate_medians: Vec<u64>,
    paired_ratios: Vec<f64>,
    exact: bool,
}

fn pairing_of(raw: &RawEvidence, shape: &str) -> Result<Option<Pairing>, String> {
    let mut trials: Vec<&RawTrial> = raw.trials.iter().filter(|t| t.shape == shape).collect();
    if trials.is_empty() {
        return Ok(None);
    }
    if trials.len() != TRIALS_PER_SHAPE {
        return Err(format!("shape {shape}: expected {TRIALS_PER_SHAPE} trials"));
    }
    trials.sort_by_key(|t| t.trial);
    let mut order = Vec::new();
    let mut baseline_medians = Vec::new();
    let mut candidate_medians = Vec::new();
    let mut paired_ratios = Vec::new();
    let mut exact = true;
    for (index, trial) in trials.iter().enumerate() {
        if trial.trial != index {
            return Err(format!("shape {shape}: trial order gap"));
        }
        let a = median_ns(&trial.a)?;
        let b = median_ns(&trial.b)?;
        if a == 0 {
            return Err(format!("shape {shape}: zero baseline median"));
        }
        order.push(trial.order.clone());
        baseline_medians.push(a);
        candidate_medians.push(b);
        paired_ratios.push(b as f64 / a as f64);
        exact &= trial.exact;
    }
    Ok(Some(Pairing {
        order,
        baseline_medians,
        candidate_medians,
        paired_ratios,
        exact,
    }))
}

fn calibration_value(raw: &RawEvidence) -> Value {
    json!({
        "clock": raw.clock,
        "records": raw.calibration.iter().map(|record| json!({
            "read_ns": record.read_ns,
            "control_a_ns": record.control_a_ns,
            "control_b_ns": record.control_b_ns,
        })).collect::<Vec<_>>(),
    })
}

// -------------------------------------------------------- loom-analysis v1

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LoomAnalysis {
    version: u32,
    dispatches: Vec<AnalysisDispatch>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AnalysisDispatch {
    shape: String,
    kind: String,
    #[serde(default)]
    device: Option<DeviceEvidence>,
    #[serde(default)]
    correctness: Option<AnalysisCorrectness>,
    #[serde(default)]
    logits: Option<LogitsEvidence>,
    #[serde(default)]
    throughput: Option<ThroughputEvidence>,
    #[serde(default)]
    telemetry: Option<Vec<TelemetrySample>>,
    #[serde(default)]
    compiler: Option<CompilerEvidence>,
    #[serde(default)]
    isa: Option<IsaEvidence>,
    #[serde(default)]
    resources: Option<ResourcesEvidence>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeviceEvidence {
    source: String,
    #[serde(default)]
    baseline_ns: Option<u64>,
    #[serde(default)]
    candidate_ns: Option<u64>,
    #[serde(default)]
    kernel: Option<String>,
    #[serde(default)]
    critical_path: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AnalysisCorrectness {
    bitwise: bool,
    #[serde(default)]
    mismatches: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LogitsEvidence {
    tokens: Vec<TokenLogits>,
    #[serde(default)]
    first_divergence: Option<Divergence>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TokenLogits {
    step: u64,
    token: u64,
    baseline: f64,
    candidate: f64,
    #[serde(default)]
    baseline_rank: Option<u64>,
    #[serde(default)]
    candidate_rank: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Divergence {
    step: u64,
    token: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ThroughputEvidence {
    source: String,
    prefill: Rate,
    decode: Rate,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rate {
    baseline: f64,
    candidate: f64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TelemetrySample {
    time_ns: u64,
    #[serde(default)]
    utilization_pct: Option<f64>,
    #[serde(default)]
    clock_mhz: Option<f64>,
    #[serde(default)]
    power_w: Option<f64>,
    #[serde(default)]
    temp_c: Option<f64>,
    #[serde(default)]
    memory_bytes: Option<u64>,
    #[serde(default)]
    bandwidth_gbs: Option<f64>,
    kind: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CompilerEvidence {
    source: String,
    #[serde(default)]
    baseline: Option<String>,
    #[serde(default)]
    candidate: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IsaEvidence {
    source: String,
    #[serde(default)]
    baseline: Option<String>,
    #[serde(default)]
    candidate: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResourcesEvidence {
    source: String,
    #[serde(default)]
    vgpr: Option<u64>,
    #[serde(default)]
    sgpr: Option<u64>,
    #[serde(default)]
    lds_bytes: Option<u64>,
    #[serde(default)]
    spills: Option<u64>,
    #[serde(default)]
    occupancy: Option<f64>,
}

fn provenance(source: &str) -> Result<&'static str, String> {
    match source {
        "measured" => Ok("measured"),
        "estimated" => Ok("estimated"),
        _ => Err(format!(
            "unknown evidence source '{source}'; expected measured or estimated"
        )),
    }
}

/// Validate one typed payload and return it keyed by shape. `known_shapes`,
/// when given, is the set of shapes the run actually measured: the payload
/// may extend those shapes, never invent new ones.
fn parse_loom_analysis(
    bytes: &[u8],
    known_shapes: Option<&[String]>,
) -> Result<BTreeMap<String, AnalysisDispatch>, String> {
    let analysis: LoomAnalysis =
        serde_json::from_slice(bytes).map_err(|e| format!("loom-analysis.json: {e}"))?;
    validate_analysis(analysis, known_shapes)
}

fn validate_analysis(
    analysis: LoomAnalysis,
    known_shapes: Option<&[String]>,
) -> Result<BTreeMap<String, AnalysisDispatch>, String> {
    if analysis.version != 1 {
        return Err(format!(
            "loom-analysis.json: unsupported version {}",
            analysis.version
        ));
    }
    if analysis.dispatches.is_empty() {
        return Err("loom-analysis.json: no dispatches".into());
    }
    let mut out = BTreeMap::new();
    for dispatch in analysis.dispatches {
        if !matches!(dispatch.kind.as_str(), "target" | "guard" | "profile") {
            return Err(format!(
                "loom-analysis.json: dispatch kind '{}' is not target, guard or profile",
                dispatch.kind
            ));
        }
        if dispatch.shape.is_empty() || dispatch.shape.len() > 32 {
            return Err("loom-analysis.json: invalid shape".into());
        }
        if dispatch.shape == TARGET_SHAPE && dispatch.kind == "guard"
            || dispatch.shape != TARGET_SHAPE && dispatch.kind == "target"
        {
            return Err("loom-analysis.json: kind does not match the shape role".into());
        }
        if let Some(shapes) = known_shapes {
            if !shapes.iter().any(|s| s == &dispatch.shape) {
                return Err(format!(
                    "loom-analysis.json: shape {} was not measured",
                    dispatch.shape
                ));
            }
        }
        if let Some(device) = &dispatch.device {
            provenance(&device.source)?;
        }
        if let Some(throughput) = &dispatch.throughput {
            provenance(&throughput.source)?;
        }
        if let Some(compiler) = &dispatch.compiler {
            provenance(&compiler.source)?;
        }
        if let Some(isa) = &dispatch.isa {
            provenance(&isa.source)?;
        }
        if let Some(resources) = &dispatch.resources {
            provenance(&resources.source)?;
        }
        if let Some(telemetry) = &dispatch.telemetry {
            if telemetry.is_empty() || telemetry.len() > MAX_TELEMETRY {
                return Err("loom-analysis.json: telemetry is empty or too large".into());
            }
            for sample in telemetry {
                provenance(&sample.kind)?;
            }
        }
        if let Some(logits) = &dispatch.logits {
            if logits.tokens.is_empty() || logits.tokens.len() > MAX_TOKENS {
                return Err("loom-analysis.json: logits are empty or too large".into());
            }
        }
        let shape = dispatch.shape.clone();
        if out.insert(shape.clone(), dispatch).is_some() {
            return Err(format!("loom-analysis.json: shape {shape} appears twice"));
        }
    }
    Ok(out)
}

// ------------------------------------------------------------- view output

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

// ------------------------------------------------- native verifier format

/// One native samples.jsonl timing record, exactly as the measurement child
/// writes it: the same paired-trial contract the standalone rig used.
#[derive(Deserialize)]
struct Sample {
    version: u32,
    shape: String,
    seed: u64,
    trial: usize,
    order: String,
    exact: bool,
    a: Vec<u64>,
    b: Vec<u64>,
}

/// Parse samples.jsonl into per-shape trial records in real order. Every
/// record must satisfy the verifier's own admission rules, or the run is not
/// evidence.
fn parse_samples(bytes: &[u8]) -> Result<BTreeMap<String, Vec<Sample>>, String> {
    let text =
        String::from_utf8(bytes.to_vec()).map_err(|_| "samples.jsonl is not UTF-8".to_string())?;
    let mut out: BTreeMap<String, Vec<Sample>> = BTreeMap::new();
    let mut count = 0;
    for (number, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        count += 1;
        if count > MAX_TRIALS {
            return Err("samples.jsonl is too large".into());
        }
        let record: Sample = serde_json::from_str(line)
            .map_err(|e| format!("samples.jsonl line {}: {e}", number + 1))?;
        if record.version != 1 {
            return Err(format!(
                "samples.jsonl line {}: unsupported version {}",
                record.version,
                number + 1
            ));
        }
        if record.seed != 42 {
            return Err(format!(
                "samples.jsonl line {}: unexpected seed",
                number + 1
            ));
        }
        if !record.exact {
            return Err(format!("samples.jsonl line {}: inexact trial", number + 1));
        }
        if record.shape.is_empty() || record.shape.len() > 32 {
            return Err("samples.jsonl: invalid shape".into());
        }
        if !matches!(record.order.as_str(), "AB" | "BA")
            || record.order
                != if record.trial.is_multiple_of(2) {
                    "AB"
                } else {
                    "BA"
                }
        {
            return Err(format!(
                "samples.jsonl line {}: invalid trial order",
                number + 1
            ));
        }
        if record.trial != out.get(&record.shape).map_or(0, Vec::len) {
            return Err(format!(
                "samples.jsonl line {}: trial order gap",
                number + 1
            ));
        }
        if record.a.len() != SAMPLES
            || record.b.len() != SAMPLES
            || record.a.iter().any(|t| *t == 0)
            || record.b.iter().any(|t| *t == 0)
        {
            return Err(format!(
                "samples.jsonl line {}: invalid samples",
                number + 1
            ));
        }
        out.entry(record.shape.clone()).or_default().push(record);
    }
    if out.is_empty() {
        return Err("samples.jsonl holds no trials".into());
    }
    Ok(out)
}

/// One native comparisons.jsonl record: a fixture comparison (shape plus
/// fixture index) or a mismatch found during a timed trial (shape plus trial
/// and arm). Both kinds carry the two output digests and the verdict.
#[derive(Deserialize)]
struct Comparison {
    version: u32,
    shape: String,
    #[serde(default)]
    fixture: Option<u64>,
    #[serde(default)]
    seed: Option<u64>,
    #[serde(default)]
    input_sha256: Option<String>,
    #[serde(default)]
    gamma_sha256: Option<String>,
    baseline_sha256: String,
    candidate_sha256: String,
    passed: bool,
    #[serde(default)]
    first_different_word: Option<u64>,
}

/// The bitwise evidence of one native run.
struct Bitwise {
    /// shape -> fixture verdicts, in recorded order
    fixtures: BTreeMap<String, Vec<bool>>,
}

fn parse_comparisons(bytes: &[u8]) -> Result<Bitwise, String> {
    let text = String::from_utf8(bytes.to_vec())
        .map_err(|_| "comparisons.jsonl is not UTF-8".to_string())?;
    let mut fixtures: BTreeMap<String, Vec<bool>> = BTreeMap::new();
    let mut count = 0;
    for (number, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        count += 1;
        if count > 64 {
            return Err("comparisons.jsonl is too large".into());
        }
        let record: Comparison = serde_json::from_str(line)
            .map_err(|e| format!("comparisons.jsonl line {}: {e}", number + 1))?;
        if record.version != 1 {
            return Err(format!(
                "comparisons.jsonl line {}: unsupported version",
                number + 1
            ));
        }
        if !is_digest(&record.baseline_sha256) || !is_digest(&record.candidate_sha256) {
            return Err(format!(
                "comparisons.jsonl line {}: invalid digest",
                number + 1
            ));
        }
        // measure.py records the first differing word of every failed
        // comparison; a failure without one is not honest evidence.
        if !record.passed && record.first_different_word.is_none() {
            return Err(format!(
                "comparisons.jsonl line {}: a failed comparison has no differing word",
                number + 1
            ));
        }
        if let Some(fixture) = record.fixture {
            if fixture > 1 || record.shape.is_empty() || record.shape.len() > 32 {
                return Err("comparisons.jsonl: invalid fixture record".into());
            }
            if record.seed != Some(42) {
                return Err(format!(
                    "comparisons.jsonl line {}: unexpected seed",
                    number + 1
                ));
            }
            for digest in [
                record.input_sha256.as_deref(),
                record.gamma_sha256.as_deref(),
            ] {
                if !digest.is_some_and(is_digest) {
                    return Err(format!(
                        "comparisons.jsonl line {}: invalid input digest",
                        number + 1
                    ));
                }
            }
            fixtures
                .entry(record.shape.clone())
                .or_default()
                .push(record.passed);
        }
    }
    Ok(Bitwise { fixtures })
}

/// One native calibration.jsonl record: the read cost and the two identical-
/// work controls as full sample arrays, exactly as results.py records them.
#[derive(Deserialize)]
struct NativeCalibration {
    version: u32,
    trial: usize,
    unit: String,
    read: Vec<u64>,
    a: Vec<u64>,
    b: Vec<u64>,
}

fn parse_native_calibration(bytes: &[u8]) -> Result<Vec<CalibrationRecord>, String> {
    let text = String::from_utf8(bytes.to_vec())
        .map_err(|_| "calibration.jsonl is not UTF-8".to_string())?;
    let mut out = Vec::new();
    for (number, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let record: NativeCalibration = serde_json::from_str(line)
            .map_err(|e| format!("calibration.jsonl line {}: {e}", number + 1))?;
        if record.version != 1 || record.unit != "ns" || record.trial != out.len() {
            return Err(format!(
                "calibration.jsonl line {}: invalid record",
                number + 1
            ));
        }
        for arm in [&record.read, &record.a, &record.b] {
            if arm.len() != SAMPLES || arm.iter().any(|t| *t == 0) {
                return Err(format!(
                    "calibration.jsonl line {}: invalid samples",
                    number + 1
                ));
            }
        }
        let (read, a, b) = (
            median_ns(&record.read)?,
            median_ns(&record.a)?,
            median_ns(&record.b)?,
        );
        // The rig's bounded stability gates.
        if !(u128::from(read) * 100 < u128::from(a)
            && u128::from(a.abs_diff(b)) * 100 <= u128::from(a) * 3)
        {
            return Err(format!(
                "calibration.jsonl line {}: unstable calibration",
                number + 1
            ));
        }
        out.push(CalibrationRecord {
            read_ns: read,
            control_a_ns: a,
            control_b_ns: b,
        });
    }
    if out.len() != CALIBRATION_RECORDS {
        return Err(format!(
            "calibration.jsonl: expected {CALIBRATION_RECORDS} records"
        ));
    }
    Ok(out)
}

/// The rig's summary of eight trial medians, exactly as results.py computes
/// it: the unsorted trial order plus the sorted range/median/iqr and the
/// twice-median integer sum the ratio gates use.
struct Summary {
    trial_medians: Vec<u64>,
    range: [u64; 2],
    median: f64,
    iqr: u64,
    middle: u128,
}

fn summarize(trial_medians: &[u64]) -> Result<Summary, String> {
    if trial_medians.len() != TRIALS_PER_SHAPE {
        return Err(format!("expected {TRIALS_PER_SHAPE} trial medians"));
    }
    let mut sorted = trial_medians.to_vec();
    sorted.sort_unstable();
    Ok(Summary {
        trial_medians: trial_medians.to_vec(),
        range: [sorted[0], sorted[TRIALS_PER_SHAPE - 1]],
        median: (sorted[3] as f64 + sorted[4] as f64) / 2.0,
        iqr: sorted[5] - sorted[2],
        middle: u128::from(sorted[3]) + u128::from(sorted[4]),
    })
}

/// Every figure of one shape, recomputed from the real paired samples.
struct Recompute {
    order: Vec<String>,
    baseline_medians: Vec<u64>,
    candidate_medians: Vec<u64>,
    paired_ratios: Vec<f64>,
    baseline_summary: Summary,
    candidate_summary: Summary,
    ratio: f64,
    /// The target gate pieces, recomputed with the verifier's own integer
    /// arithmetic: every pair strictly under 3%, median twice-sum within 3%,
    /// and separated trial ranges.
    pairs_below: bool,
    medians_within: bool,
    separated: bool,
    /// The guard gate: median twice-sum within 3%.
    guard_within: bool,
}

fn recompute_shape(trials: &[Sample]) -> Result<Recompute, String> {
    if trials.len() != TRIALS_PER_SHAPE {
        return Err(format!("expected {TRIALS_PER_SHAPE} paired trials"));
    }
    let mut order = Vec::new();
    let mut baseline_medians = Vec::new();
    let mut candidate_medians = Vec::new();
    for trial in trials {
        order.push(trial.order.clone());
        baseline_medians.push(median_ns(&trial.a)?);
        candidate_medians.push(median_ns(&trial.b)?);
    }
    let mut paired_ratios = Vec::new();
    let mut pairs_below = true;
    for (a, b) in baseline_medians.iter().zip(&candidate_medians) {
        if *a == 0 {
            return Err("zero baseline median".into());
        }
        // results.py compares paired medians as integers, including at 3%.
        pairs_below &= u128::from(*b) * 100 < u128::from(*a) * 97;
        paired_ratios.push(*b as f64 / *a as f64);
    }
    let baseline_summary = summarize(&baseline_medians)?;
    let candidate_summary = summarize(&candidate_medians)?;
    if baseline_summary.middle == 0 {
        return Err("zero baseline twice-median".into());
    }
    Ok(Recompute {
        order,
        baseline_medians,
        candidate_medians,
        paired_ratios,
        ratio: candidate_summary.middle as f64 / baseline_summary.middle as f64,
        pairs_below,
        medians_within: candidate_summary.middle * 100 <= baseline_summary.middle * 97,
        separated: candidate_summary.range[1] < baseline_summary.range[0],
        guard_within: candidate_summary.middle * 100 <= baseline_summary.middle * 103,
        baseline_summary,
        candidate_summary,
    })
}

/// Two finite figures a JSON round trip may shift by an ulp: the parser is
/// not always correctly rounded, so a genuine verifier figure can come back
/// one ulp off the correctly rounded recomputation. Display ratios are
/// compared within four ulps — still closed against any tampering that
/// matters, which is orders of magnitude larger.
fn within_few_ulps(reported: f64, recomputed: f64) -> bool {
    if !reported.is_finite() || !recomputed.is_finite() {
        return false;
    }
    // Map doubles onto one monotonic integer axis so the difference is the
    // true ulp distance, signs included.
    let order = |v: f64| {
        if v.is_sign_negative() {
            u64::MAX - v.to_bits()
        } else {
            v.to_bits()
        }
    };
    order(reported).abs_diff(order(recomputed)) <= 4
}

/// The report's figures for one shape must reproduce from the real samples
/// exactly; anything else is an invalidated measurement.
fn cross_check_entry(
    shape: &str,
    entry: &Value,
    re: &Recompute,
    control: bool,
) -> Result<(), String> {
    let fail = |what: &str| format!("report {shape}: {what} does not reproduce from samples.jsonl");
    for (arm, medians, summary) in [
        ("baseline", &re.baseline_medians, &re.baseline_summary),
        ("candidate", &re.candidate_medians, &re.candidate_summary),
    ] {
        let recorded = entry[arm]
            .as_object()
            .ok_or_else(|| fail("summary is missing"))?;
        let trials = recorded["trial_medians_ns"]
            .as_array()
            .ok_or_else(|| fail("trial medians are missing"))?;
        if trials.len() != medians.len() {
            return Err(fail("trial count"));
        }
        for (index, value) in trials.iter().enumerate() {
            if value.as_u64() != Some(medians[index]) {
                return Err(fail("a trial median"));
            }
        }
        let range = recorded["range_ns"]
            .as_array()
            .ok_or_else(|| fail("range is missing"))?;
        if range.len() != 2
            || range[0].as_u64() != Some(summary.range[0])
            || range[1].as_u64() != Some(summary.range[1])
        {
            return Err(fail("range"));
        }
        if !recorded["median_ns"]
            .as_f64()
            .is_some_and(|v| within_few_ulps(v, summary.median))
        {
            return Err(fail("median"));
        }
        if recorded["iqr_ns"].as_u64() != Some(summary.iqr) {
            return Err(fail("iqr"));
        }
    }
    if !entry["ratio"]
        .as_f64()
        .is_some_and(|v| within_few_ulps(v, re.ratio))
    {
        return Err(fail("ratio"));
    }
    let paired = entry["paired_ratios"]
        .as_array()
        .ok_or_else(|| fail("paired ratios are missing"))?;
    if paired.len() != re.paired_ratios.len() {
        return Err(fail("paired ratio count"));
    }
    for (index, value) in paired.iter().enumerate() {
        if !value
            .as_f64()
            .is_some_and(|v| within_few_ulps(v, re.paired_ratios[index]))
        {
            return Err(fail("a paired ratio"));
        }
    }
    if shape == TARGET_SHAPE {
        if entry["ranges_separated"].as_bool() != Some(re.separated) {
            return Err(fail("ranges_separated"));
        }
        let target_passed = re.pairs_below && re.medians_within && re.separated;
        if entry["passed"].as_bool() != Some(target_passed && !control) {
            return Err(fail("passed"));
        }
    }
    Ok(())
}

/// Rebuild one native run in the verifier's own format: every summary, ratio
/// and gate is recomputed from samples.jsonl and must reproduce the report
/// exactly; the bitwise verdict comes from comparisons.jsonl; the companion
/// files are bound by the report's own files_sha256 map.
#[allow(clippy::too_many_arguments)]
fn native_verifier(
    id: &str,
    job: &Value,
    state: &str,
    result: &Value,
    report: &Value,
    session_pass: Option<bool>,
    companions: &BTreeMap<String, Vec<u8>>,
    analysis_bytes: Option<Vec<u8>>,
    refs: &BTreeMap<String, Value>,
    artifacts: &[Value],
) -> Result<Value, String> {
    let valid = report["valid"]
        .as_bool()
        .ok_or("report has no valid verdict")?;
    let control_flag = report["control"].as_bool();
    let session_pass = session_pass.ok_or("report has no session verdict")?;
    // The stage checks the verifier declares, all six of them.
    let declared = report["checks"].as_object().ok_or("report has no checks")?;
    let mut stages = serde_json::Map::new();
    for name in STAGES {
        let value = declared
            .get(name)
            .and_then(Value::as_str)
            .ok_or(format!("checks.{name} is missing"))?;
        if !matches!(
            value,
            "passed" | "failed" | "not_run" | "running" | "incomplete"
        ) {
            return Err(format!("checks.{name} is not a known state"));
        }
        stages.insert(name.to_string(), json!(value));
    }
    // The report's file map binds every companion artifact.
    let files = report["files_sha256"]
        .as_object()
        .ok_or("report has no files_sha256")?;
    let mut digests: BTreeMap<String, String> = BTreeMap::new();
    for (name, digest) in files {
        let digest = digest
            .as_str()
            .ok_or("files_sha256 entry is not a string")?;
        if !is_digest(digest) {
            return Err(format!(
                "files_sha256 {name}: digest must be 64 lowercase hex characters"
            ));
        }
        let reference = refs.get(name).ok_or(format!(
            "the report lists companion {name}, but it was not transferred"
        ))?;
        if reference["sha256"].as_str() != Some(digest) {
            return Err(format!(
                "the report and the artifact list disagree about {name}"
            ));
        }
        digests.insert(name.clone(), digest.to_string());
    }
    for required in ["provenance.json", "exactness.json"] {
        if !digests.contains_key(required) {
            return Err(format!(
                "native evidence is incomplete: {required} is missing"
            ));
        }
    }
    let companion = |name: &str| -> Result<Vec<u8>, String> {
        if !digests.contains_key(name) {
            return Err(format!("the report does not list {name}"));
        }
        companions
            .get(name)
            .cloned()
            .ok_or(format!("companion {name} is missing"))
    };
    // Provenance: the worker's own record of the job it ran and of the
    // calibration window, bound here to the dispatched job digest.
    let provenance: Value = serde_json::from_slice(&companion("provenance.json")?)
        .map_err(|_| "provenance.json is not valid JSON".to_string())?;
    let job_sha256 = field(&provenance, "job_sha256")?;
    if job_sha256 != result["job_digest"].as_str().unwrap_or_default() {
        return Err("provenance does not match the dispatched job".into());
    }
    let age = provenance["calibration_age_ns"]
        .as_u64()
        .ok_or("provenance has no calibration age")?;
    if age > 120_000_000_000 {
        return Err("expired calibration".into());
    }
    // Exactness: the record's state must match the report's stage verdict.
    let exactness: Value = serde_json::from_slice(&companion("exactness.json")?)
        .map_err(|_| "exactness.json is not valid JSON".to_string())?;
    if exactness["state"].as_str() != stages["exactness"].as_str() {
        return Err("exactness state contradicts the report".into());
    }
    // Timing: a run that failed before the timing stage carries none. When
    // timings exist, every figure must reproduce from the real paired
    // samples, or the measurement is invalidated.
    let timing = match report["timings"].as_object() {
        Some(timings) => {
            let control = control_flag.ok_or("report has timings but no control flag")?;
            let samples = parse_samples(&companion("samples.jsonl")?)?;
            let mut shape_keys: Vec<&str> = samples.keys().map(String::as_str).collect();
            shape_keys.sort_unstable();
            if shape_keys != NATIVE_SHAPES {
                return Err("samples.jsonl does not cover the predeclared shapes".into());
            }
            let mut recomputes: BTreeMap<&str, Recompute> = BTreeMap::new();
            for shape in NATIVE_SHAPES {
                recomputes.insert(shape, recompute_shape(&samples[shape])?);
            }
            let mut timing_keys: Vec<&str> = timings.keys().map(String::as_str).collect();
            timing_keys.sort_unstable();
            if timing_keys != NATIVE_SHAPES {
                return Err("report timings do not cover the predeclared shapes".into());
            }
            for shape in NATIVE_SHAPES {
                let entry = timings
                    .get(shape)
                    .ok_or(format!("report timings lack {shape}"))?;
                cross_check_entry(shape, entry, &recomputes[shape], control)?;
            }
            // Guards: the same recomputation, verdict included.
            let guards = report["guards"].as_object().ok_or("report has no guards")?;
            let mut guard_keys: Vec<&str> = guards.keys().map(String::as_str).collect();
            guard_keys.sort_unstable();
            let guard_shapes: Vec<&str> = NATIVE_SHAPES
                .iter()
                .copied()
                .filter(|s| *s != TARGET_SHAPE)
                .collect();
            if guard_keys != guard_shapes {
                return Err("report guards do not cover the predeclared guard shapes".into());
            }
            for shape in &guard_shapes {
                let entry = guards
                    .get(*shape)
                    .and_then(Value::as_object)
                    .ok_or("guard entry is not an object")?;
                if !entry["ratio"]
                    .as_f64()
                    .is_some_and(|v| within_few_ulps(v, recomputes[shape].ratio))
                {
                    return Err(format!(
                        "report {shape}: guard ratio does not reproduce from samples.jsonl"
                    ));
                }
                if entry["passed"].as_bool() != Some(recomputes[shape].guard_within) {
                    return Err(format!(
                        "report {shape}: guard verdict does not reproduce from samples.jsonl"
                    ));
                }
            }
            // The session verdict must also reproduce, never merely be repeated.
            let mut expected_session = !control;
            if expected_session {
                let target = &recomputes[TARGET_SHAPE];
                expected_session &= target.pairs_below && target.medians_within && target.separated;
                for shape in &guard_shapes {
                    expected_session &= recomputes[shape].guard_within;
                }
            }
            if expected_session != session_pass {
                return Err("report session verdict does not reproduce from samples.jsonl".into());
            }
            Some(recomputes)
        }
        None => None,
    };
    // Bitwise: the independent fixture comparisons, when the run recorded
    // any. They are bound by the report's file map like every companion.
    let bitwise = if digests.contains_key("comparisons.jsonl") {
        Some(parse_comparisons(&companion("comparisons.jsonl")?)?)
    } else {
        None
    };
    let exactness_state = stages["exactness"].as_str().unwrap_or("not_run");
    if exactness_state == "passed" {
        let bitwise = bitwise
            .as_ref()
            .ok_or("incomplete independent bitwise comparisons")?;
        if bitwise.fixtures.len() != NATIVE_SHAPES.len()
            || NATIVE_SHAPES
                .iter()
                .any(|shape| bitwise.fixtures.get(*shape).map_or(true, |v| v.len() != 2))
        {
            return Err("incomplete independent bitwise comparisons".into());
        }
        for verdicts in bitwise.fixtures.values() {
            if verdicts.iter().any(|passed| !passed) {
                return Err("a bitwise comparison did not pass".into());
            }
        }
    }
    // Calibration: the recorded controls, re-verified against the rig's gates.
    let calibration = match stages["calibration"].as_str() {
        Some("passed") => Some(parse_native_calibration(&companion("calibration.jsonl")?)?),
        _ => match companions.get("calibration.jsonl") {
            Some(bytes) => Some(parse_native_calibration(bytes)?),
            None => None,
        },
    };
    let calibration_output = calibration.as_ref().map(|records| {
        json!({"clock": Value::Null, "records": records.iter().map(|record| json!({
            "read_ns": record.read_ns,
            "control_a_ns": record.control_a_ns,
            "control_b_ns": record.control_b_ns,
        })).collect::<Vec<_>>()})
    });
    // Checks: the verifier's own stages where they map, and the recomputed
    // gates everywhere else. A missing check stays not_run.
    let mut checks = not_run_checks();
    checks["validity"] = json!(if valid { "passed" } else { "failed" });
    match stages["quiet"].as_str() {
        Some("passed") => checks["contention"] = json!("passed"),
        Some("failed") => checks["contention"] = json!("failed"),
        _ => {}
    }
    match exactness_state {
        "passed" => checks["correctness"] = json!("passed"),
        "failed" => checks["correctness"] = json!("failed"),
        _ => {}
    }
    match stages["calibration"].as_str() {
        Some("passed") if calibration.is_some() => checks["calibration"] = json!("passed"),
        Some("failed") => checks["calibration"] = json!("failed"),
        _ => {}
    }
    if let Some(recomputes) = &timing {
        let control = control_flag.unwrap_or(false);
        if control {
            // An A/A control is stable only when every pair agrees within
            // 3%, recomputed here from the real samples.
            let mut stable = true;
            for shape in NATIVE_SHAPES {
                for (a, b) in recomputes[shape]
                    .baseline_medians
                    .iter()
                    .zip(&recomputes[shape].candidate_medians)
                {
                    if u128::from(a.abs_diff(*b)) * 100 > u128::from(*a) * 3 {
                        stable = false;
                    }
                }
            }
            checks["stability"] = json!(if stable { "passed" } else { "failed" });
        } else {
            let target = &recomputes[TARGET_SHAPE];
            checks["separation"] = json!(if target.separated { "passed" } else { "failed" });
            checks["threshold"] = json!(if target.pairs_below
                && target.medians_within
                && target.separated
            {
                "passed"
            } else {
                "failed"
            });
            let guard_shapes: Vec<&str> = NATIVE_SHAPES
                .iter()
                .copied()
                .filter(|s| *s != TARGET_SHAPE)
                .collect();
            let mut guards_ok = true;
            for shape in &guard_shapes {
                guards_ok &= recomputes[shape].guard_within;
            }
            checks["guards"] = json!(if guards_ok { "passed" } else { "failed" });
        }
    }
    // Dispatches: host figures from the recomputed real pairs, in real
    // order, so row i of both series and paired_ratios[i] are one pair.
    let mut dispatches = Vec::new();
    if let Some(recomputes) = &timing {
        let shapes: Vec<String> = NATIVE_SHAPES.iter().map(|s| s.to_string()).collect();
        let analysis = match &analysis_bytes {
            Some(bytes) => Some(parse_loom_analysis(bytes, Some(&shapes))?),
            None => None,
        };
        let workload = job["contract"]["workload"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.to_string());
        for shape in NATIVE_SHAPES {
            let re = &recomputes[shape];
            let merged = analysis.as_ref().is_some_and(|map| map.contains_key(shape));
            // Every figure in this dispatch names the file it came from.
            let mut evidence = Vec::new();
            for name in ["report.json", "samples.jsonl", "comparisons.jsonl"] {
                if let Some(reference) = refs.get(name) {
                    evidence.push(reference.clone());
                }
            }
            if merged {
                if let Some(reference) = refs.get("loom-analysis.json") {
                    evidence.push(reference.clone());
                }
            }
            let mut dispatch = dispatch_skeleton(
                &format!("{id}/{shape}"),
                workload.as_deref(),
                shape,
                if shape == TARGET_SHAPE {
                    "target"
                } else {
                    "guard"
                },
                &evidence,
            );
            dispatch["host"] = json!({
                "baseline": {
                    "median_ns": re.baseline_summary.median,
                    "range_ns": re.baseline_summary.range,
                    "iqr_ns": re.baseline_summary.iqr,
                    "trials_ns": re.baseline_summary.trial_medians,
                },
                "candidate": {
                    "median_ns": re.candidate_summary.median,
                    "range_ns": re.candidate_summary.range,
                    "iqr_ns": re.candidate_summary.iqr,
                    "trials_ns": re.candidate_summary.trial_medians,
                },
                "ratio": re.ratio,
                "order": re.order,
                "paired_ratios": re.paired_ratios,
            });
            // Bitwise evidence per shape: the fixture verdicts of that shape.
            dispatch["correctness"] = match bitwise
                .as_ref()
                .and_then(|bitwise| bitwise.fixtures.get(shape))
            {
                Some(verdicts) if !verdicts.is_empty() => {
                    let failed = verdicts.iter().filter(|passed| !**passed).count() as u64;
                    json!({"bitwise": failed == 0, "mismatches": if failed == 0 { json!(0) } else { json!(failed) }})
                }
                _ => Value::Null,
            };
            merge_analysis(&mut dispatch, analysis.as_ref(), shape);
            dispatches.push(dispatch);
        }
    }
    let baseline = job["contract"]["baseline"].as_str().map(|s| s.to_string());
    let reason = report["error"]
        .as_str()
        .or(result["error"].as_str())
        .map(|s| s.to_string());
    Ok(json!({
        "id": id,
        "variant": result["variant"].clone(),
        "revision": result["revision"].clone(),
        "baseline": baseline,
        "worker": result["worker"].clone(),
        "state": state,
        "qualifying": session_pass,
        "checks": checks,
        "calibration": calibration_output,
        "artifacts": artifacts,
        "dispatches": dispatches,
        "reason": reason,
    }))
}
/// On Linux the dispatched job is also stored immutably in the fleet store;
/// the canonical digest recorded at dispatch must match, which binds the
/// variant, revision and baseline of the result to that exact job. Both job
/// copies are compared in canonical form so storage order never matters.
#[cfg(target_os = "linux")]
fn verify_job_binding(c: &Controller, job: &Value, result: &Value) -> Result<(), String> {
    let store = crate::experiments::fleet::artifacts::Store::open(&c.dir);
    let job_id = field(result, "job_id")?;
    let (stored, digest) = store
        .load_job(job_id)?
        .ok_or("the dispatched job record is missing")?;
    let recorded = result["job_digest"]
        .as_str()
        .ok_or("result has no job digest")?;
    if digest != recorded {
        return Err("job digest does not match the stored job record".into());
    }
    let canonical = crate::experiments::fleet::artifacts::canonical;
    if canonical(&stored)? != canonical(job)? {
        return Err("the stored job record does not match the attempt".into());
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn verify_job_binding(_c: &Controller, _job: &Value, _result: &Value) -> Result<(), String> {
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

    fn samples(value: u64) -> Vec<u64> {
        vec![value; SAMPLES]
    }

    fn varying(base: u64) -> Vec<u64> {
        (0..SAMPLES as u64).map(|i| base + i).collect()
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "analysis-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    const REVISION: &str = "0100cf37fd5c5207f4bd8feb5bab083540c6a755";
    const SHAPES: [&str; 4] = ["1x2304", "1x37", "2x2304", "3x2304"];

    /// Target baseline arm bases, in trial order. The resulting trial
    /// medians (base + 250) are deliberately NOT sorted, so a view that
    /// leaked sorted summary trials as if they were paired records cannot
    /// pass: the rendered series must be the real, unsorted order.
    const TARGET_BASES: [u64; 8] = [6000, 2000, 10000, 14000, 18000, 22000, 26000, 30000];

    /// A minimal unsealed standalone-style bundle with one attempt named
    /// `name`. The target arm uses known, separated medians in an
    /// deliberately unsorted trial order (see TARGET_BASES): baseline trial
    /// medians are TARGET_BASES[trial] + 250, the candidate median is a
    /// constant 1800, and the guards compare identical 2000 ns arms. With
    /// `guard_over` the last guard shape compares a 2070 ns candidate, which
    /// seals as a non-passing result instead of failing closed.
    fn fixture_bundle(dir: &Path, name: &str, guard_over: bool) -> PathBuf {
        fixture_bundle_with(dir, name, guard_over, None)
    }

    fn fixture_bundle_with(
        dir: &Path,
        name: &str,
        guard_over: bool,
        analysis: Option<&str>,
    ) -> PathBuf {
        let bundle = dir.join(format!("bundle-{name}"));
        fs::create_dir_all(bundle.join(name)).unwrap();
        fs::create_dir_all(bundle.join("rig/src")).unwrap();
        let job = b"fixture job".to_vec();
        let job_hash = sha256_hex(&job);
        let patch = "--- a/rms.loom\n+++ b/rms.loom\n@@ -1 +1 @@\n-a\n+b\n";
        let source = format!("{REVISION}\n M DESIGN.md\n");
        let log = format!(
            "tailor-transport: run f000000000000000 job=/arboretum/fixture/session digest={job_hash} timeout=120 target=quaternion@frame\ntailor-transport: worker connected for run f000000000000000\nDIAG digest verified {job_hash} for /arboretum/fixture/session/job\nCAP host=frame\nCAP kernel=7.3.4-arch1-2\nLEASE gpu gpu-fixture01\nLEASE build-quiet build-fixture1\nSTART 1797472000\nEND 1797472010\nJOB-EXIT 0\nLEASE-RELEASED build-quiet build-fixture1\nLEASE-RELEASED gpu gpu-fixture01\n"
        );
        let mut raw = format!(
            "{}\n",
            json!({
                "boot": "fixture-boot", "calibration": "c".repeat(64), "clock": "tsc",
                "driver": "FIXTUREDRIVER", "firmware": "fixture-fw", "gpu": "gfx1151",
                "gpu_id": "30758", "harness": "h".repeat(64), "host": "frame",
                "patch": sha256_hex(patch.as_bytes()), "runtime": "r".repeat(64),
                "source": sha256_hex(source.as_bytes()),
            })
        );
        for i in 0..CALIBRATION_RECORDS {
            raw.push_str(&format!(
                "{i} {} {} {}\n",
                json!(samples(20)),
                json!(samples(6000)),
                json!(samples(6000 + i as u64))
            ));
        }
        for (index, shape) in SHAPES.iter().enumerate() {
            for trial in 0..TRIALS_PER_SHAPE {
                let (a, b): (Vec<u64>, Vec<u64>) = if *shape == TARGET_SHAPE {
                    (varying(TARGET_BASES[trial]), samples(1800))
                } else if guard_over && index == SHAPES.len() - 1 {
                    (samples(2000), samples(2070))
                } else {
                    (samples(2000), samples(2000))
                };
                raw.push_str(&format!(
                    "{}\n",
                    json!({
                        "shape": shape,
                        "order": if trial.is_multiple_of(2) { "AB" } else { "BA" },
                        "trial": trial,
                        "a": a,
                        "b": b,
                        "exact": true,
                        "seed": 42,
                    })
                ));
            }
        }
        raw.push_str("EXCLUSIVE\n");
        let mut listed: BTreeMap<String, String> = BTreeMap::new();
        let mut write = |rel: &str, text: &str| {
            let path = bundle.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
            listed.insert(rel.to_string(), text.to_string());
        };
        write("rig/src/revision.txt", &format!("{REVISION}\n"));
        write(&format!("{name}/source.txt"), &source);
        write(
            &format!("{name}/job"),
            &String::from_utf8(job.clone()).unwrap(),
        );
        write(&format!("{name}/job.sha256"), &format!("{job_hash}\n"));
        write(&format!("{name}/candidate.patch"), patch);
        write(&format!("{name}/worker.log"), &log);
        write(&format!("{name}/raw"), &raw);
        if let Some(analysis) = analysis {
            write(&format!("{name}/loom-analysis.json"), analysis);
        }
        let mut sums = String::new();
        for rel in listed.keys() {
            let bytes = fs::read(bundle.join(rel)).unwrap();
            sums.push_str(&format!("{}  ./{rel}\n", sha256_hex(&bytes)));
        }
        fs::write(bundle.join("SHA256SUMS"), sums).unwrap();
        bundle
    }

    struct Fixture {
        c: Controller,
        owner: crate::auth::Session,
        project: String,
        card: String,
    }

    fn fixture(name: &str) -> Fixture {
        let c = Controller::open_fixture(&Controller::scratch(name), 1).unwrap();
        let owner = c
            .auth
            .setup_owner("owner", "fixture-pass")
            .unwrap()
            .unwrap();
        let project = c.board.create_project(name).unwrap().id;
        let card = c
            .board
            .create_card(&project, "norm", "", 0, &[])
            .unwrap()
            .id;
        c.experiment(
            &owner.token,
            &project,
            json!({"op":"enable","enabled":true}),
        )
        .unwrap();
        c.experiment(
            &owner.token,
            &project,
            json!({"op":"create","card":card,"hypothesis":"latency"}),
        )
        .unwrap();
        Fixture {
            c,
            owner,
            project,
            card,
        }
    }

    fn attach(f: &Fixture, bundle: &Path) -> String {
        let report =
            f.c.import_experiment(&f.owner.token, &f.project, &f.card, bundle)
                .unwrap();
        report["id"].as_str().unwrap().to_string()
    }

    fn conn(f: &Fixture) -> crate::board::BoardConnection<'_> {
        f.c.board.conn_for_events().unwrap()
    }

    /// The real shipped proof: seven attempts, all figures recomputed, and
    /// kernel-only evidence with nothing fabricated.
    #[test]
    #[ignore = "requires the extracted proof directory in ENTROPY_TAILOR_PROOF"]
    fn the_real_imported_proof_renders_only_validated_facts() {
        let bundle = PathBuf::from(
            std::env::var_os("ENTROPY_TAILOR_PROOF").expect("set ENTROPY_TAILOR_PROOF"),
        );
        let f = fixture("real-proof");
        let id = attach(&f, &bundle);
        let observed = view(&f.c, &conn(&f), &f.project, &f.card, &id).unwrap();
        assert_eq!(observed["replay_only"], true);
        assert_eq!(observed["id"], json!(id));
        let runs = observed["runs"].as_array().unwrap();
        assert_eq!(runs.len(), 7);
        let run = |name: &str| {
            runs.iter()
                .find(|r| r["id"] == name)
                .unwrap_or_else(|| panic!("attempt {name}"))
                .clone()
        };
        // Ground truth published in the bundle's REPORT.md for confirm-02.
        let confirm = run("confirm-02");
        assert_eq!(confirm["state"], "replayed");
        assert_eq!(confirm["qualifying"], true);
        let checks = &confirm["checks"];
        for name in [
            "validity",
            "correctness",
            "calibration",
            "contention",
            "separation",
            "threshold",
            "guards",
        ] {
            assert_eq!(checks[name], json!("passed"), "{name}");
        }
        assert_eq!(checks["stability"], json!("not_run"));
        let dispatches = confirm["dispatches"].as_array().unwrap();
        assert_eq!(dispatches.len(), 4);
        let target = dispatches.iter().find(|d| d["shape"] == "1x2304").unwrap();
        assert_eq!(target["kind"], "target");
        assert_eq!(target["host"]["baseline"]["median_ns"], json!(7759.5));
        assert_eq!(target["host"]["candidate"]["median_ns"], json!(5795.5));
        assert_eq!(target["host"]["baseline"]["range_ns"], json!([7735, 7775]));
        assert_eq!(target["host"]["candidate"]["range_ns"], json!([5780, 5801]));
        let paired = target["host"]["paired_ratios"].as_array().unwrap();
        assert_eq!(paired.len(), TRIALS_PER_SHAPE);
        assert!(paired.iter().all(|r| r.as_f64().unwrap() < 0.97));
        let order = target["host"]["order"].as_array().unwrap();
        assert_eq!(order[0], "AB");
        assert_eq!(order[1], "BA");
        // Row i of both series and paired_ratios[i] describe one real pair,
        // taken from the real raw records of the shipped proof.
        let baseline_trials = target["host"]["baseline"]["trials_ns"].as_array().unwrap();
        let candidate_trials = target["host"]["candidate"]["trials_ns"].as_array().unwrap();
        assert_eq!(baseline_trials.len(), TRIALS_PER_SHAPE);
        for i in 0..TRIALS_PER_SHAPE {
            let base = baseline_trials[i].as_u64().unwrap();
            let cand = candidate_trials[i].as_u64().unwrap();
            assert!(base > 0);
            let ratio = paired[i].as_f64().unwrap();
            assert!((cand as f64 / base as f64 - ratio).abs() < 1e-12);
        }
        // Kernel-only evidence fabricates nothing: no device time, logits,
        // throughput, telemetry, compiler, ISA or resources.
        for section in [
            "device",
            "logits",
            "throughput",
            "telemetry",
            "compiler",
            "isa",
            "resources",
        ] {
            assert_eq!(target[section], Value::Null, "{section}");
        }
        assert_eq!(
            target["correctness"],
            json!({"bitwise": true, "mismatches": null})
        );
        assert!(target["workload"].is_null());
        let raw_digest = target["evidence"][0]["sha256"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(is_digest(&raw_digest));
        assert!(target["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["name"].as_str().unwrap().ends_with("/raw")));
        // The recorded file map is the same digest the evidence names.
        let record: Value = serde_json::from_slice(
            &fs::read(
                f.c.artifact_root()
                    .join("imports")
                    .join(format!("{id}.json")),
            )
            .unwrap(),
        )
        .unwrap();
        assert!(record["files"]
            .as_object()
            .unwrap()
            .keys()
            .any(|rel| rel == "confirm-02/raw"));
        assert_eq!(
            record["files"]["confirm-02/raw"].as_str().unwrap(),
            raw_digest
        );
        assert_eq!(
            confirm["calibration"]["records"].as_array().unwrap().len(),
            CALIBRATION_RECORDS
        );
        // Failures stay failures, with their recorded reason and no invented
        // dispatch evidence.
        let failed = run("aa1");
        assert_eq!(failed["state"], "failed");
        assert_eq!(failed["qualifying"], Value::Null);
        assert!(failed["reason"].as_str().unwrap().len() > 0);
        assert!(failed["checks"]
            .as_object()
            .unwrap()
            .values()
            .all(|v| v == "not_run" || v == "failed"));
        assert_eq!(failed["dispatches"].as_array().unwrap().len(), 0);
        // Cross-card rejection: the same id on another card of another project.
        let other = f.c.board.create_project("other").unwrap().id;
        let other_card =
            f.c.board
                .create_card(&other, "other", "", 0, &[])
                .unwrap()
                .id;
        f.c.experiment(
            &f.owner.token,
            &other,
            json!({"op":"enable","enabled":true}),
        )
        .unwrap();
        f.c.experiment(
            &f.owner.token,
            &other,
            json!({"op":"create","card":other_card,"hypothesis":"x"}),
        )
        .unwrap();
        assert!(view(&f.c, &conn(&f), &other, &other_card, &id).is_err());
    }

    /// A synthetic passing attempt renders exact validated figures, and its
    /// extended sections stay null without a payload.
    #[test]
    fn a_synthetic_import_renders_only_validated_facts() {
        let dir = temp("synthetic");
        let bundle = fixture_bundle(&dir, "ok", false);
        let f = fixture("synthetic");
        let id = attach(&f, &bundle);
        let view = view(&f.c, &conn(&f), &f.project, &f.card, &id).unwrap();
        let run = &view["runs"][0];
        assert_eq!(run["id"], "ok");
        assert_eq!(run["state"], "replayed");
        assert_eq!(run["qualifying"], true);
        assert_eq!(run["revision"], REVISION);
        assert_eq!(run["baseline"], REVISION);
        assert_eq!(run["worker"], "frame");
        let checks = &run["checks"];
        for name in checks.as_object().unwrap().keys() {
            if name != "stability" {
                assert_eq!(checks[name], json!("passed"), "{name}");
            }
        }
        assert_eq!(checks["stability"], json!("not_run"));
        // The raw records above used known medians which are deliberately
        // NOT in sorted trial order (TARGET_BASES): the baseline trial
        // medians are TARGET_BASES[trial] + 250 and the candidate median is
        // a constant 1800 ns. Every figure must be exactly those medians,
        // in the real trial order the rig recorded.
        let target = &run["dispatches"][0];
        assert_eq!(target["shape"], "1x2304");
        assert_eq!(target["kind"], "target");
        let baseline = &target["host"]["baseline"];
        let candidate = &target["host"]["candidate"];
        // The rig reduces eight sorted trial medians to their middle pair:
        // the same eight values sorted, the median is (14250 + 18250) / 2.
        assert_eq!(baseline["median_ns"], json!(16250.0));
        let mut expected_sorted: Vec<u64> = TARGET_BASES.map(|base| base + 250).to_vec();
        expected_sorted.sort_unstable();
        let baseline_trials = baseline["trials_ns"].as_array().unwrap();
        let candidate_trials = candidate["trials_ns"].as_array().unwrap();
        assert_eq!(baseline_trials.len(), TRIALS_PER_SHAPE);
        // The rendered series are the real records, not the sorted summary:
        // unsorted in trial order, and row-aligned with paired_ratios.
        for trial in 0..TRIALS_PER_SHAPE {
            assert_eq!(
                baseline_trials[trial].as_u64().unwrap(),
                TARGET_BASES[trial] + 250
            );
            assert_eq!(candidate_trials[trial].as_u64().unwrap(), 1800);
        }
        assert_ne!(
            baseline_trials
                .iter()
                .map(Value::as_u64)
                .collect::<Option<Vec<u64>>>()
                .unwrap(),
            expected_sorted
        );
        let paired = target["host"]["paired_ratios"].as_array().unwrap();
        assert_eq!(paired.len(), TRIALS_PER_SHAPE);
        for trial in 0..TRIALS_PER_SHAPE {
            let base = (TARGET_BASES[trial] + 250) as f64;
            assert!((paired[trial].as_f64().unwrap() - 1800.0 / base).abs() < 1e-12);
            // Row i of both series and paired_ratios[i] describe one pair.
            let cand = candidate_trials[trial].as_u64().unwrap() as f64;
            assert!((cand / base - paired[trial].as_f64().unwrap()).abs() < 1e-12);
        }
        assert_eq!(target["device"], Value::Null);
        assert_eq!(target["logits"], Value::Null);
        assert_eq!(target["resources"], Value::Null);
    }

    /// A guard regression must surface as a failed check, never as a pass.
    #[test]
    fn a_synthetic_guard_regression_is_reported_as_failed() {
        let dir = temp("guard");
        let bundle = fixture_bundle(&dir, "slow", true);
        let f = fixture("guard");
        let id = attach(&f, &bundle);
        let view = view(&f.c, &conn(&f), &f.project, &f.card, &id).unwrap();
        let run = &view["runs"][0];
        assert_eq!(run["state"], "replayed");
        assert_eq!(run["qualifying"], false);
        assert_eq!(run["checks"]["guards"], json!("failed"));
        assert_eq!(run["checks"]["threshold"], json!("passed"));
        assert_eq!(run["checks"]["validity"], json!("passed"));
    }

    /// The typed loom-analysis payload extends evidence, and its digest binds
    /// it: tampering with the stored bytes fails the whole view closed.
    #[test]
    fn a_numeric_regression_traces_to_its_evidence() {
        let dir = temp("numeric");
        let analysis = json!({"version": 1, "dispatches": [
            {"shape": "1x2304", "kind": "target",
             "device": {"source": "measured", "baseline_ns": 900, "candidate_ns": 700,
                        "kernel": "inkling_rms_norm", "critical_path": "wave62:V_DOT4"},
             "logits": {"tokens": [
                 {"step": 0, "token": 7, "baseline": -1.25, "candidate": -1.25,
                  "baseline_rank": 1, "candidate_rank": 1},
                 {"step": 1, "token": 9, "baseline": 0.5, "candidate": 0.44,
                  "baseline_rank": 2, "candidate_rank": 3}],
                "first_divergence": {"step": 1, "token": 9}},
             "throughput": {"source": "estimated", "prefill": {"baseline": 100.0, "candidate": 110.0},
                            "decode": {"baseline": 50.0, "candidate": 52.0}},
             "telemetry": [
                 {"time_ns": 0, "utilization_pct": 91.0, "clock_mhz": 2400.0, "power_w": 180.0,
                  "temp_c": 61.0, "memory_bytes": 1024, "bandwidth_gbs": 500.0, "kind": "measured"},
                 {"time_ns": 1000, "kind": "estimated"}],
             "compiler": {"source": "measured", "baseline": "rocminfo-6.4.4", "candidate": "rocminfo-6.4.4"},
             "isa": {"source": "measured", "baseline": "B.isa", "candidate": "B.isa"},
             "resources": {"source": "estimated", "vgpr": 48, "sgpr": 12, "lds_bytes": 0,
                           "spills": 0, "occupancy": 0.5}}
        ]}).to_string();
        let bundle = fixture_bundle_with(&dir, "num", false, Some(&analysis));
        let f = fixture("numeric");
        let id = attach(&f, &bundle);
        let output = view(&f.c, &conn(&f), &f.project, &f.card, &id).unwrap();
        let target = &output["runs"][0]["dispatches"][0];
        assert_eq!(target["device"]["source"], "measured");
        assert_eq!(target["device"]["baseline_ns"], 900);
        assert_eq!(target["device"]["candidate_ns"], 700);
        let logits = &target["logits"];
        assert_eq!(logits["tokens"][1]["baseline"], json!(0.5));
        assert_eq!(logits["tokens"][1]["candidate_rank"], 3);
        assert_eq!(logits["first_divergence"], json!({"step": 1, "token": 9}));
        assert_eq!(target["throughput"]["source"], "estimated");
        assert_eq!(target["telemetry"][1]["kind"], "estimated");
        assert_eq!(target["resources"]["source"], "estimated");
        // The host figures stay backed by the raw records even with the payload.
        assert_eq!(target["host"]["baseline"]["median_ns"], json!(16250.0));
        // Now tamper with the stored payload under its own digest.
        let root = f.c.artifact_root();
        let record: Value = serde_json::from_slice(
            &fs::read(root.join("imports").join(format!("{id}.json"))).unwrap(),
        )
        .unwrap();
        let rel = record["files"]
            .as_object()
            .unwrap()
            .keys()
            .find(|k| k.ends_with("loom-analysis.json"))
            .unwrap()
            .clone();
        let digest = record["files"][&rel].as_str().unwrap();
        let blob = root.join("blobs").join(&digest[..2]).join(digest);
        fs::write(&blob, b"tampered").unwrap();
        let err =
            view(&f.c, &conn(&f), &f.project, &f.card, &id).expect_err("digest binding must hold");
        assert!(err.contains("digest") || err.contains("corrupt"), "{err}");
    }

    /// Unattached, unknown and uncommitted ids are all refused.
    #[test]
    fn foreign_and_uncommitted_evidence_is_refused() {
        let dir = temp("foreign");
        let bundle = fixture_bundle(&dir, "ok", false);
        let f = fixture("foreign");
        let id = attach(&f, &bundle);
        // The id of another project's card.
        let other = f.c.board.create_project("foreign-other").unwrap().id;
        let other_card =
            f.c.board
                .create_card(&other, "other", "", 0, &[])
                .unwrap()
                .id;
        f.c.experiment(
            &f.owner.token,
            &other,
            json!({"op":"enable","enabled":true}),
        )
        .unwrap();
        f.c.experiment(
            &f.owner.token,
            &other,
            json!({"op":"create","card":other_card,"hypothesis":"x"}),
        )
        .unwrap();
        assert!(view(&f.c, &conn(&f), &other, &other_card, &id).is_err());
        // An unattached import id on the right card.
        let stranger = "imp-0000000000000000000000000000000000000000000000000000000000000000";
        assert!(view(&f.c, &conn(&f), &f.project, &f.card, stranger).is_err());
        // A reserved but uncommitted native attempt is not evidence yet.
        let attempt = uuid::Uuid::new_v4().to_string();
        let job = json!({"id": attempt, "project": f.project, "card": f.card});
        let conn = conn(&f);
        conn.execute(
            "INSERT INTO experiment_attempts(id,card,effect_key,worker,actor,job,state,heartbeat,charge)
             VALUES(?1,?2,'key','frame','owner',?3,'started',0,1)",
            params![attempt, f.card, job.to_string()],
        )
        .unwrap();
        assert!(view(&f.c, &conn, &f.project, &f.card, &attempt).is_err());
    }

    /// A committed native attempt is rendered from its digest-bound evidence:
    /// the stored job record, the verified report blob and the typed payload.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_committed_native_attempt_renders_its_bound_evidence() {
        use crate::experiments::fleet::artifacts::{canonical, sha256_hex as fleet_sha};
        let f = fixture("native");
        let attempt = uuid::Uuid::new_v4().to_string();
        let baseline = "a".repeat(40);
        let revision = "b".repeat(64);
        let job = json!({"id": attempt, "project": f.project, "card": f.card,
            "variant": "one", "revision": revision,
            "patch": "--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b\n",
            "contract": {"baseline": baseline, "worker": "frame", "workload": "rmsnorm",
                "verifier": "loom", "edit_paths": ["x"], "model": "fixture", "tools": ["measure"],
                "gpu_seconds": 10, "max_gpu_seconds": 10, "max_attempts": 1,
                "deadline": chrono::Utc::now().timestamp() + 3600, "model_budget_micros": 1}});
        let job_bytes = canonical(&job).unwrap();
        let job_digest = fleet_sha(&job_bytes);
        // The verifier's report: validity and session verdict, no shapes.
        let report = json!({"valid": true, "session_pass": false});
        let report_bytes = serde_json::to_vec(&report).unwrap();
        // The typed payload: one divergence and estimated resource counters.
        let analysis = json!({"version": 1, "dispatches": [
            {"shape": "1x2304", "kind": "target",
             "logits": {"tokens": [
                 {"step": 0, "token": 7, "baseline": -1.25, "candidate": -1.25,
                  "baseline_rank": 1, "candidate_rank": 1},
                 {"step": 1, "token": 9, "baseline": 0.5, "candidate": 0.44,
                  "baseline_rank": 2, "candidate_rank": 3}],
                "first_divergence": {"step": 1, "token": 9}},
             "resources": {"source": "estimated", "vgpr": 48, "sgpr": 12, "lds_bytes": 0,
                           "spills": 0, "occupancy": 0.5}}
        ]});
        let analysis_bytes = serde_json::to_vec(&analysis).unwrap();
        let artifacts = vec![
            json!({"name": "report.json", "sha256": fleet_sha(&report_bytes),
                "bytes": report_bytes.len()}),
            json!({"name": "loom-analysis.json", "sha256": fleet_sha(&analysis_bytes),
                "bytes": analysis_bytes.len()}),
        ];
        let result = json!({
            "valid": true, "session_pass": false,
            "attempt_id": attempt, "job_id": attempt, "job_digest": job_digest,
            "project": f.project, "card": f.card, "variant": "one", "revision": revision,
            "worker": "frame", "worker_kind": "local", "state": "completed",
            "cancelled": false, "gpu_seconds": 3, "artifacts": artifacts, "leases": [],
        });
        // Stage the fleet store exactly as a dispatch would.
        let store_root = f.c.dir.join("experiments/fleet");
        fs::create_dir_all(store_root.join("jobs")).unwrap();
        fs::write(
            store_root.join("jobs").join(format!("{attempt}.json")),
            &job_bytes,
        )
        .unwrap();
        for bytes in [&report_bytes, &analysis_bytes] {
            let digest = fleet_sha(bytes);
            // The fleet store keeps one flat blob per digest, unlike the
            // content-addressed import store.
            let dir = store_root.join("attempts").join(&attempt).join("blobs");
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join(&digest), bytes).unwrap();
        }
        let conn = conn(&f);
        conn.execute(
            "INSERT INTO experiment_attempts(id,card,effect_key,worker,actor,job,state,heartbeat,charge,result)
             VALUES(?1,?2,'key','frame','owner',?3,'completed',0,3,?4)",
            params![attempt, f.card, job.to_string(), result.to_string()],
        )
        .unwrap();
        let output = view(&f.c, &conn, &f.project, &f.card, &attempt).unwrap();
        assert_eq!(output["replay_only"], false);
        let run = &output["runs"][0];
        assert_eq!(run["id"], attempt);
        assert_eq!(run["variant"], "one");
        assert_eq!(run["revision"], revision);
        assert_eq!(run["baseline"], baseline);
        assert_eq!(run["worker"], "frame");
        assert_eq!(run["state"], "completed");
        assert_eq!(run["qualifying"], false);
        assert_eq!(run["checks"]["validity"], "passed");
        assert_eq!(run["checks"]["correctness"], "not_run");
        let dispatch = &run["dispatches"][0];
        assert_eq!(dispatch["shape"], "1x2304");
        assert_eq!(dispatch["kind"], "target");
        assert_eq!(dispatch["workload"], "rmsnorm");
        assert_eq!(dispatch["host"], Value::Null);
        assert_eq!(
            dispatch["logits"]["first_divergence"],
            json!({"step": 1, "token": 9})
        );
        assert_eq!(dispatch["resources"]["source"], "estimated");
        assert!(dispatch["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["sha256"].as_str().unwrap().len() == 64));
        // Tamper with one artifact blob: the view must fail closed.
        let digest = result["artifacts"][0]["sha256"].as_str().unwrap();
        let blob = store_root
            .join("attempts")
            .join(&attempt)
            .join("blobs")
            .join(digest);
        fs::write(&blob, b"tampered").unwrap();
        assert!(view(&f.c, &conn, &f.project, &f.card, &attempt).is_err());
    }

    /// Stage one committed native attempt in the verifier's own format:
    /// report.json with timings and guards, bound to samples.jsonl,
    /// comparisons.jsonl, calibration.jsonl, provenance.json and
    /// exactness.json through the report's files_sha256 map. The scenarios
    /// perturb one binding each, so every invalidation path is exercised.
    #[cfg(target_os = "linux")]
    fn native_verifier_attempt(f: &Fixture, attempt: &str, scenario: &str) {
        use crate::experiments::fleet::artifacts::{canonical, sha256_hex as fleet_sha};
        let medians: Vec<u64> = TARGET_BASES.map(|base| base + 250).to_vec();
        let guard_regret = scenario == "guard-regret";
        let bitwise_fail = scenario == "bitwise-fail";
        // samples.jsonl: the measurement child's records, known medians in
        // a deliberately unsorted trial order.
        let mut samples_jsonl = String::new();
        for (index, shape) in SHAPES.iter().enumerate() {
            for trial in 0..TRIALS_PER_SHAPE {
                let (a, b) = if *shape == TARGET_SHAPE {
                    (varying(TARGET_BASES[trial]), samples(1800))
                } else if guard_regret && index == SHAPES.len() - 1 {
                    (samples(2000), samples(2070))
                } else {
                    (samples(2000), samples(2000))
                };
                samples_jsonl.push_str(&format!(
                    "{}\n",
                    json!({"shape": shape, "seed": 42, "trial": trial,
                        "order": if trial.is_multiple_of(2) { "AB" } else { "BA" },
                        "exact": true, "a": a, "b": b, "version": 1})
                ));
            }
        }
        // comparisons.jsonl: the eight independent fixture comparisons.
        let input = "ab".repeat(32);
        let gamma = "cd".repeat(32);
        let output = "ef".repeat(32);
        let mut comparisons_jsonl = String::new();
        for shape in SHAPES {
            for fixture in 0..2u64 {
                let passed = !(bitwise_fail && shape == TARGET_SHAPE && fixture == 0);
                comparisons_jsonl.push_str(&format!(
                    "{}\n",
                    json!({"version": 1, "shape": shape, "fixture": fixture, "seed": 42,
                        "input_sha256": input.clone(), "gamma_sha256": gamma.clone(),
                        "baseline_sha256": output.clone(),
                        "candidate_sha256": if passed { output.clone() } else { input.clone() },
                        "passed": passed,
                        "first_different_word": if passed { Value::Null } else { json!(0) }})
                ));
            }
        }
        // calibration.jsonl: the eight recorded control windows.
        let mut calibration_jsonl = String::new();
        for trial in 0..CALIBRATION_RECORDS {
            calibration_jsonl.push_str(&format!(
                "{}\n",
                json!({"version": 1, "trial": trial, "unit": "ns",
                    "read": samples(20), "a": samples(6000),
                    "b": samples(6000 + trial as u64)})
            ));
        }
        // The job and the worker's own provenance record.
        let job = json!({"id": attempt, "project": f.project, "card": f.card,
            "variant": "rowzero", "revision": "b".repeat(64),
            "patch": "--- a/crates/kernels/rms_norm.loom\n+++ b/crates/kernels/rms_norm.loom\n@@ -1 +1 @@\n-a\n+b\n",
            "contract": {"baseline": "a".repeat(40), "worker": "frame", "workload": "rmsnorm",
                "verifier": "loom", "edit_paths": ["crates/kernels/rms_norm.loom"],
                "model": "fixture", "tools": ["measure"], "gpu_seconds": 10,
                "max_gpu_seconds": 10, "max_attempts": 1,
                "deadline": chrono::Utc::now().timestamp() + 3600, "model_budget_micros": 1}});
        let job_bytes = canonical(&job).unwrap();
        let job_digest = fleet_sha(&job_bytes);
        let provenance = json!({"version": 1, "origin": "worker",
            "job_sha256": if scenario == "bad-provenance" { "0".repeat(64) } else { job_digest.clone() },
            "calibration_age_ns": 5_000_000_000u64, "baseline": "a".repeat(40)});
        let exactness = json!({"version": 1,
            "state": if bitwise_fail { "failed" } else { "passed" },
            "tolerance": "bitwise FP32", "embedded": {}});
        let companions = [
            ("samples.jsonl", samples_jsonl),
            ("comparisons.jsonl", comparisons_jsonl),
            ("calibration.jsonl", calibration_jsonl),
            (
                "provenance.json",
                serde_json::to_string(&provenance).unwrap(),
            ),
            ("exactness.json", serde_json::to_string(&exactness).unwrap()),
        ];
        // The report: results.py's evaluate output for exactly those records.
        let guard_timing = |candidate: u64| {
            json!({
                "baseline": {"trial_medians_ns": vec![2000; 8], "range_ns": [2000, 2000],
                    "median_ns": 2000.0, "iqr_ns": 0},
                "candidate": {"trial_medians_ns": vec![candidate; 8],
                    "range_ns": [candidate, candidate],
                    "median_ns": candidate as f64, "iqr_ns": 0},
                "ratio": (2 * candidate) as f64 / 4000.0,
                "paired_ratios": vec![candidate as f64 / 2000.0; 8],
            })
        };
        let timings = if bitwise_fail {
            Value::Null
        } else {
            json!({
                "1x2304": {
                    "baseline": {"trial_medians_ns": medians, "range_ns": [2250, 30250],
                        "median_ns": 16250.0, "iqr_ns": 12000},
                    "candidate": {"trial_medians_ns": vec![1800; 8],
                        "range_ns": [1800, 1800], "median_ns": 1800.0, "iqr_ns": 0},
                    "ratio": 3600.0 / 32500.0,
                    "paired_ratios": medians.iter().map(|m| 1800.0 / *m as f64).collect::<Vec<_>>(),
                    "ranges_separated": true,
                    "passed": true,
                },
                "1x37": guard_timing(2000),
                "2x2304": guard_timing(2000),
                "3x2304": guard_timing(if guard_regret { 2070 } else { 2000 }),
            })
        };
        let guards = if bitwise_fail {
            Value::Null
        } else {
            json!({"1x37": {"passed": true, "ratio": 1.0},
                "2x2304": {"passed": true, "ratio": 1.0},
                "3x2304": {"passed": !guard_regret,
                    "ratio": if guard_regret { 4140.0 / 4000.0 } else { 1.0 }}})
        };
        let mut report = json!({
            "version": 1,
            "valid": !bitwise_fail,
            "session_pass": !(bitwise_fail || guard_regret),
            "timings": timings,
            "guards": guards,
            "checks": {
                "admission": "passed", "build": "passed", "quiet": "passed",
                "calibration": "passed",
                "exactness": if bitwise_fail { "failed" } else { "passed" },
                "timing": if bitwise_fail { "not_run" } else { "passed" },
            },
            "control": false,
            "unit": "ns",
            "boundary": "host synchronous dispatch through observed completion",
            "seed": 42, "warmups": 100, "samples_per_arm": 501, "paired_trials": 8,
        });
        if bitwise_fail {
            report["error"] = json!("bitwise mismatch at word 0 in 1x2304");
        }
        if scenario == "bad-pairing" {
            let ratio = report["timings"]["1x2304"]["paired_ratios"][0]
                .as_f64()
                .unwrap()
                + 0.001;
            report["timings"]["1x2304"]["paired_ratios"][0] = json!(ratio);
        }
        // files_sha256 binds every companion; one scenario disagrees on
        // purpose, so the view must fail closed on the mismatch.
        let mut files = serde_json::Map::new();
        for (name, content) in &companions {
            let mut digest = fleet_sha(content.as_bytes());
            if scenario == "bad-files" && *name == "samples.jsonl" {
                let first = digest.chars().next().unwrap();
                digest.replace_range(..1, if first == 'a' { "b" } else { "a" });
            }
            files.insert((*name).to_string(), json!(digest));
        }
        report["files_sha256"] = json!(files);
        // Stage the job record, every artifact blob, and the committed row.
        let store_root = f.c.dir.join("experiments/fleet");
        fs::create_dir_all(store_root.join("jobs")).unwrap();
        fs::write(
            store_root.join("jobs").join(format!("{attempt}.json")),
            &job_bytes,
        )
        .unwrap();
        let blob_dir = store_root.join("attempts").join(attempt).join("blobs");
        fs::create_dir_all(&blob_dir).unwrap();
        let stage = |name: &str, bytes: &[u8]| -> Value {
            let digest = fleet_sha(bytes);
            fs::write(blob_dir.join(&digest), bytes).unwrap();
            json!({"name": name, "sha256": digest, "bytes": bytes.len()})
        };
        let report_bytes = serde_json::to_vec(&report).unwrap();
        let mut artifacts = vec![stage("report.json", &report_bytes)];
        for (name, content) in &companions {
            artifacts.push(stage(name, content.as_bytes()));
        }
        let result = json!({
            "valid": report["valid"], "session_pass": report["session_pass"],
            "attempt_id": attempt, "job_id": attempt, "job_digest": job_digest,
            "project": f.project, "card": f.card, "variant": "rowzero",
            "revision": "b".repeat(64), "worker": "frame", "worker_kind": "local",
            "state": "completed", "cancelled": false, "gpu_seconds": 3,
            "artifacts": artifacts, "leases": [],
        });
        let conn = conn(f);
        conn.execute(
            "INSERT INTO experiment_attempts(id,card,effect_key,worker,actor,job,state,heartbeat,charge,result)
             VALUES(?1,?2,?3,'frame','owner',?4,'completed',0,3,?5)",
            params![
                attempt,
                f.card,
                format!("key-{attempt}"),
                job.to_string(),
                result.to_string()
            ],
        )
        .unwrap();
    }

    /// The native verifier format, end to end: every figure in the report
    /// must reproduce from the real paired samples, the rendered series are
    /// the real unsorted medians, and every binding that does not reproduce
    /// invalidates the run.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_native_verifier_format_run_renders_only_reproducible_figures() {
        let f = fixture("native-verifier");
        let medians: Vec<u64> = TARGET_BASES.map(|base| base + 250).to_vec();
        let attempt = uuid::Uuid::new_v4().to_string();
        native_verifier_attempt(&f, &attempt, "pass");
        let output = view(&f.c, &conn(&f), &f.project, &f.card, &attempt).unwrap();
        assert_eq!(output["replay_only"], false);
        let run = &output["runs"][0];
        assert_eq!(run["id"], attempt);
        assert_eq!(run["state"], "completed");
        assert_eq!(run["qualifying"], true);
        assert!(run["reason"].is_null());
        let checks = &run["checks"];
        for name in [
            "validity",
            "correctness",
            "calibration",
            "contention",
            "separation",
            "threshold",
            "guards",
        ] {
            assert_eq!(checks[name], json!("passed"), "{name}");
        }
        assert_eq!(checks["stability"], json!("not_run"));
        // The calibration record is the real one, re-verified against the
        // rig's own gates.
        let records = run["calibration"]["records"].as_array().unwrap();
        assert_eq!(records.len(), CALIBRATION_RECORDS);
        assert_eq!(records[0]["read_ns"], 20);
        assert_eq!(records[1]["control_a_ns"], 6000);
        let dispatches = run["dispatches"].as_array().unwrap();
        assert_eq!(dispatches.len(), 4);
        let target = &dispatches[0];
        assert_eq!(target["shape"], "1x2304");
        assert_eq!(target["kind"], "target");
        assert_eq!(target["workload"], "rmsnorm");
        let host = &target["host"];
        assert_eq!(host["baseline"]["median_ns"], json!(16250.0));
        assert_eq!(host["baseline"]["range_ns"], json!([2250, 30250]));
        assert_eq!(host["baseline"]["iqr_ns"], 12000);
        let baseline_trials = host["baseline"]["trials_ns"].as_array().unwrap();
        let candidate_trials = host["candidate"]["trials_ns"].as_array().unwrap();
        // A bitwise failure before timing has no timings object at all,
        // and its dispatches carry no host evidence.
        let no_timing = run["timings"].is_null();
        assert!(no_timing || run["timings"].as_object().unwrap().len() == SHAPES.len());
        if !no_timing {
            for trial in 0..TRIALS_PER_SHAPE {
                // The real, unsorted trial medians — never a sorted summary.
                assert_eq!(baseline_trials[trial], json!(medians[trial]));
                assert_eq!(candidate_trials[trial], json!(1800));
            }
        }
        assert_eq!(host["ratio"], json!(3600.0 / 32500.0));
        let paired = host["paired_ratios"].as_array().unwrap();
        for trial in 0..TRIALS_PER_SHAPE {
            assert_eq!(paired[trial], json!(1800.0 / medians[trial] as f64));
            // Row i of both series and paired_ratios[i] describe one pair.
            let cand = candidate_trials[trial].as_u64().unwrap() as f64;
            let base = baseline_trials[trial].as_u64().unwrap() as f64;
            assert!((cand / base - paired[trial].as_f64().unwrap()).abs() < 1e-12);
        }
        assert_eq!(
            target["correctness"],
            json!({"bitwise": true, "mismatches": 0})
        );
        let evidence: Vec<&str> = target["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["name"].as_str().unwrap())
            .collect();
        for name in ["report.json", "samples.jsonl", "comparisons.jsonl"] {
            assert!(evidence.contains(&name), "{name} must be cited");
        }
        // Every perturbed binding must invalidate the run.
        for (scenario, needle) in [
            ("bad-pairing", "reproduce"),
            ("bad-provenance", "provenance"),
            ("bad-files", "disagree"),
        ] {
            let bad = uuid::Uuid::new_v4().to_string();
            native_verifier_attempt(&f, &bad, scenario);
            let err = view(&f.c, &conn(&f), &f.project, &f.card, &bad).expect_err(scenario);
            assert!(err.contains(needle), "{scenario}: {err}");
        }
        // Tamper with a staged blob after the successful view: the digest
        // binding must still hold.
        let digest = output["runs"][0]["artifacts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["name"] == "samples.jsonl")
            .unwrap()
            .clone();
        let digest = digest["sha256"].as_str().unwrap().to_string();
        let blob =
            f.c.dir
                .join("experiments/fleet/attempts")
                .join(&attempt)
                .join("blobs")
                .join(&digest);
        fs::write(&blob, b"tampered").unwrap();
        assert!(view(&f.c, &conn(&f), &f.project, &f.card, &attempt).is_err());
    }

    /// A run that failed its independent bitwise comparisons before timing
    /// must render failed, never absent; a guard regression with full
    /// timing must fail the gate, not the view.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_native_bitwise_failure_and_guard_regression_render_failed() {
        let f = fixture("native-bitwise");
        let bitwise = uuid::Uuid::new_v4().to_string();
        native_verifier_attempt(&f, &bitwise, "bitwise-fail");
        let output = view(&f.c, &conn(&f), &f.project, &f.card, &bitwise).unwrap();
        let run = &output["runs"][0];
        assert_eq!(run["qualifying"], false);
        assert_eq!(run["checks"]["validity"], json!("failed"));
        assert_eq!(run["checks"]["correctness"], json!("failed"));
        // No timing evidence was ever produced: those checks stay not_run.
        assert_eq!(run["checks"]["separation"], json!("not_run"));
        assert_eq!(run["checks"]["threshold"], json!("not_run"));
        assert_eq!(run["checks"]["guards"], json!("not_run"));
        assert_eq!(run["dispatches"].as_array().unwrap().len(), 0);
        assert!(run["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("bitwise"));
        let guard = uuid::Uuid::new_v4().to_string();
        native_verifier_attempt(&f, &guard, "guard-regret");
        let output = view(&f.c, &conn(&f), &f.project, &f.card, &guard).unwrap();
        let run = &output["runs"][0];
        assert_eq!(run["qualifying"], false);
        assert_eq!(run["checks"]["guards"], json!("failed"));
        assert_eq!(run["checks"]["threshold"], json!("passed"));
        assert_eq!(run["checks"]["validity"], json!("passed"));
        let guard_dispatch = run["dispatches"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["shape"] == "3x2304")
            .unwrap();
        assert_eq!(
            guard_dispatch["host"]["candidate"]["median_ns"],
            json!(2070.0)
        );
        assert_eq!(guard_dispatch["host"]["ratio"], json!(4140.0 / 4000.0));
    }

    /// The typed payload refuses unknown fields, bad provenance, unsupported
    /// versions and shapes the run never measured.
    #[test]
    fn loom_analysis_validation_fails_closed() {
        let ok = json!({"version": 1, "dispatches": [{"shape": "1x2304", "kind": "target"}]});
        assert!(parse_loom_analysis(&serde_json::to_vec(&ok).unwrap(), None).is_ok());
        for bad in [
            json!({"version": 2, "dispatches": [{"shape": "1x2304", "kind": "target"}]}),
            json!({"version": 1, "dispatches": []}),
            json!({"version": 1, "dispatches": [{"shape": "1x37", "kind": "target"}]}),
            json!({"version": 1, "dispatches": [{"shape": "1x2304", "kind": "profile", "extra": 1}]}),
            json!({"version": 1, "dispatches": [{"shape": "1x2304", "kind": "target",
                "resources": {"source": "guessed"}}]}),
        ] {
            assert!(parse_loom_analysis(&serde_json::to_vec(&bad).unwrap(), None).is_err());
        }
        let known = ["1x2304".to_string()];
        let foreign = json!({"version": 1, "dispatches": [
            {"shape": "1x37", "kind": "guard"}]});
        assert!(parse_loom_analysis(&serde_json::to_vec(&foreign).unwrap(), Some(&known)).is_err());
    }
}
