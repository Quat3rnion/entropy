//! Project directories and SSHGit enrollment.
//!
//! Clone URLs are validated before Git starts. Git takes argument vectors
//! rather than a shell command. Hosts use SSH; phones use HTTPS and obtain
//! credentials from the controller secret store, not from project records.

use crate::board::{Board, BoardError, Project};
use crate::types::scratch_root;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitProjectError {
    InvalidUrl(String),
    InvalidDirectory(String),
    Git(String),
}

impl std::fmt::Display for GitProjectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidUrl(msg) => write!(f, "invalid SSH URL: {msg}"),
            Self::InvalidDirectory(msg) => write!(f, "invalid directory: {msg}"),
            Self::Git(msg) => write!(f, "git failed: {msg}"),
        }
    }
}
impl std::error::Error for GitProjectError {}

/// Accept scp-style `git@host:path` and `ssh://host/path` only. Reject shell
/// metacharacters and embedded passwords before Git sees the URL.
pub fn validate_ssh_url(url: &str) -> Result<(), GitProjectError> {
    let url = url.trim();
    if url.is_empty() {
        return Err(GitProjectError::InvalidUrl("empty".to_string()));
    }
    let scp = url.starts_with("git@") && url.contains(':');
    let scheme = url.starts_with("ssh://") && url.len() > "ssh://".len();
    if !scp && !scheme {
        return Err(GitProjectError::InvalidUrl(
            "expected git@host:path or ssh://host/path".to_string(),
        ));
    }
    let forbidden = [
        ' ', '\t', '\n', '\r', ';', '|', '&', '$', '`', '\'', '"', '\\',
    ];
    if url.chars().any(|c| forbidden.contains(&c)) {
        return Err(GitProjectError::InvalidUrl(
            "contains whitespace or shell metacharacters".to_string(),
        ));
    }
    if let Some((userinfo, _)) = url.split_once('@') {
        let userinfo = userinfo.rsplit("//").next().unwrap_or(userinfo);
        if userinfo.contains(':') {
            return Err(GitProjectError::InvalidUrl(
                "embedded credentials are not allowed".to_string(),
            ));
        }
    }
    Ok(())
}

fn run_git(args: &[&str], dir: Option<&Path>) -> Result<String, GitProjectError> {
    let mut command = std::process::Command::new("git");
    command.args(args);
    if let Some(dir) = dir {
        command.current_dir(dir);
    }
    let out = command
        .output()
        .map_err(|e| GitProjectError::Git(e.to_string()))?;
    if !out.status.success() {
        return Err(GitProjectError::Git(
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub(crate) fn phone_endpoint(input: &str) -> Result<url::Url, String> {
    let url = url::Url::parse(input).map_err(|_| "Enter an HTTPS Git URL.")?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() == "/"
    {
        return Err("Enter an HTTPS Git URL without credentials, a query, or a fragment.".into());
    }
    Ok(url)
}

impl crate::controller::Controller {
    pub(crate) fn phone_branch_status(
        &self,
        id: &str,
        review: &serde_json::Value,
    ) -> Option<serde_json::Value> {
        let card = self.board.card(id).ok()?;
        let repo = self.board.project(&card.project_id).ok()?;
        let url = phone_endpoint(repo.git_url.as_deref()?).ok()?;
        let attempt = review["attempt_id"].as_str()?;
        let sha = review["checks"]["candidate_revision"].as_str()?;
        let record = self
            .effects
            .get(&crate::effect::effect_key(&[
                "publish.phone_branch",
                id,
                attempt,
                sha,
                url.as_str(),
            ]))
            .ok()??;
        let branch = record.result_ref.as_deref()?.strip_prefix("refs/heads/")?;
        Some(phone_branch_result(branch, sha))
    }

    pub(crate) fn phone_candidate_patch(&self, card_id: &str) -> Result<Vec<u8>, String> {
        use std::io::Read;
        use std::process::Stdio;
        let card = self.board.card(card_id).map_err(|err| err.to_string())?;
        let review = self
            .board
            .review_state(card_id)
            .map_err(|err| err.to_string())?;
        let revision = |field: &str| {
            review["checks"][field]
                .as_str()
                .filter(|value| {
                    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
                })
                .ok_or("There is no Git candidate to export.")
        };
        let root = self.phone_workspace(&card.project_id, false)?;
        let candidate = revision("candidate_revision")?;
        if crate::verifier::git(
            &root,
            &[
                "rev-parse",
                "--verify",
                &format!("refs/entropy/verified/{candidate}"),
            ],
        )? != candidate
        {
            return Err("The candidate Git commit is no longer available.".into());
        }
        let mut git = crate::execution::controller_git()
            .current_dir(root)
            .args([
                "diff",
                "--binary",
                "--full-index",
                "--no-ext-diff",
                "--no-textconv",
                revision("base_revision")?,
                candidate,
                "--",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| err.to_string())?;
        const MAX: usize = 16 * 1024 * 1024;
        let mut bytes = Vec::new();
        let read = git
            .stdout
            .take()
            .expect("piped Git diff")
            .take(MAX as u64 + 1)
            .read_to_end(&mut bytes);
        if read.is_err() || bytes.len() > MAX {
            let _ = git.kill();
            let _ = git.wait();
            return Err("Could not read the patch or it exceeds 16 MiB.".into());
        }
        if !git.wait().map_err(|err| err.to_string())?.success() {
            return Err("Git could not export the candidate patch.".into());
        }
        Ok(bytes)
    }

    pub(crate) fn create_phone_project(
        &self,
        name: &str,
        git_url: Option<&str>,
    ) -> Result<Project, String> {
        let source = git_url.map(phone_endpoint).transpose()?;
        let project = self
            .board
            .create_project(name)
            .map_err(|err| err.to_string())?;
        let root = match self.phone_workspace(&project.id, true) {
            Ok(root) => root,
            Err(error) => {
                let _ = self.board.delete_project(&project.id);
                return Err(error);
            }
        };
        let result = (|| {
            let path = root.to_str().ok_or("Invalid phone workspace path.")?;
            if let Some(url) = &source {
                let mut cmd = crate::execution::controller_git();
                self.phone_git_credentials(&mut cmd, url)?;
                let out = cmd
                    .args([
                        "clone",
                        "--depth",
                        "1",
                        "--no-local",
                        "--",
                        url.as_str(),
                        path,
                    ])
                    .output()
                    .map_err(|err| err.to_string())?;
                if !out.status.success() {
                    return Err("Git clone failed. Check the HTTPS URL and Git credentials.".into());
                }
            } else {
                crate::verifier::git(&root, &["init", "-q", "-b", "main"])?;
                crate::verifier::git(
                    &root,
                    &[
                        "-c",
                        "user.name=Entropy",
                        "-c",
                        "user.email=entropy@localhost",
                        "commit",
                        "-q",
                        "--allow-empty",
                        "-m",
                        "Initialize workspace",
                    ],
                )?;
            }
            let branch =
                crate::verifier::git(&root, &["symbolic-ref", "--quiet", "--short", "HEAD"]).ok();
            self.board
                .set_project_location(
                    &project.id,
                    path,
                    source.as_ref().map(url::Url::as_str),
                    branch.as_deref(),
                )
                .map_err(|err| err.to_string())
        })();
        if result.is_err() {
            let _ = std::fs::remove_dir_all(&root);
            let _ = self.board.delete_project(&project.id);
        }
        result
    }

    pub(crate) fn phone_git_credentials(
        &self,
        cmd: &mut std::process::Command,
        url: &url::Url,
    ) -> Result<(), String> {
        // Named credentials are set by the operator in the secret store,
        // never copied into project configuration or command arguments.
        let project = format!("git:{url}");
        if let Ok(token) = self.secrets.resolve_named(&project, "token") {
            cmd.env("ENTROPY_GIT_TOKEN", token).env(
                "ENTROPY_GIT_USER",
                self.secrets
                    .resolve_named(&project, "username")
                    .unwrap_or_else(|_| "x-access-token".into()),
            );
        }
        Ok(())
    }

    pub(crate) fn save_phone_git_credential(
        &self,
        value: &serde_json::Value,
    ) -> Result<(), String> {
        let url = phone_endpoint(value["url"].as_str().unwrap_or(""))?;
        let key = format!("git:{url}");
        let token = value["token"]
            .as_str()
            .ok_or("Enter the Git access token.")?;
        let username = value["username"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("x-access-token");
        if [token, username].iter().any(|s| s.contains(['\r', '\n'])) {
            return Err("Git credentials cannot contain line breaks.".into());
        }
        self.secrets.save_named(&key, "token", token)?;
        self.secrets.save_named(&key, "username", username)
    }

    pub(crate) fn publish_phone_branch(
        &self,
        id: &str,
        value: &serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        use crate::{board::CardStatus, effect::effect_key, verifier};

        let _activity = self.phone_runs.start()?;
        let _lock = self.publish_gate.lock().map_err(|err| err.to_string())?;
        let card = self.board.card(id).map_err(|err| err.to_string())?;
        let project = self
            .board
            .project(&card.project_id)
            .map_err(|err| err.to_string())?;
        if self
            .board
            .project_settings(&project.id)
            .map_err(|err| err.to_string())?
            .network_forbidden()
        {
            return Err("Project policy does not allow Git publication on the network.".into());
        }
        let review = self.board.review_state(id).map_err(|err| err.to_string())?;
        let attempt = review["attempt_id"]
            .as_str()
            .ok_or("There is no candidate to publish.")?;
        let sha = review["checks"]["candidate_revision"]
            .as_str()
            .filter(|value| {
                matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
            })
            .ok_or("The candidate has no Git commit.")?;
        if card.status != CardStatus::Done
            || value["attempt_id"].as_str() != Some(attempt)
            || !review["history"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|event| event["kind"] == "review.approved" && event["attempt_id"] == attempt)
        {
            return Err("Approve this exact candidate before publishing a branch.".into());
        }
        let url = phone_endpoint(
            project
                .git_url
                .as_deref()
                .ok_or("This project has no HTTPS Git remote.")?,
        )?;
        let root = self.phone_workspace(&project.id, false)?;
        let sealed = format!("refs/entropy/verified/{sha}");
        if verifier::git(&root, &["rev-parse", "--verify", &sealed])? != sha {
            return Err("The approved Git commit is no longer available.".into());
        }
        let branch = format!("entropy/{id}-{}", &sha[..12]);
        let reference = format!("refs/heads/{branch}");
        if card.project_id != project.id
            || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err("The card cannot be mapped to a Git branch.".into());
        }
        let git = || {
            let mut cmd = crate::execution::controller_git();
            self.phone_git_credentials(&mut cmd, &url)?;
            cmd.current_dir(&root);
            Ok::<_, String>(cmd)
        };
        let key = effect_key(&["publish.phone_branch", id, attempt, sha, url.as_str()]);
        let observed = git()?
            .args(["ls-remote", "--refs", "--", url.as_str(), &reference])
            .output()
            .map_err(|err| err.to_string())?;
        if !observed.status.success() {
            return Err(
                "Cannot read the remote branch. Check the network and Git credentials.".into(),
            );
        }
        let observed = String::from_utf8_lossy(&observed.stdout);
        if let Some((head, _)) = observed.trim().split_once('\t') {
            if head != sha {
                return Err("The remote branch has a different commit. Nothing was pushed.".into());
            }
            self.effects.begin(&key, attempt)?;
            self.effects.reconcile(&key, &reference)?;
        } else {
            if self.effects.get(&key)?.is_some() {
                return Err("The result of an earlier push is unknown. Check the remote; the phone will not replay it.".into());
            }
            // A new reservation is durable before the Git process starts.
            // The publication lock makes the read/reserve sequence exclusive.
            self.effects.begin(&key, attempt)?;
            let push = git()?
                .args([
                    "push",
                    "--no-verify",
                    &format!("--force-with-lease={reference}:"),
                    "--",
                    url.as_str(),
                    &format!("{sealed}:{reference}"),
                ])
                .output()
                .map_err(|err| err.to_string())?;
            if !push.status.success() {
                return Err(
                    "Git did not confirm the push. Check the remote branch and credential.".into(),
                );
            }
            self.effects.complete(&key, &reference)?;
        }
        Ok(phone_branch_result(&branch, sha))
    }
}

fn phone_branch_result(branch: &str, sha: &str) -> serde_json::Value {
    serde_json::json!({"status":"branch_pushed","message":"Branch pushed (no PR on this phone)","branch":branch,"revision":sha})
}

fn default_branch(root: &Path) -> Option<String> {
    run_git(&["symbolic-ref", "--quiet", "--short", "HEAD"], Some(root))
        .ok()
        .filter(|branch| !branch.is_empty())
}

/// Enroll an existing local checkout as the project's working directory.
pub fn locate(board: &Board, id: &str, directory: &str) -> Result<Project, GitProjectError> {
    let path = PathBuf::from(directory);
    if !path.is_dir() {
        return Err(GitProjectError::InvalidDirectory(
            "directory does not exist".to_string(),
        ));
    }
    let head = run_git(&["rev-parse", "--git-dir"], Some(&path))?;
    if head.is_empty() {
        return Err(GitProjectError::InvalidDirectory(
            "not a Git checkout".to_string(),
        ));
    }
    let canonical = path
        .canonicalize()
        .map_err(|e| GitProjectError::InvalidDirectory(e.to_string()))?;
    board
        .set_project_location(
            id,
            canonical.to_string_lossy().as_ref(),
            None,
            default_branch(&canonical).as_deref(),
        )
        .map_err(|err: BoardError| GitProjectError::Git(err.to_string()))
}

/// Clone an SSH remote into managed scratch space and bind it to a new project.
pub fn clone(board: &Board, name: &str, url: &str) -> Result<Project, GitProjectError> {
    validate_ssh_url(url)?;
    if name.trim().is_empty() {
        return Err(GitProjectError::InvalidDirectory(
            "empty project name".to_string(),
        ));
    }
    let project = board
        .create_project(name)
        .map_err(|err| GitProjectError::Git(err.to_string()))?;
    let root = scratch_root().join("projects").join(&project.id);
    std::fs::create_dir_all(root.parent().unwrap())
        .map_err(|e| GitProjectError::Git(e.to_string()))?;
    let target = root.to_string_lossy().to_string();
    if let Err(err) = run_git(&["clone", "--depth", "1", url, &target], None) {
        let _ = std::fs::remove_dir_all(&root);
        let _ = board.delete_project(&project.id);
        return Err(err);
    }
    let branch = default_branch(&root);
    board
        .set_project_location(&project.id, &target, Some(url.trim()), branch.as_deref())
        .map_err(|err| GitProjectError::Git(err.to_string()))
}
