//! Controller-owned continuation of an approved, verified card attempt.

use crate::board::Card;
use crate::controller::Controller;
use crate::effect::{effect_key, EffectBegin, EffectRecord};
use crate::fixture::DisposableRepo;
use crate::forge::{
    card_change, log_tail, CardChange, CardContext, ChangeStatus, ForgeError, ForgeOutcome,
    MergeIntent,
};
pub use crate::forge::{Destination, PublishForge, PublishedPr};
use crate::forge_wait::Parked;
use crate::policy::Policy;
use crate::sandbox::Sandbox;
use crate::verifier::{self, CheckOutcome};
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum State {
    Requested,
    Pushing,
    PrOpen,
    WaitingOnChecks,
    DraftOpen,
    WaitingForReview,
    Merging,
    Merged,
    Failed,
    Closed,
    Abandoned,
    SecondaryPublished,
}

impl State {
    pub(crate) fn active(self) -> bool {
        !matches!(
            self,
            Self::Merged | Self::Failed | Self::Closed | Self::Abandoned | Self::SecondaryPublished
        )
    }

    pub(crate) fn event(self) -> &'static str {
        match self {
            Self::Requested => "publish.requested",
            Self::Pushing => "publish.pushing",
            Self::PrOpen => "publish.pr_open",
            Self::WaitingOnChecks => "publish.waiting_on_checks",
            Self::DraftOpen => "publish.draft_open",
            Self::WaitingForReview => "publish.waiting_for_review",
            Self::Merging => "publish.merging",
            Self::Merged => "publish.merged",
            Self::Failed => "publish.failed",
            Self::Closed => "publish.closed",
            Self::Abandoned => "publish.abandoned",
            Self::SecondaryPublished => "publish.secondary_published",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Publication {
    pub state: State,
    pub attempt: String,
    pub branch: String,
    pub candidate_revision: String,
    base_revision: String,
    pub checks: Value,
    dest: Option<Destination>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) secondary: Option<crate::forge_upstreams::publication::Approved>,
    policy: Policy,
    pub number: Option<u64>,
    pub latest: Option<ChangeStatus>,
    merge_commit: Option<String>,
    pub reason: Option<String>,
    pub failure_context: Option<String>,
    pub poll_at: DateTime<Utc>,
    deadline: DateTime<Utc>,
    previous_revision: Option<String>,
    operator_retry: bool,
    /// Consecutive temporary failures.
    #[serde(default)]
    failures: u32,
}

/// About two hours of failed polls with the longest delay of five minutes.
const MAX_TEMPORARY_FAILURES: u32 = 30;

fn branch_name(card: &Card) -> String {
    let mut slug = String::new();
    for ch in card.title.chars() {
        if slug.len() >= 48 {
            break;
        }
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug = slug.trim_end_matches('-');
    let short = card.id.trim_start_matches("card-");
    let short = &short[..short.len().min(12)];
    format!(
        "entropy/{short}-{}",
        if slug.is_empty() { "card" } else { slug }
    )
}

impl Publication {
    pub(crate) fn forge_link(
        &self,
        card: &Card,
        at: DateTime<Utc>,
    ) -> Option<crate::forge_store::ForgeLink> {
        use crate::forge_store::{ForgeLink, ForgeLinkKind};
        let dest = self.dest.as_ref()?;
        let number = self.number?;
        let pull = dest.pull(number);
        Some(ForgeLink {
            id: format!("flnk-published-{}", self.attempt),
            card_id: card.id.clone(),
            project_id: card.project_id.clone(),
            kind: ForgeLinkKind::MergeRequest,
            iid: number,
            web_url: pull.url,
            gitlab_project: self
                .secondary
                .as_ref()
                .map(|a| a.selection.repository_key.clone())
                .unwrap_or_else(|| format!("{}/{}", pull.host, pull.path)),
            title: card.title.clone(),
            state: match self.state {
                State::Merged => "merged",
                State::Closed => "closed",
                _ => "opened",
            }
            .into(),
            created_at: at,
            updated_at: at,
        })
    }

    pub(crate) fn requested(
        card: &Card,
        attempt: &str,
        revision: &str,
        checks: &Value,
        policy: Policy,
        dest: Option<Destination>,
    ) -> Self {
        let now = Utc::now();
        Self {
            state: State::Requested,
            attempt: attempt.into(),
            branch: branch_name(card),
            candidate_revision: revision.into(),
            base_revision: checks["base_revision"].as_str().unwrap_or("").into(),
            checks: checks.clone(),
            dest,
            secondary: None,
            policy,
            number: None,
            latest: None,
            merge_commit: None,
            reason: None,
            failure_context: None,
            poll_at: now,
            deadline: now + TimeDelta::hours(24),
            previous_revision: None,
            operator_retry: false,
            failures: 0,
        }
    }

    pub(crate) fn summary(&self) -> Value {
        let pull = self
            .dest
            .as_ref()
            .zip(self.number)
            .map(|(dest, n)| dest.pull(n));
        let mut summary = json!({"state":self.state, "attempt_id":self.attempt, "policy":self.policy.key(),
            "forge":self.dest.as_ref().map(|d|d.kind), "number":self.number,
            "url":pull.map(|p| p.url), "branch":self.branch,
            "base_revision":self.base_revision, "candidate_revision":self.candidate_revision,
            "checks":self.checks, "merge_commit":self.merge_commit, "reason":self.reason,
            "check_details": self.latest.as_ref().map(|status| &status.checks)});
        if let Some(s) = &self.secondary {
            summary["secondary_publication"] = json!(s.selection);
        }
        summary
    }

    pub(crate) fn parked(&self) -> Option<Parked> {
        if !matches!(
            self.state,
            State::PrOpen | State::WaitingOnChecks | State::Merging
        ) {
            return None;
        }
        Some(Parked::publication(
            self.dest.as_ref()?.pull(self.number?),
            self.deadline,
            self.latest.clone(),
        ))
    }

    pub(crate) fn passed_checks(&self) -> Vec<String> {
        let mut checks: Vec<_> = ["regression", "base"]
            .into_iter()
            .filter(|name| self.checks[*name] == "passed")
            .map(str::to_owned)
            .collect();
        checks.extend(
            self.latest
                .iter()
                .flat_map(|status| &status.checks)
                .filter(|check| check.status == crate::forge::CheckState::Success)
                .map(|check| check.name.clone()),
        );
        checks
    }

    /// Keep the state and poll again later. A draft waits for the operator
    /// and has no deadline, so it has no failure limit.
    fn retry_later(&mut self, message: &str, now: DateTime<Utc>) {
        self.failures = self.failures.saturating_add(1);
        self.reason = Some(log_tail(message));
        if self.failures >= MAX_TEMPORARY_FAILURES && self.state != State::DraftOpen {
            self.state = State::Failed;
            return;
        }
        let seconds = 5i64 << (self.failures - 1).min(6);
        self.poll_at = now + TimeDelta::seconds(seconds.min(300));
    }

    pub(crate) fn operator_action(&mut self, retry: bool) {
        if retry {
            self.state = State::Requested;
            self.poll_at = Utc::now();
            self.deadline = self.poll_at + TimeDelta::hours(24);
            self.operator_retry = true;
            self.failures = 0;
        } else {
            self.state = State::Abandoned;
        }
        self.reason = None;
        self.failure_context = None;
    }
}

pub(crate) fn valid_sha(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

impl Controller {
    /// Inject a deterministic publisher instead of using the host CLI.
    pub fn with_publish_forge(mut self, forge: Arc<dyn PublishForge>) -> Self {
        self.publish_forge = Some(forge);
        self
    }

    pub fn sweep_publications(&self, now: DateTime<Utc>) -> Result<(), String> {
        let _guard = self.publish_gate.lock().map_err(|e| e.to_string())?;
        let mut errors = Vec::new();
        for id in self
            .board
            .due_publications(now)
            .map_err(|e| e.to_string())?
        {
            if let Err(error) = self.publish_one(&id, now) {
                errors.push(format!("{id}: {error}"));
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("; "))
        }
    }

    fn publish_one(&self, id: &str, now: DateTime<Utc>) -> Result<(), String> {
        let mut row = self
            .board
            .publication(id)
            .map_err(|e| e.to_string())?
            .ok_or("missing publication")?;
        let card = self.board.card(id).map_err(|e| e.to_string())?;
        if !row.state.active() || row.poll_at > now {
            return Ok(());
        }
        let failures = row.failures;
        let reason = row.reason.clone();
        let disposition = match self.advance_publication(&card, &mut row, now) {
            Ok(disposition) => {
                if failures > 0 {
                    row.failures = 0;
                    if row.reason == reason {
                        row.reason = None;
                    }
                }
                disposition
            }
            Err(ForgeError::Unavailable(message)) => {
                row.retry_later(&message, now);
                None
            }
            Err(ForgeError::LostResponse) => {
                // Stay at the persisted intent. The next poll reads the forge first.
                row.poll_at = now + TimeDelta::seconds(5);
                None
            }
            Err(ForgeError::RateLimited(delay)) => {
                row.poll_at = now
                    + TimeDelta::from_std(delay.min(std::time::Duration::from_secs(3600)))
                        .unwrap_or(TimeDelta::minutes(1))
                        .max(TimeDelta::seconds(5));
                None
            }
            Err(error) => {
                row.state = State::Failed;
                row.reason = Some(log_tail(&error.to_string()));
                None
            }
        };
        // Saving a merge promotes dependent cards. Hold their automatic start
        // until the follow-up below ends, on every way out.
        let _following =
            (row.state == State::Merged && row.dest.is_some() && row.merge_commit.is_some())
                .then(|| crate::forge::merged_base::follow_guard(&self.dir, &card.project_id));
        self.board
            .save_publication(id, &row, disposition)
            .map_err(|e| e.to_string())?;
        // A draft has no failure limit, so say once that it cannot be read.
        if row.state == State::DraftOpen
            && failures < MAX_TEMPORARY_FAILURES
            && row.failures >= MAX_TEMPORARY_FAILURES
        {
            let reason = row.reason.as_deref().unwrap_or_default();
            self.notifications.append(
                crate::notifications::NotificationKind::Warning,
                "Draft publication cannot be read",
                &format!(
                    "Entropy cannot read the draft of \"{}\" and will continue to try. Check the draft and the forge access. Last error: {}",
                    card.title,
                    crate::traces::TraceStore::redact(reason)
                ),
                Some(&card.id),
                None,
            )?;
        }
        // The merge is durable now. This runs once: the row is no longer due.
        if row.state == State::Merged {
            if let (Some(dest), Some(commit)) = (&row.dest, &row.merge_commit) {
                self.follow_merge(&card, dest, commit);
            }
        }
        if let Some(link) = row.forge_link(&card, Utc::now()) {
            self.forge.remember_published_link(&link)?;
        }
        Ok(())
    }

    fn publish_context(
        &self,
        card: &Card,
        row: &Publication,
    ) -> Result<(Destination, Sandbox), ForgeError> {
        let read = |e: crate::board::BoardError| ForgeError::Read(e.to_string());
        let project = self.board.project(&card.project_id).map_err(read)?;
        let settings = self
            .board
            .project_settings(&card.project_id)
            .map_err(read)?;
        let dest = row.dest.as_ref().ok_or_else(|| ForgeError::Read("No supported forge remote was enrolled at approval. Abandon and approve a new attempt after enrollment.".into()))?;
        if settings.network_forbidden()
            || Destination::from_project(&project).as_ref() != Some(dest)
            || self
                .board
                .publication_mode(&card.project_id)
                .map_err(read)?
                != row.policy
            || row.checks["command"].as_str() != Some(settings.verification_command())
        {
            return Err(ForgeError::Read("Project remote, verification command, network policy or publication policy changed after approval.".into()));
        }
        Ok((
            dest.clone(),
            Sandbox {
                environment: self
                    .published_environment(card, &row.attempt)
                    .map_err(ForgeError::Read)?,
                settings,
                state_dir: Some(self.dir.clone()),
                project: Some(card.project_id.clone()),
                read_only: false,
                resources: Some(crate::resource_guard::Scope::new(
                    self.resources.clone(),
                    &row.attempt,
                    None,
                    Some(&card.id),
                )),
                ..Default::default()
            },
        ))
    }

    fn advance_publication(
        &self,
        card: &Card,
        row: &mut Publication,
        now: DateTime<Utc>,
    ) -> Result<Option<CardChange>, ForgeError> {
        if now >= row.deadline && row.state != State::DraftOpen {
            let last = match &row.reason {
                Some(reason) if row.failures > 0 => format!(" Last error: {reason}"),
                _ => String::new(),
            };
            return Err(ForgeError::Read(format!("Forge wait timed out.{last}")));
        }
        if !valid_sha(&row.base_revision)
            || !valid_sha(&row.candidate_revision)
            || row.checks["regression"] != "passed"
        {
            return Err(ForgeError::Read("This attempt has no publishable Git verification evidence. Abandon and run a new attempt.".into()));
        }
        // Once the merge request is open, the sealed candidate is on the forge
        // and the local target branch can move with other merges.
        let opened = row.number.is_some();
        let bound = crate::experiments::publication_git(
            &self.board,
            &card.project_id,
            &card.id,
            &row.candidate_revision,
        )
        .and_then(|git| {
            let mut conn = self.board.conn_for_events().map_err(|e| e.to_string())?;
            // One view of the records for all the checks.
            let tx = conn.transaction().map_err(|e| e.to_string())?;
            crate::experiments::publication_binding(
                &tx,
                &card.project_id,
                &card.id,
                &row.candidate_revision,
                &row.checks,
                git.as_ref(),
                !opened,
            )
        });
        if matches!(&bound, Err(error) if error == crate::experiments::CHANGED) {
            // Look again in the next pass. Nothing was sent.
            row.poll_at = now + TimeDelta::seconds(5);
            return Ok(None);
        }
        // A project that turned experiments off keeps no experiment check.
        let checked = self
            .board
            .conn_for_events()
            .map_err(|e| e.to_string())
            .and_then(|conn| crate::experiments::project_enabled(&conn, &card.project_id));
        let approved = bound.and_then(|pin| {
            if checked? == false || pin.as_deref() == row.checks["experiment_preview"].as_str() {
                Ok(pin.is_some())
            } else {
                Err("Experiment approval changed.".into())
            }
        });
        if row.secondary.is_some() {
            approved.map_err(ForgeError::Read)?;
            return self.publish_secondary(card, row);
        }
        let (dest, sandbox) = self.publish_context(card, row)?;
        let forge = crate::forge::publisher(self, &dest)?;
        let forge = forge.as_ref();
        row.poll_at = now + TimeDelta::seconds(5);
        if matches!(row.state, State::Requested | State::Pushing) {
            let experiment = approved.map_err(ForgeError::Read)?;
            if experiment
                && !opened
                && forge.base(&dest).map_err(ForgeError::temporary)? != row.base_revision
            {
                return Err(ForgeError::Read(
                    "Experiment target moved. Remeasure before publishing.".into(),
                ));
            }
            // Reloads after a crash resume lookup and use the same source ref.
            row.state = State::Pushing;
            self.board
                .save_publication(&card.id, row, None)
                .map_err(board_error)?;
            return self.push_and_open(card, row, &dest, forge).map(|()| None);
        }
        let number = row
            .number
            .ok_or_else(|| ForgeError::Read("Missing persisted PR number.".into()))?;
        let status = forge.status(&dest, number).map_err(ForgeError::temporary)?;
        if status.head_sha != row.candidate_revision {
            return Err(ForgeError::Read(format!(
                "PR #{number} no longer points to the verified candidate."
            )));
        }
        // A merge or close that the forge already did is recorded as it is.
        if status.terminal_outcome().is_none() {
            approved.map_err(ForgeError::Read)?;
        }
        if let Some(outcome) = status.terminal_outcome() {
            let disposition = card_change(CardContext::Publication, &outcome);
            match disposition {
                CardChange::Complete => {
                    let ForgeOutcome::Merged { commit } = outcome else {
                        unreachable!("only a merge completes the publication");
                    };
                    self.observed_merge(card, row, status, commit)?;
                }
                CardChange::NeedsInput => {
                    row.state = State::Closed;
                    row.reason = Some(format!("PR #{number} closed without merging."));
                }
                _ => unreachable!("invalid terminal publication disposition: {disposition:?}"),
            }
            return Ok(Some(disposition));
        }
        row.reason = None;
        if row.state == State::DraftOpen {
            row.poll_at = now + TimeDelta::minutes(1);
            row.latest = Some(status);
            return Ok(None);
        }
        row.latest = Some(status.clone());
        let outcome = forge.checks(&dest, number, &status);
        let disposition = card_change(CardContext::Publication, &outcome);
        match disposition {
            CardChange::WaitOnChecks => {
                row.state = State::WaitingOnChecks;
                return Ok(None);
            }
            CardChange::Requeue => {
                let ForgeOutcome::ChecksFailed { checks } = outcome else {
                    unreachable!("only check failure requeues a publication");
                };
                row.state = State::Failed;
                row.reason = Some(format!("PR #{number}: checks failed."));
                let failing: Vec<_> = checks.into_iter().map(|check| match check.log {
                    Ok(log) => json!({"name":check.name, "url":check.url, "log_tail":log.as_deref().map(log_tail)}),
                    Err(error) => json!({"name":check.name, "url":check.url, "log_error":log_tail(&error.to_string())}),
                }).collect();
                row.failure_context = Some(format!(
                    "PR #{number}: checks failed\n{}",
                    json!({"failing_checks":failing})
                ));
                return Ok(Some(disposition));
            }
            CardChange::CheckMergePolicy => {}
            _ => unreachable!("invalid checks disposition: {disposition:?}"),
        }
        if row.policy == Policy::DraftPrMr {
            row.state = State::DraftOpen;
            return Ok(None);
        }
        let base = forge.base(&dest).map_err(ForgeError::temporary)?;
        if base != row.base_revision {
            return self
                .rebuild_publication(card, row, &dest, forge, &sandbox, &base)
                .map(|()| None);
        }
        let intent = if row.policy == Policy::HumanApproval {
            MergeIntent::AfterApproval
        } else {
            MergeIntent::WhenReady
        };
        let review = forge
            .review_gate(&dest, number, &status, intent)
            .map_err(ForgeError::temporary)?;
        if let Some(review) = review {
            match card_change(CardContext::Publication, &review) {
                CardChange::WaitOnReview(reason) => {
                    row.state = State::WaitingForReview;
                    row.reason = reason.map(str::to_owned);
                    row.poll_at = now + TimeDelta::seconds(15);
                    return Ok(None);
                }
                CardChange::TryMerge => {
                    if !matches!(review, ForgeOutcome::Approved { head } if head == row.candidate_revision)
                    {
                        return Err(ForgeError::ReviewConflict);
                    }
                }
                change => unreachable!("invalid review disposition: {change:?}"),
            }
        }
        self.merge_publication(card, row, &dest, forge, &sandbox, now)
    }

    fn publish_repo(&self, card: &Card) -> Result<DisposableRepo, ForgeError> {
        let project = self.board.project(&card.project_id).map_err(board_error)?;
        let path = project
            .directory
            .map(PathBuf::from)
            .ok_or_else(|| ForgeError::Read("The project has no checkout.".into()))?;
        Ok(DisposableRepo::wrap(path))
    }

    fn publish_secondary(
        &self,
        card: &Card,
        row: &mut Publication,
    ) -> Result<Option<CardChange>, ForgeError> {
        use crate::forge_upstreams::publication::Action;
        let _guard = self
            .forge
            .upstream_changes
            .lock()
            .map_err(|e| ForgeError::Read(e.to_string()))?;
        let approved = row.secondary.as_ref().ok_or(ForgeError::Denied)?;
        let selection = &approved.selection;
        let dest = row.dest.as_ref().ok_or(ForgeError::Denied)?;
        let sha = &row.candidate_revision;
        let repo = self.publish_repo(card)?;
        let validate = || -> Result<(), ForgeError> {
            let project = self.board.project(&card.project_id).map_err(board_error)?;
            let (target, current) = self
                .resolve_publication_target(&project, selection)
                .map_err(ForgeError::Read)?;
            let review = self.board.review_state(&card.id).map_err(board_error)?;
            let settings = self
                .board
                .project_settings(&project.id)
                .map_err(board_error)?;
            if &target != approved
                || &current != dest
                || sha != &selection.candidate_revision
                || project.directory.as_deref().map(std::path::Path::new)
                    != Some(repo.root.as_path())
                || self.board.card(&card.id).map_err(board_error)?.status
                    != crate::board::CardStatus::Review
                || review["attempt_id"] != row.attempt
                || review["checks"] != row.checks
                || review["publish_requested"]["secondary_publication"] != json!(selection)
                || row.checks["command"].as_str() != Some(settings.verification_command())
                || review["publish_policy"] != row.policy.key()
                || row.policy == Policy::PatchOnly
                || !matches!(
                    self.board
                        .publication(&card.id)
                        .map_err(board_error)?
                        .map(|r| r.state),
                    Some(State::Requested | State::Pushing)
                )
                || verifier::git(
                    &repo.root,
                    &[
                        "rev-parse",
                        "--verify",
                        &format!("refs/entropy/verified/{sha}"),
                    ],
                )
                .map_err(ForgeError::Read)?
                    != *sha
            {
                return Err(ForgeError::ReviewConflict);
            }
            self.board
                .check_publication_contract(&card.id, row)
                .map_err(board_error)
        };
        validate()?;
        let token = self
            .publication_token(&card.project_id, selection)
            .map_err(ForgeError::Read)?;
        let git = |push| {
            crate::forge_cli::secondary_git(&repo.root, dest, &token, &row.branch, sha, push)
        };
        let key = |stage: &str| {
            effect_key(&[
                stage,
                &card.project_id,
                &card.id,
                &row.attempt,
                &selection.upstream_id,
                &selection.repository_key,
                sha,
                &row.branch,
            ])
        };
        let push_key = key("publish.secondary.push");
        if let Some(head) = git(false).map_err(ForgeError::temporary)? {
            if &head != sha {
                return Err(ForgeError::ReviewConflict);
            }
            self.effects
                .begin(&push_key, &row.attempt)
                .map_err(ForgeError::Read)?;
            self.effects
                .reconcile(&push_key, &row.branch)
                .map_err(ForgeError::Read)?;
        } else {
            validate()?;
            if !matches!(
                self.effects
                    .begin(&push_key, &row.attempt)
                    .map_err(ForgeError::Read)?,
                EffectBegin::Inserted(_)
            ) {
                return Err(ForgeError::Read(
                    "Earlier secondary push is unconfirmed. No replay.".into(),
                ));
            }
            git(true)?;
            self.effects
                .complete(&push_key, &row.branch)
                .map_err(ForgeError::Read)?;
        }
        if selection.action == Action::DraftPr {
            validate()?;
            if git(false).map_err(ForgeError::temporary)?.as_deref() != Some(sha) {
                return Err(ForgeError::ReviewConflict);
            }
            let open_key = key("publish.secondary.open_draft");
            let upstream = self
                .secondary(&card.project_id, &selection.upstream_id)
                .map_err(|e| ForgeError::Read(e.to_string()))?;
            validate()?;
            let number = match self
                .effects
                .begin(&open_key, &row.attempt)
                .map_err(ForgeError::Read)?
            {
                EffectBegin::Existing(e) => match &e.result_ref {
                    Some(result) => result.parse::<u64>().map_err(|_| {
                        ForgeError::Read("Unconfirmed secondary draft reference.".into())
                    })?,
                    // A lost response must not be replayed. Recover the number
                    // only from an exact repository/branch/base/head match.
                    None => {
                        let found = self
                            .secondary_find_draft(&upstream, &row.branch, &dest.target.branch, sha)
                            .map_err(ForgeError::Unavailable)?
                            .ok_or_else(|| {
                                ForgeError::Read(
                                    "Earlier secondary draft request is unconfirmed. No replay."
                                        .into(),
                                )
                            })?;
                        self.effects
                            .reconcile(&open_key, &found.to_string())
                            .map_err(ForgeError::Read)?;
                        found
                    }
                },
                EffectBegin::Inserted(_) => {
                    let n = self
                        .secondary_draft(
                            &upstream,
                            &row.branch,
                            &dest.target.branch,
                            &card.title,
                            &self.pr_body(card, row),
                            sha,
                        )
                        .map_err(ForgeError::Read)?;
                    self.effects
                        .complete(&open_key, &n.to_string())
                        .map_err(ForgeError::Read)?;
                    n
                }
            };
            row.number = Some(number);
        }
        row.state = State::SecondaryPublished;
        Ok(Some(CardChange::Complete))
    }

    fn push_and_open(
        &self,
        card: &Card,
        row: &mut Publication,
        dest: &Destination,
        forge: &dyn PublishForge,
    ) -> Result<(), ForgeError> {
        let repo = self.publish_repo(card)?;
        let expected = verifier::git(
            &repo.root,
            &[
                "rev-parse",
                "--verify",
                &format!("refs/entropy/verified/{}", row.candidate_revision),
            ],
        )
        .map_err(|_| {
            ForgeError::Read(
                "The verifier candidate is no longer available in the enrolled checkout.".into(),
            )
        })?;
        if expected != row.candidate_revision {
            return Err(ForgeError::Read(
                "The verifier ref changed after approval.".into(),
            ));
        }
        let existing = forge
            .find(dest, &row.branch)
            .map_err(ForgeError::temporary)?;
        if let Some(pr) = existing.as_ref() {
            if row.number.is_some_and(|number| number != pr.number) {
                return Err(ForgeError::ReviewConflict);
            }
            if pr.head != row.candidate_revision && Some(&pr.head) != row.previous_revision.as_ref()
            {
                return Err(ForgeError::Read(
                    "The source PR contains unexpected commits; no branch was changed.".into(),
                ));
            }
        } else if row.number.is_some() {
            return Err(ForgeError::Read(
                "The previously recorded PR was not found by source branch.".into(),
            ));
        }
        let key = effect_key(&["publish.open", &card.id, &row.attempt]);
        let current = self.effects.get(&key).map_err(ForgeError::Read)?;
        if existing.is_none()
            && current
                .as_ref()
                .is_some_and(|effect| effect.result_ref.is_some() || !row.operator_retry)
        {
            return Err(ForgeError::Read("The prior PR request has no observable result. Check the forge before confirming a retry.".into()));
        }
        // Push is a compare-and-set on the source ref. A repeat with the
        // same head does nothing; it cannot overwrite somebody else's work.
        if existing
            .as_ref()
            .is_none_or(|pr| pr.head != row.candidate_revision)
        {
            let push_key = effect_key(&[
                "publish.push",
                &card.id,
                &row.attempt,
                &row.candidate_revision,
            ]);
            let effect = match self.effects.get(&push_key).map_err(ForgeError::Read)? {
                Some(effect) => effect,
                None => self.publish_intent(card, row, &push_key, "publish.push")?,
            };
            self.publish_context(card, row)?;
            forge.push(
                dest,
                &repo.root,
                &row.branch,
                &row.candidate_revision,
                row.previous_revision.as_deref(),
            )?;
            self.observe_effect(&effect, &row.candidate_revision, &row.branch, false)?;
        }
        let pr = if let Some(pr) = existing {
            if let Some(effect) = current {
                self.observe_effect(
                    &effect,
                    &row.candidate_revision,
                    &dest.pull(pr.number).url,
                    true,
                )?;
            } else {
                let effect = self.publish_intent(card, row, &key, "publish.open")?;
                self.observe_effect(
                    &effect,
                    &row.candidate_revision,
                    &dest.pull(pr.number).url,
                    true,
                )?;
            }
            pr
        } else {
            let effect = match current {
                Some(effect) => effect,
                None => self.publish_intent(card, row, &key, "publish.open")?,
            };
            row.operator_retry = false;
            self.board
                .save_publication(&card.id, row, None)
                .map_err(board_error)?;
            self.publish_context(card, row)?;
            let pr = forge.open(
                dest,
                &row.branch,
                &card.title,
                &self.pr_body(card, row),
                row.policy == Policy::DraftPrMr,
            )?;
            if pr.head != row.candidate_revision || pr.number == 0 {
                return Err(ForgeError::ReviewConflict);
            }
            self.observe_effect(
                &effect,
                &row.candidate_revision,
                &dest.pull(pr.number).url,
                false,
            )?;
            pr
        };
        if pr.number == 0 {
            return Err(ForgeError::ReviewConflict);
        }
        if row.previous_revision.is_some() {
            self.publish_context(card, row)?;
            forge.update_body(dest, pr.number, &self.pr_body(card, row))?;
        }
        row.number = Some(pr.number);
        row.previous_revision = None;
        row.state = State::PrOpen;
        Ok(())
    }

    fn publish_intent(
        &self,
        card: &Card,
        row: &Publication,
        key: &str,
        tool: &str,
    ) -> Result<EffectRecord, ForgeError> {
        let intent = self
            .journal
            .begin_intent(
                &card.id,
                &row.attempt,
                tool,
                &row.summary().to_string(),
                &row.base_revision,
            )
            .map_err(|e| ForgeError::Read(e.to_string()))?;
        self.effects
            .begin(key, &intent.id)
            .map_err(ForgeError::Read)
            .map(EffectBegin::into_record)
    }

    fn observe_effect(
        &self,
        effect: &EffectRecord,
        revision: &str,
        url: &str,
        reconciled: bool,
    ) -> Result<(), ForgeError> {
        if let Some(prior) = &effect.result_ref {
            if prior != url {
                return Err(ForgeError::ReviewConflict);
            }
        } else if reconciled {
            self.effects
                .reconcile(&effect.key, url)
                .map_err(ForgeError::Read)?;
        } else {
            self.effects
                .complete(&effect.key, url)
                .map_err(ForgeError::Read)?;
        }
        if self
            .journal
            .unresolved()
            .map_err(|e| ForgeError::Read(e.to_string()))?
            .iter()
            .any(|intent| intent.id == effect.intent_id)
        {
            self.journal
                .finish_intent(&effect.intent_id, 0, revision, url)
                .map_err(|e| ForgeError::Read(e.to_string()))?;
        }
        Ok(())
    }

    fn pr_body(&self, card: &Card, row: &Publication) -> String {
        let redact = crate::traces::TraceStore::redact;
        let summary: String = redact(&card.body).chars().take(4000).collect();
        let base = row.checks["base"].as_str().unwrap_or("not_run");
        let revision = &row.candidate_revision;
        let base_revision = &row.base_revision;
        let id = &card.id;
        let origin = std::env::var("ENTROPY_PUBLIC_URL").unwrap_or_default();
        let link = url::Url::parse(&origin)
            .ok()
            .filter(|u| {
                matches!(u.scheme(), "http" | "https")
                    && u.username().is_empty()
                    && u.password().is_none()
            })
            .map(|mut url| {
                url.set_query(None);
                url.set_fragment(None);
                url.query_pairs_mut()
                    .append_pair("project", &card.project_id)
                    .append_pair("view", "board")
                    .append_pair("card", id);
                url
            })
            .map_or_else(|| format!("`{id}`"), |url| format!("[{id}](<{url}>)"));
        format!("{summary}\n\n### Verification\n\n- Base `{base_revision}`: {base}\n- Candidate `{revision}`: regression passed\n- Entropy card: {link}")
    }

    fn rebuild_publication(
        &self,
        card: &Card,
        row: &mut Publication,
        dest: &Destination,
        forge: &dyn PublishForge,
        sandbox: &Sandbox,
        base: &str,
    ) -> Result<(), ForgeError> {
        if row.checks.get("experiment_preview").is_some()
            && self
                .board
                .conn_for_events()
                .map_err(board_error)
                .and_then(|conn| {
                    crate::experiments::project_enabled(&conn, &card.project_id)
                        .map_err(ForgeError::Read)
                })?
        {
            return Err(ForgeError::Read(
                "Experiment target moved. Automatic rebuild is not permitted.".into(),
            ));
        }
        if !valid_sha(base) {
            return Err(ForgeError::Read(
                "The forge returned an invalid target revision.".into(),
            ));
        }
        let repo = self.publish_repo(card)?;
        forge
            .fetch_base(dest, &repo.root)
            .map_err(ForgeError::temporary)?;
        let (revision, base_check) = verifier::rebuild(
            &repo,
            &card.id,
            &row.base_revision,
            &row.candidate_revision,
            base,
            sandbox.settings.verification_command(),
            sandbox,
        )
        .map_err(|error| ForgeError::Read(format!("Target advanced to {base}: {error}")))?;
        row.previous_revision = Some(std::mem::replace(&mut row.candidate_revision, revision));
        row.base_revision = base.into();
        row.checks["base"] = json!(match base_check {
            CheckOutcome::Passed => "passed",
            CheckOutcome::Failed => "failed",
            CheckOutcome::NotRun => "not_run",
        });
        row.checks["base_revision"] = json!(base);
        row.checks["candidate_revision"] = json!(row.candidate_revision);
        row.latest = None;
        row.state = State::Pushing;
        Ok(())
    }

    fn merge_publication(
        &self,
        card: &Card,
        row: &mut Publication,
        dest: &Destination,
        forge: &dyn PublishForge,
        sandbox: &Sandbox,
        now: DateTime<Utc>,
    ) -> Result<Option<CardChange>, ForgeError> {
        let number = row.number.expect("PR already recorded");
        self.board
            .check_publication_contract(&card.id, row)
            .map_err(board_error)?;
        let key = merge_key(card, row);
        let current = self.effects.get(&key).map_err(ForgeError::Read)?;
        if current
            .as_ref()
            .is_some_and(|effect| !row.operator_retry || effect.result_ref.is_some())
        {
            if current.as_ref().is_some_and(|effect| {
                row.state == State::Merging
                    && now.signed_duration_since(effect.created_at) < TimeDelta::seconds(45)
            }) {
                return Ok(None);
            }
            return Err(ForgeError::Read("The prior merge has no observable result yet. Check the forge before confirming a retry.".into()));
        }
        let effect = match current {
            Some(effect) => effect,
            None => self.publish_intent(card, row, &key, "publish.merge")?,
        };
        row.operator_retry = false;
        row.state = State::Merging;
        self.board
            .save_publication(&card.id, row, None)
            .map_err(board_error)?;
        self.publish_context(card, row)?;
        match forge.merge(dest, number, &row.candidate_revision, &row.base_revision) {
            Err(ForgeError::Stale { actual }) => {
                return self
                    .rebuild_publication(card, row, dest, forge, sandbox, &actual)
                    .map(|()| None)
            }
            Err(error @ ForgeError::Unavailable(_)) => {
                // Nothing was sent, so the next poll can use the same intent.
                row.operator_retry = true;
                return Err(error);
            }
            Err(error) => return Err(error),
            Ok(()) => {}
        }
        let status = forge.status(dest, number).map_err(ForgeError::temporary)?;
        if status.head_sha == row.candidate_revision {
            if let Some(outcome @ ForgeOutcome::Merged { .. }) = status.terminal_outcome() {
                let disposition = card_change(CardContext::Publication, &outcome);
                let ForgeOutcome::Merged { commit } = outcome else {
                    unreachable!()
                };
                self.observe_effect(
                    &effect,
                    commit.as_deref().unwrap_or(&row.candidate_revision),
                    &dest.pull(number).url,
                    false,
                )?;
                self.observed_merge(card, row, status, commit)?;
                return Ok(Some(disposition));
            }
        }
        Ok(None)
    }

    fn observed_merge(
        &self,
        card: &Card,
        row: &mut Publication,
        status: ChangeStatus,
        commit: Option<String>,
    ) -> Result<(), ForgeError> {
        let revision = commit.filter(|rev| valid_sha(rev)).ok_or_else(|| {
            ForgeError::Read("The forge has not reported the merge commit SHA.".into())
        })?;
        if let Some(effect) = self
            .effects
            .get(&merge_key(card, row))
            .map_err(ForgeError::Read)?
        {
            let url = row.dest.as_ref().unwrap().pull(row.number.unwrap()).url;
            self.observe_effect(&effect, &revision, &url, true)?;
        }
        row.latest = Some(status);
        row.merge_commit = Some(revision);
        row.reason = None;
        // An operator can merge a draft directly on the forge. Preserve
        // that observation even when the local completion contract refuses Done.
        self.board
            .check_publication_contract(&card.id, row)
            .map_err(board_error)?;
        row.state = State::Merged;
        Ok(())
    }
}

fn merge_key(card: &Card, row: &Publication) -> String {
    effect_key(&[
        "publish.merge",
        &card.id,
        &row.attempt,
        &row.candidate_revision,
    ])
}

fn board_error(error: crate::board::BoardError) -> ForgeError {
    ForgeError::Read(error.to_string())
}
