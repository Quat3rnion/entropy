use super::*;

// ---------------------------------------------------------------------------
// Git reconciliation
// ---------------------------------------------------------------------------

pub(super) const DIFF_LIMIT: usize = 64 * 1024;

pub(super) struct GitSnapshot {
    repository: bool,
    head: Option<String>,
    status: Option<String>,
}

pub(super) fn git_snapshot(checkout: &Path, sandbox: &crate::sandbox::Sandbox) -> GitSnapshot {
    let head =
        git_run(checkout, sandbox, &["rev-parse", "HEAD"]).map(|output| output.trim().to_string());
    match git_run(
        checkout,
        sandbox,
        &["status", "--porcelain", "--ignore-submodules=all"],
    ) {
        Some(status) => GitSnapshot {
            repository: true,
            head,
            status: Some(status),
        },
        None => GitSnapshot {
            repository: false,
            head: None,
            status: None,
        },
    }
}

pub(super) fn git_run(
    checkout: &Path,
    sandbox: &crate::sandbox::Sandbox,
    args: &[&str],
) -> Option<String> {
    // Repository configuration can invoke programs. Inspect inside the same
    // confinement, with a read-only checkout and no registration credentials.
    let mut reader = sandbox.clone();
    reader.acp_home_session = None;
    reader.read_only = true;
    reader.resources = None;
    reader.resource_permit = None;
    let output = reader
        .output(
            checkout,
            "git",
            [
                "--no-optional-locks",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.hooksPath=/dev/null",
            ]
            .into_iter()
            .chain(args.iter().copied()),
        )
        .ok()?
        .output;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

pub(super) fn reconcile(
    checkout: &Path,
    before: &GitSnapshot,
    sandbox: &crate::sandbox::Sandbox,
    secrets: &redact::Secrets,
) -> GitReconciliation {
    let after = git_snapshot(checkout, sandbox);
    if !after.repository {
        return GitReconciliation {
            repository: false,
            note: Some("Git status is unavailable in this checkout.".to_string()),
            ..Default::default()
        };
    }
    let mut diff = git_run(
        checkout,
        sandbox,
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=all",
            "--no-color",
            before.head.as_deref().unwrap_or("HEAD"),
        ],
    )
    .unwrap_or_default();
    // Before the cut, so that no part of a value stays at the end.
    diff = secrets.text(&diff);
    let diff_truncated = diff.len() > DIFF_LIMIT;
    diff.truncate(diff.floor_char_boundary(DIFF_LIMIT.min(diff.len())));
    GitReconciliation {
        repository: true,
        head_before: before.head.clone(),
        head_after: after.head.clone(),
        changed_files: changed_files(after.status.as_deref().unwrap_or_default())
            .iter()
            .map(|path| secrets.text(path))
            .collect(),
        diff,
        diff_truncated,
        note: before
            .status
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(|_| {
                "The checkout already had changes before this turn. The diff includes them.".into()
            }),
    }
}

pub(super) fn changed_files(status: &str) -> Vec<String> {
    let mut files: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for line in status.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            continue;
        }
        // Porcelain v1: two status columns, a space, then the path. Renames
        // read "old -> new"; the new path is the attributed one.
        let path = line
            .get(3..)
            .unwrap_or(line)
            .rsplit(" -> ")
            .next()
            .unwrap_or(line)
            .trim()
            .trim_matches('"');
        if !path.is_empty() {
            files.insert(path.to_string());
        }
    }
    files.into_iter().collect()
}
