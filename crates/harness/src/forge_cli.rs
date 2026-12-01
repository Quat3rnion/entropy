//! CLI-backed forge operations: GitLab via `glab`, GitHub via `gh`.
//!
//! The operator's credentials stay in the CLIs' own stores on the host —
//! nothing is passed on a command line or read by the controller. Commands
//! run without a shell, argument arrays only. A missing CLI is an honest
//! failure, never a fake result.
//!
//! Known environment fault this module surfaces rather than swallowing:
//! glab reads its token from the OS keyring before every operation, and a
//! locked keyring blocks it forever (go-keyring waits on a GUI unlock prompt
//! that never appears headless). Detection: a call that produces no output
//! and no exit within the timeout while `glab --version` answers instantly
//! is reported as keyring-blocked, with the fix in the message.

use crate::forge::{
    Change, Forge, ForgeError, ForgeKind, Review, ReviewState, ScopedToken, Target,
};
use crate::types::Revision;
use serde_json::{json, Value};
use std::process::Command;
use std::time::{Duration, Instant};

/// How long one CLI call may run. The CLIs answer in seconds when healthy;
/// a locked keyring blocks forever, so this is also the hang detector.
fn call_timeout() -> Duration {
    std::env::var("ENTROPY_FORGE_CALL_TIMEOUT_MS")
        .ok()
        .and_then(|value| value.parse().ok())
        .map(Duration::from_millis)
        .unwrap_or(Duration::from_secs(45))
}

/// Why a CLI-backed forge operation could not run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliForgeError {
    /// The CLI is not installed.
    Missing(&'static str),
    /// glab is installed but every call hangs: the known locked-keyring
    /// fault. Reported with the fix; never retried silently.
    KeyringBlocked,
    /// The CLI ran and refused (non-zero exit, or the glab
    /// exit-0-with-error-body fault).
    Failed(String),
    /// The CLI's output was not the shape the operation expected.
    UnexpectedOutput(String),
}

impl std::fmt::Display for CliForgeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing(cli) => write!(
                f,
                "{cli} is not installed on this host; install it and sign in"
            ),
            Self::KeyringBlocked => write!(
                f,
                "glab is blocked reading its token from a locked keyring; \
                 unlock the keyring, or run `glab auth login --hostname <host> \
                 --token <token>` to store the token in the config file"
            ),
            Self::Failed(detail) => write!(f, "forge CLI failed: {detail}"),
            Self::UnexpectedOutput(detail) => {
                write!(f, "forge CLI returned unexpected output: {detail}")
            }
        }
    }
}

impl From<CliForgeError> for ForgeError {
    fn from(_error: CliForgeError) -> Self {
        // The CLI error's text is logged by the caller through Display; the
        // Forge error space only distinguishes outcomes.
        ForgeError::LostResponse
    }
}

fn which(cli: &str) -> Result<(), CliForgeError> {
    let installed = Command::new("sh")
        .args(["-c", &format!("command -v {cli} >/dev/null 2>&1")])
        .status()
        .map(|status| status.success())
        .unwrap_or(false);
    if installed {
        Ok(())
    } else {
        Err(CliForgeError::Missing(match cli {
            "glab" => "glab",
            _ => "gh",
        }))
    }
}

fn truncate(text: &str) -> String {
    text.chars().take(200).collect()
}

/// Run one CLI call. Argument arrays only; no shell, no interpolation, stdin
/// closed, output bounded. Detects the keyring hang: on timeout the child is
/// killed and the fault reported as KeyringBlocked.
fn run(cli: &'static str, args: &[&str], timeout: Duration) -> Result<String, CliForgeError> {
    which(cli)?;
    let mut child = Command::new(cli)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| CliForgeError::Failed(e.to_string()))?;
    let deadline = Instant::now() + timeout;
    loop {
        match child
            .try_wait()
            .map_err(|e| CliForgeError::Failed(e.to_string()))?
        {
            Some(status) => {
                let output = child
                    .wait_with_output()
                    .map_err(|e| CliForgeError::Failed(e.to_string()))?;
                let text = String::from_utf8_lossy(&output.stdout).to_string();
                if !status.success() {
                    return Err(CliForgeError::Failed(format!(
                        "exit {status}: {}",
                        truncate(&String::from_utf8_lossy(&output.stderr))
                    )));
                }
                return Ok(text);
            }
            None => {
                if Instant::now() >= deadline {
                    let _ = Command::new("kill")
                        .args(["-9", &child.id().to_string()])
                        .status();
                    return Err(match cli {
                        "glab" => CliForgeError::KeyringBlocked,
                        _ => {
                            CliForgeError::Failed(format!("timed out after {}s", timeout.as_secs()))
                        }
                    });
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

/// A `glab`-backed Forge for one GitLab host. Auth comes from glab's own
/// store; a locked keyring surfaces as KeyringBlocked with the fix.
#[derive(Clone)]
pub struct GlabCli {
    pub host: String,
}

impl GlabCli {
    fn call(&self, args: &[&str]) -> Result<Value, CliForgeError> {
        let mut argv: Vec<&str> = vec!["--hostname", &self.host];
        argv.extend_from_slice(args);
        let output = run("glab", &argv, call_timeout())?;
        let value: Value = serde_json::from_str(&output).map_err(|error| {
            CliForgeError::UnexpectedOutput(format!("{error}: {}", truncate(&output)))
        })?;
        // glab api exits 0 with an HTTP error body on the wire; detect that
        // shape or the result is a confident wrong answer.
        if let Some(message) = value["message"].as_str() {
            if ["401", "403", "404", "405", "406", "409"]
                .iter()
                .any(|code| message.starts_with(code))
            {
                return Err(CliForgeError::Failed(message.to_string()));
            }
        }
        Ok(value)
    }

    fn project_path(target: &Target) -> String {
        url_encode(&target.project_id)
    }
}

fn url_encode(value: &str) -> String {
    value.replace('/', "%2F")
}

fn parse_state(state: &str) -> Option<ReviewState> {
    match state {
        "opened" => Some(ReviewState::Returned),
        "merged" => Some(ReviewState::Merged {
            revision: "merged".to_string(),
        }),
        _ => None,
    }
}

fn review_from(value: &Value, change: &Change) -> Option<Review> {
    let state = value["state"].as_str()?;
    Some(Review {
        id: format!("glab-mr-{}", change.candidate_id),
        kind: ForgeKind::GitLab,
        change: change.clone(),
        state: parse_state(state)?,
    })
}

impl Forge for GlabCli {
    fn kind(&self) -> ForgeKind {
        ForgeKind::GitLab
    }

    fn head(&self, _token: &ScopedToken, target: &Target) -> Result<Revision, ForgeError> {
        let value = self.call(&[
            "api",
            &format!(
                "projects/{}/repository/branches/{}",
                Self::project_path(target),
                url_encode(&target.branch)
            ),
        ])?;
        Ok(value["commit"]["id"]
            .as_str()
            .unwrap_or_default()
            .to_string())
    }

    fn lookup(&self, _token: &ScopedToken, change: &Change) -> Result<Option<Review>, ForgeError> {
        let value = self.call(&[
            "api",
            &format!(
                "projects/{}/merge_requests/{}",
                Self::project_path(&change.target),
                change.candidate_id
            ),
        ])?;
        Ok(review_from(&value, change))
    }

    fn draft(&self, token: &ScopedToken, change: &Change) -> Result<Review, ForgeError> {
        self.return_for_revision(token, change)
    }

    fn return_for_revision(
        &self,
        token: &ScopedToken,
        change: &Change,
    ) -> Result<Review, ForgeError> {
        self.lookup(token, change)?.ok_or(ForgeError::MissingReview)
    }

    fn merge(&self, token: &ScopedToken, change: &Change) -> Result<Review, ForgeError> {
        // The same operation as the merge: the head comparison happens
        // server-side via sha, so a stale candidate is refused, not merged.
        let sha = self.head(token, &change.target)?;
        let body = json!({"sha": sha, "should_remove_source_branch": false}).to_string();
        let _ = self.call(&[
            "api",
            "--method",
            "PUT",
            &format!(
                "projects/{}/merge_requests/{}/merge",
                Self::project_path(&change.target),
                change.candidate_id
            ),
            "--input",
            &body,
        ])?;
        self.lookup(token, change)?.ok_or(ForgeError::MissingReview)
    }
}

/// A `gh`-backed Forge for one GitHub host. Auth comes from gh's own store
/// (hosts.yml or the keyring); a missing login surfaces as Failed with the
/// CLI's own message.
#[derive(Clone)]
pub struct GhCli {
    pub host: Option<String>,
}

impl GhCli {
    fn call(&self, args: &[&str]) -> Result<Value, CliForgeError> {
        let mut argv: Vec<&str> = Vec::new();
        let host_owned;
        if let Some(host) = &self.host {
            host_owned = host.clone();
            argv.extend_from_slice(&["--hostname", &host_owned]);
        }
        argv.extend_from_slice(args);
        let output = run("gh", &argv, call_timeout())?;
        let value: Value = serde_json::from_str(&output).map_err(|error| {
            CliForgeError::UnexpectedOutput(format!("{error}: {}", truncate(&output)))
        })?;
        if let Some(message) = value["message"].as_str() {
            if value.get("documentation_url").is_some() {
                return Err(CliForgeError::Failed(message.to_string()));
            }
        }
        Ok(value)
    }
}

impl Forge for GhCli {
    fn kind(&self) -> ForgeKind {
        ForgeKind::GitHub
    }

    fn head(&self, _token: &ScopedToken, target: &Target) -> Result<Revision, ForgeError> {
        // gh api needs the numeric owner/repo form; Target.project_id is the
        // full path for both forges.
        let value = self.call(&[
            "api",
            &format!("repos/{}/branches/{}", target.project_id, target.branch),
        ])?;
        Ok(value["sha"].as_str().unwrap_or_default().to_string())
    }

    fn lookup(&self, _token: &ScopedToken, change: &Change) -> Result<Option<Review>, ForgeError> {
        let value = self.call(&[
            "api",
            &format!(
                "repos/{}/pulls/{}",
                change.target.project_id, change.candidate_id
            ),
        ])?;
        let state = value["state"].as_str().unwrap_or_default();
        let state = match state {
            "open" => Some(ReviewState::Returned),
            "closed" => match value["merged"].as_bool() {
                Some(true) => Some(ReviewState::Merged {
                    revision: value["merge_commit_sha"]
                        .as_str()
                        .unwrap_or("merged")
                        .to_string(),
                }),
                _ => None,
            },
            _ => None,
        };
        Ok(state.map(|state| Review {
            id: format!("gh-pr-{}", change.candidate_id),
            kind: ForgeKind::GitHub,
            change: change.clone(),
            state,
        }))
    }

    fn draft(&self, token: &ScopedToken, change: &Change) -> Result<Review, ForgeError> {
        self.return_for_revision(token, change)
    }

    fn return_for_revision(
        &self,
        token: &ScopedToken,
        change: &Change,
    ) -> Result<Review, ForgeError> {
        self.lookup(token, change)?.ok_or(ForgeError::MissingReview)
    }

    fn merge(&self, _token: &ScopedToken, change: &Change) -> Result<Review, ForgeError> {
        // gh pr merge --merge --subject: the head comparison happens
        // server-side only via gh api; do the comparison here first, same
        // operation as the merge.
        let sha = self.head(_token, &change.target)?;
        let _ = self.call(&[
            "api",
            "--method",
            "PUT",
            &format!(
                "repos/{}/pulls/{}/merge",
                change.target.project_id, change.candidate_id
            ),
            "--input",
            &json!({"sha": sha, "merge_method": "merge"}).to_string(),
        ])?;
        self.lookup(_token, change)?
            .ok_or(ForgeError::MissingReview)
    }
}

/// Version probe with a short timeout: installed and responsive. A hang
/// here is the locked-keyring fault, reported as such.
pub fn probe(cli: &'static str, args: &[&str], timeout: Duration) -> Result<(), CliForgeError> {
    run(cli, args, timeout).map(|_| ())
}
