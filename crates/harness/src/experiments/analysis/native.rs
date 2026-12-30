use super::*;

// ------------------------------------------------- native verifier format

/// One native samples.jsonl timing record, exactly as the measurement child
/// writes it: the same paired-trial contract the standalone rig used.
#[derive(Deserialize)]
pub(super) struct Sample {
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
pub(super) fn parse_samples(bytes: &[u8]) -> Result<BTreeMap<String, Vec<Sample>>, String> {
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
pub(super) struct Comparison {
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
pub(super) struct Bitwise {
    /// shape -> fixture verdicts, in recorded order
    fixtures: BTreeMap<String, Vec<bool>>,
}

pub(super) fn parse_comparisons(bytes: &[u8]) -> Result<Bitwise, String> {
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
pub(super) struct NativeCalibration {
    version: u32,
    trial: usize,
    unit: String,
    read: Vec<u64>,
    a: Vec<u64>,
    b: Vec<u64>,
}

pub(super) fn parse_native_calibration(bytes: &[u8]) -> Result<Vec<CalibrationRecord>, String> {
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
pub(super) struct Summary {
    trial_medians: Vec<u64>,
    range: [u64; 2],
    median: f64,
    iqr: u64,
    middle: u128,
}

pub(super) fn summarize(trial_medians: &[u64]) -> Result<Summary, String> {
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
pub(super) struct Recompute {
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

pub(super) fn recompute_shape(trials: &[Sample]) -> Result<Recompute, String> {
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
pub(super) fn within_few_ulps(reported: f64, recomputed: f64) -> bool {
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
pub(super) fn cross_check_entry(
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
pub(super) fn native_verifier(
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
pub(super) fn verify_job_binding(
    c: &Controller,
    job: &Value,
    result: &Value,
) -> Result<(), String> {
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
pub(super) fn verify_job_binding(
    _c: &Controller,
    _job: &Value,
    _result: &Value,
) -> Result<(), String> {
    Ok(())
}
