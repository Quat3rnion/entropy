//! Clean verifier: reconstruct only this card's patch, run the regression on
//! the base revision and then on the candidate, and name each revision tested.

use crate::attribution::Delta;
use crate::fixture::DisposableRepo;
use crate::sandbox::Sandbox;
use crate::types::Revision;
use crate::workspace::Workspace;
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckOutcome {
    NotRun,
    Failed,
    Passed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verification {
    pub card_id: String,
    pub base_revision: Revision,
    pub candidate_revision: Revision,
    pub regression_command: String,
    pub base: CheckOutcome,
    pub candidate: CheckOutcome,
    pub shared_tree: CheckOutcome,
    pub dirty_false_positive: bool,
    pub sandbox_notices: Vec<String>,
}

#[derive(Default)]
pub(crate) struct FailedExcerpts {
    pub base: String,
    pub candidate: String,
}

fn run(
    dir: &std::path::Path,
    command: &str,
    sandbox: &Sandbox,
    notices: &mut Vec<String>,
) -> (CheckOutcome, String) {
    // A per-checkout cargo target dir keeps artifacts from one verification
    // from satisfying another's fingerprints (same package name, shared
    // target dir => cargo skips compilation and stale binaries pass).
    let script = format!("exec 2>&1\n{command}");
    match sandbox.run(dir, "sh", &["-c", &script], &[], None, ".verify-target") {
        Ok(out) => {
            if let Some(reason) = out.unconfined {
                notices.push(format!("unconfined: {reason}"));
            }
            if out.output.status.success() {
                (CheckOutcome::Passed, String::new())
            } else {
                let stdout = String::from_utf8_lossy(&out.output.stdout);
                let stderr = String::from_utf8_lossy(&out.output.stderr);
                (
                    CheckOutcome::Failed,
                    output_tail(&format!("{stdout}\n{stderr}")),
                )
            }
        }
        Err(err) => {
            let excerpt = output_tail(&err);
            notices.push(excerpt.clone());
            (CheckOutcome::NotRun, excerpt)
        }
    }
}

fn output_tail(text: &str) -> String {
    let safe = crate::traces::TraceStore::redact(text);
    let safe = safe.trim_end();
    let mut start = safe.len().saturating_sub(4096);
    if let Some((offset, _)) = safe.match_indices('\n').rev().nth(59) {
        start = start.max(offset + 1);
    }
    while !safe.is_char_boundary(start) {
        start += 1;
    }
    safe[start..].to_owned()
}

fn checkout(repo: &DisposableRepo, label: &str, revision: &str) -> Result<PathBuf, String> {
    let path = crate::types::scratch_root().join(format!("{label}-{}", Uuid::new_v4()));
    let output = repo.git(&[
        "worktree",
        "add",
        "--detach",
        path.to_str().unwrap(),
        revision,
    ]);
    if output.status.success() {
        Ok(path)
    } else {
        Err(format!(
            "create verifier checkout: {}",
            output_tail(&String::from_utf8_lossy(&output.stderr))
        ))
    }
}

/// Verify a card in two clean checkouts: the untouched base and the base plus
/// only that card's deltas. Also run the shared tree to expose false positives
/// caused by unrelated dirty changes.
pub fn verify(
    repo: &DisposableRepo,
    ws: &Workspace,
    card_id: &str,
    regression_command: &str,
) -> Result<Verification, String> {
    verify_with_deltas(repo, card_id, &ws.deltas_for(card_id), regression_command)
}

/// Verify from a durable delta list. This lets a fresh CLI process verify a
/// patch recorded by an earlier run without keeping the workspace in memory.
pub fn verify_with_deltas(
    repo: &DisposableRepo,
    card_id: &str,
    deltas: &[Delta],
    regression_command: &str,
) -> Result<Verification, String> {
    verify_with_evidence(
        repo,
        card_id,
        deltas,
        regression_command,
        &Sandbox::default(),
    )
    .map(|(proof, _)| proof)
}

pub(crate) fn verify_with_evidence(
    repo: &DisposableRepo,
    card_id: &str,
    deltas: &[Delta],
    regression_command: &str,
    sandbox: &Sandbox,
) -> Result<(Verification, FailedExcerpts), String> {
    let head = repo.git(&["rev-parse", "--verify", "HEAD"]);
    if !head.status.success() {
        return Err(format!(
            "resolve verifier base: {}",
            output_tail(&String::from_utf8_lossy(&head.stderr))
        ));
    }
    let base_revision = String::from_utf8_lossy(&head.stdout).trim().to_owned();
    let base_dir = checkout(repo, "verify-base", &base_revision)?;
    let mut sandbox_notices = Vec::new();
    let (base, base_output) = run(&base_dir, regression_command, sandbox, &mut sandbox_notices);
    remove_checkout(repo, &base_dir)?;
    let candidate_dir = checkout(repo, "verify-candidate", &base_revision)?;

    let checked = (|| -> Result<_, String> {
        for delta in deltas {
            let target = candidate_dir.join(&delta.path);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            std::fs::write(&target, &delta.after).map_err(|e| e.to_string())?;
        }
        Ok(run(
            &candidate_dir,
            regression_command,
            sandbox,
            &mut sandbox_notices,
        ))
    })();
    let cleanup = remove_checkout(repo, &candidate_dir);
    let (candidate, candidate_output) = checked?;
    cleanup?;
    let applied = deltas;
    let candidate_revision = if applied.is_empty() {
        base_revision.clone()
    } else {
        let mut ids: Vec<String> = applied.iter().map(|d| d.result_revision.clone()).collect();
        ids.sort();
        format!(
            "patch-{}",
            crate::types::revision_of(ids.join("").as_bytes())
        )
    };
    let (shared_tree, _) = run(
        &repo.root,
        regression_command,
        sandbox,
        &mut sandbox_notices,
    );
    // The per-checkout cargo target must not stay behind in the wrapped
    // project directory; the worktree checkouts are removed whole below.
    let _ = std::fs::remove_dir_all(repo.root.join(".verify-target"));

    let result = Verification {
        card_id: card_id.to_string(),
        base_revision,
        candidate_revision,
        regression_command: regression_command.to_string(),
        base,
        candidate,
        shared_tree,
        dirty_false_positive: shared_tree == CheckOutcome::Passed
            && candidate == CheckOutcome::Failed,
        sandbox_notices,
    };

    Ok((
        result,
        FailedExcerpts {
            base: base_output,
            candidate: candidate_output,
        },
    ))
}

fn remove_checkout(repo: &DisposableRepo, dir: &std::path::Path) -> Result<(), String> {
    let output = repo.git(&["worktree", "remove", "--force", dir.to_str().unwrap()]);
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "remove verifier checkout: {}",
            output_tail(&String::from_utf8_lossy(&output.stderr))
        ))
    }
}
