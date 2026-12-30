use super::*;

impl Controller {
    /// Provision an isolated git worktree for a card, based on the card's
    /// execution override (base branch, default main). The worktree gets its
    /// own branch `entropy/<card>`; commits there never move the base.
    /// Re-provisioning returns the existing record when the path still exists.
    pub fn card_worktree(&self, card_id: &str) -> Result<serde_json::Value, String> {
        let card = self.board.card(card_id).map_err(|err| err.to_string())?;
        if let Some((path, branch, base, _)) = self.forge.worktree_get(card_id)? {
            if std::path::Path::new(&path).is_dir() {
                return Ok(serde_json::json!({
                    "card_id": card_id, "path": path, "branch": branch,
                    "base_branch": base, "existing": true
                }));
            }
            self.forge.worktree_delete(card_id)?;
        }
        let project = self
            .board
            .project(&card.project_id)
            .map_err(|err| err.to_string())?;
        let project_dir = self
            .workspace_root(&project)?
            .filter(|path| path.is_dir())
            .ok_or_else(|| "the project has no enrolled directory".to_string())?;
        if !self.on_phone() && !crate::folder_mode::has_git_base(&project_dir) {
            return Err(crate::folder_mode::needs_git(
                "A card worktree",
                &project_dir,
            ));
        }
        let override_ = self.overrides.get(card_id).map_err(|err| err.to_string())?;
        let base = override_
            .as_ref()
            .and_then(|o| o.base_branch.clone())
            .filter(|branch| !branch.trim().is_empty())
            // Then the merged target branch, if it holds all local commits.
            .or_else(|| crate::forge::merged_base::card_base(&project, &project_dir))
            .unwrap_or_else(|| Self::local_card_base(&project_dir));
        let guard = match Self::reuse_card_branch(&project_dir, &card.project_id, card_id)? {
            Some(guard) => guard,
            None => crate::execution::WorktreeGuard::create(
                &project_dir,
                &card.project_id,
                card_id,
                Some(&base),
            )
            .map_err(|err| err.to_string())?,
        };
        let path = guard.root.to_string_lossy().to_string();
        // The branch name follows the guard's convention.
        let branch = format!("entropy/{card_id}");
        self.forge
            .worktree_put(card_id, &card.project_id, &path, &branch, &base)
            .map_err(|err| err.to_string())?;
        // A manual run does not wait for the follow-up of a merge. Say which
        // base it got.
        if crate::forge::merged_base::following(&self.dir, &card.project_id) {
            self.board
                .conn_for_events()
                .map_err(|err| err.to_string())?
                .execute(
                    "INSERT INTO events (at, card_id, kind, detail) VALUES (?1, ?2, 'worktree.base_during_merge', ?3)",
                    rusqlite::params![
                        chrono::Utc::now().to_rfc3339(),
                        card_id,
                        serde_json::json!({"base_branch": base}).to_string()
                    ],
                )
                .map_err(|err| err.to_string())?;
        }
        // The guard intentionally leaks (keeps the worktree alive): it is the
        // card's working directory, not a scoped run. Removal goes through
        // card_worktree_remove.
        std::mem::forget(guard);
        Ok(serde_json::json!({
            "card_id": card_id, "path": path, "branch": branch,
            "base_branch": base, "existing": false
        }))
    }

    /// Record that a card run waits for an action of the operator. The caller
    /// parks the card as for a `question` call.
    pub(crate) fn ask_operator_to_act(
        &self,
        project: &str,
        card: &str,
        session: &str,
        agent: &str,
        profile: Option<&str>,
        action: &str,
    ) -> Result<String, String> {
        let kind = crate::interactions::Kind::Question;
        let action = crate::traces::TraceStore::redact(action);
        let mut payload = crate::interactions::action_request(&action);
        // A specialist gets only the answers to its own questions.
        if let Some(profile) = profile {
            payload["profile_id"] = serde_json::json!(profile);
        }
        let item =
            self.interactions
                .create(kind, project, Some(card), Some(session), agent, payload)?;
        let entry = serde_json::json!({"id":item.id,"kind":kind,"title":item.title()});
        self.sessions
            .append(session, "interaction", &entry.to_string())
            .map_err(|error| error.to_string())?;
        // No run waits for this answer: defer it to the next run of the card.
        self.interactions
            .wait(&item.id, std::time::Duration::ZERO)?;
        Ok(item.id)
    }

    /// The local base of a card worktree: main, then master, then HEAD.
    pub(crate) fn local_card_base(project_dir: &Path) -> String {
        ["main", "master"]
            .into_iter()
            .find(|branch| {
                crate::execution::controller_git()
                    .args(["rev-parse", "--verify", "--quiet", branch])
                    .current_dir(project_dir)
                    .output()
                    .is_ok_and(|out| out.status.success())
            })
            .unwrap_or("HEAD")
            .to_string()
    }

    /// Check out the branch that an earlier worktree of this card left, so its
    /// commits are not lost. None when the card has no branch yet.
    fn reuse_card_branch(
        project_dir: &Path,
        project_id: &str,
        card_id: &str,
    ) -> Result<Option<crate::execution::WorktreeGuard>, String> {
        let reference = format!("refs/heads/entropy/{card_id}");
        let exists = crate::execution::controller_git()
            .args(["show-ref", "--verify", "--quiet", &reference])
            .current_dir(project_dir)
            .status()
            .map_err(|err| err.to_string())?;
        if !exists.success() {
            return Ok(None);
        }
        if let Some(path) = Self::branch_worktree(project_dir, card_id)? {
            if Path::new(&path).exists() {
                return Err(format!(
                    "the card branch entropy/{card_id} is already checked out at {path}"
                ));
            }
            Self::worktree_git(project_dir, &["worktree", "remove", "--", &path])?;
        }
        let root = crate::types::scratch_root().join(format!(
            "wt-{project_id}-{card_id}-{}",
            uuid::Uuid::new_v4()
        ));
        let guard =
            crate::execution::WorktreeGuard::detached_at(project_dir, root.clone(), &reference)?;
        // The files already match the branch. Only attach HEAD to it.
        Self::worktree_git(&root, &["symbolic-ref", "HEAD", &reference])?;
        Ok(Some(guard))
    }

    /// The worktrees that Git records for a project: path and branch reference.
    fn git_worktrees(project_dir: &Path) -> Result<Vec<(String, String)>, String> {
        let list = Self::worktree_git(project_dir, &["worktree", "list", "--porcelain"])?;
        Ok(list
            .split("\n\n")
            .filter_map(|entry| {
                let field = |name| entry.lines().find_map(|line| line.strip_prefix(name));
                Some((
                    field("worktree ")?.to_string(),
                    field("branch ").unwrap_or_default().to_string(),
                ))
            })
            .collect())
    }

    fn branch_worktree(project_dir: &Path, card_id: &str) -> Result<Option<String>, String> {
        let wanted = format!("refs/heads/entropy/{card_id}");
        Ok(Self::git_worktrees(project_dir)?
            .into_iter()
            .find_map(|(path, branch)| (branch == wanted).then_some(path)))
    }

    /// Run a Git command and return its output, or the reason of Git.
    fn worktree_git(directory: &Path, args: &[&str]) -> Result<String, String> {
        let mut command = crate::execution::controller_git();
        command.args(args).current_dir(directory);
        let out = if args.first() == Some(&"worktree") {
            crate::execution::worktree_turn(directory, || command.output())
        } else {
            command.output()
        }
        .map_err(|err| err.to_string())?;
        if out.status.success() {
            return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
        }
        Err(format!(
            "git {} failed: {}",
            args[0],
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }

    /// Refuse to delete a worktree that holds work which is on no branch.
    fn check_worktree_saved(root: &Path) -> Result<(), String> {
        if !root.join(".git").exists() {
            return Err("the worktree has no Git data, so its files are not checked; pass force to delete it".into());
        }
        let dirty = Self::worktree_git(root, &["status", "--porcelain", "--untracked-files=all"])?
            .lines()
            .count();
        if dirty > 0 {
            return Err(format!(
                "the worktree has {dirty} uncommitted file(s); commit or stash them, or pass force"
            ));
        }
        let unsaved = Self::worktree_git(
            root,
            &[
                "rev-list",
                "--max-count=1",
                "HEAD",
                "--not",
                "--glob=refs/*",
            ],
        )?;
        if !unsaved.trim().is_empty() {
            return Err(
                "the worktree has commits that are on no branch; create a branch for them, or pass force"
                    .into(),
            );
        }
        Ok(())
    }

    /// Remove the worktree of a card. The card branch and its commits stay, and
    /// the next worktree of the card uses that branch again.
    /// Refuses when the worktree has uncommitted changes.
    pub fn card_worktree_remove(&self, card_id: &str, force: bool) -> Result<(), String> {
        let card = self.board.card(card_id).map_err(|err| err.to_string())?;
        let project = self
            .board
            .project(&card.project_id)
            .map_err(|err| err.to_string())?;
        let project_dir = self
            .workspace_root(&project)?
            .filter(|path| path.is_dir())
            .ok_or_else(|| "the project has no enrolled directory".to_string())?;
        let path = match self.forge.worktree_get(card_id)? {
            Some((path, ..)) => path,
            // Git can still list a worktree whose directory and record are gone.
            None => Self::branch_worktree(&project_dir, card_id)?
                .filter(|path| !Path::new(path).exists())
                .ok_or_else(|| format!("card {card_id} has no worktree"))?,
        };
        let root = std::path::PathBuf::from(&path);
        if root.is_dir() && !force {
            Self::check_worktree_saved(&root)?;
        }
        let mut args = vec!["worktree", "remove"];
        if force {
            args.push("--force");
        }
        args.extend(["--", &path]);
        if let Err(err) = Self::worktree_git(&project_dir, &args) {
            // Without a Git record only the directory is left to delete. The
            // directory name is unique, also when the path has a link in it.
            if Self::git_worktrees(&project_dir)?
                .iter()
                .any(|(listed, _)| Path::new(listed).file_name() == root.file_name())
            {
                return Err(err);
            }
        }
        crate::execution::remove_private_dir(&root)
            .map_err(|err| format!("could not delete the worktree directory: {err}"))?;
        self.forge
            .worktree_delete(card_id)
            .map_err(|err| err.to_string())
    }
}
