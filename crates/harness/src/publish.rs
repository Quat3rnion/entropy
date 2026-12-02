//! Durable candidate evidence and the only credential-bearing publication service.

use crate::attribution::Delta;
use crate::board::Card;
use crate::delegation::Delegation;
use crate::fixture::DisposableRepo;
use crate::forge::{
    Change, Forge, ForgeError, ForgeKind, Review, ReviewState, ScopedToken, Target,
};
use crate::policy::{canonical_path, Policy, ProjectPolicy};
use crate::types::{revision_of, Revision};
use crate::verifier::{verify_with_deltas, CheckOutcome};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

/// One required check and its outcomes on the clean base and candidate.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CheckEvidence {
    pub command: String,
    pub base_revision: Revision,
    pub verifier_revision: Revision,
    #[serde(with = "outcome")]
    pub base: CheckOutcome,
    #[serde(with = "outcome")]
    pub candidate: CheckOutcome,
}

mod outcome {
    use super::*;

    #[derive(Deserialize, Serialize)]
    enum Outcome {
        NotRun,
        Failed,
        Passed,
    }

    pub(super) fn serialize<S: serde::Serializer>(
        value: &CheckOutcome,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            CheckOutcome::NotRun => Outcome::NotRun,
            CheckOutcome::Failed => Outcome::Failed,
            CheckOutcome::Passed => Outcome::Passed,
        }
        .serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<CheckOutcome, D::Error> {
        Ok(match Outcome::deserialize(deserializer)? {
            Outcome::NotRun => CheckOutcome::NotRun,
            Outcome::Failed => CheckOutcome::Failed,
            Outcome::Passed => CheckOutcome::Passed,
        })
    }
}

/// Durable state; stale and returned candidates cannot be revived.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum CandidateState {
    Prepared,
    Stale { actual: Revision },
    Returned,
    Merged(Review),
}

/// Publication input and the evidence tied to that exact input.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CandidateRecord {
    pub change: Change,
    pub card_id: String,
    pub policy: Policy,
    pub governing_edit: bool,
    pub checks: Vec<CheckEvidence>,
    pub approved_by: Option<String>,
    pub state: CandidateState,
    forge: Option<ForgeKind>,
}

impl CandidateRecord {
    fn needs_approval(&self) -> bool {
        self.governing_edit || self.policy == Policy::HumanApproval
    }

    fn can_merge(&self) -> bool {
        matches!(self.policy, Policy::AutoMerge | Policy::HumanApproval)
            && (!self.needs_approval() || self.approved_by.is_some())
    }
}

/// Result of applying the effective policy to a candidate.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Published {
    Patch(Change),
    Draft(Review),
    /// No draft is exposed before approval of a governing edit.
    NeedsApproval(Option<Review>),
    Merged(Review),
}

/// A failure that prevented publication.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PublishError {
    Storage(String),
    ConfigurationChanged,
    CandidatePolicyChanged,
    InvalidCandidate,
    InvalidApprover,
    Unauthorized(String),
    ApprovalNotRequired,
    MissingCandidate,
    MissingForge,
    WrongForge,
    ChecksNotGreen,
    Returned,
    AlreadyMerged,
    EvidenceMismatch,
    Verification(String),
    Stale {
        expected: Revision,
        actual: Revision,
    },
    Forge(ForgeError),
}

impl std::fmt::Display for PublishError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for PublishError {}

impl From<rusqlite::Error> for PublishError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Storage(err.to_string())
    }
}

impl From<serde_json::Error> for PublishError {
    fn from(err: serde_json::Error) -> Self {
        Self::Storage(err.to_string())
    }
}

struct Remote {
    forge: Box<dyn Forge>,
    token: ScopedToken,
}

pub(crate) fn initialize_policy(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS publish_policy (
            project TEXT PRIMARY KEY, settings TEXT NOT NULL
        );",
    )
}

pub(crate) fn project_policy(
    db: &Connection,
    project: &str,
) -> Result<ProjectPolicy, PublishError> {
    let settings: Option<String> = db
        .query_row(
            "SELECT settings FROM publish_policy WHERE project = ?1",
            [project],
            |row| row.get(0),
        )
        .optional()?;
    match settings {
        Some(settings) => Ok(serde_json::from_str(&settings)?),
        // Local-only by default; a project never gains forge effects by
        // leaving publication unconfigured.
        None => Ok(ProjectPolicy::new(
            Policy::PatchOnly,
            [ProjectPolicy::DEFAULT_REVIEW_CHECK],
            [] as [&str; 0],
        )
        .expect("valid default publication policy")),
    }
}

pub(crate) fn set_project_mode(
    db: &Connection,
    project: &str,
    mode: Policy,
) -> Result<(), PublishError> {
    let settings = serde_json::to_string(&project_policy(db, project)?.with_mode(mode))?;
    db.execute(
        "INSERT INTO publish_policy VALUES (?1, ?2)
         ON CONFLICT(project) DO UPDATE SET settings = excluded.settings",
        params![project, settings],
    )?;
    Ok(())
}

/// Trusted publisher for one project target. The operator supplies its policy
/// and optional token; neither is accepted from a worker or a candidate.
pub struct Publisher {
    db: Connection,
    target: Target,
    policy: ProjectPolicy,
    remote: Option<Remote>,
}

impl Publisher {
    /// Open durable publisher state. Pending work uses the prior project settings;
    /// reopening with different settings cannot silently weaken them.
    pub fn open(path: &Path, target: Target, policy: ProjectPolicy) -> Result<Self, PublishError> {
        let db = Connection::open(path)?;
        initialize_policy(&db)?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS publish_candidate (
                id TEXT PRIMARY KEY, record TEXT NOT NULL
            );",
        )?;
        let settings = serde_json::to_string(&policy)?;
        db.execute(
            "INSERT OR IGNORE INTO publish_policy VALUES (?1, ?2)",
            params![target.project_id, settings],
        )?;
        let prior: String = db.query_row(
            "SELECT settings FROM publish_policy WHERE project = ?1",
            [&target.project_id],
            |row| row.get(0),
        )?;
        if serde_json::from_str::<ProjectPolicy>(&prior)? != policy {
            return Err(PublishError::ConfigurationChanged);
        }
        Ok(Self {
            db,
            target,
            policy,
            remote: None,
        })
    }

    /// Publish only when the delegation service authorizes this actor on the
    /// card. A child cannot publish to the target independently; the parent
    /// integration owner must be the actor here.
    pub fn publish_authorized(
        &mut self,
        id: &str,
        delegation: &Delegation<'_>,
        card: &str,
        actor: &str,
    ) -> Result<Published, PublishError> {
        delegation
            .authorize_target(card, actor)
            .map_err(PublishError::Unauthorized)?;
        self.publish(id)
    }

    /// Move the scoped token into the publisher. Do not pass it to the verifier.
    pub fn with_forge(mut self, forge: impl Forge + 'static, token: ScopedToken) -> Self {
        self.remote = Some(Remote {
            forge: Box::new(forge),
            token,
        });
        self
    }

    /// Reconstruct, check and persist a candidate from attributed file edits.
    ///
    /// The controller must authorize the caller and pin the checkout's HEAD during
    /// verification. To rebuild after an advance, check out the new target and
    /// supply deltas whose per-file base revisions match that checkout.
    pub fn prepare(
        &mut self,
        repo: &DisposableRepo,
        card: &Card,
        deltas: &[Delta],
        card_policy: Option<Policy>,
    ) -> Result<Revision, PublishError> {
        if card.project_id != self.target.project_id || deltas.is_empty() {
            return Err(PublishError::InvalidCandidate);
        }
        let base = repo.head();
        let files = validated_files(repo, &base, &card.id, deltas)?;
        let policy = self.policy.effective_mode(card_policy);
        let governing_edit = files.keys().any(|path| self.policy.governs(path));
        // Include path, content, target, base and card in the durable ID. The
        // M3 verifier's revision identifies only the applied delta contents.
        let candidate_id = revision_of(&serde_json::to_vec(&(
            &self.target,
            &base,
            &card.id,
            &files,
        ))?);
        let mut delta_ids: Vec<_> = deltas
            .iter()
            .map(|delta| delta.result_revision.as_str())
            .collect();
        delta_ids.sort_unstable();
        let verifier_revision = format!("patch-{}", revision_of(delta_ids.concat().as_bytes()));
        let mut checks = Vec::new();
        for command in self.policy.required_checks() {
            let result = verify_with_deltas(repo, &card.id, deltas, command)
                .map_err(PublishError::Verification)?;
            if result.card_id != card.id
                || result.base_revision != base
                || result.candidate_revision != verifier_revision
                || result.regression_command != *command
                || repo.head() != base
            {
                return Err(PublishError::EvidenceMismatch);
            }
            checks.push(CheckEvidence {
                command: result.regression_command,
                base_revision: result.base_revision,
                verifier_revision: result.candidate_revision,
                base: result.base,
                candidate: result.candidate,
            });
        }
        let record = CandidateRecord {
            change: Change {
                target: self.target.clone(),
                base,
                candidate_id: candidate_id.clone(),
                files,
            },
            card_id: card.id.clone(),
            policy,
            governing_edit,
            checks,
            approved_by: None,
            state: CandidateState::Prepared,
            forge: None,
        };
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // A live publisher cannot keep using its old policy after a settings
        // change. Already prepared evidence must be rebuilt under new policy.
        if project_policy(&tx, &self.target.project_id)? != self.policy {
            return Err(PublishError::ConfigurationChanged);
        }
        if let Some(existing) = load(&tx, &self.target, &candidate_id)? {
            if existing.policy != record.policy {
                return Err(PublishError::CandidatePolicyChanged);
            }
            // Keep terminal states. If a recheck changes the evidence, the
            // previous decision no longer applies, even on the same base.
            if existing.state == CandidateState::Prepared && existing.checks != record.checks {
                save(
                    &tx,
                    &CandidateRecord {
                        checks: record.checks,
                        approved_by: None,
                        ..existing
                    },
                )?;
            }
        } else {
            save(&tx, &record)?;
        }
        tx.commit()?;
        Ok(candidate_id)
    }

    /// Inspect durable evidence, even after publisher restart.
    pub fn record(&self, id: &str) -> Result<CandidateRecord, PublishError> {
        load(&self.db, &self.target, id)?.ok_or(PublishError::MissingCandidate)
    }

    /// Record the authenticated operator's approval of this exact candidate.
    pub fn approve(&mut self, id: &str, operator: &str) -> Result<(), PublishError> {
        self.update(id, |record, _| {
            require_prepared(record)?;
            if !record.needs_approval() {
                return Err(PublishError::ApprovalNotRequired);
            }
            if operator.trim().is_empty() {
                return Err(PublishError::InvalidApprover);
            }
            require_green(record)?;
            record.approved_by = Some(operator.into());
            Ok(())
        })
    }

    /// Apply the effective policy and recover any existing remote result first.
    pub fn publish(&mut self, id: &str) -> Result<Published, PublishError> {
        self.update(id, |record, remote| {
            if let CandidateState::Merged(review) = &record.state {
                return Ok(Published::Merged(review.clone()));
            }
            require_prepared(record)?;
            if record.governing_edit && record.approved_by.is_none() {
                require_green(record)?;
                return Ok(Published::NeedsApproval(None));
            }
            if record.policy == Policy::PatchOnly {
                return Ok(Published::Patch(record.change.clone()));
            }
            require_green(record)?;

            let remote = remote.ok_or(PublishError::MissingForge)?;
            let existing = remote.lookup(record)?;
            if let Some(review) = &existing {
                match review.state {
                    ReviewState::Draft => {}
                    ReviewState::Returned => {
                        record.state = CandidateState::Returned;
                        return Err(PublishError::Returned);
                    }
                    ReviewState::Merged { .. } => return finish_merge(record, review.clone()),
                }
            }
            let head = remote
                .forge
                .head(&remote.token, &record.change.target)
                .map_err(PublishError::Forge)?;
            if head != record.change.base {
                return Err(stale(record, head));
            }
            let draft = match existing {
                Some(review) => review,
                None => remote.apply(record, |forge, token, change| forge.draft(token, change))?,
            };
            if draft.state != ReviewState::Draft {
                return Err(PublishError::EvidenceMismatch);
            }
            if record.policy == Policy::DraftPrMr {
                return Ok(Published::Draft(draft));
            }
            if !record.can_merge() {
                return Ok(Published::NeedsApproval(Some(draft)));
            }
            let merged = remote.apply(record, |forge, token, change| forge.merge(token, change))?;
            finish_merge(record, merged)
        })
    }

    /// Return a draft for revision; a new candidate must be prepared before merge.
    pub fn return_for_revision(&mut self, id: &str) -> Result<Review, PublishError> {
        self.update(id, |record, remote| {
            require_prepared(record)?;
            if record.policy == Policy::PatchOnly {
                return Err(PublishError::MissingForge);
            }
            let remote = remote.ok_or(PublishError::MissingForge)?;
            remote
                .lookup(record)?
                .ok_or(PublishError::Forge(ForgeError::MissingReview))?;
            let review = remote.apply(record, |forge, token, change| {
                forge.return_for_revision(token, change)
            })?;
            if review.state != ReviewState::Returned {
                return Err(PublishError::EvidenceMismatch);
            }
            record.approved_by = None;
            record.state = CandidateState::Returned;
            Ok(review)
        })
    }

    fn update<T>(
        &mut self,
        id: &str,
        action: impl FnOnce(&mut CandidateRecord, Option<&Remote>) -> Result<T, PublishError>,
    ) -> Result<T, PublishError> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if project_policy(&tx, &self.target.project_id)? != self.policy {
            return Err(PublishError::ConfigurationChanged);
        }
        let mut record = load(&tx, &self.target, id)?.ok_or(PublishError::MissingCandidate)?;
        if record.policy < self.policy.effective_mode(None)
            || !record
                .checks
                .iter()
                .map(|check| &check.command)
                .eq(self.policy.required_checks())
            || record.governing_edit
                != record
                    .change
                    .files
                    .keys()
                    .any(|path| self.policy.governs(path))
        {
            return Err(PublishError::CandidatePolicyChanged);
        }
        let result = action(&mut record, self.remote.as_ref());
        // Keep stale evidence as an audit record, but never mark it usable again.
        save(&tx, &record)?;
        tx.commit()?;
        result
    }
}

impl Remote {
    fn lookup(&self, record: &mut CandidateRecord) -> Result<Option<Review>, PublishError> {
        let kind = self.forge.kind();
        if record.forge.is_some_and(|existing| existing != kind) {
            return Err(PublishError::WrongForge);
        }
        let review = self
            .forge
            .lookup(&self.token, &record.change)
            .map_err(PublishError::Forge)?;
        if let Some(review) = &review {
            self.validate(record, review)?;
        }
        record.forge = Some(kind);
        Ok(review)
    }

    fn validate(&self, record: &CandidateRecord, review: &Review) -> Result<(), PublishError> {
        if review.kind == self.forge.kind() && review.change == record.change {
            return Ok(());
        }
        Err(PublishError::EvidenceMismatch)
    }

    fn apply(
        &self,
        record: &mut CandidateRecord,
        operation: impl FnOnce(&dyn Forge, &ScopedToken, &Change) -> Result<Review, ForgeError>,
    ) -> Result<Review, PublishError> {
        let review = match operation(self.forge.as_ref(), &self.token, &record.change) {
            Ok(review) => review,
            Err(ForgeError::Stale { actual }) => return Err(stale(record, actual)),
            Err(ForgeError::LostResponse) => self
                .lookup(record)?
                .ok_or(PublishError::Forge(ForgeError::LostResponse))?,
            Err(err) => return Err(PublishError::Forge(err)),
        };
        self.validate(record, &review)?;
        Ok(review)
    }
}

fn require_prepared(record: &CandidateRecord) -> Result<(), PublishError> {
    match &record.state {
        CandidateState::Prepared => Ok(()),
        CandidateState::Returned => Err(PublishError::Returned),
        CandidateState::Merged(_) => Err(PublishError::AlreadyMerged),
        CandidateState::Stale { actual } => Err(PublishError::Stale {
            expected: record.change.base.clone(),
            actual: actual.clone(),
        }),
    }
}

fn require_green(record: &CandidateRecord) -> Result<(), PublishError> {
    if record
        .checks
        .iter()
        .all(|check| check.candidate == CheckOutcome::Passed)
    {
        return Ok(());
    }
    Err(PublishError::ChecksNotGreen)
}

fn stale(record: &mut CandidateRecord, actual: Revision) -> PublishError {
    record.approved_by = None;
    record.state = CandidateState::Stale {
        actual: actual.clone(),
    };
    PublishError::Stale {
        expected: record.change.base.clone(),
        actual,
    }
}

fn finish_merge(record: &mut CandidateRecord, review: Review) -> Result<Published, PublishError> {
    if !record.can_merge()
        || !matches!(&review.state, ReviewState::Merged { revision } if *revision == record.change.candidate_id)
    {
        return Err(PublishError::EvidenceMismatch);
    }
    record.state = CandidateState::Merged(review.clone());
    Ok(Published::Merged(review))
}

fn load(
    db: &Connection,
    target: &Target,
    id: &str,
) -> Result<Option<CandidateRecord>, PublishError> {
    let json: Option<String> = db
        .query_row(
            "SELECT record FROM publish_candidate WHERE id = ?1",
            [id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(json) = json else { return Ok(None) };
    let record: CandidateRecord = serde_json::from_str(&json)?;
    Ok((record.change.target == *target).then_some(record))
}

fn save(db: &Connection, record: &CandidateRecord) -> Result<(), PublishError> {
    db.execute(
        "INSERT INTO publish_candidate VALUES (?1, ?2)
         ON CONFLICT(id) DO UPDATE SET record = excluded.record",
        params![record.change.candidate_id, serde_json::to_string(record)?],
    )?;
    Ok(())
}

fn validated_files(
    repo: &DisposableRepo,
    base: &str,
    card_id: &str,
    deltas: &[Delta],
) -> Result<BTreeMap<String, String>, PublishError> {
    let mut files: BTreeMap<String, String> = BTreeMap::new();
    for delta in deltas {
        if delta.card_id != card_id
            || !canonical_path(&delta.path)
            || delta.result_revision != revision_of(delta.after.as_bytes())
        {
            return Err(PublishError::InvalidCandidate);
        }
        let prior = if let Some(content) = files.get(&delta.path) {
            revision_of(content.as_bytes())
        } else {
            // Only edit tracked regular files; never follow a symlink in the checkout.
            let entry = repo.git(&[
                "ls-tree",
                "-z",
                base,
                "--",
                &format!(":(literal){}", delta.path),
            ]);
            if !entry.status.success()
                || !(entry.stdout.starts_with(b"100644 blob ")
                    || entry.stdout.starts_with(b"100755 blob "))
            {
                return Err(PublishError::InvalidCandidate);
            }
            let file = repo.git(&["show", &format!("{base}:{}", delta.path)]);
            if !file.status.success() {
                return Err(PublishError::InvalidCandidate);
            }
            revision_of(&file.stdout)
        };
        if prior != delta.base_revision {
            return Err(PublishError::InvalidCandidate);
        }
        files.insert(delta.path.clone(), delta.after.clone());
    }
    Ok(files)
}
