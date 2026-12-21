//! What the enrolled checkout does after the publisher observes a merge.
//!
//! The controller records the forge's target branch in its own ref. It moves
//! the local default branch only when that is a clean fast-forward.

use super::{Destination, ForgeError};
use crate::board::{Card, Project};
use crate::card_run_lifecycle::CheckoutGuard;
use crate::controller::Controller;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Command;

/// The controller-owned ref for one destination branch. `/` becomes `%`, which
/// no accepted branch name has, so two branches never make a path conflict.
pub(crate) fn reference(branch: &str) -> String {
    format!("refs/entropy/merged/{}", branch.replace('/', "%"))
}

/// The base for a new card worktree, when the merged ref is safe to use: the
/// local default branch is an ancestor of it, so no local commit is left out.
pub(crate) fn card_base(project: &Project, directory: &Path) -> Option<String> {
    let branch = project.default_branch.as_deref()?;
    let reference = reference(branch);
    let tip = commit(directory, &reference)?;
    Destination::from_project(project)?;
    let local = commit(directory, &format!("refs/heads/{branch}"))?;
    is_ancestor(directory, &local, &tip).then_some(reference)
}

impl Controller {
    /// Best effort, after the merge is durably recorded. It writes one card
    /// event and never fails the publication. The next merge is the retry.
    pub(crate) fn follow_merge(&self, card: &Card, dest: &Destination, merge_commit: &str) {
        let result = self.board.project(&card.project_id).map_err(text);
        let (kind, detail) = match result.and_then(|project| {
            let directory = self
                .workspace_root(&project)?
                .filter(|path| path.is_dir())
                .ok_or("The project has no enrolled directory.")?;
            Ok((project, directory))
        }) {
            Ok((project, directory)) => self.merged_event(&project, &directory, dest, merge_commit),
            Err(reason) => ("publish.base_fetch_failed", json!({ "reason": reason })),
        };
        let written = self.board.conn_for_events().map_err(text).and_then(|db| {
            db.execute(
                "INSERT INTO events (at, card_id, kind, detail) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![
                    chrono::Utc::now().to_rfc3339(),
                    card.id,
                    kind,
                    detail.to_string()
                ],
            )
            .map_err(text)
        });
        if let Err(error) = written {
            eprintln!("Could not record what happened to the enrolled checkout: {error}");
        }
    }

    fn merged_event(
        &self,
        project: &Project,
        directory: &Path,
        dest: &Destination,
        merge_commit: &str,
    ) -> (&'static str, Value) {
        let branch = &dest.target.branch;
        let reference = reference(branch);
        let recorded = self.record_merged(directory, dest, merge_commit, &reference);
        let next_base =
            || card_base(project, directory).unwrap_or_else(|| Self::local_card_base(directory));
        let mut detail = json!({"branch": branch, "ref": reference, "merge_commit": merge_commit});
        let tip = match recorded {
            Ok(tip) => tip,
            Err(reason) => {
                detail["reason"] = json!(crate::traces::TraceStore::redact(&reason));
                detail["new_cards_start_from"] = json!(next_base());
                return ("publish.base_fetch_failed", detail);
            }
        };
        detail["tip"] = json!(tip);
        match fast_forward(directory, branch, &tip) {
            Ok(action) => {
                detail["local_branch"] = json!(action);
                ("publish.base_updated", detail)
            }
            Err(reason) => {
                detail["reason"] = json!(reason);
                detail["new_cards_start_from"] = json!(next_base());
                ("publish.base_kept", detail)
            }
        }
    }

    /// Fetch the target branch and record it, only if it holds the merge commit.
    fn record_merged(
        &self,
        directory: &Path,
        dest: &Destination,
        merge_commit: &str,
        reference: &str,
    ) -> Result<String, String> {
        let forge = super::publisher(self, dest).map_err(text)?;
        let tip = forge
            .fetch_target(dest, directory)
            .map_err(|error: ForgeError| error.to_string())?;
        if !crate::publish_worker::valid_sha(&tip) || !is_ancestor(directory, merge_commit, &tip) {
            return Err("The fetched target branch does not contain the merge commit.".into());
        }
        run(directory, &["update-ref", reference, &tip])?;
        Ok(tip)
    }
}

/// Move `branch` to `new` only as a clean fast-forward. The error is the reason
/// that the branch was left alone.
fn fast_forward(directory: &Path, branch: &str, new: &str) -> Result<&'static str, String> {
    let local = format!("refs/heads/{branch}");
    let old = commit(directory, &local).ok_or("There is no local default branch.")?;
    if old == new {
        return Ok("already_current");
    }
    if !is_ancestor(directory, &old, new) {
        return Err(if is_ancestor(directory, new, &old) {
            "The local branch already contains the merged commit and has newer commits."
        } else {
            "The local branch has commits that are not in the merged history."
        }
        .into());
    }
    let top = PathBuf::from(run(directory, &["rev-parse", "--show-toplevel"])?)
        .canonicalize()
        .map_err(text)?;
    if operation_in_progress(&top, &local)? {
        return Err("A rebase, merge, cherry-pick, revert or bisect is in progress.".into());
    }
    let listed = run(&top, &["worktree", "list", "--porcelain", "-z"])?;
    let mut path = "";
    let mut holders = Vec::new();
    for field in listed.split('\0') {
        if let Some(value) = field.strip_prefix("worktree ") {
            path = value;
        } else if field.strip_prefix("branch ") == Some(&local) {
            holders.push(PathBuf::from(path));
        }
    }
    if holders.is_empty() {
        // Compare and swap: a branch that moved in the meantime stays.
        run(
            &top,
            &[
                "update-ref",
                "-m",
                "entropy: merged on the forge",
                &local,
                new,
                &old,
            ],
        )?;
        return Ok("fast_forwarded");
    }
    if holders.len() != 1 || holders[0].canonicalize().ok().as_ref() != Some(&top) {
        return Err("The local branch is checked out in another worktree.".into());
    }
    // Held until the merge ends, so no shared-tree run starts in the middle.
    let _claim = CheckoutGuard::claim(&top)?.ok_or("A card run is using the enrolled checkout.")?;
    let status = run(
        &top,
        &[
            "--no-optional-locks",
            "status",
            "--porcelain",
            "--untracked-files=no",
        ],
    )?;
    if !status.is_empty() {
        return Err("The enrolled checkout has changes to tracked files.".into());
    }
    // The controller turns Git filters off. A merge of a filtered file would
    // then write the stored form, not the form the operator expects.
    if touches_filtered_file(&top, &old, new)? {
        return Err("The merge changes files that use a Git content filter.".into());
    }
    let mut merge = crate::execution::checkout_git(&top).map_err(text)?;
    crate::execution::local_git_checkout(&mut merge);
    let options = format!("branch.{branch}.mergeOptions=");
    merge.args([
        "-c",
        &options,
        "merge",
        "--ff-only",
        "--no-squash",
        "--no-autostash",
        // Git overwrites ignored files by default.
        "--no-overwrite-ignore",
        "--no-stat",
        new,
    ]);
    output(merge).map_err(|error| format!("Git refused the fast-forward: {error}"))?;
    Ok("fast_forwarded")
}

/// Any operation in this worktree, or one in another worktree that will write
/// `local` when it ends.
fn operation_in_progress(top: &Path, local: &str) -> Result<bool, String> {
    let own = PathBuf::from(run(top, &["rev-parse", "--absolute-git-dir"])?);
    if [
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "BISECT_LOG",
        "rebase-merge",
        "rebase-apply",
        "sequencer",
    ]
    .iter()
    .any(|name| own.join(name).exists())
    {
        return Ok(true);
    }
    let common = PathBuf::from(run(
        top,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?);
    let mut directories = vec![common.clone()];
    if let Ok(entries) = std::fs::read_dir(common.join("worktrees")) {
        directories.extend(entries.filter_map(|entry| Some(entry.ok()?.path())));
    }
    let branch = local.trim_start_matches("refs/heads/");
    Ok(directories.iter().any(|git| {
        let lines = |name: &str| std::fs::read_to_string(git.join(name)).unwrap_or_default();
        [
            "rebase-merge/head-name",
            "rebase-apply/head-name",
            "rebase-merge/update-refs",
            "BISECT_START",
        ]
        .iter()
        .any(|name| {
            lines(name)
                .lines()
                .any(|line| line == local || line == branch)
        })
    }))
}

fn touches_filtered_file(top: &Path, old: &str, new: &str) -> Result<bool, String> {
    let mut config = crate::execution::controller_git();
    config.current_dir(top).args([
        "config",
        "--null",
        "--name-only",
        "--get-regexp",
        r"^filter\..*\.",
    ]);
    let config = config.output().map_err(text)?;
    let config = String::from_utf8_lossy(&config.stdout).into_owned();
    let drivers: Vec<&str> = config
        .split('\0')
        .filter_map(|key| Some(key.strip_prefix("filter.")?.rsplit_once('.')?.0))
        .collect();
    if drivers.is_empty() {
        return Ok(false);
    }
    let changed = run(
        top,
        &["diff", "--name-only", "--no-renames", "-z", old, new],
    )?;
    let paths: Vec<&str> = changed
        .split('\0')
        .filter(|path| !path.is_empty())
        .collect();
    for source in [old, new] {
        let source = format!("--source={source}");
        for chunk in paths.chunks(100) {
            let mut args = vec!["check-attr", "-z", &source, "filter", "--"];
            args.extend(chunk);
            let found = run(top, &args)?;
            let fields: Vec<_> = found.split('\0').collect();
            if fields.chunks_exact(3).any(|row| drivers.contains(&row[2])) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn text(error: impl std::fmt::Display) -> String {
    error.to_string()
}

fn output(mut command: Command) -> Result<String, String> {
    let output = command.output().map_err(text)?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        return Err(crate::traces::TraceStore::redact(error.trim())
            .chars()
            .take(300)
            .collect());
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .trim_end_matches(['\r', '\n'])
        .to_owned())
}

/// One local Git command: real objects, no transport, no hooks.
fn run(directory: &Path, args: &[&str]) -> Result<String, String> {
    let mut command = crate::execution::controller_git();
    crate::execution::local_git_objects(&mut command);
    command.current_dir(directory).args(args);
    output(command)
}

fn commit(directory: &Path, name: &str) -> Option<String> {
    let name = format!("{name}^{{commit}}");
    run(directory, &["rev-parse", "--verify", "--quiet", &name]).ok()
}

fn is_ancestor(directory: &Path, older: &str, newer: &str) -> bool {
    run(directory, &["merge-base", "--is-ancestor", older, newer]).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::DisposableRepo;

    /// `main` at the base, and a commit on a side branch that changes `new.txt`.
    fn repo() -> (DisposableRepo, String, String) {
        let repo = DisposableRepo::new("merged-base");
        repo.git_ok(&["branch", "-M", "main"]);
        let base = repo.head();
        repo.git_ok(&["switch", "-qc", "incoming"]);
        repo.write("new.txt", "from the forge\n");
        repo.git_ok(&["add", "."]);
        repo.git_ok(&["commit", "-qm", "incoming"]);
        let new = repo.head();
        repo.git_ok(&["switch", "-q", "main"]);
        (repo, base, new)
    }

    fn left_alone(repo: &DisposableRepo, base: &str, new: &str) -> String {
        let reason = fast_forward(&repo.root, "main", new).unwrap_err();
        assert_eq!(commit(&repo.root, "refs/heads/main").unwrap(), base);
        reason
    }

    #[test]
    fn a_branch_name_cannot_make_a_ref_path_conflict() {
        assert_eq!(reference("main"), "refs/entropy/merged/main");
        assert_eq!(reference("release/v2"), "refs/entropy/merged/release%v2");
        let (repo, base, _) = repo();
        for branch in ["release", "release/v2"] {
            run(&repo.root, &["update-ref", &reference(branch), &base]).unwrap();
        }
    }

    #[test]
    fn an_ignored_or_untracked_file_is_not_overwritten() {
        for ignored in [true, false] {
            let (repo, base, new) = repo();
            if ignored {
                std::fs::write(repo.root.join(".git/info/exclude"), "new.txt\n").unwrap();
            }
            repo.write("new.txt", "operator\n");
            let reason = left_alone(&repo, &base, &new);
            assert!(reason.contains("Git refused"), "{reason}");
            assert_eq!(repo.read("new.txt"), "operator\n");
        }
    }

    #[test]
    fn a_claimed_checkout_and_a_merge_in_progress_are_left_alone() {
        let (repo, base, new) = repo();
        let claim = CheckoutGuard::claim(&repo.root).unwrap().unwrap();
        assert!(left_alone(&repo, &base, &new).contains("card run"));
        drop(claim);
        std::fs::write(repo.root.join(".git/MERGE_HEAD"), format!("{new}\n")).unwrap();
        assert!(left_alone(&repo, &base, &new).contains("in progress"));
    }

    #[test]
    fn a_branch_in_another_worktree_or_in_a_rebase_is_left_alone() {
        let (repo, base, new) = repo();
        repo.git_ok(&["switch", "-qc", "feature"]);
        let other = repo.root.with_extension("other");
        repo.git_ok(&["worktree", "add", "-q", other.to_str().unwrap(), "main"]);
        assert!(left_alone(&repo, &base, &new).contains("another worktree"));
        // A rebase detaches HEAD, so the branch does not look checked out.
        run(&other, &["switch", "-q", "--detach"]).unwrap();
        let git = PathBuf::from(run(&other, &["rev-parse", "--absolute-git-dir"]).unwrap());
        std::fs::create_dir(git.join("rebase-merge")).unwrap();
        std::fs::write(git.join("rebase-merge/head-name"), "refs/heads/main\n").unwrap();
        assert!(left_alone(&repo, &base, &new).contains("in progress"));
        std::fs::remove_dir_all(other).unwrap();
    }

    #[test]
    fn a_filtered_file_is_not_written_without_its_filter() {
        let (repo, base, new) = repo();
        repo.git_ok(&["config", "filter.secret.smudge", "cat"]);
        std::fs::write(
            repo.root.join(".git/info/attributes"),
            "new.txt filter=secret\n",
        )
        .unwrap();
        assert!(left_alone(&repo, &base, &new).contains("content filter"));
        std::fs::remove_file(repo.root.join(".git/info/attributes")).unwrap();
        assert_eq!(
            fast_forward(&repo.root, "main", &new).unwrap(),
            "fast_forwarded"
        );
        assert_eq!(repo.read("new.txt"), "from the forge\n");
    }
}
