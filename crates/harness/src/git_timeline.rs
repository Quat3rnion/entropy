//! Local git timeline, branches, stashes and QoL reads.
//!
//! Every operation runs `git` with an argument vector in the project's
//! directory. Reads never mutate state. Writes are explicit and named: branch
//! create/checkout/delete, stash push/pop/apply/drop. There is no reset,
//! clean, rebase, force-push or any command that discards work; an operator
//! who wants those runs them in a terminal.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;

const MAX_FILES_PER_COMMIT: usize = 200;
const MAX_DIFF_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitViewError {
    NoDirectory,
    NotARepo(String),
    Git(String),
    Invalid(String),
}

impl std::fmt::Display for GitViewError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoDirectory => write!(f, "the project has no enrolled directory"),
            Self::NotARepo(msg) => write!(f, "not a git repository: {msg}"),
            Self::Git(msg) => write!(f, "git failed: {msg}"),
            Self::Invalid(msg) => write!(f, "invalid request: {msg}"),
        }
    }
}
impl std::error::Error for GitViewError {}

fn run(directory: &Path, args: &[&str]) -> Result<String, GitViewError> {
    let mut command = crate::execution::controller_git();
    command.args(args).current_dir(directory);
    // These read the list of worktrees.
    let out = if matches!(args.first(), Some(&("branch" | "switch" | "for-each-ref")))
        || args.contains(&"--all")
    {
        crate::execution::worktree_turn(directory, || command.output())
    } else {
        command.output()
    }
    .map_err(|e| GitViewError::Git(e.to_string()))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if stderr.contains("not a git repository") {
            return Err(GitViewError::NotARepo(stderr.chars().take(200).collect()));
        }
        return Err(GitViewError::Git(stderr.chars().take(400).collect()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

fn safe_branch(name: &str) -> Result<(), GitViewError> {
    if name.trim().is_empty()
        || name.len() > 200
        || name.starts_with('-')
        || name.chars().any(|c| {
            c.is_whitespace()
                || matches!(
                    c,
                    '~' | '^'
                        | ':'
                        | '?'
                        | '*'
                        | '['
                        | '\\'
                        | ';'
                        | '&'
                        | '|'
                        | '$'
                        | '`'
                        | '\''
                        | '"'
                )
        })
        || name.ends_with(".lock")
        || name.contains("..")
        || name.contains("@{")
    {
        return Err(GitViewError::Invalid(format!(
            "'{name}' is not a valid branch name"
        )));
    }
    Ok(())
}

/// Accept a full or abbreviated object ID only. Revision expressions, branch
/// names and options are refused.
fn object_id(value: &str) -> Result<(), GitViewError> {
    if !(4..=64).contains(&value.len()) || !value.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(GitViewError::Invalid(
            "a commit must be named by its object ID".into(),
        ));
    }
    Ok(())
}

/// A ref decoration parsed from `log --decorate`: branch names and tags that
/// point at a commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitRef {
    pub name: String,
    pub kind: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommitRow {
    pub sha: String,
    pub short_sha: String,
    pub parents: Vec<String>,
    pub subject: String,
    pub author: String,
    pub email: String,
    pub at: DateTime<Utc>,
    pub refs: Vec<CommitRef>,
    pub files_changed: u64,
    pub insertions: Option<u64>,
    pub deletions: Option<u64>,
}

/// One lane assignment for the graph: a commit's parent links in order, so
/// the web UI can draw lanes without reimplementing topological logic.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GraphRow {
    pub sha: String,
    pub parents: Vec<String>,
    pub refs: Vec<CommitRef>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Timeline {
    pub commits: Vec<CommitRow>,
    pub graph: Vec<GraphRow>,
    /// True when more commits exist beyond `limit`.
    pub has_more: bool,
    pub branch: String,
}

/// Parse `--pretty=tformat:...%s%x00`: NUL-terminated records, unit-separated fields.
/// output. Unit-separator fields, record-separator rows.
fn parse_log(raw: &str) -> Vec<(Vec<String>, String)> {
    let mut rows = Vec::new();
    for record in raw.split('\0') {
        let record = record.trim_start_matches('\n');
        if record.trim().is_empty() {
            continue;
        }
        rows.push((
            record
                .split('\x1f')
                .map(|field| field.trim().to_string())
                .collect(),
            record.to_string(),
        ));
    }
    rows
}

fn parse_refs(field: &str) -> Vec<CommitRef> {
    let mut out = Vec::new();
    for part in field.split(", ") {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        // `HEAD -> main`, `tag: v1.2`, `origin/main`
        let name = part
            .strip_prefix("HEAD -> ")
            .or_else(|| part.strip_prefix("tag: "))
            .unwrap_or(part);
        let kind = if part.starts_with("HEAD -> ") {
            "head"
        } else if part.starts_with("tag: ") {
            "tag"
        } else if part.starts_with("origin/")
            || part.starts_with("upstream/")
            || part.contains('/')
                && part
                    .split('/')
                    .next()
                    .map(|prefix| {
                        // A remote-tracking ref's first path component is a remote
                        // name; a local branch like feature/x has no remote prefix in
                        // %D output. "remotes/" appears with --decorate=full.
                        prefix == "remotes"
                    })
                    .unwrap_or(false)
        {
            "remote"
        } else {
            "branch"
        };
        out.push(CommitRef {
            name: name.to_string(),
            kind: kind.to_string(),
        });
    }
    out
}

fn numstat(directory: &Path, sha: &str) -> (u64, u64, u64) {
    let out = match run(directory, &["show", "--numstat", "--format=", sha]) {
        Ok(text) => text,
        Err(_) => return (0, 0, 0),
    };
    let mut files = 0u64;
    let mut ins = 0u64;
    let mut del = 0u64;
    for line in out.lines() {
        let mut parts = line.split('\t');
        let added = parts.next().unwrap_or("");
        let removed = parts.next().unwrap_or("");
        if parts.next().is_some() {
            files += 1;
            ins += added.parse::<u64>().unwrap_or(0);
            del += removed.parse::<u64>().unwrap_or(0);
        }
    }
    (files, ins, del)
}

/// Commit timeline for one branch, newest first, first-parent when `first_parent`
/// is set so the main history stays readable. `since` is a short sha: pagination
/// resumes from it.
pub fn timeline(
    directory: &Path,
    branch: Option<&str>,
    first_parent: bool,
    limit: usize,
    since: Option<&str>,
) -> Result<Timeline, GitViewError> {
    let limit = limit.clamp(1, 200);
    let branch = branch.filter(|value| !value.is_empty());
    if let Some(branch) = branch {
        safe_branch(branch)?;
    }
    let since = since.filter(|value| !value.is_empty());
    if let Some(since) = since {
        object_id(since)?;
    }
    let mut args: Vec<&str> = vec![
        "log",
        "--pretty=tformat:%H%x1f%h%x1f%P%x1f%an%x1f%ae%x1f%aI%x1f%D%x1f%s%x00",
        "--date=iso-strict",
        "--decorate=short",
    ];
    args.push(if first_parent {
        "--first-parent"
    } else {
        "--all"
    });
    // Stable topological order makes --skip pagination deterministic.
    args.push("--topo-order");
    // The cursor is exclusive: skip everything at or before it.
    // rev-list --count <cursor> already includes the cursor itself, so
    // skipping that many resumes exactly after it.
    // Position of the cursor in the same ordering the log uses:
    // total commits minus the cursor's own ancestor chain gives the number
    // of newer commits, which is exactly what --skip must pass over.
    let skip = match since {
        Some(since) => {
            let mut total_args = vec!["rev-list", "--count"];
            let mut cursor_args = vec!["rev-list", "--count"];
            if first_parent {
                total_args.push("--first-parent");
                cursor_args.push("--first-parent");
            } else {
                total_args.push("--all");
            }
            let head = "HEAD".to_string();
            total_args.push(&head);
            cursor_args.push("--end-of-options");
            cursor_args.push(since);
            cursor_args.push("--");
            let total = run(directory, &total_args)?
                .trim()
                .parse::<usize>()
                .unwrap_or(0);
            let up_to = run(directory, &cursor_args)?
                .trim()
                .parse::<usize>()
                .unwrap_or(0);
            // The cursor's position in this order is total - up_to; page 2
            // starts after it.
            total.saturating_sub(up_to) + 1
        }
        None => 0,
    };
    let skip_str = skip.to_string();
    let limit_str = (limit + 1).to_string();
    if skip > 0 {
        args.push("--skip");
        args.push(&skip_str);
    }
    args.push("-n");
    args.push(&limit_str);
    if let Some(branch) = branch {
        args.push("--end-of-options");
        args.push(branch);
        args.push("--");
    }
    let raw = run(directory, &args)?;
    let rows = parse_log(&raw);
    let has_more = rows.len() > limit;
    let rows: Vec<_> = rows.into_iter().take(limit).collect();
    let mut commits = Vec::new();
    let mut graph = Vec::new();
    for (fields, _) in &rows {
        if fields.len() < 8 {
            continue;
        }
        let sha = fields[0].clone();
        let refs = parse_refs(&fields[6]);
        let (files_changed, insertions, deletions) = numstat(directory, &sha);
        commits.push(CommitRow {
            sha: sha.clone(),
            short_sha: fields[1].clone(),
            parents: fields[2].split_whitespace().map(str::to_string).collect(),
            subject: fields[7].clone(),
            author: fields[3].clone(),
            email: fields[4].clone(),
            at: fields[5].parse().unwrap_or_else(|_| Utc::now()),
            refs,
            files_changed,
            insertions: Some(insertions),
            deletions: Some(deletions),
        });
        graph.push(GraphRow {
            sha: sha.clone(),
            parents: fields[2].split_whitespace().map(str::to_string).collect(),
            refs: parse_refs(&fields[6]),
        });
        let _ = sha;
    }
    let branch_name = run(directory, &["rev-parse", "--abbrev-ref", "HEAD"])
        .ok()
        .map(|text| text.trim().to_string())
        .unwrap_or_default();
    Ok(Timeline {
        commits,
        graph,
        has_more,
        branch: branch_name,
    })
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BranchRow {
    pub name: String,
    pub current: bool,
    pub head: String,
    pub upstream: Option<String>,
    pub ahead: u64,
    pub behind: u64,
    pub last_commit_subject: String,
    pub last_commit_at: DateTime<Utc>,
    pub last_commit_author: String,
    pub worktree: Option<String>,
}

/// Local and remote-tracking branches with ahead/behind against upstream.
pub fn branches(directory: &Path) -> Result<Vec<BranchRow>, GitViewError> {
    let raw = run(
        directory,
        &[
            "for-each-ref",
            "--format=%(refname:short)%09%(objectname:short)%09%(upstream:short)%09%(upstream:track)%09%(contents:subject)%09%(committerdate:iso-strict)%09%(authorname)%09%(worktreepath)",
            "--sort=-committerdate",
            "refs/heads",
            "refs/remotes",
        ],
    )?;
    let mut out = Vec::new();
    let current = run(directory, &["rev-parse", "--abbrev-ref", "HEAD"])
        .map(|text| text.trim().to_string())
        .unwrap_or_default();
    for line in raw.lines() {
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() < 8 || fields[0].is_empty() {
            continue;
        }
        let track = fields[3];
        let (mut ahead, mut behind) = (0u64, 0u64);
        for token in track.trim_matches(['[', ']']).split(',') {
            let token = token.trim();
            if let Some(count) = token.strip_prefix("ahead ") {
                ahead = count.parse().unwrap_or(0);
            } else if let Some(count) = token.strip_prefix("behind ") {
                behind = count.parse().unwrap_or(0);
            }
        }
        let worktree = if fields[7].trim().is_empty() {
            None
        } else {
            Some(fields[7].trim().to_string())
        };
        out.push(BranchRow {
            name: fields[0].to_string(),
            current: fields[0] == current,
            head: fields[1].to_string(),
            upstream: if fields[2].trim().is_empty() {
                None
            } else {
                Some(fields[2].trim().to_string())
            },
            ahead,
            behind,
            last_commit_subject: fields[4].to_string(),
            last_commit_at: fields[5].parse().unwrap_or_else(|_| Utc::now()),
            last_commit_author: fields[6].to_string(),
            worktree,
        });
    }
    Ok(out)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StashRow {
    pub index: u64,
    pub message: String,
    pub branch: String,
    pub at: DateTime<Utc>,
    pub sha: String,
}

/// Stash list, newest first, with the branch each stash was made on.
pub fn stashes(directory: &Path) -> Result<Vec<StashRow>, GitViewError> {
    let raw = run(
        directory,
        &[
            "stash",
            "list",
            "--date=iso-strict",
            "--format=%gd%x09%H%x09%gs%x09%aI",
        ],
    )?;
    let mut out = Vec::new();
    for line in raw.lines() {
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() < 4 {
            continue;
        }
        // `stash@{0}` and `On main: message`. Newer git prints
        // `stash@{0}` only when `--format` includes %gd; some builds
        // abbreviate it, so fall back to the line position.
        let index = fields[0]
            .trim_start_matches("stash@{")
            .trim_end_matches('}')
            .parse()
            .unwrap_or(out.len() as u64);
        let message = fields[2]
            .split_once(": ")
            .map(|(_, message)| message.to_string())
            .unwrap_or_else(|| fields[2].to_string());
        let branch = fields[2]
            .strip_prefix("On ")
            .and_then(|rest| rest.split(": ").next())
            .unwrap_or("")
            .to_string();
        out.push(StashRow {
            index,
            message,
            branch,
            at: fields[3].parse().unwrap_or_else(|_| Utc::now()),
            sha: fields[1].to_string(),
        });
    }
    Ok(out)
}

/// Per-file stats and a bounded patch for one commit, both against the first
/// parent for merges.
pub fn commit_diff(directory: &Path, sha: &str) -> Result<(Value, String), GitViewError> {
    object_id(sha)?;
    let raw = run(
        directory,
        &[
            "show",
            "--diff-merges=first-parent",
            "--format=",
            "--numstat",
            sha,
        ],
    )?;
    let mut files: Vec<Value> = Vec::new();
    for line in raw.lines() {
        let mut parts = line.split('\t');
        let added = parts.next().unwrap_or("");
        let removed = parts.next().unwrap_or("");
        if let Some(path) = parts.next() {
            files.push(json!({
                "path": path,
                "insertions": added.parse::<u64>().unwrap_or(0),
                "deletions": removed.parse::<u64>().unwrap_or(0),
                "binary": added == "-" || removed == "-",
            }));
        }
    }
    let full = run(
        directory,
        &[
            "show",
            "--diff-merges=first-parent",
            "--format=",
            "--patch",
            sha,
        ],
    )?;
    let truncated = full.len() > MAX_DIFF_BYTES;
    let patch: String = if truncated {
        full.chars().take(MAX_DIFF_BYTES).collect()
    } else {
        full
    };
    Ok((
        json!({
            "sha": sha,
            "files": files.into_iter().take(MAX_FILES_PER_COMMIT).collect::<Vec<_>>(),
            "truncated": truncated,
        }),
        patch,
    ))
}

/// Which commits touched one file, newest first.
pub fn file_history(
    directory: &Path,
    path: &str,
    limit: usize,
) -> Result<Vec<CommitRow>, GitViewError> {
    if path.contains("..") || path.starts_with('/') || path.contains('\0') {
        return Err(GitViewError::Invalid("path must be relative".into()));
    }
    let limit = limit.clamp(1, 100);
    let limit_str = limit.to_string();
    let raw = run(
        directory,
        &[
            "log",
            "--pretty=tformat:%H%x1f%h%x1f%P%x1f%an%x1f%ae%x1f%aI%x1f%D%x1f%s%x00",
            "--date=iso-strict",
            "--decorate=short",
            "-n",
            &limit_str,
            "--follow",
            "--",
            path,
        ],
    )?;
    let mut out = Vec::new();
    for (fields, _) in parse_log(&raw) {
        if fields.len() < 8 {
            continue;
        }
        out.push(CommitRow {
            sha: fields[0].clone(),
            short_sha: fields[1].clone(),
            parents: fields[2].split_whitespace().map(str::to_string).collect(),
            subject: fields[7].clone(),
            author: fields[3].clone(),
            email: fields[4].clone(),
            at: fields[5].parse().unwrap_or_else(|_| Utc::now()),
            refs: parse_refs(&fields[6]),
            files_changed: 1,
            insertions: None,
            deletions: None,
        });
    }
    Ok(out)
}

/// Explicit, non-destructive writes. Every command here keeps work or is
/// reversible through git itself; nothing resets, cleans or force-updates.
pub mod write {
    use super::{run, safe_branch, GitViewError};
    use std::path::Path;

    /// Create a branch at the current HEAD without checking it out.
    pub fn create_branch(directory: &Path, name: &str) -> Result<(), GitViewError> {
        safe_branch(name)?;
        run(directory, &["branch", name]).map(|_| ())
    }

    /// Create a branch and switch to it. Uncommitted changes come along.
    pub fn checkout_new_branch(directory: &Path, name: &str) -> Result<(), GitViewError> {
        safe_branch(name)?;
        run(directory, &["switch", "-c", name]).map(|_| ())
    }

    /// Switch to an existing local branch. Uncommitted changes must not
    /// conflict; git refuses when they do, and that error is returned as-is.
    pub fn checkout(directory: &Path, name: &str) -> Result<(), GitViewError> {
        safe_branch(name)?;
        run(directory, &["switch", name]).map(|_| ())
    }

    /// Delete a fully merged local branch. `-d` (not `-D`) refuses
    /// unmerged branches, so work cannot be lost here.
    pub fn delete_branch(directory: &Path, name: &str) -> Result<(), GitViewError> {
        safe_branch(name)?;
        if name == "main" || name == "master" || name == "HEAD" {
            return Err(GitViewError::Invalid(
                "refusing to delete the default branch".into(),
            ));
        }
        run(directory, &["branch", "-d", name]).map(|_| ())
    }

    /// Stash everything, including untracked files, with a message.
    pub fn stash_push(directory: &Path, message: &str) -> Result<(), GitViewError> {
        if message.chars().count() > 300 {
            return Err(GitViewError::Invalid("stash message is too long".into()));
        }
        run(
            directory,
            &["stash", "push", "--include-untracked", "-m", message],
        )
        .map(|_| ())
    }

    /// Apply a stash and keep it in the list. Conflicts are returned as-is:
    /// resolving them is a human decision in the checkout.
    pub fn stash_apply(directory: &Path, index: u64) -> Result<(), GitViewError> {
        run(
            directory,
            &["stash", "apply", &format!("stash@{{{index}}}")],
        )
        .map(|_| ())
    }

    /// Apply a stash and drop it.
    pub fn stash_pop(directory: &Path, index: u64) -> Result<(), GitViewError> {
        run(directory, &["stash", "pop", &format!("stash@{{{index}}}")]).map(|_| ())
    }

    /// Drop one stash. This discards that snapshot only, and it is
    /// recoverable from the stash commit sha for a while via reflog.
    pub fn stash_drop(directory: &Path, index: u64) -> Result<(), GitViewError> {
        run(directory, &["stash", "drop", &format!("stash@{{{index}}}")]).map(|_| ())
    }
}

/// Everything the UI needs for one project's git overview in a single call:
/// timeline head, branches, stashes and worktree status.
pub fn overview(
    directory: &Path,
    include_remote: bool,
    limit: usize,
) -> Result<BTreeMap<String, serde_json::Value>, GitViewError> {
    let mut out = BTreeMap::new();
    let timeline = timeline(directory, None, false, limit, None)?;
    out.insert(
        "timeline".to_string(),
        serde_json::to_value(&timeline).map_err(|e| GitViewError::Git(e.to_string()))?,
    );
    let mut all_branches = branches(directory)?;
    if !include_remote {
        all_branches.retain(|branch| !branch.name.contains('/'));
    }
    out.insert(
        "branches".to_string(),
        serde_json::to_value(&all_branches).map_err(|e| GitViewError::Git(e.to_string()))?,
    );
    let stashes = stashes(directory)?;
    out.insert(
        "stashes".to_string(),
        serde_json::to_value(&stashes).map_err(|e| GitViewError::Git(e.to_string()))?,
    );
    let status = crate::gitlab::worktree_status(directory).map_err(GitViewError::Git)?;
    out.insert(
        "status".to_string(),
        serde_json::to_value(&status).map_err(|e| GitViewError::Git(e.to_string()))?,
    );
    Ok(out)
}
