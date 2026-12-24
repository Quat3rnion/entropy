//! Read-only forge tools and the durable continuation for parked card runs.

use crate::board::Board;
use crate::controller::Controller;
use crate::forge::{
    card_change, log_tail, CardChange, CardContext, ChangeStatus, Check, CheckState, Forge,
    ForgeError, ForgeOutcome, Pull, Reader, WaitFor,
};
use crate::forge_feed::{ForgeGate, Handover};
use crate::tools::{ToolContext, ToolError, ToolResult, ToolRun};
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const STREAM_CHARS: usize = 64_000;

fn pull(board: &Board, project: &str, input: &Value) -> Result<Pull, String> {
    Pull::from_project(
        &board.project(project).map_err(|error| error.to_string())?,
        input,
    )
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

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Parked {
    #[serde(flatten)]
    pull: Pull,
    #[serde(rename = "for")]
    condition: WaitFor,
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
    pub(crate) fn agent(&self) -> Option<&str> {
        (!self.publication).then_some(self.agent.as_str())
    }

    pub(crate) fn publication(
        pull: Pull,
        deadline: DateTime<Utc>,
        latest: Option<ChangeStatus>,
    ) -> Self {
        Self {
            pull,
            condition: WaitFor::Checks,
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
                WaitFor::Checks => "checks",
                WaitFor::Merge => "merge",
                WaitFor::Either => "checks or merge",
            }
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum ToolOutcome {
    Status,
    ChecksPassed,
    ChecksFailed,
    Merged,
    Closed,
    Timeout,
}

impl ToolOutcome {
    fn from_forge(outcome: &ForgeOutcome) -> Option<Self> {
        match outcome {
            ForgeOutcome::ChecksPassed => Some(Self::ChecksPassed),
            ForgeOutcome::ChecksFailed { .. } => Some(Self::ChecksFailed),
            ForgeOutcome::Merged { .. } => Some(Self::Merged),
            ForgeOutcome::Closed => Some(Self::Closed),
            ForgeOutcome::ChecksPending
            | ForgeOutcome::MergePending
            | ForgeOutcome::ReviewPending
            | ForgeOutcome::Approved { .. }
            | ForgeOutcome::ChangesRequested
            | ForgeOutcome::WaitingForMaintainer { .. } => None,
        }
    }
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

fn result(
    reader: &Reader,
    pull: &Pull,
    status: Option<&ChangeStatus>,
    outcome: ToolOutcome,
    observation: Option<ForgeOutcome>,
) -> Value {
    let mut output = status.map_or_else(|| json!({}), |status| json!(status));
    output["pr"] = json!(pull.pr);
    output["url"] = json!(pull.url);
    output["outcome"] = json!(outcome);
    let failed = match observation {
        Some(ForgeOutcome::ChecksFailed { checks }) => checks,
        _ => status.map_or_else(Vec::new, |status| {
            reader.failing_checks(pull, status, outcome == ToolOutcome::Timeout)
        }),
    };
    output["failing_checks"] = json!(failed.into_iter().map(|check| match check.log {
        Ok(log) => json!({"name": check.name, "url": check.url, "log_tail": log.as_deref().map(log_tail)}),
        Err(error) => json!({"name": check.name, "url": check.url, "log_error": error.to_string()}),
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
    let check_permission = |previous: Option<&crate::tool_call_policy::ForgeGrant>| {
        crate::tool_call_policy::forge_permission(
            &controller.permissions,
            run.agent,
            tool,
            args,
            ctx,
            previous,
        )
    };
    let initial = check_permission(None)?;
    let value = if tool == "forge_status" {
        let status = reader.status(&pull).map_err(convert)?;
        result(&reader, &pull, Some(&status), ToolOutcome::Status, None)
    } else {
        let condition: WaitFor = serde_json::from_value(args["for"].clone())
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
            check_permission(Some(&initial))?;
            if settings.network_forbidden() {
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
                    let observation = reader.wait(&pull, &status, condition, fail_fast);
                    if let Some(resolved) = ToolOutcome::from_forge(&observation) {
                        break result(&reader, &pull, Some(&status), resolved, Some(observation));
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
                    needed_approval: initial.needed_approval(),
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
                break result(&reader, &pull, latest.as_ref(), ToolOutcome::Timeout, None);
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

/// The forge text that is kept for the next run of a card.
pub(crate) struct KeptText {
    /// The result of the last forge wait.
    wait: Option<String>,
    /// Quoted review and check events.
    pub(crate) reviews: Vec<String>,
    /// The review text is the only known reason why the card is ready.
    pub(crate) reason: bool,
}

/// The text stays until an attempt in `read` gave it to a model. `attempt` is
/// the run that reads the text, when it is already reserved.
pub(crate) fn kept_forge_text(
    events: &[crate::board::Event],
    read: &std::collections::HashSet<String>,
    attempt: Option<&str>,
) -> KeptText {
    let mut wait = None;
    let mut reviews = Vec::new();
    // Whether the latest reason to run is the review text.
    let mut made_ready = false;
    let mut before = false;
    for event in events {
        match event.kind.as_str() {
            "attempt.reserved" if Some(event.detail.as_str()) == attempt => break,
            "attempt.reserved" if read.contains(&event.detail) => {
                wait = None;
                reviews.clear();
                made_ready = false;
            }
            "forge.wait_resolved" => wait = Some(event.detail.clone()),
            "forge.feed_rework" => {
                reviews.push(event.detail.clone());
                before = made_ready;
                made_ready = true;
            }
            // The card was to run before this feedback came.
            "forge.rework_from" if matches!(event.detail.as_str(), "ready" | "todo") => {
                made_ready = before;
            }
            "card.ready"
            | "card.unblocked"
            | "card.resumed"
            | "card.moved"
            | "card.updated"
            | "card.commented"
            | "card.specified"
            | "review.changes_requested"
            | "plan.approved"
            | "plan.rejected" => made_ready = false,
            _ => {}
        }
    }
    let reason = !reviews.is_empty() && wait.is_none() && made_ready;
    KeptText {
        wait,
        reviews,
        reason,
    }
}

/// Whether a model can have read the forge text of one run attempt. The board
/// holds the record from before a send. It is withdrawn only when every send
/// of the attempt is known not to have reached a model, so that a crash at
/// any point keeps it.
pub(crate) struct TextRead {
    board: Arc<Board>,
    attempt: String,
    card: String,
    gate: Option<Arc<ForgeGate>>,
    /// Set when the goal holds forge text: the review text in it.
    offered: std::sync::OnceLock<Vec<String>>,
    /// The text was no longer permitted at a send.
    stopped: AtomicBool,
    /// Sends without an answer, and whether one can have reached a model.
    sends: Mutex<(u32, bool)>,
}

impl TextRead {
    pub(crate) fn new(
        board: Arc<Board>,
        card: &str,
        attempt: &str,
        gate: Option<Arc<ForgeGate>>,
    ) -> Self {
        Self {
            board,
            attempt: attempt.into(),
            card: card.into(),
            gate,
            offered: Default::default(),
            stopped: AtomicBool::new(false),
            sends: Mutex::new((0, false)),
        }
    }

    pub(crate) fn offer(&self, reviews: Vec<String>) {
        let _ = self.offered.set(reviews);
    }

    /// Whether a send was stopped. Nothing of this run reached a model then.
    pub(crate) fn stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    /// Call before each send. An error sends nothing.
    pub(crate) fn sending(&self) -> Result<(), String> {
        let Some(reviews) = self.offered.get() else {
            return Ok(());
        };
        let mut sends = self.sends.lock().unwrap_or_else(|err| err.into_inner());
        // The settings can have changed since the goal was built. Text that a
        // model can already have is not checked again. The turn is held until
        // the record exists. No caller holds a board or session lock here.
        let gate = self.gate.as_deref().filter(|_| *sends == (0, false));
        let _turn = gate.map(ForgeGate::hold);
        if let Some(gate) = gate {
            let mut permitted = true;
            for quoted in reviews {
                // A check that fails permits nothing.
                permitted &= matches!(gate.admit_rework(&self.card, quoted), Ok(Handover::Read));
            }
            if !permitted {
                self.stopped.store(true, Ordering::SeqCst);
                return Err("The forge feedback of this run is no longer permitted.".into());
            }
        }
        self.board
            .record_forge_text_read(&self.attempt)
            .map_err(|error| error.to_string())?;
        sends.0 += 1;
        // A run whose send was admitted ran: it does not end as unsent.
        self.stopped.store(false, Ordering::SeqCst);
        Ok(())
    }

    /// The result of a send. `refused` means that it did not reach a model. A
    /// send without this call counts as read.
    pub(crate) fn answered(&self, refused: bool) {
        if self.offered.get().is_none() {
            return;
        }
        let mut sends = self.sends.lock().unwrap_or_else(|err| err.into_inner());
        sends.0 = sends.0.saturating_sub(1);
        sends.1 |= !refused;
        if *sends == (0, false) {
            if let Err(err) = self.board.withdraw_forge_text_read(&self.attempt) {
                // The record stays: the text counts as read.
                eprintln!("Could not keep forge feedback for the next run: {err}");
            }
        }
    }
}

/// What a run does with the kept text.
pub(crate) enum RunText {
    /// The text for the goal, and the review text in it.
    Proceed(Option<String>, Vec<String>),
    /// An access answer is missing. Try again later.
    Wait,
    /// The only reason to run was refused.
    Refused,
}

pub(crate) fn goal_context(controller: &Controller, card: &str, attempt: Option<&str>) -> RunText {
    let recorded = controller
        .board
        .events(card)
        .and_then(|events| Ok((events, controller.board.forge_text_reads(card)?)));
    let (events, read) = match recorded {
        Ok(recorded) => recorded,
        Err(err) => {
            eprintln!("Could not read forge feedback: {err}");
            return RunText::Wait;
        }
    };
    let kept = kept_forge_text(&events, &read, attempt);
    // The settings can have changed since the text was kept. A failed check
    // holds the run.
    let mut reviews = Vec::new();
    let mut waiting = false;
    for quoted in kept.reviews {
        match controller.admit_forge_rework(card, &quoted) {
            Ok(Handover::Read) => reviews.push(quoted),
            Ok(Handover::Refused) => {}
            Ok(Handover::Wait) => waiting = true,
            Err(err) => {
                eprintln!("Could not check forge feedback: {err}");
                waiting = true;
            }
        }
    }
    if waiting {
        controller.note_forge_wait(card);
        return RunText::Wait;
    }
    if reviews.is_empty() {
        return if kept.reason {
            RunText::Refused
        } else {
            RunText::Proceed(kept.wait, Vec::new())
        };
    }
    // Keep the latest external feedback bounded without cutting a quote
    // into a line that could be mistaken for a controller instruction.
    let waited = usize::from(kept.wait.is_some());
    if let Some(detail) = kept.wait {
        reviews.insert(0, detail);
    }
    let start = reviews.len().saturating_sub(8);
    let offered = reviews[start.max(waited)..].to_vec();
    RunText::Proceed(Some(reviews[start..].join("\n\n")), offered)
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
                services: self.tool_services(&crate::run_context::RunContext::permission_probe(
                    self.platform,
                    project,
                ))?,
                board: Some(self.board.clone()),
                journal: None,
            };
            let permissions = self.permissions.get(&parked.agent)?;
            if !crate::tool_call_policy::parked_forge_allowed(
                &permissions,
                &json!({"pr": parked.pull.url}),
                &ctx,
                parked.needed_approval,
            ) {
                blocked("Forge wait stopped: permission was revoked")?;
                continue;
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
                    let observation =
                        reader.wait(&parked.pull, &status, parked.condition, parked.fail_fast);
                    let headline = match card_change(CardContext::Wait, &observation) {
                        CardChange::KeepWaiting => {
                            baseline.latest = Some(status);
                            let updated = serde_json::to_string(&baseline)
                                .map_err(|error| error.to_string())?;
                            self.board
                                .update_forge_wait(&card_id, &claimed, &updated)
                                .map_err(|error| error.to_string())?;
                            continue;
                        }
                        CardChange::NeedsInput => {
                            blocked(&format!("PR #{}: closed without merge", parked.pull.pr))?;
                            continue;
                        }
                        CardChange::Resume(headline) => headline,
                        change => unreachable!("invalid wait disposition: {change:?}"),
                    };
                    let resolved =
                        ToolOutcome::from_forge(&observation).expect("terminal wait outcome");
                    let details = result(
                        &reader,
                        &parked.pull,
                        Some(&status),
                        resolved,
                        Some(observation),
                    );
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

#[cfg(test)]
mod goal_tests {
    use super::*;
    use crate::forge_feed::{EventKind, FeedForge, Item, Observation, RemoteEvent};
    use crate::forge_store::{link_payload, ForgeLinkKind};
    use std::sync::Mutex;

    #[derive(Default)]
    struct Mock(Mutex<bool>);

    impl FeedForge for Mock {
        fn poll(&self, _: &Item, _: DateTime<Utc>) -> Result<Observation, ForgeError> {
            Ok(Observation {
                identity: "entropy".into(),
                events: vec![RemoteEvent {
                    id: "r1".into(),
                    kind: EventKind::ChangesRequested,
                    author: Some("helper".into()),
                    bot: false,
                    write_access: Some(true),
                    access_pending: None,
                    url: "https://github.com/example/project/pull/7#r1".into(),
                    text: "Rename the field".into(),
                    at: Utc::now() + TimeDelta::seconds(1),
                }],
                state: None,
                incomplete: false,
            })
        }

        fn people(&self, _: &Item) -> Result<Vec<String>, ForgeError> {
            Ok(vec![])
        }

        fn validate_user(&self, _: &Item, name: &str) -> Result<String, ForgeError> {
            Ok(name.into())
        }

        fn write_access(&self, _: &Item, _: &str) -> Result<Option<bool>, ForgeError> {
            if *self.0.lock().unwrap() {
                Err(ForgeError::Read("unavailable".into()))
            } else {
                Ok(Some(true))
            }
        }
    }

    #[test]
    fn a_later_send_that_is_admitted_clears_the_stop() {
        let dir = Controller::scratch("forge-send");
        let mock = Arc::new(Mock::default());
        let controller = Controller::open_fixture(&dir, 2)
            .unwrap()
            .with_feed_forge(mock.clone());
        let project = controller.board.create_project("send").unwrap().id;
        let card = controller
            .board
            .create_card(&project, "Change", "Do the work", 1, &[])
            .unwrap()
            .id;
        controller
            .forge
            .link(&link_payload(
                &card,
                &project,
                ForgeLinkKind::MergeRequest,
                "github.com/example/project",
                &serde_json::json!({"iid":7,"title":"Change","state":"opened",
                    "web_url":"https://github.com/example/project/pull/7"}),
            ))
            .unwrap();
        controller.board.ready(&card).unwrap();
        controller.board.mark_running(&card).unwrap();
        controller.board.request_review(&card).unwrap();
        controller.sweep_forge_feed(Utc::now()).unwrap();
        let events = controller.board.events(&card).unwrap();
        let quoted = events
            .iter()
            .find(|event| event.kind == "forge.feed_rework")
            .unwrap()
            .detail
            .clone();
        let read = TextRead::new(
            controller.board.clone(),
            &card,
            "attempt-send",
            controller.sessions.shared_forge_gate(),
        );
        read.offer(vec![quoted]);
        *mock.0.lock().unwrap() = true;
        controller
            .sweep_forge_feed(Utc::now() + TimeDelta::minutes(6))
            .unwrap();
        assert!(read.sending().is_err());
        assert!(read.stopped());
        *mock.0.lock().unwrap() = false;
        controller
            .sweep_forge_feed(Utc::now() + TimeDelta::minutes(9))
            .unwrap();
        read.sending().unwrap();
        assert!(!read.stopped());
        drop(read);
        drop(controller);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn kept_rework_text_is_checked_again_when_a_run_takes_it() {
        for outage in [false, true] {
            let dir = Controller::scratch("forge-goal");
            let mock = Arc::new(Mock::default());
            let controller = Controller::open_fixture(&dir, 2)
                .unwrap()
                .with_feed_forge(mock.clone());
            let project = controller.board.create_project("goal").unwrap().id;
            let card = controller
                .board
                .create_card(&project, "Change", "Do the work", 1, &[])
                .unwrap()
                .id;
            controller
                .forge
                .link(&link_payload(
                    &card,
                    &project,
                    ForgeLinkKind::MergeRequest,
                    "github.com/example/project",
                    &serde_json::json!({"iid":7,"title":"Change","state":"opened",
                        "web_url":"https://github.com/example/project/pull/7"}),
                ))
                .unwrap();
            controller.board.ready(&card).unwrap();
            controller.board.mark_running(&card).unwrap();
            controller.board.request_review(&card).unwrap();
            controller.sweep_forge_feed(Utc::now()).unwrap();
            let text = |context| match context {
                RunText::Proceed(text, _) => text.unwrap_or_default(),
                _ => panic!("the text is held"),
            };
            let text = text(goal_context(&controller, &card, Some("next")));
            assert!(text.contains("Rename the field"), "{text}");
            if outage {
                *mock.0.lock().unwrap() = true;
                controller
                    .sweep_forge_feed(Utc::now() + TimeDelta::minutes(6))
                    .unwrap();
                assert!(matches!(
                    goal_context(&controller, &card, Some("next")),
                    RunText::Wait
                ));
            }
            drop(controller);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
}

#[cfg(test)]
mod kept_tests {
    use super::*;

    #[test]
    fn forge_text_stays_until_an_attempt_reads_it() {
        let events: Vec<_> = [
            ("forge.wait_resolved", "checks passed"),
            ("forge.feed_rework", "> one"),
            ("attempt.reserved", "a1"),
            ("attempt.reserved", "a2"),
            ("forge.feed_rework", "> two"),
        ]
        .into_iter()
        .map(|(kind, detail)| crate::board::Event {
            seq: 0,
            at: Utc::now(),
            card_id: "card".into(),
            kind: kind.into(),
            detail: detail.into(),
        })
        .collect();
        let kept = |read: &[&str]| {
            let read = read.iter().map(|id| id.to_string()).collect();
            let kept = kept_forge_text(&events, &read, None);
            (kept.wait, kept.reviews.join(" "))
        };
        let all = (Some("checks passed".into()), "> one > two".into());
        assert_eq!(kept(&[]), all);
        assert_eq!(kept(&["a2"]), (None, "> two".into()));
    }
}
