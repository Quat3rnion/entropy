//! Clean verifier: reconstruct only this card's patch, run the regression on
//! the base revision and then on the candidate, and name each revision tested.

use crate::attribution::Delta;
use crate::fixture::DisposableRepo;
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
}

fn run(dir: &PathBuf, command: &str) -> CheckOutcome {
    // A per-checkout cargo target dir keeps artifacts from one verification
    // from satisfying another's fingerprints (same package name, shared
    // target dir => cargo skips compilation and stale binaries pass).
    let target = dir.join(".verify-target");
    let out = std::process::Command::new("sh")
        .args(["-c", command])
        .current_dir(dir)
        .env("CARGO_TARGET_DIR", &target)
        .output();
    match out {
        Ok(out) if out.status.success() => CheckOutcome::Passed,
        Ok(_) => CheckOutcome::Failed,
        Err(_) => CheckOutcome::NotRun,
    }
}

fn checkout(repo: &DisposableRepo, label: &str) -> PathBuf {
    let path = crate::types::scratch_root().join(format!("{label}-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&path).expect("checkout dir");
    repo.git_ok(&[
        "worktree",
        "add",
        "--detach",
        path.to_str().unwrap(),
        "HEAD",
    ]);
    path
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
    let base_dir = checkout(repo, "verify-base");
    let candidate_dir = checkout(repo, "verify-candidate");
    let base_revision = repo.head();
    let base = run(&base_dir, regression_command);

    for delta in deltas {
        let target = candidate_dir.join(&delta.path);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(&target, &delta.after).map_err(|e| e.to_string())?;
    }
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
    let candidate = run(&candidate_dir, regression_command);
    let shared_tree = run(&repo.root, regression_command);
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
    };

    for dir in [&base_dir, &candidate_dir] {
        repo.git_ok(&["worktree", "remove", "--force", dir.to_str().unwrap()]);
        let _ = std::fs::remove_dir_all(dir);
    }
    Ok(result)
}
