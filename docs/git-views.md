# Git timeline, branches, stashes and card worktrees

The Git page gives operators a local repository view: commit timeline with a
graph, branch and stash management, commit and file-history detail, and
per-card isolated worktrees. It reads the project's enrolled directory with
`git`; every operation uses argument vectors, never a shell.

## Principles

- **Reads are free; writes are explicit and reversible.** The UI exposes
  create, checkout, delete (merged only) and stash apply/pop/drop. It does not
  expose reset, clean, rebase, cherry-pick or force push; those stay in the
  operator's terminal.
- **The default branch is protected.** `delete` refuses `main`, `master` and
  `HEAD`, and git's `-d` (not `-D`) refuses unmerged branches.
- **Conflicts are reported, never auto-resolved.** A conflicted stash apply
  keeps the stash entry; the error text comes from git.

## Data model

| Endpoint | Returns |
| --- | --- |
| `GET /api/git/overview?project=&limit=` | `{timeline, branches, stashes, status}` in one call. |
| `GET /api/git/timeline?project=&limit=&since=&first_parent=&branch=` | Bounded commit page. |
| `GET /api/git/commit?project=&sha=` | `{summary:{files[],truncated}, patch}` with the patch capped at 256 KB. |
| `GET /api/git/file_history?project=&path=&limit=` | Commits touching one file. |
| `GET /api/git/branches?project=` | Branch rows with upstream and ahead/behind. |
| `GET /api/git/stashes?project=` | Stash rows with index, message and branch. |
| `POST /api/git/branches` | `{project_id, action, name}`; `create`, `checkout_new`, `checkout`, `delete`. |
| `POST /api/git/stashes` | `{project_id, action, message?, index?}`; `push`, `apply`, `pop`, `drop`. |

A `CommitRow` carries `sha`, `short_sha`, `parents[]`, `subject`, `author`,
`email`, `at`, `refs[]` (`head`, `tag`, `branch`, `remote`), and per-commit
`files_changed`, `insertions`, `deletions` from `--numstat`. `GraphRow` carries
`sha`, `parents[]` and `refs[]` so the web UI can draw lanes without
reimplementing topology.

Pagination is stable: `--topo-order` with a `--skip` computed from the cursor's
position, so page boundaries do not shuffle. The cursor is the previous page's
last `short_sha`, and it is exclusive. `first_parent=1` (the default) follows
the main line; `first_parent=0` adds `--all`.

`status` comes from `git status -b --porcelain` plus `rev-parse`: branch,
upstream, ahead, behind, dirty file count and short `HEAD`.

The timeline accepts a branch name or an object ID only for `branch` and
`since`. It refuses options, revision expressions and reflog selectors with
status 400.

## Branch and stash rules

- Branch names are validated before git sees them: no leading `-`, no
  whitespace, no `~^:?*[\` or shell metacharacters, no `..`, no `.lock`
  suffix.
- `checkout` carries uncommitted changes; git refuses when that would
  conflict, and the refusal is surfaced as the error.
- `stash push` includes untracked files (`--include-untracked`) and takes an
  optional message. `apply` keeps the entry, `pop` removes it on success, and
  `drop` discards one entry only.

**Known defect in v0.4.0:** Git selects stash entries by position. If another
client changes the stash list after you select an entry, `apply`, `pop` or
`drop` can act on the wrong entry. `pop` and `drop` can cause data loss.
Stop other stash operations in all worktrees of the repository. Refresh the
list and check the entry before you proceed. If you cannot prevent concurrent
changes, do not use these actions.

## Card worktrees

A card can declare worktree execution through its execution override:
`{"worktree": true, "base_branch": "main"}`. The controller provisions an
isolated git worktree on demand.

| Endpoint | Behaviour |
| --- | --- |
| `GET /api/cards/:id/worktree` | Provisions on first call and returns `{card_id, path, branch, base_branch, existing}`. Idempotent while the path still exists. |
| `DELETE /api/cards/:id/worktree?force=1` | Removes the worktree and keeps the card branch. Refuses uncommitted files or commits on no branch, unless `force=1`. |

The worktree's branch is `entropy/<card-id>` (or a random name if the card id
is unsafe) created from the base branch, so commits in the worktree never move
the base. The base branch defaults to `main` when it exists, then `master`,
then `HEAD`. Provisioning records the worktree in `forge.db`; removal deletes
the record and runs `git worktree remove`.

## Relationship to the GitLab integration

`docs/git-and-gitlab.md` covers the remote forge. This page is the local
repository surface; the GitLab page is issues, merge requests and card links.
The two connect through cards: a card can carry a forge link and a worktree at
the same time.

## Safety notes

- Nothing in this surface stages, commits, pushes or rewrites history. The
  timeline and diffs are read-only.
- `stash drop` and branch `delete` are the only destructive operations, both
  guarded (confirmation in the UI, `-d` and default-branch refusal in git).
- All remote text and all diff content is untrusted data rendered as text.
