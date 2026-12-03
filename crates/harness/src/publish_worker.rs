//! Controller-owned continuation of an approved, verified card attempt.

use crate::board::{Card, Project};
use crate::controller::Controller;
use crate::effect::{effect_key, EffectRecord};
use crate::fixture::DisposableRepo;
use crate::forge::{ChangeState, ChangeStatus, Check, ForgeError, ForgeKind, Overall, Target};
use crate::forge_wait::{self, Parked, Pull};
use crate::policy::Policy;
use crate::sandbox::Sandbox;
use crate::verifier::{self, CheckOutcome};
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Destination {
    pub host: String,
    pub target: Target,
    pub kind: ForgeKind,
}

impl Destination {
    pub(crate) fn from_project(project: &Project) -> Option<Self> {
        let (host, path) = forge_wait::project_remote(project).ok()?;
        let kind = if host == "github.com" {
            ForgeKind::GitHub
        } else {
            ForgeKind::GitLab
        };
        if kind == ForgeKind::GitHub && path.split('/').count() != 2 {
            return None;
        }
        let branch = project.default_branch.clone()?;
        // The branch becomes a ref and a gh argument, never an option.
        if branch.starts_with('-')
            || !branch.split('/').all(|part| {
                !part.is_empty()
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
                    && !part.starts_with('.')
                    && !part.ends_with('.')
                    && !part.contains("..")
                    && !part.ends_with(".lock")
            })
        {
            return None;
        }
        Some(Self {
            host,
            kind,
            target: Target::new(path, branch),
        })
    }

    fn pull(&self, number: u64) -> Pull {
        let marker = match self.kind {
            ForgeKind::GitHub => "pull",
            ForgeKind::GitLab => "-/merge_requests",
        };
        let path = &self.target.project_id;
        let host = &self.host;
        Pull {
            pr: number,
            url: format!("https://{host}/{path}/{marker}/{number}"),
            host: host.clone(),
            path: path.clone(),
            branch: self.target.branch.clone(),
            kind: self.kind,
        }
    }
}

#[derive(Clone, Debug)]
pub struct PublishedPr {
    pub number: u64,
    pub head: String,
}

/// The worker owns this adapter. Card tools cannot call it or get its credentials.
pub trait PublishForge: Send + Sync {
    fn forge_kind(&self) -> ForgeKind;
    fn base(&self, dest: &Destination) -> Result<String, ForgeError>;
    fn find(&self, dest: &Destination, branch: &str) -> Result<Option<PublishedPr>, ForgeError>;
    fn fetch_base(&self, dest: &Destination, repo: &Path) -> Result<(), ForgeError>;
    fn push(
        &self,
        dest: &Destination,
        repo: &Path,
        branch: &str,
        candidate: &str,
        previous: Option<&str>,
    ) -> Result<(), ForgeError>;
    fn open(
        &self,
        dest: &Destination,
        branch: &str,
        title: &str,
        body: &str,
        draft: bool,
    ) -> Result<PublishedPr, ForgeError>;
    fn status(&self, dest: &Destination, number: u64) -> Result<ChangeStatus, ForgeError>;
    fn approved(
        &self,
        _dest: &Destination,
        _number: u64,
        status: &ChangeStatus,
    ) -> Result<bool, ForgeError> {
        Ok(matches!(
            status.review_decision.as_deref(),
            Some("APPROVED" | "approved")
        ))
    }
    fn update_body(
        &self,
        _dest: &Destination,
        _number: u64,
        _body: &str,
    ) -> Result<(), ForgeError> {
        Ok(())
    }
    fn merge(
        &self,
        dest: &Destination,
        number: u64,
        candidate: &str,
        base: &str,
    ) -> Result<(), ForgeError>;
    fn failed_log(
        &self,
        _dest: &Destination,
        _number: u64,
        _check: &Check,
    ) -> Result<Option<String>, ForgeError> {
        Ok(None)
    }
}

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
}

impl State {
    pub(crate) fn active(self) -> bool {
        !matches!(
            self,
            Self::Merged | Self::Failed | Self::Closed | Self::Abandoned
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
}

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
            gitlab_project: format!("{}/{}", pull.host, pull.path),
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
        }
    }

    pub(crate) fn summary(&self) -> Value {
        let pull = self
            .dest
            .as_ref()
            .zip(self.number)
            .map(|(dest, n)| dest.pull(n));
        json!({"state":self.state, "attempt_id":self.attempt, "policy":self.policy.key(),
            "forge":self.dest.as_ref().map(|d|d.kind), "number":self.number,
            "url":pull.map(|p| p.url), "branch":self.branch,
            "base_revision":self.base_revision, "candidate_revision":self.candidate_revision,
            "checks":self.checks, "merge_commit":self.merge_commit, "reason":self.reason,
            "check_details": self.latest.as_ref().map(|status| &status.checks)})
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

    pub(crate) fn operator_action(&mut self, retry: bool) {
        if retry {
            self.state = State::Requested;
            self.poll_at = Utc::now();
            self.deadline = self.poll_at + TimeDelta::hours(24);
            self.operator_retry = true;
        } else {
            self.state = State::Abandoned;
        }
        self.reason = None;
        self.failure_context = None;
    }
}

fn valid_sha(value: &str) -> bool {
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
        let result = self.advance_publication(&card, &mut row, now);
        match result {
            Ok(()) => {}
            Err(ForgeError::LostResponse) => {
                // Stay at the persisted intent. The next poll reads the forge first.
                row.poll_at = now + TimeDelta::seconds(5);
            }
            Err(ForgeError::RateLimited(delay)) => {
                row.poll_at = now
                    + TimeDelta::from_std(delay.min(std::time::Duration::from_secs(3600)))
                        .unwrap_or(TimeDelta::minutes(1))
                        .max(TimeDelta::seconds(5));
            }
            Err(error) => {
                row.state = State::Failed;
                row.reason = Some(forge_wait::log_tail(&error.to_string()));
            }
        }
        self.board
            .save_publication(id, &row)
            .map_err(|e| e.to_string())?;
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
                read_only: false,
            },
        ))
    }

    fn advance_publication(
        &self,
        card: &Card,
        row: &mut Publication,
        now: DateTime<Utc>,
    ) -> Result<(), ForgeError> {
        if now >= row.deadline && row.state != State::DraftOpen {
            return Err(ForgeError::Read("Forge wait timed out.".into()));
        }
        if !valid_sha(&row.base_revision)
            || !valid_sha(&row.candidate_revision)
            || row.checks["regression"] != "passed"
        {
            return Err(ForgeError::Read("This attempt has no publishable Git verification evidence. Abandon and run a new attempt.".into()));
        }
        let (dest, sandbox) = self.publish_context(card, row)?;
        let github = crate::forge_cli::GhCli {
            host: Some(dest.host.clone()),
        };
        let gitlab = crate::forge_cli::GlabCli {
            host: dest.host.clone(),
        };
        let forge = self.publish_forge.as_deref().unwrap_or(match dest.kind {
            ForgeKind::GitHub => &github,
            ForgeKind::GitLab => &gitlab,
        });
        if forge.forge_kind() != dest.kind {
            return Err(ForgeError::Denied);
        }
        row.poll_at = now + TimeDelta::seconds(5);
        if matches!(row.state, State::Requested | State::Pushing) {
            // Reloads after a crash resume lookup and use the same source ref.
            row.state = State::Pushing;
            self.board
                .save_publication(&card.id, row)
                .map_err(board_error)?;
            return self.push_and_open(card, row, &dest, forge);
        }
        let number = row
            .number
            .ok_or_else(|| ForgeError::Read("Missing persisted PR number.".into()))?;
        let status = forge.status(&dest, number)?;
        if status.head_sha != row.candidate_revision {
            return Err(ForgeError::Read(format!(
                "PR #{number} no longer points to the verified candidate."
            )));
        }
        if status.state == ChangeState::Merged {
            return self.observed_merge(card, row, status);
        }
        if status.state == ChangeState::Closed {
            row.state = State::Closed;
            row.reason = Some(format!("PR #{number} closed without merging."));
            return Ok(());
        }
        row.reason = None;
        if row.state == State::DraftOpen {
            row.poll_at = now + TimeDelta::minutes(1);
            row.latest = Some(status);
            return Ok(());
        }
        row.latest = Some(status.clone());
        match status.overall {
            Overall::Pending => {
                row.state = State::WaitingOnChecks;
                return Ok(());
            }
            Overall::Failure => {
                row.state = State::Failed;
                row.reason = Some(format!("PR #{number}: checks failed."));
                let mut limited = false;
                let failing: Vec<_> = status.checks.iter().filter(|check| check.status.failed()).map(|check| {
                    let log = if limited { Ok(None) } else { forge.failed_log(&dest, number, check) };
                    limited |= matches!(log, Err(ForgeError::RateLimited(_)));
                    match log {
                        Ok(log) => json!({"name":check.name, "url":check.url, "log_tail":log.as_deref().map(forge_wait::log_tail)}),
                        Err(error) => json!({"name":check.name, "url":check.url, "log_error":forge_wait::log_tail(&error.to_string())}),
                    }
                }).collect();
                row.failure_context = Some(format!(
                    "PR #{number}: checks failed\n{}",
                    json!({"failing_checks":failing})
                ));
                return Ok(());
            }
            Overall::Success => {}
        }
        if row.policy == Policy::DraftPrMr {
            row.state = State::DraftOpen;
            return Ok(());
        }
        let base = forge.base(&dest)?;
        if base != row.base_revision {
            return self.rebuild_publication(card, row, &dest, forge, &sandbox, &base);
        }
        let manual_gitlab = row.policy == Policy::HumanApproval && dest.kind == ForgeKind::GitLab;
        if manual_gitlab
            || status.state == ChangeState::Draft
            || (row.policy == Policy::HumanApproval && !forge.approved(&dest, number, &status)?)
        {
            row.state = State::WaitingForReview;
            if manual_gitlab {
                row.reason = Some("Waiting for a maintainer to merge on GitLab (Entropy can't confirm which revision was approved)".into());
            }
            row.poll_at = now + TimeDelta::seconds(15);
            return Ok(());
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
        let existing = forge.find(dest, &row.branch)?;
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
                .save_publication(&card.id, row)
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
        if !valid_sha(base) {
            return Err(ForgeError::Read(
                "The forge returned an invalid target revision.".into(),
            ));
        }
        let repo = self.publish_repo(card)?;
        forge.fetch_base(dest, &repo.root)?;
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
    ) -> Result<(), ForgeError> {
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
                return Ok(());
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
            .save_publication(&card.id, row)
            .map_err(board_error)?;
        self.publish_context(card, row)?;
        match forge.merge(dest, number, &row.candidate_revision, &row.base_revision) {
            Err(ForgeError::Stale { actual }) => {
                return self.rebuild_publication(card, row, dest, forge, sandbox, &actual)
            }
            Err(error) => return Err(error),
            Ok(()) => {}
        }
        let status = forge.status(dest, number)?;
        if status.state == ChangeState::Merged && status.head_sha == row.candidate_revision {
            self.observe_effect(
                &effect,
                status
                    .merge_commit
                    .as_deref()
                    .unwrap_or(&row.candidate_revision),
                &dest.pull(number).url,
                false,
            )?;
            self.observed_merge(card, row, status)?;
        }
        Ok(())
    }

    fn observed_merge(
        &self,
        card: &Card,
        row: &mut Publication,
        status: ChangeStatus,
    ) -> Result<(), ForgeError> {
        let revision = status
            .merge_commit
            .clone()
            .filter(|rev| valid_sha(rev))
            .ok_or_else(|| {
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
