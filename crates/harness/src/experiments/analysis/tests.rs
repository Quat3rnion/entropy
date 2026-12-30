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
    let bundle =
        PathBuf::from(std::env::var_os("ENTROPY_TAILOR_PROOF").expect("set ENTROPY_TAILOR_PROOF"));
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
    let record: Value =
        serde_json::from_slice(&fs::read(root.join("imports").join(format!("{id}.json"))).unwrap())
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
