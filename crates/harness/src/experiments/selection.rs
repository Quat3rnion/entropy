//! M7.3 winner ranking and M7.4 baseline refresh validation.
//!
//! Both entry points are read-side checks. `rank` consumes only the attempt
//! history that `runs::list` returns; `refresh` verifies a named branch
//! against the approved baseline with read-only local Git. Neither reserves
//! an attempt, writes a checkout, or changes an experiment: the parent
//! pipeline owns advance approval, policy checks and persistence.
use super::*;

/// Largest baseline file the in-memory conflict check reads.
#[cfg(not(target_os = "linux"))]
const MAX_PATCH_FILE_BYTES: usize = 16 * 1024 * 1024;

// ------------------------------------------------------------------ ranking

/// One qualifying confirmation session: a completed comparison of the
/// baseline against one variant revision, with the session's own metrics.
struct Confirmation {
    attempt: String,
    /// `1 - target ratio`: the improvement of this session, as a fraction.
    gain: f64,
    /// Worst guard ratio minus one: the largest guard slowdown, as a fraction.
    guard_regression: f64,
}

/// Classify one `runs::list` entry. `None` means the attempt cannot confirm
/// a winner: it is not a terminal completed handoff, it is not a valid native
/// observation, it is a control or profile session, it does not match the
/// approved contract, the current worker pin and the variant's current
/// snapshot, or its verifier report carries no usable timing data.
fn measured(entry: &Value, approved: &Value, exp: &Experiment) -> Option<()> {
    if entry["state"] != "completed"
        || entry["result"]["state"] != "completed"
        || entry["result"]["attempt_id"] != entry["id"]
        || entry["cancel_requested"] == true
        || entry["policy_pin"].as_str() != exp.policy_pin.as_deref()
    {
        return None;
    }
    let result = &entry["result"];
    // Terminal native handoff only: never a cancelled, replayed or
    // reconciled effect, and replay-only evidence never counts.
    if result["cancelled"] == json!(true)
        || result["replayed"] == json!(true)
        || result["reconciled"] == json!(true)
    {
        return None;
    }
    // Instrumented profiling is never a qualifying latency measurement.
    if result["qualifying"] == json!(false) {
        return None;
    }
    if result["valid"] != json!(true) || !result["session_pass"].is_boolean() {
        return None;
    }
    // An identical-work control session cannot confirm a candidate.
    if result["control"] != json!(false) {
        return None;
    }
    // The evidence must describe the very attempt it is attached to.
    if result["job_id"] != entry["id"]
        || result["variant"] != entry["variant"]
        || result["revision"] != entry["revision"]
    {
        return None;
    }
    let contract = entry["contract"].as_object()?;
    // The worker pin recorded at reservation is the registration binding: a
    // re-registered worker invalidates every measurement reserved before it.
    let expected_pin = exp.worker_pin.as_deref()?;
    if contract.get("worker_pin").and_then(Value::as_str) != Some(expected_pin) {
        return None;
    }
    // Compare with the approved contract after removing the controller-
    // injected runtime bindings, exactly like the negative-result check.
    let mut comparable = contract.clone();
    comparable.remove("handbook");
    comparable.remove("worker_pin");
    if comparable.remove("agent_task").is_some() {
        // The agent task's tighter deadline was approved inside the contract.
        if let Some(deadline) = comparable.remove("approved_deadline") {
            comparable.insert("deadline".into(), deadline);
        }
    }
    if Value::Object(comparable) != *approved {
        return None;
    }
    // Only the variant's current snapshot, with the exact tested patch.
    let variant = exp.variants.get(entry["variant"].as_str()?)?;
    let snapshot = variant.snapshots.last()?;
    if entry["revision"] != json!(snapshot.revision) || entry["patch"] != json!(snapshot.patch) {
        return None;
    }
    Some(())
}

fn confirmation_of(
    entry: &Value,
    approved: &Value,
    exp: &Experiment,
) -> Option<(String, Confirmation)> {
    measured(entry, approved, exp)?;
    let id = entry["id"].as_str()?;
    let result = &entry["result"];
    if result["session_pass"] != true {
        return None;
    }
    // The verifier's own session report carries the target shape in
    // `timings` and the guard shapes separately in `guards`.
    let timings = result["timings"].as_object()?;
    let guards = result["guards"].as_object()?;
    if guards.is_empty() {
        return None;
    }
    let mut target: Option<&Value> = None;
    for (name, value) in timings {
        if guards.contains_key(name) {
            continue;
        }
        if target.is_some() {
            // More than one non-guard shape: not a known session report.
            return None;
        }
        target = Some(value);
    }
    let Some(target) = target else {
        return None;
    };
    let ratio = target["ratio"].as_f64().filter(|value| value.is_finite())?;
    if ratio <= 0.0
        || ratio > 0.97
        || target["passed"] != true
        || target["ranges_separated"] != true
    {
        return None;
    }
    let mut guard_regression = f64::NEG_INFINITY;
    for (name, guard) in guards {
        let guard_ratio = guard["ratio"].as_f64().filter(|value| value.is_finite())?;
        if guard_ratio <= 0.0
            || guard_ratio > 1.03
            || guard["passed"] != true
            || timings.get(name)?["ratio"] != guard["ratio"]
        {
            return None;
        }
        guard_regression = guard_regression.max(guard_ratio - 1.0);
    }
    Some((
        entry["variant"].as_str()?.to_string(),
        Confirmation {
            attempt: id.to_string(),
            gain: 1.0 - ratio,
            guard_regression,
        },
    ))
}

/// M7.3 winner ranking at search end. Consumes only `runs::list` output.
///
/// A winner needs two independent confirmations: two distinct attempts that
/// each carry a qualifying comparison session (see `confirmation_of`).
/// Confirmed variants rank deterministically by the greatest improvement in
/// their weaker session, then lower guard regression, then the stable
/// variant name. Only the winner enters the publication pipeline; the other
/// confirmed variants follow as `contenders`, and every unconfirmed variant
/// is listed in `pending` with its honest confirmation count. Improvements
/// and regressions are fractions, never percentages.
pub(super) fn rank(exp: &Experiment, attempts: &[Value]) -> Result<Value, String> {
    let approved = match &exp.contract {
        Some(contract) => {
            serde_json::to_value(contract).map_err(|error| format!("Approved contract: {error}"))?
        }
        None => Value::Null,
    };
    let mut counted = std::collections::BTreeSet::new();
    let mut confirmations: Vec<(String, Confirmation)> = vec![];
    for entry in attempts {
        // Never count the same attempt twice.
        let id = entry["id"].as_str().unwrap_or_default().to_string();
        if !counted.insert(id) {
            continue;
        }
        if let Some((variant, confirmation)) = confirmation_of(entry, &approved, exp) {
            confirmations.push((variant, confirmation));
        }
    }
    struct Standing {
        variant: String,
        revision: String,
        attempts: Vec<String>,
        weaker_improvement: f64,
        worst_guard_regression: f64,
    }
    let mut ranked: Vec<Standing> = vec![];
    let mut pending: Vec<Value> = vec![];
    let mut needs_recheck = vec![];
    for (name, variant) in &exp.variants {
        let mut mine: Vec<&Confirmation> = confirmations
            .iter()
            .filter(|(other, _)| other == name)
            .map(|(_, confirmation)| confirmation)
            .collect();
        // Deterministic evidence order; never count the same attempt twice.
        mine.sort_by(|a, b| a.attempt.cmp(&b.attempt));
        let Some(snapshot) = variant.snapshots.last() else {
            pending.push(json!({"variant": name, "confirmations": mine.len()}));
            continue;
        };
        if mine.len() < 2 {
            if exp.refreshed
                && !attempts.iter().any(|entry| {
                    entry["variant"] == *name
                        && entry["result"]["session_pass"] == false
                        && measured(entry, &approved, exp).is_some()
                })
            {
                needs_recheck.push(name);
            }
            pending.push(json!({"variant": name, "confirmations": mine.len()}));
            continue;
        }
        // The weaker session decides: the least improvement across
        // confirmations, and the worst guard slowdown across all of them.
        let weaker_improvement = mine
            .iter()
            .map(|confirmation| confirmation.gain)
            .fold(f64::INFINITY, f64::min);
        let worst_guard_regression = mine
            .iter()
            .map(|confirmation| confirmation.guard_regression)
            .fold(f64::NEG_INFINITY, f64::max);
        ranked.push(Standing {
            variant: name.clone(),
            revision: snapshot.revision.clone(),
            attempts: mine
                .iter()
                .map(|confirmation| confirmation.attempt.clone())
                .collect(),
            weaker_improvement,
            worst_guard_regression,
        });
    }
    ranked.sort_by(|a, b| {
        // Greatest improvement in the weaker session first.
        b.weaker_improvement
            .partial_cmp(&a.weaker_improvement)
            .unwrap_or(std::cmp::Ordering::Equal)
            // Then lower guard regression.
            .then(
                a.worst_guard_regression
                    .partial_cmp(&b.worst_guard_regression)
                    .unwrap_or(std::cmp::Ordering::Equal),
            )
            // Then the stable candidate ID.
            .then(a.variant.cmp(&b.variant))
    });
    let standing = |entry: &Standing| {
        json!({"variant": entry.variant, "revision": entry.revision,
            "baseline": approved["baseline"], "attempts": entry.attempts,
            "weaker_improvement": entry.weaker_improvement,
            "worst_guard_regression": entry.worst_guard_regression})
    };
    Ok(json!({
        "winner": ranked.first().map(standing),
        "contenders": ranked.iter().skip(1).map(standing).collect::<Vec<_>>(),
        "pending": pending,
        "needs_recheck": needs_recheck,
    }))
}

// ----------------------------------------------------------------- refresh

/// One file section of a unified diff. `old_path` is `None` for `/dev/null`.
struct PatchFile {
    old_path: Option<String>,
    new_path: Option<String>,
    hunks: Vec<Hunk>,
}

struct Hunk {
    old_start: i64,
    old_count: i64,
    /// Raw body lines, each with its marker character.
    lines: Vec<String>,
}

fn full_oid(value: &str) -> bool {
    (value.len() == 40 || value.len() == 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Read-only Git in the enrolled checkout: argument vectors, no shell, no
/// network and no inherited Git environment.
const GIT_LIMIT: u64 = 16 * 1024 * 1024;

fn git(directory: &str, args: &[&str]) -> Result<std::process::Output, String> {
    #[cfg(test)]
    super::hooks::on_git();
    let mut command = crate::execution::controller_git();
    command
        .env_clear()
        .env(
            "PATH",
            std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into()),
        )
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .current_dir(directory)
        .args(args);
    let output =
        super::process::bounded_output(command, GIT_LIMIT, crate::forge_cli::call_timeout())
            .map_err(|error| format!("Git did not run: {error}"))?;
    if output.stdout.len() as u64 > GIT_LIMIT {
        return Err("Git output exceeds the limit.".into());
    }
    Ok(output)
}

fn git_failure(output: &std::process::Output) -> String {
    let detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if detail.is_empty() {
        "Git refused the read-only check.".to_string()
    } else {
        format!("Git refused the read-only check: {detail}")
    }
}

fn git_ok(directory: &str, args: &[&str]) -> Result<String, String> {
    let output = git(directory, args)?;
    if !output.status.success() {
        return Err(git_failure(&output));
    }
    String::from_utf8(output.stdout).map_err(|_| "Git output is not UTF-8.".into())
}

/// Resolve one named branch to its full commit hash, read-only. Approval and
/// preview use this to show the current base before any refresh.
pub(super) fn head(directory: &str, branch: &str) -> Result<String, String> {
    if branch.is_empty() || branch.chars().any(char::is_control) {
        return Err("Expected a branch name.".into());
    }
    git_ok(
        directory,
        &["check-ref-format", &format!("refs/heads/{branch}")],
    )?;
    let output = git_ok(
        directory,
        &["rev-parse", "--verify", &format!("refs/heads/{branch}")],
    )?;
    let oid = output.trim();
    if !full_oid(oid) {
        return Err("The branch does not resolve to a full commit hash.".into());
    }
    Ok(oid.to_string())
}

/// Read one file from the new baseline without a checkout. `None` means the
/// new baseline does not have the file.
fn baseline_file(directory: &str, oid: &str, path: &str) -> Result<Option<String>, String> {
    #[cfg(target_os = "linux")]
    {
        let bytes = agents::workspace::read_pinned_blob(directory, oid, path)?;
        return bytes
            .map(|v| {
                String::from_utf8(v).map_err(|_| "The new baseline file is not UTF-8 text.".into())
            })
            .transpose();
    }
    #[cfg(not(target_os = "linux"))]
    {
        let output = git(directory, &["cat-file", "blob", &format!("{oid}:{path}")])?;
        if !output.status.success() {
            return Ok(None);
        }
        if output.stdout.len() > MAX_PATCH_FILE_BYTES {
            return Err("The new baseline file is too large to recheck.".into());
        }
        let content = String::from_utf8(output.stdout)
            .map_err(|_| "The new baseline file is not UTF-8 text.")?;
        Ok(Some(content))
    }
}

/// Parse one strict unified diff. Header lines outside a file section are
/// limited to the metadata Git writes; anything else fails closed.
fn parse_patch(patch: &str) -> Result<Vec<PatchFile>, String> {
    fn header_end(token: &str) -> Option<(i64, i64)> {
        let (start, count) = token.split_once(',')?;
        let start: i64 = start.parse().ok()?;
        let count: i64 = count.parse().ok()?;
        (start >= 0 && count >= 0).then_some((start, count))
    }
    fn hunk_bound(token: &str, sign: char) -> Result<(i64, i64), String> {
        let Some(body) = token.strip_prefix(sign) else {
            return Err("Malformed hunk header.".into());
        };
        if body.is_empty() || !body.bytes().all(|b| b.is_ascii_digit() || b == b',') {
            return Err("Malformed hunk header.".into());
        }
        if let Some((start, count)) = header_end(body) {
            return Ok((start, count));
        }
        // An omitted count means one line.
        let start: i64 = body.parse().map_err(|_| "Malformed hunk header.")?;
        Ok((start, 1))
    }
    let lines: Vec<&str> = patch.lines().collect();
    let mut files: Vec<PatchFile> = vec![];
    let mut after_body = false;
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        // A no-newline marker follows the line it modifies.
        if after_body && line.starts_with('\\') {
            after_body = false;
            i += 1;
            continue;
        }
        if let Some(rest) = line.strip_prefix("@@ ") {
            // Hunk headers only appear inside a file section.
            let Some((old, range)) = rest.split_once(' ') else {
                return Err("Malformed hunk header.".into());
            };
            let (old_start, old_count) = hunk_bound(old, '-')?;
            let Some((new_token, _context)) = range.split_once(" @@") else {
                return Err("Malformed hunk header.".into());
            };
            let (new_start, new_count) = hunk_bound(new_token, '+')?;
            if old_count > 0 && old_start < 1 {
                return Err("Malformed hunk header.".into());
            }
            if new_count > 0 && new_start < 1 {
                return Err("Malformed hunk header.".into());
            }
            i += 1;
            let mut body: Vec<String> = vec![];
            let (mut old_seen, mut new_seen) = (0, 0);
            while i < lines.len() && (old_seen < old_count || new_seen < new_count) {
                let hunk_line = lines[i];
                match hunk_line.as_bytes().first() {
                    Some(b' ') => {
                        old_seen += 1;
                        new_seen += 1;
                    }
                    Some(b'-') => old_seen += 1,
                    Some(b'+') => new_seen += 1,
                    // A no-newline marker modifies the previous line only.
                    Some(b'\\') => {}
                    _ => return Err("Invalid hunk line.".into()),
                }
                body.push(hunk_line.to_string());
                i += 1;
            }
            if old_seen != old_count || new_seen != new_count {
                return Err("Truncated hunk.".into());
            }
            after_body = true;
            let Some(file) = files.last_mut() else {
                return Err("Hunk without a file header.".into());
            };
            file.hunks.push(Hunk {
                old_start,
                old_count,
                lines: body,
            });
            continue;
        }
        if let Some(path) = line.strip_prefix("--- ") {
            let old_path = if path == "/dev/null" {
                None
            } else {
                Some(
                    path.strip_prefix("a/")
                        .ok_or("Unsupported patch path.")?
                        .to_string(),
                )
            };
            i += 1;
            let next = lines.get(i).ok_or("Truncated patch header.")?;
            let Some(new) = next.strip_prefix("+++ ") else {
                return Err("Truncated patch header.".into());
            };
            let new_path = if new == "/dev/null" {
                None
            } else {
                Some(
                    new.strip_prefix("b/")
                        .ok_or("Unsupported patch path.")?
                        .to_string(),
                )
            };
            match (&old_path, &new_path) {
                (Some(old), Some(new)) if old == new => {}
                (None, Some(_)) | (Some(_), None) => {}
                _ => return Err("Mismatched patch paths.".into()),
            }
            files.push(PatchFile {
                old_path,
                new_path,
                hunks: vec![],
            });
            i += 1;
            continue;
        }
        if line.starts_with("diff --git ")
            || line.starts_with("index ")
            || line.starts_with("new file mode ")
            || line.starts_with("deleted file mode ")
        {
            i += 1;
            continue;
        }
        return Err("Unsupported patch line.".into());
    }
    for file in &files {
        if file.hunks.is_empty() {
            return Err("A patch file has no hunk.".into());
        }
        // A pure insertion of a new file cannot carry removed or context lines.
        if file.old_path.is_none() && file.hunks.iter().any(|hunk| hunk.old_count > 0) {
            return Err("Unsupported patch line.".into());
        }
    }
    Ok(files)
}

/// Verify one file's hunks against the new baseline content, in memory only.
/// A hunk whose context or removed lines do not match is a conflict.
fn check_hunks(hunks: &[Hunk], base: &[String], label: &str) -> Result<(), String> {
    let mut previous_end: i64 = 0;
    for hunk in hunks {
        if hunk.old_start < previous_end {
            return Err(format!("{label}: the patch hunks overlap."));
        }
        previous_end = hunk.old_start + hunk.old_count;
        if hunk.old_count == 0 {
            // A pure insertion at a line boundary.
            continue;
        }
        let start = usize::try_from(hunk.old_start - 1)
            .map_err(|_| format!("{label}: the patch starts before the file."))?;
        let end = start
            .checked_add(
                usize::try_from(hunk.old_count)
                    .map_err(|_| format!("{label}: the patch count overflows."))?,
            )
            .ok_or_else(|| format!("{label}: the patch count overflows."))?;
        if end > base.len() {
            return Err(format!(
                "{label}: the patch reaches past the end of the file."
            ));
        }
        let mut cursor = start;
        for line in &hunk.lines {
            match line.as_bytes().first() {
                Some(b' ') | Some(b'-') => {
                    if base[cursor].as_str() != &line[1..] {
                        return Err(format!(
                            "{label}: the patch conflicts with the new baseline."
                        ));
                    }
                    cursor += 1;
                }
                _ => {}
            }
        }
    }
    Ok(())
}

/// M7.4 baseline refresh validation for one named branch.
///
/// Read-only and local only: the approved baseline must still exist in the
/// enrolled checkout, the branch tip must be a fast-forward of it (a force
/// move or a diverged branch stops for review), every variant patch must
/// still apply to the new base without a checkout, and the original shared
/// budget must still fit two confirmations per contender inside the original
/// deadline. A branch that has not moved is a valid refresh of the same
/// base. Returns the new baseline only when every check passes; the parent
/// owns advance approval, the policy fingerprint and persistence.
pub(super) fn refresh(
    directory: &str,
    exp: &Experiment,
    attempts: &[Value],
    branch: &str,
) -> Result<Value, String> {
    let approved = match &exp.contract {
        Some(contract) => {
            serde_json::to_value(contract).map_err(|error| format!("Approved contract: {error}"))?
        }
        None => return Err("Approval required.".into()),
    };
    let previous = field(&approved, "baseline")?;
    if !full_oid(previous) {
        return Err("The approved baseline is not a full commit hash.".into());
    }
    let current = head(directory, branch)?;
    // The approved baseline must still exist locally: refresh never fetches.
    let present = git(
        directory,
        &["rev-parse", "--verify", &format!("{previous}^{{commit}}")],
    )
    .map(|output| output.status.success())?;
    if !present {
        return Err("The approved baseline is no longer present in the local checkout.".into());
    }
    // Fast-forward only: the approved baseline must be an ancestor of the tip.
    let ancestor = git(
        directory,
        &["merge-base", "--is-ancestor", previous, &current],
    )?;
    match ancestor.status.code() {
        Some(0) => {}
        Some(1) => {
            return Err(format!(
                "Branch {branch} is no longer a fast-forward of the approved baseline. A force move or a diverged branch requires review."
            ));
        }
        _ => return Err(git_failure(&ancestor)),
    }
    // Every contender must be recheckable: its exact patch must still apply
    // to the new base, read from Git objects only.
    let mut variants = vec![];
    for (name, variant) in &exp.variants {
        let snapshot = variant
            .snapshots
            .last()
            .ok_or_else(|| format!("Variant {name} has no revision to recheck."))?;
        let label = format!("Variant {name}");
        for file in parse_patch(&snapshot.patch).map_err(|error| format!("{label}: {error}"))? {
            let path = file
                .old_path
                .as_deref()
                .or(file.new_path.as_deref())
                .ok_or_else(|| format!("{label}: the patch has no file path."))?;
            let content = baseline_file(directory, &current, path)
                .map_err(|error| format!("{label}: {error}"))?;
            match (&file.old_path, content) {
                (None, Some(_)) => {
                    return Err(format!(
                        "{label}: the new baseline already has {path}, so the patch conflicts."
                    ));
                }
                (Some(_), None) => {
                    return Err(format!(
                        "{label}: the new baseline does not have {path}, so the patch conflicts."
                    ));
                }
                (None, None) => {}
                (Some(_), Some(text)) => {
                    let base: Vec<String> = text.lines().map(str::to_string).collect();
                    check_hunks(&file.hunks, &base, &label)?;
                }
            }
        }
        variants.push(json!({"variant": name, "revision": snapshot.revision}));
    }
    // The card lease serializes all confirmations, even across variants.
    let gpu_seconds = approved["gpu_seconds"]
        .as_u64()
        .ok_or("Invalid approved contract.")?;
    let max_gpu_seconds = approved["max_gpu_seconds"]
        .as_u64()
        .ok_or("Invalid approved contract.")?;
    let max_attempts = approved["max_attempts"]
        .as_u64()
        .ok_or("Invalid approved contract.")?;
    let deadline = approved["deadline"]
        .as_i64()
        .ok_or("Invalid approved contract.")?;
    let mut spent = 0u64;
    for entry in attempts {
        spent = spent
            .checked_add(
                entry["gpu_seconds"]
                    .as_u64()
                    .ok_or("An attempt has no recorded runtime.")?,
            )
            .ok_or("Attempt budget overflow.")?;
    }
    let recheck = variants
        .len()
        .checked_mul(2)
        .ok_or("Too many contenders.")?;
    let used = attempts.len();
    if u64::try_from(used)
        .map_err(|_| "Too many recorded attempts.")?
        .saturating_add(u64::try_from(recheck).map_err(|_| "Too many variants.")?)
        > max_attempts
    {
        return Err(
            "The shared budget cannot recheck every contender: the attempt limit is exhausted."
                .into(),
        );
    }
    if spent
        .checked_add(gpu_seconds.saturating_mul(recheck as u64))
        .ok_or("GPU budget overflow.")?
        > max_gpu_seconds
    {
        return Err(
            "The shared budget cannot recheck every contender: the GPU seconds are exhausted."
                .into(),
        );
    }
    if Utc::now().timestamp().saturating_add(
        i64::try_from(gpu_seconds.saturating_mul(recheck as u64)).unwrap_or(i64::MAX),
    ) > deadline
    {
        return Err("The original deadline cannot fit a recheck.".into());
    }
    Ok(json!({
        "baseline": current,
        "previous": previous,
        "branch": branch,
        "variants": variants,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    const BASE: &str = "0100cf37fd5c5207f4bd8feb5bab083540c6a755";
    const PIN: &str = "c0ffee0000000000000000000000000000000000000000000000000000000000";
    const PATCH: &str = "--- a/k.loom\n+++ b/k.loom\n@@ -1 +1 @@\n-a\n+b\n";

    fn revision_of(patch: &str) -> String {
        Sha256::digest(patch.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    /// A fixed far-future deadline keeps every fixture byte-identical; the
    /// expired-budget case lowers it explicitly.
    fn contract(baseline: &str) -> Value {
        json!({"baseline": baseline, "worker": "frame", "workload": "rmsnorm",
            "verifier": "loom", "edit_paths": ["k.loom"], "model": "fixture",
            "tools": ["measure"], "gpu_seconds": 10, "max_gpu_seconds": 10_000,
            "max_attempts": 40, "deadline": 4102444800i64,
            "model_budget_micros": 1000})
    }

    fn experiment(contract: Option<Value>, variants: &[(&str, &str)]) -> Experiment {
        let mut exp = Experiment {
            hypothesis: "Reduce latency".into(),
            ..Default::default()
        };
        exp.contract = contract.map(|value| serde_json::from_value(value).unwrap());
        exp.worker_pin = Some(PIN.into());
        for (name, patch) in variants {
            exp.variants.insert(
                (*name).to_string(),
                Variant {
                    author: "owner".into(),
                    snapshots: vec![Snapshot {
                        revision: revision_of(patch),
                        patch: (*patch).to_string(),
                    }],
                },
            );
        }
        exp
    }

    /// A stored attempt contract: the approved fields plus the bindings the
    /// controller injects at reservation.
    fn stored_contract(approved: &Value, pin: Option<&str>, agent_task: bool) -> Value {
        let mut value = approved.clone();
        value["handbook"] = json!("snapshot");
        value["worker_pin"] = json!(pin.unwrap_or(PIN));
        if agent_task {
            value["agent_task"] = json!("task-1");
            value["approved_deadline"] = value["deadline"].clone();
            value["deadline"] = json!(Utc::now().timestamp() + 60);
        }
        value
    }

    fn session(id: &str, variant: &str, revision: &str, target: f64, guards: [f64; 3]) -> Value {
        json!({"valid": true, "session_pass": true, "control": false, "state":"completed",
            "replayed": false, "reconciled": false, "cancelled": false,
            "attempt_id": id, "job_id": id, "variant": variant, "revision": revision,
            "timings": {"1x2304": {"ratio": target, "ranges_separated": true, "passed": true},
                "1x37": {"ratio": guards[0]}, "2x2304": {"ratio": guards[1]},
                "3x2304": {"ratio": guards[2]}},
            "guards": {"1x37": {"ratio": guards[0],"passed":true}, "2x2304": {"ratio": guards[1],"passed":true},
                "3x2304": {"ratio": guards[2],"passed":true}}})
    }

    fn attempt(
        id: &str,
        variant: &str,
        revision: &str,
        patch: &str,
        approved: &Value,
        result: Value,
    ) -> Value {
        json!({"id": id, "project": "kernels", "card": "card-1", "variant": variant,
            "revision": revision, "patch": patch,
            "contract": stored_contract(approved, Some(PIN), false),
            "key": format!("key-{id}"), "actor": "owner", "state": "completed",
            "gpu_seconds": 10, "cancel_requested": false, "result": result})
    }

    fn qualified(id: &str, variant: &str, revision: &str, target: f64, guards: [f64; 3]) -> Value {
        let approved = contract(BASE);
        attempt(
            id,
            variant,
            revision,
            PATCH,
            &approved,
            session(id, variant, revision, target, guards),
        )
    }

    fn assert_fraction(actual: &Value, expected: f64) {
        let value = actual
            .as_f64()
            .unwrap_or_else(|| panic!("not a number: {actual}"));
        assert!(
            (value - expected).abs() < 1e-12,
            "expected a fraction near {expected}, got {value}"
        );
    }

    #[test]
    fn two_independent_confirmations_rank_one_winner() {
        let revision = revision_of(PATCH);
        let approved = contract(BASE);
        let exp = experiment(Some(approved.clone()), &[("alpha", PATCH)]);
        let attempts = vec![
            qualified("id-1", "alpha", &revision, 0.75, [1.0, 1.0, 1.0]),
            qualified("id-2", "alpha", &revision, 0.80, [1.02, 1.0, 0.99]),
        ];
        let ranked = rank(&exp, &attempts).unwrap();
        assert_eq!(ranked["winner"]["variant"], "alpha");
        assert_eq!(ranked["winner"]["revision"], revision);
        assert_eq!(ranked["winner"]["baseline"], BASE);
        assert_eq!(ranked["winner"]["attempts"], json!(["id-1", "id-2"]));
        // The weaker session decides: 1 - 0.80, as a fraction, not 20 percent.
        assert_fraction(&ranked["winner"]["weaker_improvement"], 0.20);
        // The worst guard slowdown across both sessions: 1.02 - 1.
        assert_fraction(&ranked["winner"]["worst_guard_regression"], 0.02);
        assert!(ranked["contenders"].as_array().unwrap().is_empty());
        assert!(ranked["pending"].as_array().unwrap().is_empty());
    }

    #[test]
    fn refreshed_search_needs_current_evidence_for_every_contender() {
        let revision = revision_of(PATCH);
        let mut exp = experiment(Some(contract(BASE)), &[("one", PATCH), ("two", PATCH)]);
        exp.refreshed = true;
        let mut attempts = vec![
            qualified("1", "one", &revision, 0.8, [1.0; 3]),
            qualified("2", "one", &revision, 0.82, [1.0; 3]),
        ];
        let mut old = qualified("3", "two", &revision, 0.8, [1.0; 3]);
        old["contract"]["baseline"] = json!("0".repeat(40));
        old["result"]["session_pass"] = json!(false);
        attempts.push(old);
        assert_eq!(
            rank(&exp, &attempts).unwrap()["needs_recheck"],
            json!(["two"])
        );
        attempts[2]["contract"]["baseline"] = json!(BASE);
        assert_eq!(rank(&exp, &attempts).unwrap()["needs_recheck"], json!([]));
    }

    #[test]
    fn one_confirmation_and_every_disqualifier_stay_pending() {
        let revision = revision_of(PATCH);
        let approved = contract(BASE);
        let exp = experiment(Some(approved.clone()), &[("alpha", PATCH)]);
        let good = || qualified("id-1", "alpha", &revision, 0.75, [1.0, 1.0, 1.0]);

        // One confirmation is not a winner.
        let ranked = rank(&exp, &[good()]).unwrap();
        assert_eq!(ranked["winner"], Value::Null);
        assert_eq!(
            ranked["pending"][0],
            json!({"variant": "alpha", "confirmations": 1})
        );

        // The same attempt listed twice never counts twice.
        let ranked = rank(&exp, &[good(), good()]).unwrap();
        assert_eq!(ranked["winner"], Value::Null);

        // Every disqualifier, applied to the second confirmation, leaves the
        // variant pending.
        let stale = revision_of(&PATCH.replace("+b", "+c"));
        let mut cases: Vec<(String, Value)> = vec![];
        let mut contradictory = qualified("id-2", "alpha", &revision, 1.2, [1.0, 1.0, 1.0]);
        cases.push(("regression marked passing".into(), contradictory.clone()));
        contradictory["result"]["timings"]["1x2304"]["ratio"] = json!(0.87);
        contradictory["result"]["guards"]["1x37"]["ratio"] = json!(1.10);
        cases.push(("guard regression marked passing".into(), contradictory));
        let mut invalid = good();
        invalid["result"]["valid"] = json!(false);
        cases.push(("invalid".into(), invalid));
        let mut failed = good();
        failed["id"] = json!("id-2");
        failed["result"]["attempt_id"] = json!("id-2");
        failed["result"]["job_id"] = json!("id-2");
        failed["result"]["session_pass"] = json!(false);
        cases.push(("failed session".into(), failed));
        let mut control = good();
        control["id"] = json!("id-2");
        control["result"]["attempt_id"] = json!("id-2");
        control["result"]["job_id"] = json!("id-2");
        control["result"]["control"] = json!(true);
        cases.push(("control session".into(), control));
        let mut replayed = good();
        replayed["id"] = json!("id-2");
        replayed["result"]["attempt_id"] = json!("id-2");
        replayed["result"]["job_id"] = json!("id-2");
        replayed["result"]["replayed"] = json!(true);
        cases.push(("replayed evidence".into(), replayed));
        let mut profile = good();
        profile["id"] = json!("id-2");
        profile["result"]["attempt_id"] = json!("id-2");
        profile["result"]["job_id"] = json!("id-2");
        profile["result"]["qualifying"] = json!(false);
        cases.push(("profile run".into(), profile));
        let mut stale_attempt = good();
        stale_attempt["id"] = json!("id-2");
        stale_attempt["revision"] = json!(stale);
        stale_attempt["patch"] = json!(PATCH.replace("+b", "+c"));
        stale_attempt["result"]["attempt_id"] = json!("id-2");
        stale_attempt["result"]["job_id"] = json!("id-2");
        stale_attempt["result"]["revision"] = json!(stale);
        cases.push(("stale revision".into(), stale_attempt));
        let mut other_contract = good();
        other_contract["id"] = json!("id-2");
        other_contract["result"]["attempt_id"] = json!("id-2");
        other_contract["result"]["job_id"] = json!("id-2");
        other_contract["contract"]["baseline"] = json!("d".repeat(40));
        cases.push(("changed contract".into(), other_contract));
        let mut other_pin = good();
        other_pin["id"] = json!("id-2");
        other_pin["result"]["attempt_id"] = json!("id-2");
        other_pin["result"]["job_id"] = json!("id-2");
        other_pin["contract"]["worker_pin"] = json!("d".repeat(64));
        cases.push(("rotated worker".into(), other_pin));
        let mut lost_pin = good();
        lost_pin["id"] = json!("id-2");
        lost_pin["result"]["attempt_id"] = json!("id-2");
        lost_pin["result"]["job_id"] = json!("id-2");
        lost_pin["contract"]
            .as_object_mut()
            .unwrap()
            .remove("worker_pin");
        cases.push(("missing worker pin".into(), lost_pin));
        let mut running = good();
        running["id"] = json!("id-2");
        running["result"]["attempt_id"] = json!("id-2");
        running["result"]["job_id"] = json!("id-2");
        running["state"] = json!("started");
        cases.push(("unfinished attempt".into(), running));
        let mut mismatched = good();
        mismatched["id"] = json!("id-2");
        mismatched["result"]["job_id"] = json!("id-9");
        cases.push(("mismatched evidence".into(), mismatched));
        let mut ghost = good();
        ghost["id"] = json!("id-2");
        ghost["result"]["attempt_id"] = json!("id-2");
        ghost["result"]["job_id"] = json!("id-2");
        ghost["variant"] = json!("ghost");
        ghost["result"]["variant"] = json!("ghost");
        cases.push(("unknown variant".into(), ghost));
        for (name, second) in cases {
            let ranked = rank(&exp, &[good(), second]).unwrap();
            assert_eq!(
                ranked["winner"],
                Value::Null,
                "the {name} attempt must never confirm a winner"
            );
            assert_eq!(ranked["pending"][0]["confirmations"], 1, "{name}");
        }
    }

    #[test]
    fn ranking_prefers_gain_then_guards_then_name() {
        let revision = revision_of(PATCH);
        let approved = contract(BASE);
        let exp = experiment(Some(approved.clone()), &[("zeta", PATCH), ("alpha", PATCH)]);
        // zeta's weaker session is still far better than alpha's best, so the
        // gain decides and the name does not.
        let attempts = vec![
            qualified("a-1", "zeta", &revision, 0.70, [1.0, 1.0, 1.0]),
            qualified("a-2", "zeta", &revision, 0.72, [1.0, 1.0, 1.0]),
            qualified("b-1", "alpha", &revision, 0.90, [1.0, 1.0, 1.0]),
            qualified("b-2", "alpha", &revision, 0.95, [1.0, 1.0, 1.0]),
        ];
        let ranked = rank(&exp, &attempts).unwrap();
        assert_eq!(ranked["winner"]["variant"], "zeta");
        assert_fraction(&ranked["winner"]["weaker_improvement"], 0.28);
        assert_eq!(ranked["contenders"][0]["variant"], "alpha");

        // Equal weaker gain: the lower guard regression ranks first, even
        // when the worse guard belongs to the alphabetically later name.
        let exp = experiment(
            Some(approved.clone()),
            &[("charlie", PATCH), ("bravo", PATCH)],
        );
        let attempts = vec![
            qualified("c-1", "charlie", &revision, 0.80, [1.03, 1.0, 1.0]),
            qualified("c-2", "charlie", &revision, 0.80, [1.0, 1.0, 1.0]),
            qualified("d-1", "bravo", &revision, 0.80, [1.01, 1.0, 1.0]),
            qualified("d-2", "bravo", &revision, 0.80, [1.0, 1.0, 1.0]),
        ];
        let ranked = rank(&exp, &attempts).unwrap();
        assert_eq!(ranked["winner"]["variant"], "bravo");
        assert_fraction(&ranked["winner"]["worst_guard_regression"], 0.01);
        assert_eq!(ranked["contenders"][0]["variant"], "charlie");
        assert_fraction(&ranked["contenders"][0]["worst_guard_regression"], 0.03);

        // Fully equal: the stable candidate ID decides.
        let exp = experiment(Some(approved.clone()), &[("bbb", PATCH), ("aaa", PATCH)]);
        let attempts = vec![
            qualified("e-1", "bbb", &revision, 0.80, [1.0, 1.0, 1.0]),
            qualified("e-2", "bbb", &revision, 0.80, [1.0, 1.0, 1.0]),
            qualified("f-1", "aaa", &revision, 0.80, [1.0, 1.0, 1.0]),
            qualified("f-2", "aaa", &revision, 0.80, [1.0, 1.0, 1.0]),
        ];
        let ranked = rank(&exp, &attempts).unwrap();
        assert_eq!(ranked["winner"]["variant"], "aaa");
        assert_eq!(ranked["contenders"][0]["variant"], "bbb");
    }

    #[test]
    fn agent_task_and_handbook_bindings_do_not_break_the_contract_check() {
        let revision = revision_of(PATCH);
        let approved = contract(BASE);
        let exp = experiment(Some(approved.clone()), &[("alpha", PATCH)]);
        let mut first = qualified("id-1", "alpha", &revision, 0.75, [1.0, 1.0, 1.0]);
        // A plain measurement carries the handbook snapshot only.
        let second = attempt(
            "id-2",
            "alpha",
            &revision,
            PATCH,
            &approved,
            session("id-2", "alpha", &revision, 0.80, [1.0, 1.0, 1.0]),
        );
        let mut second = second;
        second["contract"] = stored_contract(&approved, Some(PIN), true);
        let ranked = rank(&exp, &[first.clone(), second]).unwrap();
        assert_eq!(ranked["winner"]["variant"], "alpha");
        // An attempt without the approval binding never qualifies.
        first["contract"]
            .as_object_mut()
            .unwrap()
            .remove("worker_pin");
        let ranked = rank(&exp, &[first]).unwrap();
        assert_eq!(ranked["winner"], Value::Null);
    }

    #[test]
    fn no_approval_never_ranks_a_winner() {
        let revision = revision_of(PATCH);
        let exp = experiment(None, &[("alpha", PATCH)]);
        let attempts = vec![qualified("id-1", "alpha", &revision, 0.75, [1.0; 3])];
        let ranked = rank(&exp, &attempts).unwrap();
        assert_eq!(ranked["winner"], Value::Null);
        assert_eq!(ranked["pending"][0]["confirmations"], 0);
    }

    // ------------------------------------------------------- git fixtures

    fn setup(dir: &Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .args([
                "-c",
                "user.name=Entropy",
                "-c",
                "user.email=entropy@localhost",
            ])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn oid(dir: &Path, rev: &str) -> String {
        let output = std::process::Command::new("git")
            .args(["rev-parse", rev])
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }

    fn repo() -> PathBuf {
        let root = crate::types::scratch_root();
        std::fs::create_dir_all(&root).unwrap();
        let dir = root.join(format!("selection-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        setup(&dir, &["init", "-q", "--initial-branch=main"]);
        std::fs::write(dir.join("k.loom"), "alpha\nbravo\ncharlie\n").unwrap();
        std::fs::write(dir.join("other.txt"), "one\n").unwrap();
        setup(&dir, &["add", "-A"]);
        setup(&dir, &["commit", "-q", "-m", "baseline"]);
        setup(&dir, &["branch", "work"]);
        dir
    }

    /// Move the enrolled work branch forward with a commit on main, so the
    /// checkout and its worktree never change during the test.
    fn advance(dir: &Path) -> String {
        std::fs::write(dir.join("other.txt"), "one\ntwo\n").unwrap();
        setup(dir, &["add", "-A"]);
        setup(dir, &["commit", "-q", "-m", "advance"]);
        let tip = oid(dir, "HEAD");
        setup(dir, &["branch", "-f", "work", &tip]);
        tip
    }

    /// A patch that touches the kernel file with context on all sides.
    const KERNEL_PATCH: &str =
        "--- a/k.loom\n+++ b/k.loom\n@@ -1,3 +1,3 @@\n alpha\n-bravo\n+bravest\n charlie\n";

    fn kernel_experiment(baseline: &str) -> Experiment {
        let approved = contract(baseline);
        experiment(Some(approved), &[("one", KERNEL_PATCH)])
    }

    #[test]
    fn head_resolves_a_named_branch_and_refuses_others() {
        let dir = repo();
        let base = oid(&dir, "main");
        setup(&dir, &["checkout", "-q", "work"]);
        assert_eq!(head(dir.to_str().unwrap(), "work").unwrap(), base);
        assert!(head(dir.to_str().unwrap(), "missing").is_err());
        assert!(head(dir.to_str().unwrap(), "").is_err());
        assert!(head(dir.to_str().unwrap(), "bad\nname").is_err());
        assert!(head(dir.to_str().unwrap(), "work^{commit}").is_err());
        // A plain folder is not an enrolled checkout.
        let plain =
            crate::types::scratch_root().join(format!("selection-plain-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&plain).unwrap();
        assert!(head(plain.to_str().unwrap(), "work").is_err());
    }

    #[test]
    fn refresh_accepts_a_fast_forward_and_never_writes_the_checkout() {
        let dir = repo();
        let base = oid(&dir, "main");
        let tip = advance(&dir);
        setup(&dir, &["checkout", "-q", "work"]);
        let index = std::fs::read(dir.join(".git/index")).unwrap();
        let result = refresh(
            dir.to_str().unwrap(),
            &kernel_experiment(&base),
            &[],
            "work",
        )
        .unwrap();
        assert_eq!(result["baseline"], tip);
        assert_eq!(result["previous"], base);
        assert_eq!(result["branch"], "work");
        assert_eq!(
            result["variants"],
            json!([{"variant": "one", "revision": revision_of(KERNEL_PATCH)}])
        );
        // Read-only: HEAD, the worktree and the index are untouched.
        assert_eq!(oid(&dir, "HEAD"), tip);
        assert_eq!(
            std::fs::read(dir.join("k.loom")).unwrap(),
            b"alpha\nbravo\ncharlie\n"
        );
        assert_eq!(std::fs::read(dir.join(".git/index")).unwrap(), index);
    }

    #[test]
    fn refresh_rejects_force_moves_and_missing_baselines() {
        let dir = repo();
        let base = oid(&dir, "main");
        // An unrelated branch: the baseline is not an ancestor.
        setup(&dir, &["checkout", "-q", "--orphan", "side"]);
        setup(&dir, &["commit", "-q", "--allow-empty", "-m", "side"]);
        let side = oid(&dir, "HEAD");
        setup(&dir, &["update-ref", "refs/heads/work", &side]);
        let error = refresh(
            dir.to_str().unwrap(),
            &kernel_experiment(&base),
            &[],
            "work",
        )
        .unwrap_err();
        assert!(error.contains("force move"), "{error}");
        // A baseline that the local checkout never had.
        let absent = "e".repeat(40);
        let error = refresh(
            dir.to_str().unwrap(),
            &kernel_experiment(&absent),
            &[],
            "work",
        )
        .unwrap_err();
        assert!(error.contains("no longer present"), "{error}");
    }

    #[test]
    fn refresh_rejects_a_patch_that_conflicts_with_the_new_baseline() {
        let dir = repo();
        let base = oid(&dir, "main");
        // The new baseline changes a context line the patch must match.
        std::fs::write(dir.join("k.loom"), "alpha\nbravo\nCHARLIE\n").unwrap();
        setup(&dir, &["add", "-A"]);
        setup(&dir, &["commit", "-q", "-m", "conflict"]);
        let tip = oid(&dir, "main");
        setup(&dir, &["branch", "-f", "work", &tip]);
        let error = refresh(
            dir.to_str().unwrap(),
            &kernel_experiment(&base),
            &[],
            "work",
        )
        .unwrap_err();
        assert!(error.contains("conflicts"), "{error}");
        // A deleted file also conflicts, and a new-file variant is fine.
        let exp = {
            let approved = contract(&base);
            let mut exp = experiment(Some(approved), &[("one", KERNEL_PATCH)]);
            let created = "--- /dev/null\n+++ b/new.loom\n@@ -0,0 +1,1 @@\n+fresh\n";
            exp.variants.insert(
                "two".into(),
                Variant {
                    author: "owner".into(),
                    snapshots: vec![Snapshot {
                        revision: revision_of(created),
                        patch: created.into(),
                    }],
                },
            );
            exp
        };
        // Restore the kernel file so only the deleted-file rule is under test.
        std::fs::write(dir.join("k.loom"), "alpha\nbravo\ncharlie\n").unwrap();
        setup(&dir, &["add", "-A"]);
        setup(&dir, &["commit", "-q", "-m", "restore"]);
        let tip = oid(&dir, "main");
        setup(&dir, &["branch", "-f", "work", &tip]);
        let result = refresh(dir.to_str().unwrap(), &exp, &[], "work").unwrap();
        assert_eq!(result["variants"].as_array().unwrap().len(), 2);
        // Now delete the file the patch needs.
        std::fs::remove_file(dir.join("k.loom")).unwrap();
        setup(&dir, &["add", "-A"]);
        setup(&dir, &["commit", "-q", "-m", "remove"]);
        let tip = oid(&dir, "main");
        setup(&dir, &["branch", "-f", "work", &tip]);
        let error = refresh(dir.to_str().unwrap(), &exp, &[], "work").unwrap_err();
        assert!(error.contains("does not have"), "{error}");
    }

    #[test]
    fn refresh_rejects_insufficient_shared_budget() {
        let dir = repo();
        let base = oid(&dir, "main");
        let tip = advance(&dir);
        setup(&dir, &["checkout", "-q", "work"]);
        let directory = dir.to_str().unwrap();
        // The attempt limit is already spent by the recorded history.
        let approved = contract(&base);
        let attempts = vec![attempt(
            "id-1",
            "one",
            &revision_of(KERNEL_PATCH),
            KERNEL_PATCH,
            &approved,
            json!({"valid": true}),
        )];
        let exhausted = {
            let mut value = approved.clone();
            value["max_attempts"] = json!(1);
            experiment(Some(value), &[("one", KERNEL_PATCH)])
        };
        let error = refresh(directory, &exhausted, &attempts, "work").unwrap_err();
        assert!(error.contains("attempt limit"), "{error}");
        let mut short = approved.clone();
        short["max_attempts"] = json!(2);
        assert!(
            refresh(
                directory,
                &experiment(Some(short), &[("one", KERNEL_PATCH)]),
                &attempts,
                "work"
            )
            .is_err(),
            "one remaining attempt cannot confirm a winner twice"
        );
        // The GPU seconds cannot fit one recheck per contender.
        let tight = {
            let mut value = approved.clone();
            value["max_gpu_seconds"] = json!(15);
            experiment(Some(value), &[("one", KERNEL_PATCH)])
        };
        let error = refresh(directory, &tight, &attempts, "work").unwrap_err();
        assert!(error.contains("GPU seconds"), "{error}");
        // The original deadline cannot fit a recheck.
        let expired = {
            let mut value = approved.clone();
            value["deadline"] = json!(Utc::now().timestamp() - 1);
            experiment(Some(value), &[("one", KERNEL_PATCH)])
        };
        let error = refresh(directory, &expired, &attempts, "work").unwrap_err();
        assert!(error.contains("deadline"), "{error}");
        // An approval is required before any refresh.
        let error = refresh(
            directory,
            &experiment(None, &[("one", KERNEL_PATCH)]),
            &[],
            "work",
        )
        .unwrap_err();
        assert!(error.contains("Approval"), "{error}");
        assert_eq!(tip, oid(&dir, "main"));
    }

    /// The parent reads the enrolled directory in its transaction; verify the
    /// enrolled project location feeds the same read-only checks.
    #[test]
    fn refresh_uses_the_enrolled_project_directory() {
        let c = Controller::open_fixture(&Controller::scratch("selection-enrolled"), 1).unwrap();
        let project = c.board.create_project("kernels").unwrap();
        let dir = repo();
        let base = oid(&dir, "main");
        let tip = advance(&dir);
        let enrolled = c
            .board
            .set_project_location(&project.id, dir.to_str().unwrap(), None, Some("work"))
            .unwrap();
        let directory = enrolled.directory.as_deref().unwrap();
        let result = refresh(directory, &kernel_experiment(&base), &[], "work").unwrap();
        assert_eq!(result["baseline"], tip);
    }
}
