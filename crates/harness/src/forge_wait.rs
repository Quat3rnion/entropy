//! Read-only forge tools and the durable continuation for parked card runs.

use crate::board::Board;
use crate::controller::Controller;
use crate::forge::{
    Change, ChangeState, ChangeStatus, Check, CheckState, Forge, ForgeError, ForgeKind, Overall,
    Scope, ScopedToken, Target,
};
use crate::forge_cli::{GhCli, GlabCli};
use crate::tools::{ToolContext, ToolError, ToolResult, ToolRun};
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const STREAM_CHARS: usize = 64_000;
const MAX_TAIL: usize = 4096;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Pull {
    pub pr: u64,
    pub url: String,
    pub host: String,
    pub path: String,
    pub branch: String,
    pub kind: ForgeKind,
}

fn safe_part(part: &str) -> bool {
    !part.is_empty()
        && part != "."
        && part != ".."
        && part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

pub(crate) fn project_remote(project: &crate::board::Project) -> Result<(String, String), String> {
    let origin = if let Some(url) = &project.git_url {
        crate::gitlab::parse_gitlab_url(url)
            .ok()
            .map(|(host, path, _)| (host, path))
    } else {
        project
            .directory
            .as_deref()
            .and_then(|dir| crate::gitlab::origin_of(Path::new(dir)))
    };
    let (host, path) = origin.ok_or("project has no supported forge remote")?;
    let host = host.trim_start_matches("git@").to_ascii_lowercase();
    if !host.split('.').all(safe_part) || !path.split('/').all(safe_part) {
        return Err("invalid forge remote".into());
    }
    Ok((host, path))
}

fn pull(board: &Board, project: &str, input: &Value) -> Result<Pull, String> {
    let project = board.project(project).map_err(|error| error.to_string())?;
    let (host, path) = project_remote(&project)?;
    let (kind, marker) = if host == "github.com" {
        (ForgeKind::GitHub, "pull")
    } else {
        (ForgeKind::GitLab, "-/merge_requests")
    };
    let base = format!("https://{host}/{path}/{marker}/");
    let number = input
        .as_u64()
        .or_else(|| input.as_str().and_then(|text| text.parse().ok()))
        .or_else(|| {
            let input = input.as_str()?;
            let (prefix, number) = input.trim_end_matches('/').rsplit_once('/')?;
            let prefix = format!("{prefix}/");
            if (kind == ForgeKind::GitHub && prefix.eq_ignore_ascii_case(&base))
                || (kind == ForgeKind::GitLab && prefix == base)
            {
                number.parse().ok()
            } else {
                None
            }
        })
        .filter(|number| *number > 0)
        .ok_or("pr must be a positive number or a PR/MR URL on the project's own remote")?;
    Ok(Pull {
        pr: number,
        url: format!("{base}{number}"),
        host,
        path,
        branch: project.default_branch.unwrap_or_else(|| "main".into()),
        kind,
    })
}

pub(crate) fn permission_host(ctx: &ToolContext<'_>, args: &Value) -> Result<String, String> {
    let board = ctx.board.as_ref().ok_or("forge tools require a project")?;
    let project = ctx
        .services
        .project
        .as_deref()
        .ok_or("forge tools require a project")?;
    Ok(pull(board, project, &args["pr"])?.host)
}

/// Bind both the permission resource and the execution to the same remote.
pub(crate) fn bind_arguments(ctx: &ToolContext<'_>, args: &Value) -> Result<Value, String> {
    let board = ctx.board.as_ref().ok_or("forge tools require a project")?;
    let project = ctx
        .services
        .project
        .as_deref()
        .ok_or("forge tools require a project")?;
    let pull = pull(board, project, &args["pr"])?;
    let mut bound = args.clone();
    bound["pr"] = json!(pull.url);
    Ok(bound)
}

enum Reader {
    Forge(Arc<dyn Forge>),
    Rest(crate::gitlab::GitLab),
}

impl Reader {
    fn new(controller: &Controller, project: &str, pull: &Pull) -> Result<Self, ForgeError> {
        if let Some(reader) = &controller.forge_reader {
            if reader.kind() != pull.kind {
                return Err(ForgeError::Denied);
            }
            return Ok(Self::Forge(reader.clone()));
        }
        match pull.kind {
            ForgeKind::GitHub => Ok(Self::Forge(Arc::new(GhCli {
                host: Some(pull.host.clone()),
            }))),
            ForgeKind::GitLab => {
                let settings = controller
                    .forge
                    .settings(project)
                    .map_err(ForgeError::Read)?;
                let var = settings.token_var.as_deref().unwrap_or("GITLAB_TOKEN");
                let configured_host = crate::gitlab::host_of(settings.gitlab_project.as_deref());
                // Don't send a host-wide environment token to an unrelated origin.
                if pull.host != "gitlab.com"
                    && (settings.token_var.is_none()
                        || configured_host.as_deref() != Some(pull.host.as_str()))
                {
                    return Ok(Self::Forge(Arc::new(GlabCli {
                        host: pull.host.clone(),
                    })));
                }
                let origin = format!("https://{}", pull.host);
                let endpoints = crate::gitlab::GitLabEndpoints {
                    api: format!("{origin}/api/v4"),
                    web: origin,
                };
                match crate::gitlab::GitLab::from_env(var, endpoints) {
                    Ok(client) => Ok(Self::Rest(client)),
                    Err(crate::gitlab::ForgeApiError::NoToken(_)) => {
                        Ok(Self::Forge(Arc::new(GlabCli {
                            host: pull.host.clone(),
                        })))
                    }
                    Err(error) => Err(ForgeError::Read(error.to_string())),
                }
            }
        }
    }

    fn scoped(pull: &Pull) -> (ScopedToken, Change) {
        let target = Target::new(&pull.path, &pull.branch);
        let token = ScopedToken::new(pull.kind, target.clone(), Scope::Draft);
        let change = Change {
            target,
            base: String::new(),
            candidate_id: pull.pr.to_string(),
            files: Default::default(),
        };
        (token, change)
    }

    fn status(&self, pull: &Pull) -> Result<ChangeStatus, ForgeError> {
        match self {
            Self::Forge(forge) => {
                let (token, change) = Self::scoped(pull);
                forge.status(&token, &change)
            }
            Self::Rest(rest) => rest.status(&pull.path, pull.pr),
        }
    }

    fn failed_log(&self, pull: &Pull, check: &Check) -> Result<Option<String>, ForgeError> {
        match self {
            Self::Forge(forge) => {
                let (token, change) = Self::scoped(pull);
                forge.failed_log(&token, &change, check)
            }
            Self::Rest(rest) => rest.failed_log(&pull.path, check),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Condition {
    Checks,
    Merge,
    Either,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Parked {
    #[serde(flatten)]
    pull: Pull,
    #[serde(rename = "for")]
    condition: Condition,
    fail_fast: bool,
    deadline: DateTime<Utc>,
    next_poll: DateTime<Utc>,
    interval_seconds: u64,
    agent: String,
    #[serde(default)]
    needed_approval: bool,
    latest: Option<ChangeStatus>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    publication: bool,
}

impl Parked {
    pub(crate) fn publication(
        pull: Pull,
        deadline: DateTime<Utc>,
        latest: Option<ChangeStatus>,
    ) -> Self {
        Self {
            pull,
            condition: Condition::Checks,
            fail_fast: true,
            deadline,
            next_poll: Utc::now(),
            interval_seconds: 5,
            agent: String::new(),
            needed_approval: false,
            latest,
            publication: true,
        }
    }

    pub fn summary(&self) -> Value {
        json!({
            "pr": self.pull.pr, "url": self.pull.url, "for": self.condition,
            "checks": self.latest.as_ref().map(|status| counts(&status.checks)),
        })
    }

    pub fn tool_result(&self) -> Value {
        let mut summary = self.summary();
        summary["outcome"] = json!("parked");
        summary["check_details"] = json!(self.latest.as_ref().map(|status| &status.checks));
        summary["state"] = json!(self.latest.as_ref().map(|status| status.state));
        summary
    }

    pub fn label(&self) -> String {
        format!(
            "Waiting on PR #{} ({})",
            self.pull.pr,
            match self.condition {
                Condition::Checks => "checks",
                Condition::Merge => "merge",
                Condition::Either => "checks or merge",
            }
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Pending,
    Status,
    ChecksPassed,
    ChecksFailed,
    Merged,
    Closed,
    Timeout,
}

fn outcome(status: &ChangeStatus, condition: Condition, fail_fast: bool) -> Outcome {
    if status.state == ChangeState::Closed {
        return Outcome::Closed;
    }
    if status.state == ChangeState::Merged && condition != Condition::Checks {
        return Outcome::Merged;
    }
    if condition != Condition::Merge {
        match status.overall {
            Overall::Success => return Outcome::ChecksPassed,
            Overall::Failure
                if fail_fast || !status.checks.iter().any(|check| check.status.pending()) =>
            {
                return Outcome::ChecksFailed;
            }
            _ => {}
        }
    }
    Outcome::Pending
}

fn counts(checks: &[Check]) -> Value {
    json!({
        "passed": checks.iter().filter(|check| check.status == CheckState::Success).count(),
        "failed": checks.iter().filter(|check| check.status.failed()).count(),
        "pending": checks.iter().filter(|check| check.status.pending()).count(),
        "total": checks.len(),
    })
}

fn progress(pull: &Pull, status: &ChangeStatus) -> Value {
    json!({
        "pr": pull.pr, "url": pull.url, "state": status.state, "overall": status.overall,
        "checks": counts(&status.checks), "check_details": status.checks,
    })
}

pub(crate) fn log_tail(log: &str) -> String {
    let log = crate::traces::TraceStore::redact(log);
    let mut start = log.len().saturating_sub(MAX_TAIL);
    while !log.is_char_boundary(start) {
        start += 1;
    }
    log[start..].to_owned()
}

fn result(reader: &Reader, pull: &Pull, status: Option<&ChangeStatus>, outcome: Outcome) -> Value {
    let mut output = status.map_or_else(|| json!({}), |status| json!(status));
    output["pr"] = json!(pull.pr);
    output["url"] = json!(pull.url);
    output["outcome"] = json!(outcome);
    let mut logs_limited = outcome == Outcome::Timeout;
    output["failing_checks"] = json!(status.into_iter().flat_map(|status| &status.checks)
        .filter(|check| check.status.failed())
        .map(|check| {
            let log = if logs_limited { Err(ForgeError::Read("log not requested after wait timeout or forge rate limit".into())) }
                else { reader.failed_log(pull, check) };
            logs_limited |= matches!(log, Err(ForgeError::RateLimited(_)));
            match log {
                Ok(log) => json!({"name": check.name, "url": check.url, "log_tail": log.as_deref().map(log_tail)}),
                Err(error) => json!({"name": check.name, "url": check.url, "log_error": error.to_string()}),
            }
        }).collect::<Vec<_>>());
    output
}

pub(crate) fn call(
    tool: &str,
    id: &str,
    args: &Value,
    ctx: &ToolContext<'_>,
    run: &ToolRun<'_>,
) -> Result<ToolResult, ToolError> {
    let controller = run.interaction.controller;
    let project = ctx
        .services
        .project
        .as_deref()
        .ok_or_else(|| ToolError::Workspace("forge tools require a project".into()))?;
    let pull = pull(&controller.board, project, &args["pr"]).map_err(ToolError::BadArguments)?;
    let convert = |err: ForgeError| ToolError::Io(err.to_string());
    let reader = Reader::new(controller, project, &pull).map_err(convert)?;
    let check_permission = || {
        let permissions = controller
            .permissions
            .get(run.agent)
            .map_err(ToolError::Workspace)?;
        crate::tool_permissions::ToolCheck::evaluate(&permissions, tool, args, ctx)
            .map_err(ToolError::Workspace)
    };
    let initial = check_permission()?;
    if initial.denied {
        return Err(ToolError::EgressDenied(tool.to_owned()));
    }
    let value = if tool == "forge_status" {
        let status = reader.status(&pull).map_err(convert)?;
        result(&reader, &pull, Some(&status), Outcome::Status)
    } else {
        let condition: Condition = serde_json::from_value(args["for"].clone())
            .map_err(|_| ToolError::BadArguments("for must be checks, merge or either".into()))?;
        let minutes = if let Some(value) = args.get("timeout_minutes") {
            value
                .as_u64()
                .filter(|&minutes| (1..=240).contains(&minutes))
                .ok_or_else(|| {
                    ToolError::BadArguments("timeout_minutes must be between 1 and 240".into())
                })?
        } else {
            30
        };
        let fail_fast = match args.get("fail_fast") {
            Some(value) => value
                .as_bool()
                .ok_or_else(|| ToolError::BadArguments("fail_fast must be a boolean".into()))?,
            None => false,
        };
        let started = Instant::now();
        let timeout = Duration::from_secs(minutes * 60);
        let until = Utc::now() + TimeDelta::minutes(minutes as i64);
        let may_park = run.park_forge && timeout > run.forge_window;
        if run.interaction.card_id.is_some() && !run.park_forge && timeout > run.forge_window {
            return Err(ToolError::BadArguments(
                "Only the card runner can park the card; ask it to call forge_wait".into(),
            ));
        }
        let window = if may_park { run.forge_window } else { timeout };
        let mut latest = None;
        let mut delay = Duration::from_secs(15);
        loop {
            if run.cancellation.is_some_and(|cancel| cancel.stopped()) {
                return Err(ToolError::Io("forge wait cancelled".into()));
            }
            let settings = controller
                .board
                .project_settings(project)
                .map_err(|error| ToolError::Workspace(error.to_string()))?;
            let fresh = check_permission()?;
            if settings.network_forbidden()
                || fresh.denied
                || !fresh
                    .ask
                    .iter()
                    .all(|resource| initial.ask.contains(resource))
            {
                return Err(ToolError::EgressDenied(tool.to_owned()));
            }
            let next = match reader.status(&pull) {
                Ok(status) => {
                    if let Some(observer) = run.observer {
                        observer(crate::chat_model::ChatEvent::ForgeWait {
                            id: id.into(),
                            progress: progress(&pull, &status),
                        });
                    }
                    let resolved = outcome(&status, condition, fail_fast);
                    if resolved != Outcome::Pending {
                        break result(&reader, &pull, Some(&status), resolved);
                    }
                    latest = Some(status);
                    delay
                }
                Err(ForgeError::RateLimited(retry)) => delay.max(retry),
                Err(error) => return Err(convert(error)),
            };
            let remaining = window.saturating_sub(started.elapsed());
            if next >= remaining && may_park {
                let now = Utc::now();
                let parked = Parked {
                    pull,
                    condition,
                    fail_fast,
                    deadline: until,
                    next_poll: next_poll(now, next.max(Duration::from_secs(60))),
                    interval_seconds: 60,
                    agent: run.agent.to_owned(),
                    needed_approval: !initial.ask.is_empty(),
                    latest,
                    publication: false,
                };
                return Err(ToolError::ForgePending(Box::new(parked)));
            }
            let sleep = next.min(remaining);
            let until_poll = Instant::now() + sleep;
            while Instant::now() < until_poll {
                if run.cancellation.is_some_and(|cancel| cancel.stopped()) {
                    return Err(ToolError::Io("forge wait cancelled".into()));
                }
                std::thread::sleep(
                    until_poll
                        .saturating_duration_since(Instant::now())
                        .min(Duration::from_millis(250)),
                );
            }
            if started.elapsed() >= window {
                break result(&reader, &pull, latest.as_ref(), Outcome::Timeout);
            }
            delay = (delay * 2).min(Duration::from_secs(120));
        }
    };
    Ok(ToolResult {
        output: value.to_string(),
        log_handle: None,
        revision: None,
    })
}

fn next_poll(now: DateTime<Utc>, delay: Duration) -> DateTime<Utc> {
    now.checked_add_signed(TimeDelta::from_std(delay).unwrap_or(TimeDelta::MAX))
        .unwrap_or(DateTime::<Utc>::MAX_UTC)
}

pub(crate) fn goal_context(board: &Board, card: &str, attempt: &str) -> Option<String> {
    let events = board.events(card).ok()?;
    let mut details = None;
    let mut reviews = Vec::new();
    for event in events {
        match event.kind.as_str() {
            "attempt.reserved" if event.detail == attempt => break,
            "attempt.reserved" => {
                details = None;
                reviews.clear();
            }
            "forge.wait_resolved" => details = Some(event.detail),
            "forge.feed_rework" => reviews.push(event.detail),
            _ => {}
        }
    }
    if reviews.is_empty() {
        details
    } else {
        // Keep the latest external feedback bounded without cutting a quote
        // into a line that could be mistaken for a controller instruction.
        if let Some(detail) = details {
            reviews.insert(0, detail);
        }
        let start = reviews.len().saturating_sub(8);
        Some(reviews[start..].join("\n\n"))
    }
}

impl Controller {
    /// Inject a deterministic reader without changing the project's remote.
    pub fn with_forge_reader(mut self, reader: Arc<dyn Forge>) -> Self {
        self.forge_reader = Some(reader);
        self
    }

    /// Poll due card waits. The board claims each poll durably before network
    /// I/O; a stale response cannot release a different operator block.
    pub fn sweep_forge_waits(&self, now: DateTime<Utc>) -> Result<(), String> {
        use crate::tool_permissions::ToolCheck;
        for (card_id, raw) in self
            .board
            .parked_forge_waits()
            .map_err(|error| error.to_string())?
        {
            let mut parked: Parked =
                serde_json::from_str(&raw).map_err(|error| error.to_string())?;
            if parked.publication || (now < parked.next_poll && now < parked.deadline) {
                continue;
            }
            let card = self
                .board
                .card(&card_id)
                .map_err(|error| error.to_string())?;
            let project = &card.project_id;
            let mut baseline = parked.clone();
            baseline.next_poll = next_poll(now, Duration::from_secs(parked.interval_seconds));
            baseline.interval_seconds = (parked.interval_seconds * 2).min(120);
            let claimed = serde_json::to_string(&baseline).map_err(|error| error.to_string())?;
            if !self
                .board
                .update_forge_wait(&card_id, &raw, &claimed)
                .map_err(|error| error.to_string())?
            {
                continue;
            }
            let blocked = |reason: &str| {
                self.board
                    .resolve_forge_wait(&card_id, &claimed, reason, true)
                    .map_err(|error| error.to_string())
            };
            if now >= parked.deadline {
                blocked(&format!("PR #{}: wait timed out", parked.pull.pr))?;
                continue;
            }
            let settings = self
                .board
                .project_settings(project)
                .map_err(|error| error.to_string())?;
            if settings.network_forbidden()
                || pull(&self.board, project, &json!(parked.pull.url))
                    .as_ref()
                    .ok()
                    != Some(&parked.pull)
            {
                blocked("Forge wait stopped: project remote or network policy changed")?;
                continue;
            }
            let ctx = ToolContext {
                root: std::path::PathBuf::new(),
                workspace: Arc::new(crate::workspace::Workspace::new(std::path::PathBuf::new())),
                card_id: card_id.clone(),
                owner: parked.agent.clone(),
                services: crate::tools::ToolServices {
                    project: Some(project.clone()),
                    ..Default::default()
                },
                board: Some(self.board.clone()),
                journal: None,
            };
            let permissions = self.permissions.get(&parked.agent)?;
            match ToolCheck::evaluate(
                &permissions,
                "forge_wait",
                &json!({"pr": parked.pull.url}),
                &ctx,
            ) {
                Ok(check) if !check.denied && (parked.needed_approval || check.ask.is_empty()) => {}
                _ => {
                    blocked("Forge wait stopped: permission was revoked")?;
                    continue;
                }
            }
            let reader = match Reader::new(self, project, &parked.pull) {
                Ok(reader) => reader,
                Err(error) => {
                    blocked(&format!("PR #{}: {error}", parked.pull.pr))?;
                    continue;
                }
            };
            match reader.status(&parked.pull) {
                Ok(status) => {
                    let resolved = outcome(&status, parked.condition, parked.fail_fast);
                    let headline = match resolved {
                        Outcome::Pending => {
                            baseline.latest = Some(status);
                            let updated = serde_json::to_string(&baseline)
                                .map_err(|error| error.to_string())?;
                            self.board
                                .update_forge_wait(&card_id, &claimed, &updated)
                                .map_err(|error| error.to_string())?;
                            continue;
                        }
                        Outcome::Closed => {
                            blocked(&format!("PR #{}: closed without merge", parked.pull.pr))?;
                            continue;
                        }
                        Outcome::ChecksPassed => "checks passed",
                        Outcome::ChecksFailed => "checks failed",
                        Outcome::Merged => "merged",
                        _ => unreachable!(),
                    };
                    let details = result(&reader, &parked.pull, Some(&status), resolved);
                    let context = format!("PR #{}: {headline}\n{details}", parked.pull.pr);
                    self.board
                        .resolve_forge_wait(&card_id, &claimed, &context, false)
                        .map_err(|error| error.to_string())?;
                }
                Err(ForgeError::RateLimited(delay)) => {
                    parked = baseline;
                    parked.next_poll = parked.next_poll.max(next_poll(now, delay));
                    let updated =
                        serde_json::to_string(&parked).map_err(|error| error.to_string())?;
                    self.board
                        .update_forge_wait(&card_id, &claimed, &updated)
                        .map_err(|error| error.to_string())?;
                }
                Err(error) => {
                    blocked(&format!("PR #{}: {error}", parked.pull.pr))?;
                }
            }
        }
        Ok(())
    }
}
