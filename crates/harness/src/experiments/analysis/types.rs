use super::*;

/// Lowercase hex of a SHA-256 digest, byte by byte (the registry convention;
/// sha2 exposes no hex formatter).
pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(64), |mut out, byte| {
            out.push_str(&format!("{byte:02x}"));
            out
        })
}

pub(super) fn is_digest(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// The content-addressed path of one stored import blob.
pub(super) fn import_blob(root: &Path, digest: &str) -> PathBuf {
    root.join("blobs")
        .join(digest.get(..2).unwrap_or("__"))
        .join(digest)
}

/// Load one import blob and re-verify it under its recorded digest. The
/// record map was already verified by the replay that precedes every view;
/// this closes the window between that verification and this read.
pub(super) fn load_import_blob(root: &Path, rel: &str, digest: &str) -> Result<Vec<u8>, String> {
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
pub(super) struct CalibrationRecord {
    pub(super) read_ns: u64,
    pub(super) control_a_ns: u64,
    pub(super) control_b_ns: u64,
}

/// One raw paired trial record, exactly as the rig wrote it.
#[derive(Debug)]
pub(super) struct RawTrial {
    pub(super) shape: String,
    pub(super) order: String,
    pub(super) trial: usize,
    pub(super) a: Vec<u64>,
    pub(super) b: Vec<u64>,
    pub(super) exact: bool,
}

/// The whole raw file of one attempt, structurally parsed and bounded. Gate
/// decisions belong to the replay; this parser only refuses records it cannot
/// read honestly, except the calibration gate, which it enforces so a native
/// `raw` artifact earns the same verdict an imported one does.
#[derive(Debug)]
pub(super) struct RawEvidence {
    pub(super) clock: Option<String>,
    pub(super) calibration: Vec<CalibrationRecord>,
    pub(super) trials: Vec<RawTrial>,
}

#[derive(Deserialize)]
pub(super) struct Trial {
    pub(super) shape: String,
    pub(super) order: String,
    pub(super) trial: usize,
    pub(super) a: Vec<u64>,
    pub(super) b: Vec<u64>,
    pub(super) exact: bool,
}

pub(super) fn median_ns(samples: &[u64]) -> Result<u64, String> {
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
pub(super) fn parse_raw(bytes: &[u8]) -> Result<RawEvidence, String> {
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
pub(super) struct Pairing {
    pub(super) order: Vec<String>,
    /// Per-trial medians of both arms, in the same real order as `order` and
    /// `paired_ratios`: row i of a series and `paired_ratios[i]` describe one
    /// pair. Sorted summaries never enter here.
    pub(super) baseline_medians: Vec<u64>,
    pub(super) candidate_medians: Vec<u64>,
    pub(super) paired_ratios: Vec<f64>,
    pub(super) exact: bool,
}

pub(super) fn pairing_of(raw: &RawEvidence, shape: &str) -> Result<Option<Pairing>, String> {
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

pub(super) fn calibration_value(raw: &RawEvidence) -> Value {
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
pub(super) struct LoomAnalysis {
    pub(super) version: u32,
    pub(super) dispatches: Vec<AnalysisDispatch>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AnalysisDispatch {
    pub(super) shape: String,
    pub(super) kind: String,
    #[serde(default)]
    pub(super) device: Option<DeviceEvidence>,
    #[serde(default)]
    pub(super) correctness: Option<AnalysisCorrectness>,
    #[serde(default)]
    pub(super) logits: Option<LogitsEvidence>,
    #[serde(default)]
    pub(super) throughput: Option<ThroughputEvidence>,
    #[serde(default)]
    pub(super) telemetry: Option<Vec<TelemetrySample>>,
    #[serde(default)]
    pub(super) compiler: Option<CompilerEvidence>,
    #[serde(default)]
    pub(super) isa: Option<IsaEvidence>,
    #[serde(default)]
    pub(super) resources: Option<ResourcesEvidence>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DeviceEvidence {
    pub(super) source: String,
    #[serde(default)]
    pub(super) baseline_ns: Option<u64>,
    #[serde(default)]
    pub(super) candidate_ns: Option<u64>,
    #[serde(default)]
    pub(super) kernel: Option<String>,
    #[serde(default)]
    pub(super) critical_path: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AnalysisCorrectness {
    pub(super) bitwise: bool,
    #[serde(default)]
    pub(super) mismatches: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LogitsEvidence {
    pub(super) tokens: Vec<TokenLogits>,
    #[serde(default)]
    pub(super) first_divergence: Option<Divergence>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TokenLogits {
    pub(super) step: u64,
    pub(super) token: u64,
    pub(super) baseline: f64,
    pub(super) candidate: f64,
    #[serde(default)]
    pub(super) baseline_rank: Option<u64>,
    #[serde(default)]
    pub(super) candidate_rank: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Divergence {
    pub(super) step: u64,
    pub(super) token: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ThroughputEvidence {
    pub(super) source: String,
    pub(super) prefill: Rate,
    pub(super) decode: Rate,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Rate {
    pub(super) baseline: f64,
    pub(super) candidate: f64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TelemetrySample {
    pub(super) time_ns: u64,
    #[serde(default)]
    pub(super) utilization_pct: Option<f64>,
    #[serde(default)]
    pub(super) clock_mhz: Option<f64>,
    #[serde(default)]
    pub(super) power_w: Option<f64>,
    #[serde(default)]
    pub(super) temp_c: Option<f64>,
    #[serde(default)]
    pub(super) memory_bytes: Option<u64>,
    #[serde(default)]
    pub(super) bandwidth_gbs: Option<f64>,
    pub(super) kind: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CompilerEvidence {
    pub(super) source: String,
    #[serde(default)]
    pub(super) baseline: Option<String>,
    #[serde(default)]
    pub(super) candidate: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct IsaEvidence {
    pub(super) source: String,
    #[serde(default)]
    pub(super) baseline: Option<String>,
    #[serde(default)]
    pub(super) candidate: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ResourcesEvidence {
    pub(super) source: String,
    #[serde(default)]
    pub(super) vgpr: Option<u64>,
    #[serde(default)]
    pub(super) sgpr: Option<u64>,
    #[serde(default)]
    pub(super) lds_bytes: Option<u64>,
    #[serde(default)]
    pub(super) spills: Option<u64>,
    #[serde(default)]
    pub(super) occupancy: Option<f64>,
}

pub(super) fn provenance(source: &str) -> Result<&'static str, String> {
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
pub(super) fn parse_loom_analysis(
    bytes: &[u8],
    known_shapes: Option<&[String]>,
) -> Result<BTreeMap<String, AnalysisDispatch>, String> {
    let analysis: LoomAnalysis =
        serde_json::from_slice(bytes).map_err(|e| format!("loom-analysis.json: {e}"))?;
    validate_analysis(analysis, known_shapes)
}

pub(super) fn validate_analysis(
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
