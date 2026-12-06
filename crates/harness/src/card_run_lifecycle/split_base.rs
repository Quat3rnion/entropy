//! Local Git evidence for the immutable base of an automatic split worker.

use crate::board::auto_triage::SplitPrerequisite;
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

pub(crate) struct SplitBase {
    pub(super) revision: String,
    prerequisites: Vec<SplitPrerequisite>,
}

impl SplitBase {
    pub(crate) fn matches(&self, current: &[SplitPrerequisite]) -> bool {
        self.prerequisites == current
    }
}

fn full_oid(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub(super) fn prove(
    repo: &Path,
    branch: Option<&str>,
    pinned_revision: Option<&str>,
    prerequisites: Vec<SplitPrerequisite>,
) -> Option<SplitBase> {
    if prerequisites.is_empty()
        || prerequisites.len() >= crate::auto_triage::decision::MAX_CHILDREN
        || !repo.is_dir()
    {
        return None;
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    let resolve = |reference: &str| {
        let expression = format!("{reference}^{{commit}}");
        let out = git(
            repo,
            &["rev-parse", "--verify", "--end-of-options", &expression],
            deadline,
        )?;
        let sha = std::str::from_utf8(&out).ok()?.trim();
        full_oid(sha).then(|| sha.to_owned())
    };
    // Match the ordinary worktree selector: explicit override, then
    // main/master, then HEAD. Never resolve from the existing card tree.
    let selected = match branch.filter(|branch| !branch.trim().is_empty()) {
        Some(branch) => resolve(branch),
        None => ["main", "master", "HEAD"].into_iter().find_map(resolve),
    }?;
    // A parked model phase keeps its original checkout base, but must also
    // prove integration still holds on the selected branch when it resumes.
    let revision = pinned_revision.unwrap_or(&selected);
    if revision != selected {
        if !full_oid(revision) {
            return None;
        }
        git(
            repo,
            &["merge-base", "--is-ancestor", revision, &selected],
            deadline,
        )?;
    }
    for prerequisite in &prerequisites {
        let candidate = prerequisite.revision.as_deref().filter(|r| full_oid(r))?;
        let base = prerequisite.base.as_deref().filter(|r| full_oid(r))?;
        let parents = git(
            repo,
            &["rev-list", "--parents", "-n1", candidate, "--"],
            deadline,
        )?;
        if parents.strip_suffix(b"\n")? != format!("{candidate} {base}").as_bytes() {
            return None;
        }
        git(
            repo,
            &["merge-base", "--is-ancestor", candidate, revision],
            deadline,
        )?;
        let changed = git(
            repo,
            &[
                "diff-tree",
                "-r",
                "--name-only",
                "-z",
                "--no-renames",
                "--no-ext-diff",
                "--no-textconv",
                "--no-relative",
                "--ignore-submodules=none",
                base,
                candidate,
                "--",
            ],
            deadline,
        )?;
        if changed.is_empty() || !changed.ends_with(b"\0") {
            return None;
        }
        let mut paths = Vec::new();
        for path in changed.strip_suffix(b"\0")?.split(|byte| *byte == 0) {
            if path.is_empty() || paths.len() >= 128 {
                return None;
            }
            // Non-UTF-8 names cannot be safely represented on every host.
            paths.push(OsString::from(std::str::from_utf8(path).ok()?));
        }
        let intact = |at: &str| {
            let mut args: Vec<OsString> = [
                "--literal-pathspecs",
                "diff-tree",
                "-r",
                "--quiet",
                "--no-renames",
                "--no-ext-diff",
                "--no-textconv",
                "--no-relative",
                "--ignore-submodules=none",
                candidate,
                at,
                "--",
            ]
            .into_iter()
            .map(OsString::from)
            .collect();
            args.extend(paths.iter().cloned());
            git(repo, &args, deadline)
        };
        intact(revision)?;
        if revision != selected {
            intact(&selected)?;
        }
    }
    Some(SplitBase {
        revision: revision.into(),
        prerequisites,
    })
}

fn git<S: AsRef<OsStr>>(repo: &Path, args: &[S], deadline: Instant) -> Option<Vec<u8>> {
    if Instant::now() >= deadline {
        return None;
    }
    const LIMIT: u64 = 64 * 1024;
    let mut command = crate::execution::controller_git();
    crate::execution::local_git_objects(&mut command);
    let mut child = command
        .current_dir(repo)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    std::thread::scope(|scope| {
        let output = scope.spawn(move || {
            let mut out = Vec::new();
            stdout.take(LIMIT + 1).read_to_end(&mut out).ok()?;
            ((out.len() as u64) <= LIMIT).then_some(out)
        });
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => return output.join().ok().flatten(),
                Ok(Some(_)) => return None,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(5))
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::DisposableRepo;

    #[test]
    fn proof_requires_ancestry_and_exact_tree_entries_including_mode_and_deletion() {
        let repo = DisposableRepo::new("split-tree-proof");
        let base = repo.head();
        repo.git_ok(&["mv", "parser.rs", "renamed.rs"]);
        repo.git_ok(&["rm", "app.rs"]);
        repo.git_ok(&["update-index", "--chmod=+x", "--", "config.rs"]);
        repo.git_ok(&["commit", "-qm", "Change mode, rename and delete paths"]);
        let candidate = repo.head();
        let proof = |branch, pinned| {
            prove(
                &repo.root,
                Some(branch),
                pinned,
                vec![SplitPrerequisite {
                    card_id: "predecessor".into(),
                    attempt_id: Some("attempt".into()),
                    revision: Some(candidate.clone()),
                    base: Some(base.clone()),
                }],
            )
        };
        let squash = repo.git(&[
            "commit-tree",
            &format!("{candidate}^{{tree}}"),
            "-p",
            &base,
            "-m",
            "Same tree, different commit",
        ]);
        assert!(squash.status.success());
        repo.git_ok(&[
            "branch",
            "squash",
            std::str::from_utf8(&squash.stdout).unwrap().trim(),
        ]);
        assert!(proof("squash", None).is_none());

        repo.write("unrelated.txt", "later edit\n");
        repo.git_ok(&["add", "--", "unrelated.txt"]);
        repo.git_ok(&["commit", "-qm", "Unrelated later path"]);
        assert_eq!(proof("HEAD", None).unwrap().revision, repo.head());
        assert_eq!(proof("HEAD", Some(&candidate)).unwrap().revision, candidate);

        repo.git_ok(&["update-index", "--chmod=-x", "--", "config.rs"]);
        repo.git_ok(&["commit", "-qm", "Undo only the mode change"]);
        assert!(proof("HEAD", None).is_none());
        assert!(proof("HEAD", Some(&candidate)).is_none());

        repo.git_ok(&["update-index", "--chmod=+x", "--", "config.rs"]);
        repo.write("app.rs", "recreated\n");
        repo.git_ok(&["add", "--", "app.rs"]);
        repo.git_ok(&["commit", "-qm", "Restore mode but recreate deleted path"]);
        assert!(proof("HEAD", None).is_none());
    }
}
