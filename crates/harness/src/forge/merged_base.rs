//! What the enrolled checkout does after the publisher observes a merge.
//!
//! The controller records the forge's target branch in its own ref. It moves
//! the local default branch only when that is a clean fast-forward. Git's own
//! ref locks keep other Git processes away while it does.

use super::{Destination, ForgeError, ForgeKind};
use crate::board::{Card, Project};
use crate::card_run_lifecycle::CheckoutGuard;
use crate::controller::Controller;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::{mpsc, Mutex, OnceLock};
use std::time::Instant;

const REFLOG: &str = "entropy: merged on the forge";

/// Test seams of the follow-up, for this thread only.
#[cfg(test)]
pub(crate) mod hooks {
    use std::cell::RefCell;
    type Hook = RefCell<Option<Box<dyn FnOnce()>>>;
    thread_local! {
        pub(crate) static BEFORE_FETCH: Hook = const { RefCell::new(None) };
        pub(crate) static AFTER_FETCH: Hook = const { RefCell::new(None) };
        pub(crate) static BEFORE_UPDATE: Hook = const { RefCell::new(None) };
    }
    pub(super) fn run(hook: &'static std::thread::LocalKey<Hook>) {
        if let Some(hook) = hook.with(RefCell::take) {
            hook();
        }
    }
}

/// The controller-owned ref for one destination branch. The digest binds it
/// to the forge, host and repository, so that a project whose remote changed
/// does not use the history of the old one. `/` in a branch becomes `%`,
/// which no accepted branch name has, so two branches never make a path
/// conflict.
pub(crate) fn reference(dest: &Destination) -> String {
    use sha2::{Digest, Sha256};
    let kind = match dest.kind {
        ForgeKind::GitHub => "github",
        ForgeKind::GitLab => "gitlab",
    };
    let digest = Sha256::digest(format!("{kind}\n{}\n{}", dest.host, dest.target.project_id));
    let digest: String = digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!(
        "refs/entropy/merged/{digest}/{}",
        dest.target.branch.replace('/', "%")
    )
}

/// The base for a new card worktree, when the merged ref is safe to use: the
/// local default branch is an ancestor of it, so no local commit is left out.
pub(crate) fn card_base(project: &Project, directory: &Path) -> Option<String> {
    let dest = Destination::from_project(project)?;
    let reference = reference(&dest);
    if is_symbolic(directory, &reference).ok()? {
        return None;
    }
    let tip = commit(directory, &reference)?;
    let local = commit(directory, &format!("refs/heads/{}", dest.target.branch))?;
    is_ancestor(directory, &local, &tip).then_some(reference)
}

/// Projects whose merge follow-up runs now, one entry for each follow-up.
static FOLLOWING: Mutex<Vec<(PathBuf, String)>> = Mutex::new(Vec::new());

/// Held while one follow-up runs; a panic releases it too.
pub(crate) struct Following(PathBuf, String);

impl Drop for Following {
    fn drop(&mut self) {
        let mut all = FOLLOWING.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(at) = all.iter().position(|(d, p)| *d == self.0 && *p == self.1) {
            all.swap_remove(at);
        }
    }
}

pub(crate) fn follow_guard(state: &Path, project: &str) -> Following {
    FOLLOWING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((state.into(), project.into()));
    Following(state.into(), project.into())
}

/// True while automatic dispatch of this project must wait for a new base.
pub(crate) fn following(state: &Path, project: &str) -> bool {
    FOLLOWING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|(d, p)| d == state && p == project)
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
            Ok(directory)
        }) {
            Ok(directory) => self.merged_event(&card.project_id, &directory, dest, merge_commit),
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

    /// The project still uses this checkout for this destination. Ask before
    /// each write: the operator can move the project at any time.
    fn same_target(
        &self,
        project_id: &str,
        directory: &Path,
        dest: &Destination,
    ) -> Result<(), String> {
        let project = self.board.project(project_id).map_err(text)?;
        if self.workspace_root(&project)?.as_deref() != Some(directory)
            || Destination::from_project(&project).as_ref() != Some(dest)
        {
            return Err("The project directory or repository changed after the merge.".into());
        }
        Ok(())
    }

    fn merged_event(
        &self,
        project_id: &str,
        directory: &Path,
        dest: &Destination,
        merge_commit: &str,
    ) -> (&'static str, Value) {
        let reference = reference(dest);
        let current = || self.same_target(project_id, directory, dest);
        let recorded = self.record_merged(directory, dest, merge_commit, &reference, &current);
        let next_base = || {
            self.board
                .project(project_id)
                .ok()
                .and_then(|project| card_base(&project, directory))
                .unwrap_or_else(|| Self::local_card_base(directory))
        };
        let mut detail =
            json!({"branch": dest.target.branch, "ref": reference, "merge_commit": merge_commit});
        let tip = match recorded {
            Ok(tip) => tip,
            Err(reason) => {
                detail["reason"] = json!(crate::traces::TraceStore::redact(&reason));
                detail["new_cards_start_from"] = json!(next_base());
                return ("publish.base_fetch_failed", detail);
            }
        };
        detail["tip"] = json!(tip);
        match fast_forward(directory, &dest.target.branch, &tip, &current) {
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
        current: &dyn Fn() -> Result<(), String>,
    ) -> Result<String, String> {
        let forge = super::publisher(self, dest).map_err(text)?;
        #[cfg(test)]
        hooks::run(&hooks::BEFORE_FETCH);
        // The fetch writes objects into the checkout.
        current()?;
        let tip = forge
            .fetch_target(dest, directory)
            .map_err(|error: ForgeError| error.to_string())?;
        if !crate::publish_worker::valid_sha(&tip) || !is_ancestor(directory, merge_commit, &tip) {
            return Err("The fetched target branch does not contain the merge commit.".into());
        }
        #[cfg(test)]
        hooks::run(&hooks::AFTER_FETCH);
        current()?;
        record_ref(directory, reference, &tip)?;
        Ok(tip)
    }
}

/// Write a controller-owned ref. A symbolic ref there would move its target.
fn record_ref(directory: &Path, reference: &str, tip: &str) -> Result<(), String> {
    if is_symbolic(directory, reference)? {
        return Err(format!(
            "The controller ref {reference} is a symbolic ref. Delete it to use it again."
        ));
    }
    run(directory, &["update-ref", "--no-deref", reference, tip])?;
    Ok(())
}

/// Move `branch` to `new` only as a clean fast-forward. The error is the reason
/// that the branch was left alone. `current` runs before each write.
fn fast_forward(
    directory: &Path,
    branch: &str,
    new: &str,
    current: &dyn Fn() -> Result<(), String>,
) -> Result<&'static str, String> {
    if !git_can_fast_forward_safely()? {
        return Err("Git is too old for a safe fast-forward.".into());
    }
    let local = format!("refs/heads/{branch}");
    if is_symbolic(directory, &local)? {
        return Err("The local default branch is a symbolic ref.".into());
    }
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
    let listed = crate::execution::worktree_turn(&top, || {
        run(&top, &["worktree", "list", "--porcelain", "-z"])
    })?;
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
        move_unused(&top, &local, &old, new, current)?;
        return Ok("fast_forwarded");
    }
    if holders.len() != 1 || holders[0].canonicalize().ok().as_ref() != Some(&top) {
        return Err("The local branch is checked out in another worktree.".into());
    }
    // Held until the update ends, so no shared-tree run starts in the middle.
    let _claim = CheckoutGuard::claim(&top)?.ok_or("A card run is using the enrolled checkout.")?;
    require_clean(&top)?;
    // The controller turns Git filters off. An update of a filtered file would
    // then write the stored form, not the form the operator expects.
    if touches_filtered_file(&top, &old, new)? {
        return Err("The merge changes files that use a Git content filter.".into());
    }
    move_checked_out(&top, &local, &old, new, current)?;
    Ok("fast_forwarded")
}

/// Move a branch that no worktree has checked out. Each worktree's HEAD is
/// verified and locked, so none can check the branch out until it moved. Git
/// refuses the HEAD of another worktree in one transaction, so each gets its
/// own transaction, held open around the branch update.
fn move_unused(
    top: &Path,
    local: &str,
    old: &str,
    new: &str,
    current: &dyn Fn() -> Result<(), String>,
) -> Result<(), String> {
    current()?;
    #[cfg(test)]
    hooks::run(&hooks::BEFORE_UPDATE);
    let git_dirs = worktree_git_dirs(top)?;
    let mut held = Vec::new();
    for git in &git_dirs {
        let git = format!("--git-dir={git}");
        let verify = match run(top, &[&git, "symbolic-ref", "-q", "HEAD"]) {
            Ok(target) if target == local => {
                return Err("The local branch was checked out in the meantime.".into())
            }
            Ok(target) => format!("symref-verify HEAD {target}"),
            // A detached HEAD.
            Err(_) => format!(
                "verify HEAD {}",
                run(top, &[&git, "rev-parse", "--verify", "HEAD"])?
            ),
        };
        let lock = RefTransaction::prepare(top, &[&git], &format!("option no-deref\n{verify}"))
            .map_err(|error| format!("Git could not lock a worktree HEAD: {error}"))?;
        held.push(lock);
    }
    if worktree_git_dirs(top)? != git_dirs {
        return Err("A worktree was added in the meantime.".into());
    }
    current()?;
    // Compare and swap: a branch that moved in the meantime stays.
    run(
        top,
        &["update-ref", "--no-deref", "-m", REFLOG, local, new, old],
    )?;
    drop(held);
    Ok(())
}

/// Move the branch that the enrolled checkout has checked out, with its index
/// and files. HEAD and the branch stay locked from before the last checks
/// until the branch moved, so a `git switch` or `git commit` there fails.
fn move_checked_out(
    top: &Path,
    local: &str,
    old: &str,
    new: &str,
    current: &dyn Fn() -> Result<(), String>,
) -> Result<(), String> {
    current()?;
    #[cfg(test)]
    hooks::run(&hooks::BEFORE_UPDATE);
    // An update through HEAD locks HEAD and the branch that it names.
    let locked = RefTransaction::prepare(top, &[], &format!("update HEAD {new} {old}"))
        .map_err(|error| format!("Git could not lock the checkout: {error}"))?;
    // Nothing can switch now. Dropping `locked` aborts the transaction.
    if run(top, &["symbolic-ref", "-q", "HEAD"]).ok().as_deref() != Some(local) {
        return Err("The default branch is no longer checked out in the enrolled checkout.".into());
    }
    if is_symbolic(top, local)? {
        return Err("The local default branch is a symbolic ref.".into());
    }
    require_clean(top)?;
    require_no_obstruction(top, old, new)?;
    current()?;
    let updated = read_tree(top, old, new)
        .and_then(|()| locked.commit())
        .map_err(|error| format!("Git refused the fast-forward: {error}"));
    updated.map_err(|error| match restore(top, old, new) {
        Ok(()) => error,
        Err(left) => format!("{error} Some files stay changed; check `git status`: {left}"),
    })
}

/// A two-tree checkout under the configuration that runs no hook, filter or
/// file system monitor. It refuses to overwrite a local change.
fn read_tree(top: &Path, old: &str, new: &str) -> Result<(), String> {
    output(checkout_command(top, &["read-tree", "-m", "-u", old, new])?).map(drop)
}

/// Put back what a failed [`read_tree`] wrote. It writes the index only on
/// success, so the index still holds `old`. A file that holds neither the old
/// nor the new content is the operator's and stays.
fn restore(top: &Path, old: &str, new: &str) -> Result<(), String> {
    // A refused update changed nothing; a committed one must go back.
    if run(top, &["diff", "--cached", "--quiet", new]).is_ok() {
        read_tree(top, new, old)?;
    }
    let changed = run(
        top,
        &["diff", "--name-status", "--no-renames", "-z", old, new],
    )?;
    let mut fields = changed.split('\0');
    let mut left = Vec::new();
    while let (Some(status), Some(path)) = (fields.next(), fields.next()) {
        let file = top.join(path);
        let present = file.symlink_metadata().is_ok();
        let written = present
            && run(top, &["hash-object", "--no-filters", "--", path]).ok()
                == run(top, &["rev-parse", &format!("{new}:{path}")]).ok();
        if status == "A" {
            if written {
                std::fs::remove_file(&file).map_err(text)?;
                // The old tree has no empty directory.
                for parent in file.ancestors().skip(1).take_while(|p| *p != top) {
                    if std::fs::remove_dir(parent).is_err() {
                        break;
                    }
                }
            }
        } else if written || !present {
            let restored =
                checkout_command(top, &["checkout-index", "-f", "--", path]).and_then(output);
            if restored.is_err() {
                left.push(path);
            }
        }
    }
    if left.is_empty() {
        Ok(())
    } else {
        Err(left.join(", "))
    }
}

fn checkout_command(top: &Path, args: &[&str]) -> Result<Command, String> {
    let mut command = crate::execution::checkout_git(top).map_err(text)?;
    crate::execution::local_git_checkout(&mut command);
    command.args(args);
    Ok(command)
}

/// Tracked files must be unchanged. No content filter runs, so a filtered
/// file can look changed; the checkout is then left alone.
fn require_clean(top: &Path) -> Result<(), String> {
    let status = output(checkout_command(
        top,
        &[
            "--no-optional-locks",
            "status",
            "--porcelain",
            "--untracked-files=no",
        ],
    )?)?;
    if status.is_empty() {
        Ok(())
    } else {
        Err("The enrolled checkout has changes to tracked files.".into())
    }
}

/// `read-tree` overwrites ignored files and has no option to refuse. So look
/// for anything untracked where the new commit adds a path.
fn require_no_obstruction(top: &Path, old: &str, new: &str) -> Result<(), String> {
    let added = run(
        top,
        &[
            "diff",
            "--name-only",
            "--no-renames",
            "--diff-filter=A",
            "-z",
            old,
            new,
        ],
    )?;
    let listed = |args: &[&str], path: &str| -> Result<String, String> {
        let mut all = vec!["--literal-pathspecs", "ls-files", "-z"];
        all.extend(args);
        all.extend(["--", path]);
        run(top, &all)
    };
    for path in added.split('\0').filter(|path| !path.is_empty()) {
        let ends = path
            .match_indices('/')
            .map(|(at, _)| at)
            .chain([path.len()]);
        for end in ends {
            let part = &path[..end];
            let in_the_way = match top.join(part).symlink_metadata() {
                Ok(found) if found.is_dir() => {
                    end == path.len() && !listed(&["--others"], part)?.is_empty()
                }
                // A tracked file that the new commit replaces is not in the way.
                Ok(_) => listed(&["--cached"], part)?.trim_end_matches('\0') != part,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
                Err(error) => return Err(text(error)),
            };
            if in_the_way {
                return Err(format!(
                    "The fast-forward would overwrite an untracked or ignored file: {part}."
                ));
            }
        }
    }
    Ok(())
}

/// The Git directory of the main worktree and of each linked one.
fn worktree_git_dirs(top: &Path) -> Result<Vec<String>, String> {
    let common = run(
        top,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let mut linked = Vec::new();
    match std::fs::read_dir(Path::new(&common).join("worktrees")) {
        Ok(entries) => {
            for entry in entries {
                let path = entry.map_err(text)?.path();
                if path.join("HEAD").symlink_metadata().is_ok() {
                    linked.push(
                        path.to_str()
                            .ok_or("A worktree path is not UTF-8.")?
                            .to_owned(),
                    );
                }
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(text(error)),
    }
    linked.sort();
    linked.insert(0, common);
    Ok(linked)
}

/// A prepared `git update-ref` transaction. Git holds its ref locks until
/// [`Self::commit`]; drop closes the input, and Git then aborts.
struct RefTransaction {
    child: Child,
    input: Option<ChildStdin>,
    replies: mpsc::Receiver<String>,
}

impl RefTransaction {
    fn prepare(directory: &Path, global: &[&str], commands: &str) -> Result<Self, String> {
        let mut command = crate::execution::controller_git();
        crate::execution::local_git_objects(&mut command);
        command
            .current_dir(directory)
            .args(global)
            .args(["update-ref", "-m", REFLOG, "--stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().map_err(text)?;
        let input = child.stdin.take();
        let output = child.stdout.take().ok_or("Git has no output.")?;
        let (send, replies) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                if send.send(line).is_err() {
                    break;
                }
            }
        });
        let mut transaction = Self {
            child,
            input,
            replies,
        };
        transaction.send(
            &format!("start\n{commands}\nprepare\n"),
            &["start: ok", "prepare: ok"],
        )?;
        Ok(transaction)
    }

    fn send(&mut self, commands: &str, expected: &[&str]) -> Result<(), String> {
        let written = self
            .input
            .as_mut()
            .ok_or("Git has no input.".to_string())
            .and_then(|input| input.write_all(commands.as_bytes()).map_err(text));
        for reply in expected {
            if written.is_err()
                || self
                    .replies
                    .recv_timeout(crate::forge_cli::call_timeout())
                    .as_deref()
                    != Ok(*reply)
            {
                return Err(self.failure());
            }
        }
        Ok(())
    }

    fn failure(&mut self) -> String {
        self.input = None;
        let _ = self.child.kill();
        let _ = self.child.wait();
        let mut error = String::new();
        if let Some(stderr) = self.child.stderr.take() {
            let _ = stderr.take(4096).read_to_string(&mut error);
        }
        redacted(&error)
    }

    fn commit(mut self) -> Result<(), String> {
        self.send("commit\n", &["commit: ok"])
    }
}

impl Drop for RefTransaction {
    fn drop(&mut self) {
        self.input = None;
        let deadline = Instant::now() + crate::forge_cli::call_timeout();
        while matches!(self.child.try_wait(), Ok(None)) {
            if Instant::now() >= deadline {
                let _ = self.child.kill();
                let _ = self.child.wait();
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}

/// `symref-verify` needs Git 2.46.
fn git_can_fast_forward_safely() -> Result<bool, String> {
    static ANSWER: OnceLock<bool> = OnceLock::new();
    if let Some(answer) = ANSWER.get() {
        return Ok(*answer);
    }
    let mut command = crate::execution::controller_git();
    command.arg("version");
    let version = output(command)?;
    Ok(*ANSWER.get_or_init(|| at_least_2_46(&version)))
}

fn at_least_2_46(version: &str) -> bool {
    let mut numbers = version
        .split_whitespace()
        .nth(2)
        .unwrap_or_default()
        .split('.')
        .map(|part| part.parse::<u32>().unwrap_or_default());
    (
        numbers.next().unwrap_or_default(),
        numbers.next().unwrap_or_default(),
    ) >= (2, 46)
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
    let config = bounded(config)?;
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

fn redacted(error: &str) -> String {
    crate::traces::TraceStore::redact(error.trim())
        .chars()
        .take(300)
        .collect()
}

/// Run one Git command with the publisher's time limit.
fn bounded(mut command: Command) -> Result<Output, String> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(text)?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let deadline = Instant::now() + crate::forge_cli::call_timeout();
    let read = |pipe: Option<Box<dyn Read + Send>>| {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut bytes);
        }
        bytes
    };
    std::thread::scope(|scope| {
        let stdout = scope.spawn(move || read(stdout.map(|p| Box::new(p) as _)));
        let stderr = scope.spawn(move || read(stderr.map(|p| Box::new(p) as _)));
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Ok(status),
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                result => {
                    // Helpers can hold the pipes: end the whole group.
                    #[cfg(unix)]
                    unsafe {
                        libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(match result {
                        Err(error) => text(error),
                        Ok(_) => "Git did not finish in time.".into(),
                    });
                }
            }
        };
        let stdout = stdout.join().map_err(|_| "Cannot read Git output.")?;
        let stderr = stderr.join().map_err(|_| "Cannot read Git output.")?;
        status.map(|status| Output {
            status,
            stdout,
            stderr,
        })
    })
}

fn output(command: Command) -> Result<String, String> {
    let output = bounded(command)?;
    if !output.status.success() {
        return Err(redacted(&String::from_utf8_lossy(&output.stderr)));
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

/// True when the ref exists as a symbolic ref.
fn is_symbolic(directory: &Path, name: &str) -> Result<bool, String> {
    let mut command = crate::execution::controller_git();
    crate::execution::local_git_objects(&mut command);
    command
        .current_dir(directory)
        .args(["symbolic-ref", "-q", name]);
    let found = bounded(command)?;
    match found.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(redacted(&String::from_utf8_lossy(&found.stderr))),
    }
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

    fn ff(repo: &DisposableRepo, new: &str) -> Result<&'static str, String> {
        fast_forward(&repo.root, "main", new, &|| Ok(()))
    }

    fn destination(path: &str, branch: &str) -> Destination {
        Destination {
            host: "git.example.invalid".into(),
            target: crate::forge::Target {
                project_id: path.into(),
                branch: branch.into(),
                ssh_port: None,
            },
            kind: ForgeKind::GitLab,
        }
    }

    fn left_alone(repo: &DisposableRepo, base: &str, new: &str) -> String {
        let reason = ff(&repo, new).unwrap_err();
        assert_eq!(commit(&repo.root, "refs/heads/main").unwrap(), base);
        reason
    }

    #[test]
    fn a_branch_name_cannot_make_a_ref_path_conflict() {
        let main = reference(&destination("group/app", "main"));
        assert!(main.starts_with("refs/entropy/merged/"), "{main}");
        assert!(main.ends_with("/main"), "{main}");
        assert_ne!(main, reference(&destination("group/other", "main")));
        let release = reference(&destination("group/app", "release/v2"));
        assert!(release.ends_with("/release%v2"), "{release}");
        let (repo, base, _) = repo();
        for branch in ["release", "release/v2"] {
            let reference = reference(&destination("group/app", branch));
            record_ref(&repo.root, &reference, &base).unwrap();
        }
    }

    #[test]
    fn a_changed_remote_does_not_use_the_old_merged_ref() {
        let (repo, base, new) = repo();
        let mut project = Project {
            id: "prj".into(),
            name: "merged".into(),
            created_at: chrono::Utc::now(),
            directory: repo.root.to_str().map(str::to_owned),
            ssh_location: None,
            git_url: Some("ssh://git@git.space.home:2222/group/app.git".into()),
            default_branch: Some("main".into()),
            instructions: Vec::new(),
        };
        let dest = Destination::from_project(&project).unwrap();
        record_ref(&repo.root, &reference(&dest), &new).unwrap();
        assert_eq!(card_base(&project, &repo.root), Some(reference(&dest)));
        project.git_url = Some("ssh://git@git.space.home:2222/group/other.git".into());
        assert_eq!(card_base(&project, &repo.root), None);
        assert_eq!(commit(&repo.root, "refs/heads/main").unwrap(), base);
    }

    #[test]
    fn git_2_46_is_the_oldest_with_symref_verify() {
        assert!(at_least_2_46("git version 2.46.0"));
        assert!(at_least_2_46("git version 3.0.0.windows.1"));
        assert!(!at_least_2_46("git version 2.45.9"));
        assert!(!at_least_2_46("git version unknown"));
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
            assert!(reason.contains("new.txt"), "{reason}");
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
        assert_eq!(ff(&repo, &new).unwrap(), "fast_forwarded");
        assert_eq!(repo.read("new.txt"), "from the forge\n");
    }

    fn at(repo: &DisposableRepo, name: &str) -> String {
        commit(&repo.root, name).unwrap()
    }

    #[test]
    fn a_checkout_that_switches_before_the_update_moves_nothing() {
        let (repo, base, new) = repo();
        repo.git_ok(&["branch", "other"]);
        let root = repo.root.clone();
        hooks::BEFORE_UPDATE.set(Some(Box::new(move || {
            run(&root, &["switch", "-q", "other"]).unwrap();
        })));
        let result = ff(&repo, &new);
        assert_eq!(at(&repo, "refs/heads/other"), base, "{result:?}");
        assert_eq!(at(&repo, "refs/heads/main"), base, "{result:?}");
        assert!(result.unwrap_err().contains("checked out"));
    }

    #[test]
    fn a_branch_checked_out_just_before_the_update_stays() {
        let (repo, base, new) = repo();
        repo.git_ok(&["switch", "-qc", "feature"]);
        let root = repo.root.clone();
        hooks::BEFORE_UPDATE.set(Some(Box::new(move || {
            run(&root, &["switch", "-q", "main"]).unwrap();
        })));
        let result = ff(&repo, &new);
        assert_eq!(at(&repo, "refs/heads/main"), base, "{result:?}");
        assert!(result.unwrap_err().contains("checked out"));
    }

    #[test]
    fn a_clean_fast_forward_keeps_head_attached_and_the_tree_clean() {
        let (repo, _, new) = repo();
        assert_eq!(ff(&repo, &new).unwrap(), "fast_forwarded");
        assert_eq!(at(&repo, "refs/heads/main"), new);
        assert_eq!(
            run(&repo.root, &["symbolic-ref", "HEAD"]).unwrap(),
            "refs/heads/main"
        );
        assert_eq!(run(&repo.root, &["status", "--porcelain"]).unwrap(), "");
        assert_eq!(repo.read("new.txt"), "from the forge\n");
    }

    #[cfg(unix)]
    #[test]
    fn a_refused_update_leaves_the_files_and_status_unchanged() {
        use std::os::unix::fs::PermissionsExt;
        let (repo, base, _) = repo();
        repo.git_ok(&["switch", "-q", "incoming"]);
        repo.write("app.rs", "changed by the forge\n");
        repo.write("locked/file", "new\n");
        repo.git_ok(&["add", "."]);
        repo.git_ok(&["commit", "-qm", "more"]);
        let new = repo.head();
        repo.git_ok(&["switch", "-q", "main"]);
        let before = repo.read("app.rs");
        let locked = repo.root.join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();
        let result = ff(&repo, &new);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(result.is_err(), "{result:?}");
        assert_eq!(left_status(&repo), "");
        assert_eq!(repo.read("app.rs"), before);
        assert!(!repo.root.join("new.txt").exists());
        assert_eq!(at(&repo, "refs/heads/main"), base);
    }

    fn left_status(repo: &DisposableRepo) -> String {
        run(&repo.root, &["status", "--porcelain"]).unwrap()
    }

    #[test]
    fn a_symbolic_ref_is_never_followed() {
        let (repo, base, new) = repo();
        repo.git_ok(&["branch", "mine"]);
        let reference = "refs/entropy/merged/main";
        run(&repo.root, &["symbolic-ref", reference, "refs/heads/mine"]).unwrap();
        let result = record_ref(&repo.root, reference, &new);
        assert_eq!(at(&repo, "refs/heads/mine"), base, "{result:?}");
        assert!(result.unwrap_err().contains("symbolic"));
        // The default branch itself.
        repo.git_ok(&["switch", "-qc", "feature"]);
        repo.git_ok(&["symbolic-ref", "refs/heads/main", "refs/heads/mine"]);
        let result = ff(&repo, &new);
        assert_eq!(at(&repo, "refs/heads/mine"), base, "{result:?}");
        assert!(result.unwrap_err().contains("symbolic"));
    }

    #[cfg(unix)]
    #[test]
    fn the_cleanliness_check_runs_no_content_filter() {
        let (repo, _, new) = repo();
        let marker = repo.root.with_extension("filter-ran");
        repo.write(".git/info/attributes", "app.rs filter=probe\n");
        repo.git_ok(&[
            "config",
            "filter.probe.clean",
            &format!("touch {}; cat", marker.display()),
        ]);
        // The same bytes with a new time make Git read the file again.
        let content = repo.read("app.rs");
        std::thread::sleep(std::time::Duration::from_millis(20));
        repo.write("app.rs", &content);
        let _ = ff(&repo, &new);
        let ran = marker.exists();
        let _ = std::fs::remove_file(marker);
        assert!(!ran, "the filter ran");
    }
}
