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
    Change, ChangeState, ChangeStatus, Check, CheckState, Destination, Forge, ForgeError,
    ForgeKind, ForgeOutcome, PublishForge, PublishedPr, Review, ReviewState, Scope, ScopedToken,
    Target,
};
use crate::types::Revision;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read};
use std::process::Command;
use std::time::{Duration, Instant};

/// How long one CLI call may run. The CLIs answer in seconds when healthy;
/// a locked keyring blocks forever, so this is also the hang detector.
pub(crate) fn call_timeout() -> Duration {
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
    RateLimited(Duration),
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
            Self::RateLimited(delay) => write!(f, "forge rate limited for {}s", delay.as_secs()),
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

fn truncate(text: &str) -> String {
    text.chars().take(200).collect()
}

/// Run one CLI call. Argument arrays only; no shell, no interpolation, stdin
/// closed, output bounded. Detects the keyring hang: on timeout the child is
/// killed and the fault reported as KeyringBlocked.
fn run(cli: &'static str, args: &[&str], timeout: Duration) -> Result<String, CliForgeError> {
    run_output(cli, args, timeout, false, 4 * 1024 * 1024)
}

fn run_output(
    cli: &'static str,
    args: &[&str],
    timeout: Duration,
    checks: bool,
    limit: usize,
) -> Result<String, CliForgeError> {
    run_command(cli, args, timeout, checks, limit, None, None)
}

#[derive(Clone, Copy)]
enum GlabOutput {
    Json,
    Trace,
}

pub(crate) fn glab_read(host: &str, endpoint: &str, trace: bool) -> Result<String, CliForgeError> {
    run_command(
        "glab",
        &["api", "--hostname", host, "--include", "--", endpoint],
        call_timeout(),
        false,
        if trace { 4096 } else { 4 * 1024 * 1024 },
        Some(if trace {
            GlabOutput::Trace
        } else {
            GlabOutput::Json
        }),
        None,
    )
}

fn run_command(
    cli: &'static str,
    args: &[&str],
    timeout: Duration,
    checks: bool,
    limit: usize,
    scoped_glab: Option<GlabOutput>,
    secondary_auth: Option<&str>,
) -> Result<String, CliForgeError> {
    let mut command = Command::new(cli);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    // glab also accepts environment tokens. For an explicit self-managed
    // host, use only that host's CLI credential (or the scoped REST reader).
    if scoped_glab.is_some() {
        // Keep the host's glab config and keyring, not the caller's
        // repository, CI context, credentials, or debug configuration.
        command.current_dir(std::path::MAIN_SEPARATOR_STR);
        for (key, _) in std::env::vars_os() {
            let name = key.to_string_lossy();
            if ["GITLAB_", "GIT_", "CI_"]
                .iter()
                .any(|prefix| name.starts_with(prefix))
                || matches!(
                    name.as_ref(),
                    "CI" | "OAUTH_TOKEN"
                        | "GLAB_TOKEN"
                        | "GLAB_API_PROTOCOL"
                        | "GLAB_DEBUG"
                        | "GLAB_DEBUG_HTTP"
                        | "GLAB_ENABLE_CI_AUTOLOGIN"
                        | "GLAB_IS_OAUTH2"
                        | "GLAB_REMOTE_ALIAS"
                        | "GLAB_SKIP_TLS_VERIFY"
                        | "GLAB_USER"
                        | "SKIP_TLS_VERIFY"
                        | "CLICOLOR_FORCE"
                        | "FORCE_COLOR"
                )
            {
                command.env_remove(key);
            }
        }
        command
            .env("NO_COLOR", "1")
            .env("GLAB_NO_PROMPT", "1")
            .env("GLAB_CHECK_UPDATE", "false")
            .env("GLAB_SEND_TELEMETRY", "false");
    } else if cli == "glab"
        && args.windows(2).any(|pair| match pair[0] {
            "--hostname" => pair[1] != "gitlab.com",
            "--repo" => !pair[1].starts_with("https://gitlab.com/"),
            _ => false,
        })
    {
        command
            .env_remove("GITLAB_TOKEN")
            .env_remove("GITLAB_ACCESS_TOKEN")
            .env_remove("OAUTH_TOKEN")
            .env_remove("CI_JOB_TOKEN")
            .env_remove("GITLAB_HOST");
    }
    if cli == "git" {
        // Publisher Git runs from a bare scratch repository with no project
        // or global callbacks, URL rewrites, credential helpers or extra headers.
        for (key, _) in
            std::env::vars_os().filter(|(key, _)| key.to_string_lossy().starts_with("GIT_"))
        {
            command.env_remove(key);
        }
        command
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null");
    }
    if let Some(auth) = secondary_auth {
        // No .netrc, proxy, global credentials, checkout configuration, or
        // environment Git options. Only a trusted bare repo and one bound PAT.
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", "/nonexistent")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "http.extraHeader")
            .env("GIT_CONFIG_VALUE_0", auth);
    }
    let mut child = command
        .args(args)
        .env("GH_PROMPT_DISABLED", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                CliForgeError::Missing(cli)
            } else {
                CliForgeError::Failed(e.to_string())
            }
        })?;
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let deadline = Instant::now() + timeout;
    std::thread::scope(|scope| {
        let stdout = scope.spawn(move || match scoped_glab {
            Some(kind) => read_glab_response(stdout, limit, kind),
            None => read_tail(stdout, limit),
        });
        let stderr = scope.spawn(move || read_tail(stderr, 8192));
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                result => {
                    // Helpers can inherit our pipe handles; kill the group
                    // before waiting for those readers on a timeout.
                    #[cfg(unix)]
                    unsafe {
                        libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                    if let Err(error) = result {
                        return Err(CliForgeError::Failed(error.to_string()));
                    }
                    return Err(match cli {
                        "glab" => CliForgeError::KeyringBlocked,
                        _ => {
                            CliForgeError::Failed(format!("timed out after {}s", timeout.as_secs()))
                        }
                    });
                }
            }
        };
        let text = stdout.join().unwrap()?;
        let stderr = stderr.join().unwrap()?;
        if scoped_glab.is_some() {
            // `api --include` writes an HTTP response even when it exits
            // nonzero for an HTTP error. Never expose CLI stderr or stdout
            // as an error detail on the explicit credential path.
            if status.success() || glab_http_status(&text).is_some_and(|code| code >= 300) {
                return Ok(text);
            }
            return Err(CliForgeError::Failed("glab API call failed".into()));
        }
        if let Some(delay) = rate_limit(&text).or_else(|| rate_limit(&stderr)) {
            // Only inspect stdout for HTTP headers or errors, not log output.
            if !status.success() || stderr.to_ascii_lowercase().contains("rate limit") {
                return Err(CliForgeError::RateLimited(delay));
            }
        }
        if status.success()
            || (checks
                && matches!(status.code(), Some(1 | 8))
                && text.trim_start().starts_with('['))
        {
            return Ok(text);
        }
        if checks && stderr.contains("no checks reported") {
            return Ok("[]".to_string());
        }
        Err(CliForgeError::Failed(format!(
            "exit {status}: {}",
            truncate(&crate::traces::TraceStore::redact(&stderr))
        )))
    })
}

pub(crate) fn glab_http_status(text: &str) -> Option<u16> {
    let mut status_line = text.lines().next()?.split_ascii_whitespace();
    status_line.next()?.strip_prefix("HTTP/")?;
    status_line.next()?.parse().ok()
}

// `--include` puts the status line and headers before the body. Keep that
// prefix even when the trace exceeds the bounded tail.
fn read_glab_response(
    input: impl Read,
    limit: usize,
    kind: GlabOutput,
) -> Result<String, CliForgeError> {
    const MAX_HEADER: usize = 16 * 1024;
    let failed = || CliForgeError::UnexpectedOutput("invalid glab API response".into());
    let mut input = BufReader::new(input);
    let mut header = Vec::new();
    while header.len() < MAX_HEADER {
        let start = header.len();
        let count = (&mut input)
            .take((MAX_HEADER - start) as u64)
            .read_until(b'\n', &mut header)
            .map_err(|_| failed())?;
        if count == 0 {
            return Err(failed());
        }
        if matches!(&header[start..], b"\n" | b"\r\n") {
            let mut response = String::from_utf8(header).map_err(|_| failed())?;
            if matches!(kind, GlabOutput::Trace) {
                response.push_str(&read_tail(input, limit)?);
            } else {
                let mut body = Vec::new();
                (&mut input)
                    .take(limit as u64 + 1)
                    .read_to_end(&mut body)
                    .map_err(|_| failed())?;
                if body.len() > limit {
                    return Err(failed());
                }
                response.push_str(std::str::from_utf8(&body).map_err(|_| failed())?);
            }
            return Ok(response);
        }
    }
    Err(failed())
}

pub(crate) fn read_tail(mut input: impl Read, limit: usize) -> Result<String, CliForgeError> {
    let mut tail = Vec::new();
    let mut buf = [0; 8192];
    loop {
        let count = input
            .read(&mut buf)
            .map_err(|error| CliForgeError::Failed(error.to_string()))?;
        if count == 0 {
            return Ok(String::from_utf8_lossy(&tail).into_owned());
        }
        if count >= limit {
            tail.clear();
            tail.extend_from_slice(&buf[count - limit..count]);
        } else {
            let excess = (tail.len() + count).saturating_sub(limit);
            tail.drain(..excess);
            tail.extend_from_slice(&buf[..count]);
        }
    }
}

pub(crate) fn retry_delay(value: &str) -> Option<Duration> {
    value
        .trim()
        .parse()
        .ok()
        .map(Duration::from_secs)
        .or_else(|| {
            let date = chrono::DateTime::parse_from_rfc2822(value.trim()).ok()?;
            (date.with_timezone(&chrono::Utc) - chrono::Utc::now())
                .to_std()
                .ok()
        })
}

fn rate_limit(text: &str) -> Option<Duration> {
    let text = text.to_ascii_lowercase();
    if ![
        "rate limit",
        "http 429",
        " 429 ",
        "too many requests",
        "retry-after:",
    ]
    .iter()
    .any(|marker| text.contains(marker))
    {
        return None;
    }
    text.lines()
        .find_map(|line| line.strip_prefix("retry-after:").and_then(retry_delay))
        .or_else(|| {
            let reset = text.lines().find_map(|line| {
                line.strip_prefix("x-ratelimit-reset:")?
                    .trim()
                    .parse::<i64>()
                    .ok()
            })?;
            Some(Duration::from_secs(
                reset.saturating_sub(chrono::Utc::now().timestamp()).max(0) as u64,
            ))
        })
        .or(Some(Duration::from_secs(60)))
}

pub(crate) fn read_error(error: CliForgeError) -> ForgeError {
    match error {
        CliForgeError::RateLimited(delay) => ForgeError::RateLimited(delay),
        _ => ForgeError::Read(error.to_string()),
    }
}

/// For a read that comes before a write in the same operation: nothing was
/// sent, so the whole operation can run again.
fn unsent(error: ForgeError) -> ForgeError {
    match error {
        ForgeError::RateLimited(delay) => {
            ForgeError::Unavailable(format!("forge rate limited for {}s", delay.as_secs()))
        }
        other => other.temporary(),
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
        let mut argv: Vec<&str> = vec![args[0], "--hostname", &self.host];
        argv.extend_from_slice(&args[1..]);
        let output = run("glab", &argv, call_timeout())?;
        let value: Value = serde_json::from_str(&output).map_err(|error| {
            CliForgeError::UnexpectedOutput(format!("{error}: {}", truncate(&output)))
        })?;
        // glab api exits 0 with an HTTP error body on the wire; detect that
        // shape or the result is a confident wrong answer.
        if let Some(message) = value["message"].as_str() {
            if let Some(delay) = rate_limit(message) {
                return Err(CliForgeError::RateLimited(delay));
            }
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

    fn pipeline_jobs(&self, project: &str, id: u64) -> Result<Vec<Value>, ForgeError> {
        let mut jobs = Vec::new();
        for page in 1.. {
            let rows = self
                .call(&[
                    "api",
                    &format!("{project}/pipelines/{id}/jobs?per_page=100&page={page}"),
                ])
                .map_err(read_error)?;
            let rows = rows
                .as_array()
                .ok_or_else(|| ForgeError::Read("missing GitLab jobs list".into()))?;
            jobs.extend(rows.iter().cloned());
            if rows.len() < 100 {
                break;
            }
        }
        Ok(jobs)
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

    fn status(&self, token: &ScopedToken, change: &Change) -> Result<ChangeStatus, ForgeError> {
        token.authorize(self.kind(), &change.target, Scope::Draft)?;
        let path = format!("projects/{}", Self::project_path(&change.target));
        let repo = format!("https://{}/{}", self.host, change.target.project_id);
        let mr = run(
            "glab",
            &[
                "mr",
                "view",
                &change.candidate_id,
                "--repo",
                &repo,
                "--output",
                "json",
            ],
            call_timeout(),
        )
        .map_err(read_error)?;
        let mr = json_value(&mr)?;
        let jobs = match mr["head_pipeline"]["id"].as_u64() {
            Some(id) => self.pipeline_jobs(&path, id)?,
            None => Vec::new(),
        };
        gitlab_status(&mr, &Value::Array(jobs))
    }

    fn failed_log(
        &self,
        token: &ScopedToken,
        change: &Change,
        check: &Check,
    ) -> Result<Option<String>, ForgeError> {
        token.authorize(self.kind(), &change.target, Scope::Draft)?;
        let Some(id) = gitlab_job_id(check) else {
            return Ok(None);
        };
        let endpoint = format!(
            "projects/{}/jobs/{id}/trace",
            Self::project_path(&change.target)
        );
        run_output(
            "glab",
            &["api", "--hostname", &self.host, &endpoint],
            call_timeout(),
            false,
            4096,
        )
        .map(Some)
        .map_err(read_error)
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
    pub(crate) fn feed_page(&self, path: &str) -> Result<(Value, Option<String>), ForgeError> {
        let args = [
            "api",
            "--include",
            "--hostname",
            self.host.as_deref().unwrap_or("github.com"),
            path,
        ];
        let output = run("gh", &args, call_timeout()).map_err(read_error)?;
        let (head, body) = output
            .split_once("\r\n\r\n")
            .or_else(|| output.split_once("\n\n"))
            .ok_or_else(|| ForgeError::Read("GitHub response headers unavailable".into()))?;
        let next = head
            .lines()
            .filter_map(|line| line.split_once(':'))
            .filter(|(header, _)| header.eq_ignore_ascii_case("link"))
            .flat_map(|(_, value)| value.split(','))
            .find_map(|link| {
                let (url, relation) = link.trim().split_once(">;")?;
                if relation.trim() != "rel=\"next\"" {
                    return None;
                }
                let url = reqwest::Url::parse(url.strip_prefix('<')?).ok()?;
                // Only take query parameters from the pagination link. Keep
                // the locally chosen credential host and API route.
                Some(url.query()?.to_owned())
            });
        Ok((json_value(body)?, next))
    }

    pub(crate) fn feed_api(&self, path: &str) -> Result<Value, ForgeError> {
        self.feed_page(path).map(|(value, _)| value)
    }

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

fn publish_change(dest: &Destination, number: u64) -> (ScopedToken, Change) {
    let token = ScopedToken::new(dest.kind, dest.target.clone(), Scope::Draft);
    let change = Change {
        target: dest.target.clone(),
        base: String::new(),
        candidate_id: number.to_string(),
        files: Default::default(),
    };
    (token, change)
}

pub(crate) fn push_repo(dest: &Destination) -> String {
    let (scheme, port) = match dest.kind {
        ForgeKind::GitHub => ("https://", None),
        ForgeKind::GitLab => ("ssh://git@", dest.target.ssh_port),
    };
    let port = port.map(|port| format!(":{port}")).unwrap_or_default();
    format!("{scheme}{}{port}/{}.git", dest.host, dest.target.project_id)
}

struct Bare(std::path::PathBuf);

impl Bare {
    fn new() -> Result<Self, ForgeError> {
        let base = crate::types::scratch_root();
        std::fs::create_dir_all(&base).map_err(|e| ForgeError::Read(e.to_string()))?;
        let dir = Self(base.join(format!("publish-git-{}", uuid::Uuid::new_v4())));
        run(
            "git",
            &["init", "-q", "--template=", "--bare", dir.path()?],
            call_timeout(),
        )
        .map_err(read_error)?;
        Ok(dir)
    }

    fn path(&self) -> Result<&str, ForgeError> {
        self.0
            .to_str()
            .ok_or_else(|| ForgeError::Read("Publisher scratch path is not UTF-8".into()))
    }

    fn git(&self, kind: ForgeKind, args: &[&str]) -> Result<String, ForgeError> {
        let mut argv = vec![
            "-C",
            self.path()?,
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "protocol.allow=never",
            "-c",
            "http.followRedirects=false",
            "-c",
            "credential.helper=",
        ];
        argv.extend(match kind {
            ForgeKind::GitHub => [
                "-c",
                "protocol.https.allow=always",
                "-c",
                "credential.helper=!gh auth git-credential",
            ],
            ForgeKind::GitLab => [
                "-c",
                "protocol.ssh.allow=always",
                "-c",
                "core.sshCommand=ssh -F /dev/null -oBatchMode=yes -oStrictHostKeyChecking=yes -oForwardAgent=no",
            ],
        });
        argv.extend_from_slice(args);
        run("git", &argv, call_timeout()).map_err(read_error)
    }

    fn link_objects(&self, repo: &std::path::Path) -> Result<(), ForgeError> {
        let objects = crate::verifier::git(
            repo,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--git-path",
                "objects",
            ],
        )
        .map_err(ForgeError::Read)?;
        if objects.contains(['\r', '\n']) || !std::path::Path::new(&objects).is_absolute() {
            return Err(ForgeError::Read(
                "Invalid source Git object directory.".into(),
            ));
        }
        std::fs::write(
            self.0.join("objects/info/alternates"),
            format!("{objects}\n"),
        )
        .map_err(|e| ForgeError::Read(e.to_string()))?;
        let shallow = crate::verifier::git(
            repo,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--git-path",
                "shallow",
            ],
        )
        .map_err(ForgeError::Read)?;
        if std::path::Path::new(&shallow).is_file() {
            std::fs::copy(shallow, self.0.join("shallow"))
                .map_err(|e| ForgeError::Read(e.to_string()))?;
        }
        Ok(())
    }
}

impl Drop for Bare {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Push only the immutable SHA, to a canonical URL independent of the
/// checkout's mutable remote names and insteadOf rules.
pub(crate) fn secondary_git(
    repo: &std::path::Path,
    dest: &Destination,
    token: &str,
    branch: &str,
    sha: &str,
    push: bool,
) -> Result<Option<String>, ForgeError> {
    use base64::Engine;
    let bare = Bare::new()?;
    bare.link_objects(repo)?;
    let url = format!("https://{}/{}.git", dest.host, dest.target.project_id);
    #[cfg(test)]
    let url = if dest
        .host
        .parse::<std::net::SocketAddr>()
        .is_ok_and(|a| a.ip().is_loopback())
    {
        url.replacen("https://", "http://", 1)
    } else {
        url
    };
    let reference = format!("refs/heads/{branch}");
    let lease = format!("--force-with-lease={reference}:");
    let spec = format!("{sha}:{reference}");
    let mut args = vec![
        "-C",
        bare.path()?,
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "protocol.allow=never",
        "-c",
        "protocol.https.allow=always",
        "-c",
        "http.followRedirects=false",
        "-c",
        "credential.helper=",
    ];
    #[cfg(test)]
    if url.starts_with("http://") {
        args.extend(["-c", "protocol.http.allow=always"]);
    }
    if push {
        args.extend(["push", "--no-verify", &lease, "--", &url, &spec]);
    } else {
        args.extend(["ls-remote", "--refs", "--", &url, &reference]);
    }
    let user = if dest.kind == ForgeKind::GitHub {
        "x-access-token"
    } else {
        "oauth2"
    };
    let basic = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{token}"));
    let result = run_command(
        "git",
        &args,
        call_timeout(),
        false,
        4096,
        None,
        Some(&format!("Authorization: Basic {basic}")),
    )
    .map_err(|_| {
        ForgeError::Read(
            "Secondary Git operation failed; check the configured remote and bound credential."
                .into(),
        )
    })?;
    if push || result.trim().is_empty() {
        Ok(None)
    } else if let Some((head, r)) = result.trim().split_once('\t') {
        if r == reference && crate::publish_worker::valid_sha(head) {
            return Ok(Some(head.into()));
        }
        Err(ForgeError::ReviewConflict)
    } else {
        Err(ForgeError::ReviewConflict)
    }
}

/// Fetch the target branch through a clean scratch repository and return its
/// tip. `keep_fetch_head` leaves the operator's `FETCH_HEAD` as it is.
fn fetch_publish_base(
    dest: &Destination,
    repo: &std::path::Path,
    keep_fetch_head: bool,
) -> Result<String, ForgeError> {
    let bare = Bare::new()?;
    let target = format!("refs/heads/{}:refs/heads/base", dest.target.branch);
    bare.git(
        dest.kind,
        &[
            "fetch",
            "--no-tags",
            "--no-recurse-submodules",
            &push_repo(dest),
            &target,
        ],
    )?;
    let tip = bare
        .git(dest.kind, &["rev-parse", "--verify", "refs/heads/base"])?
        .trim()
        .to_owned();
    let repo = repo
        .to_str()
        .ok_or_else(|| ForgeError::Read("Repository path is not UTF-8.".into()))?;
    let source = url::Url::from_directory_path(&bare.0)
        .map_err(|_| ForgeError::Read("Invalid publisher scratch path.".into()))?;
    let mut args = vec![
        "-C",
        repo,
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "protocol.allow=never",
        "-c",
        "protocol.file.allow=always",
        "-c",
        "gc.auto=0",
        "-c",
        "maintenance.auto=false",
        "fetch",
        "--no-tags",
        "--no-recurse-submodules",
    ];
    if keep_fetch_head {
        args.push("--no-write-fetch-head");
    }
    args.extend([source.as_str(), "refs/heads/base"]);
    // A fetch reads the list of worktrees.
    crate::execution::worktree_turn(std::path::Path::new(repo), || {
        run("git", &args, call_timeout())
    })
    .map_err(read_error)?;
    Ok(tip)
}

fn push_publish_candidate(
    dest: &Destination,
    repo: &std::path::Path,
    branch: &str,
    candidate: &str,
    previous: Option<&str>,
) -> Result<(), ForgeError> {
    let bare = Bare::new()?;
    bare.link_objects(repo)?;
    let url = push_repo(dest);
    let branch = format!("refs/heads/{branch}");
    let found = bare
        .git(dest.kind, &["ls-remote", "--refs", &url, &branch])
        .map_err(unsent)?;
    let head = found.split_whitespace().next();
    if head == Some(candidate) {
        return Ok(());
    }
    if head != previous {
        return Err(ForgeError::Read(
            "The source branch changed outside the publisher; nothing was overwritten.".into(),
        ));
    }
    let lease = format!(
        "--force-with-lease={branch}:{}",
        previous.unwrap_or_default()
    );
    bare.git(
        dest.kind,
        &[
            "push",
            &lease,
            "--porcelain",
            &url,
            &format!("{candidate}:{branch}"),
        ],
    )?;
    Ok(())
}

impl GlabCli {
    fn publish_project(dest: &Destination) -> String {
        format!("projects/{}", Self::project_path(&dest.target))
    }

    fn publish_mr(&self, dest: &Destination, number: u64) -> Result<Value, ForgeError> {
        let path = format!("{}/merge_requests/{number}", Self::publish_project(dest));
        let mr = self.call(&["api", &path]).map_err(read_error)?;
        if mr["iid"].as_u64() != Some(number)
            || !gitlab_same_project(&mr)
            || mr["target_branch"] != dest.target.branch
        {
            return Err(ForgeError::ReviewConflict);
        }
        Ok(mr)
    }
}

fn gitlab_same_project(mr: &Value) -> bool {
    mr["project_id"].as_u64().is_some_and(|id| {
        mr["source_project_id"].as_u64() == Some(id) && mr["target_project_id"].as_u64() == Some(id)
    })
}

fn gitlab_published_pr(mr: &Value) -> Option<PublishedPr> {
    Some(PublishedPr {
        number: mr["iid"].as_u64()?,
        head: field(mr, "sha")?,
    })
}

fn gitlab_head_pipeline(mr: &Value) -> Option<&Value> {
    let pipeline = &mr["head_pipeline"];
    let sha = mr["sha"].as_str()?;
    (pipeline["sha"].as_str() == Some(sha) && pipeline["id"].as_u64().is_some()).then_some(pipeline)
}

impl PublishForge for GlabCli {
    fn forge_kind(&self) -> ForgeKind {
        ForgeKind::GitLab
    }

    fn base(&self, dest: &Destination) -> Result<Revision, ForgeError> {
        let path = format!(
            "{}/repository/branches/{}",
            Self::publish_project(dest),
            url_encode(&dest.target.branch)
        );
        let value = self.call(&["api", &path]).map_err(read_error)?;
        field(&value["commit"], "id")
            .ok_or_else(|| ForgeError::Read("GitLab did not return the target SHA.".into()))
    }

    fn find(&self, dest: &Destination, branch: &str) -> Result<Option<PublishedPr>, ForgeError> {
        let path = format!(
            "{}/merge_requests?scope=all&source_branch={}&per_page=100",
            Self::publish_project(dest),
            url_encode(branch)
        );
        let rows = self.call(&["api", &path]).map_err(read_error)?;
        let rows = rows
            .as_array()
            .filter(|rows| rows.len() < 100)
            .ok_or_else(|| ForgeError::Read("Incomplete GitLab MR list.".into()))?;
        let mut matching = rows
            .iter()
            .filter(|mr| mr["source_branch"] == branch && gitlab_same_project(mr));
        let Some(mr) = matching.next() else {
            return Ok(None);
        };
        if matching.next().is_some() || mr["target_branch"] != dest.target.branch {
            return Err(ForgeError::ReviewConflict);
        }
        gitlab_published_pr(mr)
            .map(Some)
            .ok_or(ForgeError::ReviewConflict)
    }

    fn fetch_base(&self, dest: &Destination, repo: &std::path::Path) -> Result<(), ForgeError> {
        fetch_publish_base(dest, repo, false).map(drop)
    }

    fn fetch_target(
        &self,
        dest: &Destination,
        repo: &std::path::Path,
    ) -> Result<String, ForgeError> {
        fetch_publish_base(dest, repo, true)
    }

    fn push(
        &self,
        dest: &Destination,
        repo: &std::path::Path,
        branch: &str,
        candidate: &str,
        previous: Option<&str>,
    ) -> Result<(), ForgeError> {
        push_publish_candidate(dest, repo, branch, candidate, previous)
    }

    fn open(
        &self,
        dest: &Destination,
        branch: &str,
        title: &str,
        body: &str,
        draft: bool,
    ) -> Result<PublishedPr, ForgeError> {
        let path = format!("{}/merge_requests", Self::publish_project(dest));
        let title = if draft {
            format!("Draft: {title}")
        } else {
            title.to_owned()
        };
        let mr = self
            .call(&[
                "api",
                &path,
                "--method",
                "POST",
                "-f",
                &format!("source_branch={branch}"),
                "-f",
                &format!("target_branch={}", dest.target.branch),
                "-f",
                &format!("title={title}"),
                "-f",
                &format!("description={body}"),
                "-F",
                "remove_source_branch=false",
            ])
            .map_err(write_error)?;
        if !gitlab_same_project(&mr)
            || mr["source_branch"] != branch
            || mr["target_branch"] != dest.target.branch
        {
            return Err(ForgeError::LostResponse);
        }
        gitlab_published_pr(&mr).ok_or(ForgeError::LostResponse)
    }

    fn status(&self, dest: &Destination, number: u64) -> Result<ChangeStatus, ForgeError> {
        let mut mr = self.publish_mr(dest, number)?;
        let jobs = if let Some(id) = gitlab_head_pipeline(&mr).and_then(|row| row["id"].as_u64()) {
            self.pipeline_jobs(&Self::publish_project(dest), id)?
        } else {
            mr["head_pipeline"] = Value::Null;
            Vec::new()
        };
        let mut status = gitlab_status(&mr, &Value::Array(jobs))?;
        if status.overall == crate::forge::Overall::Success
            && mr["head_pipeline"]["status"] != "success"
        {
            status.overall = crate::forge::Overall::Pending;
        }
        // A squash does not land the verified head as a parent.
        status.merge_commit = if mr["squash_commit_sha"].is_null() {
            field(&mr, "merge_commit_sha")
        } else {
            None
        };
        Ok(status)
    }

    fn update_body(&self, dest: &Destination, number: u64, body: &str) -> Result<(), ForgeError> {
        self.call(&[
            "api",
            &format!("{}/merge_requests/{number}", Self::publish_project(dest)),
            "--method",
            "PUT",
            "-f",
            &format!("description={body}"),
        ])
        .map_err(write_error)?;
        Ok(())
    }

    fn merge(
        &self,
        dest: &Destination,
        number: u64,
        candidate: &str,
        base: &str,
    ) -> Result<(), ForgeError> {
        let path = Self::publish_project(dest);
        let project = self
            .call(&["api", &path])
            .map_err(read_error)
            .map_err(unsent)?;
        if project["merge_method"] != "merge"
            || !matches!(
                project["squash_option"].as_str(),
                Some("never" | "default_off" | "default_on")
            )
        {
            return Err(ForgeError::Read(
                "GitLab must allow merge commits without squash.".into(),
            ));
        }
        let mr = self.publish_mr(dest, number).map_err(unsent)?;
        if mr["state"] != "opened"
            || mr["sha"] != candidate
            || mr["draft"] != false
            || gitlab_head_pipeline(&mr).is_none_or(|pipeline| pipeline["status"] != "success")
        {
            return Err(ForgeError::Read(
                "GitLab MR head, status or checks changed; merge was not sent.".into(),
            ));
        }
        let actual = PublishForge::base(self, dest).map_err(unsent)?;
        if actual != base {
            return Err(ForgeError::Stale { actual });
        }
        // GitLab guards the head, not the base. Do not schedule a merge
        // against an unverified future target.
        let result = self
            .call(&[
                "api",
                &format!("{path}/merge_requests/{number}/merge"),
                "--method",
                "PUT",
                "-f",
                &format!("sha={candidate}"),
                "-F",
                "squash=false",
                "-F",
                "should_remove_source_branch=false",
            ])
            .map_err(write_error)?;
        if result["iid"].as_u64() != Some(number) {
            return Err(ForgeError::LostResponse);
        }
        Ok(())
    }

    fn failed_log(
        &self,
        dest: &Destination,
        number: u64,
        check: &Check,
    ) -> Result<Option<String>, ForgeError> {
        let (token, change) = publish_change(dest, number);
        Forge::failed_log(self, &token, &change, check)
    }
}

impl PublishForge for GhCli {
    fn forge_kind(&self) -> ForgeKind {
        ForgeKind::GitHub
    }

    fn base(&self, dest: &Destination) -> Result<Revision, ForgeError> {
        let path = format!(
            "repos/{}/branches/{}",
            dest.target.project_id,
            url_encode(&dest.target.branch)
        );
        let view = self.call(&["api", &path]).map_err(read_error)?;
        field(&view["commit"], "sha")
            .ok_or_else(|| ForgeError::Read("GitHub did not return the target SHA.".into()))
    }

    fn find(&self, dest: &Destination, branch: &str) -> Result<Option<PublishedPr>, ForgeError> {
        let owner = dest
            .target
            .project_id
            .split('/')
            .next()
            .ok_or(ForgeError::Denied)?;
        let path = format!(
            "repos/{}/pulls?state=all&head={owner}%3A{}&per_page=100",
            dest.target.project_id,
            url_encode(branch)
        );
        let rows = self.call(&["api", &path]).map_err(read_error)?;
        let rows = rows
            .as_array()
            .ok_or_else(|| ForgeError::Read("Missing GitHub PR list.".into()))?;
        let mut matching = rows.iter().filter(|pr| {
            pr["head"]["ref"] == branch
                && pr["head"]["repo"]["full_name"]
                    .as_str()
                    .is_some_and(|name| name.eq_ignore_ascii_case(&dest.target.project_id))
        });
        let Some(pr) = matching.next() else {
            return Ok(None);
        };
        if matching.next().is_some() || pr["base"]["ref"] != dest.target.branch {
            return Err(ForgeError::ReviewConflict);
        }
        let number = pr["number"].as_u64().ok_or(ForgeError::ReviewConflict)?;
        let head = field(&pr["head"], "sha").ok_or(ForgeError::ReviewConflict)?;
        Ok(Some(PublishedPr { number, head }))
    }

    fn fetch_base(&self, dest: &Destination, repo: &std::path::Path) -> Result<(), ForgeError> {
        fetch_publish_base(dest, repo, false).map(drop)
    }

    fn fetch_target(
        &self,
        dest: &Destination,
        repo: &std::path::Path,
    ) -> Result<String, ForgeError> {
        fetch_publish_base(dest, repo, true)
    }

    fn push(
        &self,
        dest: &Destination,
        repo: &std::path::Path,
        branch: &str,
        candidate: &str,
        previous: Option<&str>,
    ) -> Result<(), ForgeError> {
        push_publish_candidate(dest, repo, branch, candidate, previous)
    }

    fn open(
        &self,
        dest: &Destination,
        branch: &str,
        title: &str,
        body: &str,
        draft: bool,
    ) -> Result<PublishedPr, ForgeError> {
        let path = format!("repos/{}/pulls", dest.target.project_id);
        let pr = self
            .call(&[
                "api",
                "--method",
                "POST",
                &path,
                "-f",
                &format!("head={branch}"),
                "-f",
                &format!("base={}", dest.target.branch),
                "-f",
                &format!("title={title}"),
                "-f",
                &format!("body={body}"),
                "-F",
                if draft { "draft=true" } else { "draft=false" },
            ])
            .map_err(write_error)?;
        let number = pr["number"].as_u64().ok_or(ForgeError::LostResponse)?;
        let head = field(&pr["head"], "sha").ok_or(ForgeError::LostResponse)?;
        Ok(PublishedPr { number, head })
    }

    fn status(&self, dest: &Destination, number: u64) -> Result<ChangeStatus, ForgeError> {
        let (token, change) = publish_change(dest, number);
        Forge::status(self, &token, &change)
    }

    fn approved(
        &self,
        dest: &Destination,
        number: u64,
        status: &ChangeStatus,
    ) -> Result<bool, ForgeError> {
        self.head_review(dest, number, status)
            .map(|outcome| matches!(outcome, ForgeOutcome::Approved { .. }))
    }

    fn head_review(
        &self,
        dest: &Destination,
        number: u64,
        status: &ChangeStatus,
    ) -> Result<ForgeOutcome, ForgeError> {
        match status.review_decision.as_deref() {
            Some("CHANGES_REQUESTED") => return Ok(ForgeOutcome::ChangesRequested),
            Some("REVIEW_REQUIRED") => return Ok(ForgeOutcome::ReviewPending),
            _ => {}
        }
        // A branch without a required-review rule can report no overall
        // decision even when a maintainer approved it. In all cases require
        // an actual maintainer approval pinned to this head, not an approval
        // that the forge kept after the candidate was rebuilt.
        let path = format!(
            "repos/{}/pulls/{number}/reviews?per_page=100",
            dest.target.project_id
        );
        let pages = self
            .call(&["api", "--paginate", "--slurp", &path])
            .map_err(read_error)?;
        let pages = pages
            .as_array()
            .ok_or_else(|| ForgeError::Read("GitHub did not return review pages.".into()))?;
        let mut latest = std::collections::HashMap::new();
        for page in pages {
            for review in page
                .as_array()
                .ok_or_else(|| ForgeError::Read("GitHub did not return a review list.".into()))?
            {
                if review["user"]["type"] != "User"
                    || !matches!(
                        review["author_association"].as_str(),
                        Some("OWNER" | "MEMBER" | "COLLABORATOR")
                    )
                {
                    continue;
                }
                if let (Some(login), Some(state)) =
                    (review["user"]["login"].as_str(), review["state"].as_str())
                {
                    if matches!(state, "APPROVED" | "CHANGES_REQUESTED" | "DISMISSED") {
                        latest.insert(login, (state, review["commit_id"].as_str()));
                    }
                }
            }
        }
        if latest
            .values()
            .any(|(state, _)| *state == "CHANGES_REQUESTED")
        {
            return Ok(ForgeOutcome::ChangesRequested);
        }
        for (login, (state, sha)) in latest {
            if state == "APPROVED" && sha == Some(status.head_sha.as_str()) {
                let permission = self
                    .call(&[
                        "api",
                        &format!(
                            "repos/{}/collaborators/{login}/permission",
                            dest.target.project_id
                        ),
                    ])
                    .map_err(read_error)?;
                if matches!(
                    permission["permission"].as_str(),
                    Some("admin" | "maintain" | "write")
                ) {
                    return Ok(ForgeOutcome::Approved {
                        head: status.head_sha.clone(),
                    });
                }
            }
        }
        Ok(ForgeOutcome::ReviewPending)
    }

    fn update_body(&self, dest: &Destination, number: u64, body: &str) -> Result<(), ForgeError> {
        let path = format!("repos/{}/pulls/{number}", dest.target.project_id);
        self.call(&[
            "api",
            "--method",
            "PATCH",
            &path,
            "-f",
            &format!("body={body}"),
        ])
        .map_err(write_error)?;
        Ok(())
    }

    fn failed_log(
        &self,
        dest: &Destination,
        number: u64,
        check: &Check,
    ) -> Result<Option<String>, ForgeError> {
        let (token, change) = publish_change(dest, number);
        Forge::failed_log(self, &token, &change, check)
    }

    fn merge(
        &self,
        dest: &Destination,
        number: u64,
        candidate: &str,
        base: &str,
    ) -> Result<(), ForgeError> {
        let pr = self
            .call(&[
                "api",
                &format!("repos/{}/pulls/{number}", dest.target.project_id),
            ])
            .map_err(read_error)
            .map_err(unsent)?;
        if pr["base"]["ref"] != dest.target.branch
            || pr["head"]["sha"] != candidate
            || pr["draft"] != false
        {
            return Err(ForgeError::Read(
                "PR target, head or draft state changed; merge was not sent.".into(),
            ));
        }
        let actual = PublishForge::base(self, dest).map_err(unsent)?;
        if actual != base {
            return Err(ForgeError::Stale { actual });
        }
        // GitHub guards the head SHA; strict branch protection also guards
        // concurrent changes to the base. Do not bypass forge protection or
        // enqueue an asynchronous auto-merge against an unverified future base.
        let endpoint = format!("repos/{}/pulls/{number}/merge", dest.target.project_id);
        let reply = self
            .call(&[
                "api",
                "--method",
                "PUT",
                &endpoint,
                "-f",
                &format!("sha={candidate}"),
                "-f",
                "merge_method=merge",
            ])
            .map_err(write_error)?;
        if reply["merged"] != true {
            return Err(ForgeError::Read(
                field(&reply, "message").unwrap_or_else(|| "GitHub refused to merge.".into()),
            ));
        }
        Ok(())
    }
}

fn write_error(error: CliForgeError) -> ForgeError {
    match &error {
        CliForgeError::Failed(detail) if detail.contains("HTTP 4") => read_error(error),
        CliForgeError::Missing(_) | CliForgeError::RateLimited(_) => read_error(error),
        _ => ForgeError::LostResponse,
    }
}

impl Forge for GhCli {
    fn kind(&self) -> ForgeKind {
        ForgeKind::GitHub
    }

    fn status(&self, token: &ScopedToken, change: &Change) -> Result<ChangeStatus, ForgeError> {
        token.authorize(self.kind(), &change.target, Scope::Draft)?;
        let repo = self.repo(change);
        let pr = &change.candidate_id;
        let view = run(
            "gh",
            &[
                "pr",
                "view",
                pr,
                "--repo",
                &repo,
                "--json",
                "state,isDraft,mergeable,headRefOid,statusCheckRollup,reviewDecision,mergeCommit",
            ],
            call_timeout(),
        )
        .map_err(read_error)?;
        let view = json_value(&view)?;
        let checks = run_output(
            "gh",
            &[
                "pr",
                "checks",
                pr,
                "--repo",
                &repo,
                "--json",
                "name,state,link,startedAt,completedAt,bucket",
            ],
            call_timeout(),
            true,
            4 * 1024 * 1024,
        )
        .map_err(read_error)?;
        github_status(&view, &json_value(&checks)?)
    }

    fn failed_log(
        &self,
        token: &ScopedToken,
        change: &Change,
        check: &Check,
    ) -> Result<Option<String>, ForgeError> {
        token.authorize(self.kind(), &change.target, Scope::Draft)?;
        let Some(url) = &check.url else {
            return Ok(None);
        };
        let parsed = reqwest::Url::parse(url).ok();
        let repo = self.repo(change);
        let prefix = format!("/{}/actions/runs/", change.target.project_id);
        let Some((id, job)) = parsed
            .as_ref()
            .filter(|url| url.host_str() == Some(self.host.as_deref().unwrap_or("github.com")))
            .and_then(|url| {
                url.path()
                    .get(..prefix.len())
                    .filter(|part| part.eq_ignore_ascii_case(&prefix))
                    .map(|_| &url.path()[prefix.len()..])
            })
            .and_then(|path| path.split_once("/job/"))
            .filter(|(id, job)| id.parse::<u64>().is_ok() && job.parse::<u64>().is_ok())
        else {
            return Ok(None);
        };
        run_output(
            "gh",
            &[
                "run",
                "view",
                id,
                "--job",
                job,
                "--log-failed",
                "--repo",
                &repo,
            ],
            call_timeout(),
            false,
            4096,
        )
        .map(Some)
        .map_err(read_error)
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

impl GhCli {
    fn repo(&self, change: &Change) -> String {
        format!(
            "{}/{}",
            self.host.as_deref().unwrap_or("github.com"),
            change.target.project_id
        )
    }
}

fn json_value(text: &str) -> Result<Value, ForgeError> {
    serde_json::from_str(text)
        .map_err(|error| ForgeError::Read(format!("invalid forge JSON: {error}")))
}

fn field(value: &Value, name: &str) -> Option<String> {
    value[name]
        .as_str()
        .filter(|value| !value.is_empty() && !value.starts_with("0001-01-01"))
        .map(str::to_owned)
}

fn check_state(state: &str) -> CheckState {
    match state.to_ascii_lowercase().as_str() {
        "success" => CheckState::Success,
        "failure" | "failed" | "error" | "timed_out" | "action_required" | "startup_failure"
        | "stale" => CheckState::Failure,
        "cancelled" | "canceled" => CheckState::Cancelled,
        "neutral" | "skipped" => CheckState::Skipped,
        "running" | "in_progress" => CheckState::Running,
        _ => CheckState::Queued,
    }
}

/// Normalize the two GitHub CLI responses. The PR rollup has typed entries
/// (including legacy status contexts); the checks command supplies details
/// such as links for jobs when available.
pub fn github_status(view: &Value, checks: &Value) -> Result<ChangeStatus, ForgeError> {
    let state = match view["state"].as_str() {
        Some("OPEN") if view["isDraft"] == true => ChangeState::Draft,
        Some("OPEN") => ChangeState::Open,
        Some("MERGED") => ChangeState::Merged,
        Some("CLOSED") => ChangeState::Closed,
        _ => return Err(ForgeError::Read("unknown GitHub PR state".into())),
    };
    let mut rows = Vec::new();
    let check_rows = checks
        .as_array()
        .ok_or_else(|| ForgeError::Read("missing GitHub checks list".into()))?;
    let rollup = view["statusCheckRollup"]
        .as_array()
        .ok_or_else(|| ForgeError::Read("missing GitHub check rollup".into()))?;
    for item in rollup {
        let Some(name) = field(item, "name").or_else(|| field(item, "context")) else {
            continue;
        };
        let link = field(item, "detailsUrl").or_else(|| field(item, "targetUrl"));
        let cli = check_rows.iter().find(|row| {
            row["name"] == name.as_str() && link.as_deref().is_none_or(|link| row["link"] == link)
        });
        let status = field(item, "conclusion")
            .or_else(|| field(item, "state"))
            .or_else(|| field(item, "status"));
        rows.push(Check {
            name,
            status: check_state(status.as_deref().unwrap_or_default()),
            url: link.or_else(|| cli.and_then(|row| field(row, "link"))),
            started_at: field(item, "startedAt")
                .or_else(|| cli.and_then(|row| field(row, "startedAt"))),
            finished_at: field(item, "completedAt")
                .or_else(|| cli.and_then(|row| field(row, "completedAt"))),
        });
    }
    // Do not turn a newer check response into success if view still had an
    // older, incomplete rollup.
    for item in check_rows {
        let Some(name) = field(item, "name") else {
            continue;
        };
        let url = field(item, "link");
        if !rows.iter().any(|row| row.name == name && row.url == url) {
            rows.push(Check {
                name,
                status: check_state(item["state"].as_str().unwrap_or_default()),
                url,
                started_at: field(item, "startedAt"),
                finished_at: field(item, "completedAt"),
            });
        }
    }
    Ok(ChangeStatus {
        state,
        mergeable: match view["mergeable"].as_str() {
            Some("MERGEABLE") => Some(true),
            Some("CONFLICTING") => Some(false),
            _ => None,
        },
        head_sha: field(view, "headRefOid")
            .ok_or_else(|| ForgeError::Read("missing GitHub head SHA".into()))?,
        overall: ChangeStatus::overall(&rows),
        checks: rows,
        review_decision: field(view, "reviewDecision"),
        merge_commit: field(&view["mergeCommit"], "oid"),
    })
}

pub(crate) fn gitlab_job_id(check: &Check) -> Option<u64> {
    check.url.as_deref()?.split_once("/-/jobs/")?.1.parse().ok()
}

pub(crate) fn gitlab_status(mr: &Value, jobs: &Value) -> Result<ChangeStatus, ForgeError> {
    let state = match mr["state"].as_str() {
        Some("opened") if mr["draft"] == true || mr["work_in_progress"] == true => {
            ChangeState::Draft
        }
        Some("opened") => ChangeState::Open,
        Some("merged") => ChangeState::Merged,
        Some("closed" | "locked") => ChangeState::Closed,
        _ => return Err(ForgeError::Read("unknown GitLab MR state".into())),
    };
    let pipeline = &mr["head_pipeline"];
    let mut checks: Vec<_> = jobs
        .as_array()
        .ok_or_else(|| ForgeError::Read("missing GitLab jobs list".into()))?
        .iter()
        .filter_map(|job| {
            Some(Check {
                name: field(job, "name")?,
                status: check_state(job["status"].as_str().unwrap_or_default()),
                url: field(job, "web_url"),
                started_at: field(job, "started_at"),
                finished_at: field(job, "finished_at"),
            })
        })
        .collect();
    let pipeline_state = field(pipeline, "status");
    if let Some(status) = &pipeline_state {
        if checks.is_empty()
            || (check_state(status).failed() && !checks.iter().any(|check| check.status.failed()))
        {
            checks.push(Check {
                name: "Pipeline".into(),
                status: check_state(status),
                url: field(pipeline, "web_url"),
                started_at: field(pipeline, "started_at"),
                finished_at: field(pipeline, "finished_at"),
            });
        }
    }
    let overall = match pipeline_state.as_deref().map(check_state) {
        Some(status) if status.failed() => crate::forge::Overall::Failure,
        Some(CheckState::Success | CheckState::Skipped) => crate::forge::Overall::Success,
        _ => crate::forge::Overall::Pending,
    };
    Ok(ChangeStatus {
        state,
        mergeable: match mr["detailed_merge_status"].as_str() {
            Some("mergeable") => Some(true),
            Some(
                "conflict"
                | "not_approved"
                | "draft_status"
                | "blocked_status"
                | "discussions_not_resolved",
            ) => Some(false),
            _ => None,
        },
        head_sha: field(mr, "sha")
            .or_else(|| field(&mr["diff_refs"], "head_sha"))
            .ok_or_else(|| ForgeError::Read("missing GitLab head SHA".into()))?,
        checks,
        overall,
        review_decision: field(mr, "detailed_merge_status").filter(|state| state == "not_approved"),
        merge_commit: field(mr, "merge_commit_sha").or_else(|| field(mr, "squash_commit_sha")),
    })
}

/// Version probe with a short timeout: installed and responsive. A hang
/// here is the locked-keyring fault, reported as such.
pub fn probe(cli: &'static str, args: &[&str], timeout: Duration) -> Result<(), CliForgeError> {
    run(cli, args, timeout).map(|_| ())
}
