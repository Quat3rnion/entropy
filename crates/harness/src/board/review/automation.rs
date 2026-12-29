//! Attempt-fenced autonomous decisions on verified board candidates.

use super::{
    best_of, board_io, comments, decode, encode, require_review, route_approved, Board, BoardError,
    Card, CardStatus, Snapshot,
};
use crate::agents::AgentScope;
use crate::auto_review::protocol::{Decision, ReviewEvidence, ReviewInput, Verdict};
use crate::effect::effect_key;
use crate::policy::{Policy, ProjectPolicy};
use crate::sessions::{Session, SessionStatus};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const MAX_REWORK: u32 = 2;

pub(super) fn initialize(db: &Connection) -> Result<(), BoardError> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS auto_review_claims (
           attempt_id TEXT PRIMARY KEY, card_id TEXT NOT NULL, session_id TEXT NOT NULL UNIQUE,
           admission TEXT NOT NULL, evidence TEXT NOT NULL, verdict TEXT, result TEXT
         );
         CREATE INDEX IF NOT EXISTS auto_review_claims_card ON auto_review_claims(card_id);
         CREATE TABLE IF NOT EXISTS auto_review_stops (attempt_id TEXT PRIMARY KEY);
         CREATE TABLE IF NOT EXISTS auto_review_project_epoch (
           project_id TEXT PRIMARY KEY, epoch INTEGER NOT NULL
         );
         DROP TRIGGER IF EXISTS auto_review_settings_changed;
         CREATE TRIGGER auto_review_settings_changed AFTER UPDATE ON projects
         WHEN OLD.directory IS NOT NEW.directory OR OLD.git_url IS NOT NEW.git_url
           OR OLD.default_branch IS NOT NEW.default_branch OR OLD.instructions IS NOT NEW.instructions
           OR OLD.worker_settings IS NOT NEW.worker_settings
           OR OLD.formatter_settings IS NOT NEW.formatter_settings
           OR OLD.ssh_location IS NOT NEW.ssh_location
         BEGIN
           INSERT INTO auto_review_project_epoch VALUES (NEW.id, 1)
             ON CONFLICT(project_id) DO UPDATE SET epoch=epoch+1;
         END;
         CREATE TRIGGER IF NOT EXISTS auto_review_policy_updated AFTER UPDATE ON publish_policy
         WHEN OLD.settings IS NOT NEW.settings
         BEGIN
           INSERT INTO auto_review_project_epoch VALUES (NEW.project, 1)
             ON CONFLICT(project_id) DO UPDATE SET epoch=epoch+1;
         END;
         CREATE TRIGGER IF NOT EXISTS auto_review_policy_inserted AFTER INSERT ON publish_policy
         BEGIN
           INSERT INTO auto_review_project_epoch VALUES (NEW.project, 1)
             ON CONFLICT(project_id) DO UPDATE SET epoch=epoch+1;
         END;",
    )
    .map_err(board_io)
}

/// A resolved profile+agent fingerprint, verified by the controller, not the model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Identity {
    pub profile_id: String,
    pub agent_name: String,
    pub scope: AgentScope,
    pub fingerprint: String,
}

impl Identity {
    fn applies_to(&self, project: &str) -> bool {
        !self.profile_id.is_empty()
            && !self.agent_name.is_empty()
            && !self.fingerprint.is_empty()
            && match &self.scope {
                AgentScope::Global => true,
                AgentScope::Project(id) => id == project,
            }
    }
}

/// Exact implementation provenance. Board checks the persisted worker binding;
/// the controller verifies live identities and sessions outside Board.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Admission {
    pub project_id: String,
    pub card_id: String,
    pub attempt_id: String,
    pub candidate_revision: String,
    pub implementer_session: String,
    pub implementer: Identity,
    pub reviewer: Identity,
    pub work_policy_stamp: String,
    /// True only for an explicit operator-run review (`run_review_now`). The
    /// automatic sweep never sets this, and persisted automatic rows decode it
    /// as `false`, so their provenance and validation are unchanged.
    #[serde(default)]
    pub manual: bool,
}

impl Admission {
    fn matches_reviewer(&self, session: &Session) -> bool {
        !session.id.is_empty()
            && session.id != self.implementer_session
            && session.is_auto_review()
            && session.project == self.project_id
            && session.profile_id == self.reviewer.profile_id
            && session.agent == self.reviewer.agent_name
            && session.parent_id.is_none()
            && session.card_id.is_none()
    }

    fn accepts_session(&self, session: &Session) -> bool {
        self.matches_reviewer(session) && session.status == SessionStatus::Running
    }
}

#[derive(Debug)]
pub(crate) struct Claim {
    admission: Admission,
    session_id: String,
    evidence: String,
    input: ReviewInput,
    inference_started: std::cell::Cell<bool>,
}

impl Claim {
    pub(crate) fn input(&self) -> &ReviewInput {
        &self.input
    }

    /// This claim is returned once, after the durable reservation commits.
    /// Retain it for terminal recording, but never admit its request twice.
    pub(crate) fn take_inference_permission(&self) -> bool {
        !self.inference_started.replace(true)
    }

    pub(crate) fn matches_admission_session(
        &self,
        admission: &Admission,
        reviewer_session: &Session,
    ) -> bool {
        self.matches_session_identity(admission, reviewer_session)
            && reviewer_session.status == SessionStatus::Running
    }

    fn matches_session_identity(&self, admission: &Admission, reviewer_session: &Session) -> bool {
        self.admission == *admission
            && self.session_id == reviewer_session.id
            && admission.matches_reviewer(reviewer_session)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Projection {
    Done,
    PublicationRequested,
    ReworkPending,
    NeedsOperator,
    Stale,
}

#[derive(Debug)]
pub(crate) enum Preflight {
    Ready(ReviewInput),
    AlreadyRecorded,
    NeedsOperator(StopReason),
    Ineligible,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum StopReason {
    IncompleteEvidence,
    SensitiveEvidence,
    ReviewerUnavailable,
}

impl StopReason {
    fn message(self) -> &'static str {
        match self {
            Self::IncompleteEvidence => "The verified candidate lacks complete review evidence.",
            Self::SensitiveEvidence => "The candidate evidence cannot be sent safely for review.",
            Self::ReviewerUnavailable => {
                "The configured reviewer could not start. Review the candidate manually."
            }
        }
    }
}

/// Why an explicit operator review run cannot start. Only `Ready` admits a
/// claim; every other variant maps to one honest operator-facing reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ManualGate {
    AlreadyRecorded,
    NotInReview,
    Superseded,
    RevisionChanged,
    Ineligible,
    Evidence,
}

impl ManualGate {
    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::AlreadyRecorded => "This attempt already has a recorded review decision.",
            Self::NotInReview => "The card is not in review.",
            Self::Superseded => "A different attempt is in review. Reload and try again.",
            Self::RevisionChanged => "The candidate revision changed. Reload and try again.",
            Self::Ineligible => {
                "The verified candidate is not eligible for review. Reload and try again."
            }
            Self::Evidence => "The verified candidate lacks complete review evidence.",
        }
    }
}

pub(crate) enum ManualPreflight {
    Ready(ReviewInput),
    Blocked(ManualGate),
}

/// The stricter locked variant of the default review command that the manual
/// path also accepts. Automatic validation stays strict about the configured
/// command, and no other command bypass exists.
const MANUAL_LOCKED_COMMAND: &str = "cargo test --locked --quiet";

fn finish(
    db: &Connection,
    admission: &Admission,
    session_id: &str,
    projection: Projection,
    verdict: Option<&Verdict>,
    reason: &str,
) -> Result<(), BoardError> {
    let kind = if admission.manual {
        "manual_review.finished"
    } else {
        "auto_review.finished"
    };
    let result = encode(&projection)?;
    db.execute(
        "UPDATE auto_review_claims SET verdict=?3, result=?4
         WHERE attempt_id=?1 AND session_id=?2 AND result IS NULL",
        params![
            admission.attempt_id,
            session_id,
            verdict.map(encode).transpose()?,
            result,
        ],
    )
    .map_err(board_io)?;
    Board::event(
        db,
        &admission.card_id,
        kind,
        &json!({
            "attempt_id": admission.attempt_id,
            "candidate_revision": admission.candidate_revision,
            "reviewer_profile": admission.reviewer.profile_id,
            "reviewer_session": session_id,
            "result": projection,
            "verdict": verdict,
            "reason": reason,
        })
        .to_string(),
    )
}

struct Sealed {
    card: Card,
    snapshot: Snapshot,
    finished_at: DateTime<Utc>,
    policy: ProjectPolicy,
    network_forbidden: bool,
    command: String,
}

impl Sealed {
    fn review_input(&self, db: &Connection) -> Result<Option<ReviewInput>, BoardError> {
        let acceptance: Option<String> = db
            .query_row(
                "SELECT acceptance FROM card_specs WHERE card_id=?1",
                [&self.card.id],
                |row| row.get(0),
            )
            .optional()
            .map_err(board_io)?;
        if self.snapshot.checks["command"] != self.command {
            return Ok(None);
        }
        Ok(ReviewInput::prepare(ReviewEvidence {
            project_id: &self.card.project_id,
            card_id: &self.card.id,
            attempt_id: &self.snapshot.attempt,
            candidate_revision: &self.snapshot.revision,
            title: &self.card.title,
            body: &self.card.body,
            acceptance: acceptance.as_deref().unwrap_or_default(),
            patch: &self.snapshot.patch,
            checks: &self.snapshot.checks,
        })
        .ok())
    }

    /// The explicit operator review accepts the card body as the requirements
    /// fallback when the saved spec has no acceptance text. The automatic path
    /// keeps requiring the saved spec acceptance, and the command was already
    /// validated by `manual_sealed`.
    fn manual_review_input(&self, db: &Connection) -> Result<Option<ReviewInput>, BoardError> {
        let acceptance: Option<String> = db
            .query_row(
                "SELECT acceptance FROM card_specs WHERE card_id=?1",
                [&self.card.id],
                |row| row.get(0),
            )
            .optional()
            .map_err(board_io)?;
        let acceptance = acceptance
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                let body = self.card.body.trim();
                (!body.is_empty()).then(|| body.to_owned())
            });
        let Some(acceptance) = acceptance else {
            return Ok(None);
        };
        Ok(ReviewInput::prepare(ReviewEvidence {
            project_id: &self.card.project_id,
            card_id: &self.card.id,
            attempt_id: &self.snapshot.attempt,
            candidate_revision: &self.snapshot.revision,
            title: &self.card.title,
            body: &self.card.body,
            acceptance: &acceptance,
            patch: &self.snapshot.patch,
            checks: &self.snapshot.checks,
        })
        .ok())
    }
}

struct Checked {
    sealed: Sealed,
    evidence: String,
    input: ReviewInput,
}

fn policy_stamp(db: &Connection, project: &str) -> Result<(String, ProjectPolicy), BoardError> {
    let epoch: Option<i64> = db
        .query_row(
            "SELECT epoch FROM auto_review_project_epoch WHERE project_id=?1",
            [project],
            |row| row.get(0),
        )
        .optional()
        .map_err(board_io)?;
    let policy = crate::publish::project_policy(db, project)
        .map_err(|err| BoardError::Io(err.to_string()))?;
    Ok((
        effect_key(&[
            "auto-review-policy-v1",
            project,
            &epoch.unwrap_or_default().to_string(),
            &encode(&policy)?,
        ]),
        policy,
    ))
}

// Only the pending verdict can account for a Review -> Ready change.
// Compare against the original Review evidence, including its event fence.
fn review_card(db: &Connection, admission: &Admission) -> Result<Card, BoardError> {
    let mut card = Board::card_in(db, &admission.card_id)?;
    if card.status == CardStatus::Ready
        && db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM auto_review_claims WHERE card_id=?1 AND attempt_id=?2
         AND admission=?3 AND result='\"rework_pending\"')",
                params![card.id, admission.attempt_id, encode(admission)?],
                |row| row.get::<_, bool>(0),
            )
            .map_err(board_io)?
    {
        card.status = CardStatus::Review;
    }
    Ok(card)
}

fn review_snapshot(
    db: &Connection,
    card: &Card,
    admission: &Admission,
) -> Result<Snapshot, BoardError> {
    if super::current_attempt(db, &card.id)?.as_deref() != Some(&admission.attempt_id)
        && Board::card_in(db, &card.id)?.status == CardStatus::Ready
        && super::rework::retry_in(db, &card.id)?.is_some_and(|r| r.source == admission.attempt_id)
    {
        super::require_not_pending(db, &card.id)?;
        return super::snapshot_for_attempt(db, Some(&admission.attempt_id))?
            .ok_or_else(|| BoardError::ReviewConflict("The rework candidate is missing.".into()));
    }
    require_review(db, card, Some(&admission.attempt_id))
}

fn sealed(db: &Connection, admission: &Admission) -> Result<Option<Sealed>, BoardError> {
    let card = review_card(db, admission)?;
    if card.status != CardStatus::Review
        || card.project_id != admission.project_id
        || card.owner_profile != admission.implementer.profile_id
        || card.recipe.is_some()
        || crate::delegation::is_delegated(&card)
        || best_of::active(db, &card.id)?
        || !admission.implementer.applies_to(&card.project_id)
        || !admission.reviewer.applies_to(&card.project_id)
        || admission.implementer_session.is_empty()
        || admission.implementer.profile_id == admission.reviewer.profile_id
        || (admission.implementer.scope == admission.reviewer.scope
            && admission.implementer.agent_name == admission.reviewer.agent_name)
    {
        return Ok(None);
    }
    let Some(worker) = Board::autonomous_run_binding_in(db, &admission.attempt_id)? else {
        return Ok(None);
    };
    if worker.project_id != admission.project_id
        || worker.card_id != admission.card_id
        || worker.attempt_id != admission.attempt_id
        || worker.session_id != admission.implementer_session
        || worker.pending.implementer != admission.implementer
        || worker.pending.reviewer != admission.reviewer
        || worker.pending.work_policy_stamp != admission.work_policy_stamp
    {
        return Ok(None);
    }

    let (_, settings, _) = Board::read_project_configuration(db, &card.project_id)?;
    let (stamp, policy) = policy_stamp(db, &card.project_id)?;
    if stamp != admission.work_policy_stamp
        || settings.auto_review_profile.as_deref() != Some(&admission.reviewer.profile_id)
        || settings.auto_review_binding.as_deref() != Some(&admission.reviewer.fingerprint)
    {
        return Ok(None);
    }
    let finished_at: Option<String> = db
        .query_row(
            "SELECT json_extract(a.payload,'$.finished_at') FROM attempts a
            WHERE a.id=?1 AND a.card_id=?2 AND a.status='finished'
              AND json_extract(a.payload,'$.finished_at') IS NOT NULL
              AND NOT EXISTS(SELECT 1 FROM best_of_attempts b WHERE b.id=a.id)
              AND EXISTS(SELECT 1 FROM events WHERE card_id=a.card_id AND kind=?3 AND detail=a.id)
              AND NOT EXISTS(SELECT 1 FROM events
                 WHERE card_id=a.card_id
                   AND kind IN ('review.approved', 'review.changes_requested', 'review.publish_requested')
                   AND (json_extract(detail,'$.attempt_id')=a.id
                     OR (kind='review.changes_requested' AND json_extract(detail,'$.attempt_id') IS NULL
                       AND seq > (SELECT MAX(seq) FROM events
                         WHERE card_id=a.card_id AND kind='attempt.reserved' AND detail=a.id))))",
            params![
                admission.attempt_id,
                card.id,
                crate::dispatch::AUTONOMOUS_ATTEMPT_EVENT
            ],
            |row| row.get(0),
        )
        .optional()
        .map_err(board_io)?;
    let Some(finished_at) = finished_at else {
        return Ok(None);
    };
    let finished_at = finished_at
        .parse()
        .map_err(|_| BoardError::Corrupt("The verified attempt has an invalid end time.".into()))?;
    let snapshot = match review_snapshot(db, &card, admission) {
        Ok(snapshot) => snapshot,
        Err(BoardError::ReviewConflict(_)) => return Ok(None),
        Err(error) => return Err(error),
    };
    if snapshot.revision != admission.candidate_revision
        || snapshot.checks["regression"] != "passed"
        || snapshot.checks["candidate_revision"]
            .as_str()
            .is_some_and(|revision| !revision.is_empty() && revision != snapshot.revision)
        || !matches!(snapshot.revision.len(), 40 | 64)
        || !snapshot
            .revision
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Ok(None);
    }
    Ok(Some(Sealed {
        card,
        snapshot,
        finished_at,
        policy,
        network_forbidden: settings.network_forbidden(),
        command: settings.verification_command().into(),
    }))
}

fn checked(db: &Connection, admission: &Admission) -> Result<Option<Checked>, BoardError> {
    let Some(sealed) = sealed(db, admission)? else {
        return Ok(None);
    };
    let Some(input) = sealed.review_input(db)? else {
        return Ok(None);
    };
    checked_evidence(db, sealed, input)
}

/// Explicit operator review of the current verified candidate. It never
/// requires the original autonomous binding or autonomous attempt event, so a
/// recovered non-autonomous attempt stays reviewable. The configured reviewer
/// and policy epoch are still exact fences, and the automatic validation above
/// stays untouched.
fn manual_sealed(db: &Connection, admission: &Admission) -> Result<Option<Sealed>, BoardError> {
    let card = review_card(db, admission)?;
    if card.status != CardStatus::Review
        || card.project_id != admission.project_id
        || card.owner_profile != admission.implementer.profile_id
        || card.recipe.is_some()
        || crate::delegation::is_delegated(&card)
        || best_of::active(db, &card.id)?
        || !admission.implementer.applies_to(&card.project_id)
        || !admission.reviewer.applies_to(&card.project_id)
        || admission.implementer.profile_id == admission.reviewer.profile_id
        || (admission.implementer.scope == admission.reviewer.scope
            && admission.implementer.agent_name == admission.reviewer.agent_name)
    {
        return Ok(None);
    }
    let (_, settings, _) = Board::read_project_configuration(db, &card.project_id)?;
    let (stamp, policy) = policy_stamp(db, &card.project_id)?;
    if stamp != admission.work_policy_stamp
        || settings.auto_review_profile.as_deref() != Some(&admission.reviewer.profile_id)
        || settings.auto_review_binding.as_deref() != Some(&admission.reviewer.fingerprint)
    {
        return Ok(None);
    }
    let finished_at: Option<String> = db
        .query_row(
            "SELECT json_extract(a.payload,'$.finished_at') FROM attempts a
             WHERE a.id=?1 AND a.card_id=?2 AND a.status='finished'
               AND json_extract(a.payload,'$.finished_at') IS NOT NULL
               AND NOT EXISTS(SELECT 1 FROM best_of_attempts b WHERE b.id=a.id)
               AND NOT EXISTS(SELECT 1 FROM events
                  WHERE card_id=a.card_id
                    AND kind IN ('review.approved', 'review.changes_requested', 'review.publish_requested')
                    AND (json_extract(detail,'$.attempt_id')=a.id
                      OR (kind='review.changes_requested' AND json_extract(detail,'$.attempt_id') IS NULL
                        AND seq > (SELECT MAX(seq) FROM events
                          WHERE card_id=a.card_id AND kind='attempt.reserved' AND detail=a.id))))",
            params![admission.attempt_id, card.id],
            |row| row.get(0),
        )
        .optional()
        .map_err(board_io)?;
    let Some(finished_at) = finished_at else {
        return Ok(None);
    };
    let finished_at = finished_at
        .parse()
        .map_err(|_| BoardError::Corrupt("The verified attempt has an invalid end time.".into()))?;
    let snapshot = match review_snapshot(db, &card, admission) {
        Ok(snapshot) => snapshot,
        Err(BoardError::ReviewConflict(_)) => return Ok(None),
        Err(error) => return Err(error),
    };
    if snapshot.revision != admission.candidate_revision
        || snapshot.checks["regression"] != "passed"
        || snapshot.checks["candidate_revision"]
            .as_str()
            .is_some_and(|revision| !revision.is_empty() && revision != snapshot.revision)
        || !matches!(snapshot.revision.len(), 40 | 64)
        || !snapshot
            .revision
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        || !snapshot.checks["command"].as_str().is_some_and(|command| {
            command == settings.verification_command()
                || (settings.verification_command() == ProjectPolicy::DEFAULT_REVIEW_CHECK
                    && command == MANUAL_LOCKED_COMMAND)
        })
    {
        return Ok(None);
    }
    Ok(Some(Sealed {
        card,
        snapshot,
        finished_at,
        policy,
        network_forbidden: settings.network_forbidden(),
        command: settings.verification_command().into(),
    }))
}

fn manual_checked(db: &Connection, admission: &Admission) -> Result<Option<Checked>, BoardError> {
    let Some(sealed) = manual_sealed(db, admission)? else {
        return Ok(None);
    };
    let Some(input) = sealed.manual_review_input(db)? else {
        return Ok(None);
    };
    checked_evidence(db, sealed, input)
}

fn checked_evidence(
    db: &Connection,
    sealed: Sealed,
    input: ReviewInput,
) -> Result<Option<Checked>, BoardError> {
    let fence = super::rework::retry_in(db, &sealed.card.id)?
        .filter(|r| r.source == sealed.snapshot.attempt)
        .map(|r| r.first_dispatch);
    // The block of a rework that never started, and the first unblock after
    // it, change no evidence.
    let event_seq: i64 = db
        .query_row(
            "SELECT COALESCE(MAX(seq), 0) FROM events e
             WHERE card_id=?1 AND (?2 IS NULL OR seq<?2) AND (
                 (kind LIKE 'card.%' AND kind!='card.inspected') OR kind LIKE 'review.%'
                 OR kind='completion.contract_set' OR kind='attempt.reserved')
             AND seq NOT IN (SELECT block_seq FROM auto_review_rework_stop_blocks)
             AND NOT (kind='card.unblocked' AND EXISTS(
                 SELECT 1 FROM auto_review_rework_stop_blocks b
                 JOIN events blocked ON blocked.seq=b.block_seq AND blocked.card_id=e.card_id
                 WHERE e.seq=(SELECT MIN(u.seq) FROM events u WHERE u.card_id=e.card_id
                     AND u.kind='card.unblocked' AND u.seq>b.block_seq)))",
            params![sealed.card.id, fence],
            |row| row.get(0),
        )
        .map_err(board_io)?;
    let evidence = effect_key(&[
        "auto-review-evidence-v1",
        &event_seq.to_string(),
        &encode(&sealed.card)?,
        input.user_message(),
    ]);
    Ok(Some(Checked {
        sealed,
        evidence,
        input,
    }))
}

/// Validate a stored claim for the rework paths. Manual admissions validate
/// through the manual seal; automatic admissions keep the exact binding check.
fn review_checked(db: &Connection, admission: &Admission) -> Result<Option<Checked>, BoardError> {
    if admission.manual {
        manual_checked(db, admission)
    } else {
        checked(db, admission)
    }
}

fn already_recorded(db: &Connection, attempt: &str) -> Result<bool, BoardError> {
    db.prepare(
        "SELECT 1 FROM auto_review_claims WHERE attempt_id=?1
         UNION ALL SELECT 1 FROM auto_review_stops WHERE attempt_id=?1",
    )
    .and_then(|mut query| query.exists([attempt]))
    .map_err(board_io)
}

// A stop for sensitive evidence or an unavailable reviewer occurred before
// any model request. Only an explicit review may recheck it. Only a terminal, verdict-free failure
// can be replaced, and only by naming that exact session.
fn review_consumed(
    db: &Connection,
    admission: &Admission,
    retry: Option<&str>,
) -> Result<bool, BoardError> {
    if let Some(session) = retry {
        if !admission.manual || session.is_empty() {
            return Ok(true);
        }
        return db
            .query_row(
                "SELECT NOT EXISTS(SELECT 1 FROM auto_review_claims
             WHERE attempt_id=?1 AND card_id=?2 AND session_id=?3 AND result=?4
             AND verdict IS NULL AND json_extract(admission,'$.candidate_revision')=?5)",
                params![
                    admission.attempt_id,
                    admission.card_id,
                    session,
                    encode(&Projection::NeedsOperator)?,
                    admission.candidate_revision
                ],
                |row| row.get(0),
            )
            .map_err(board_io);
    }
    if !admission.manual {
        return already_recorded(db, &admission.attempt_id);
    }
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM auto_review_claims WHERE attempt_id=?1)
         OR (EXISTS(SELECT 1 FROM auto_review_stops WHERE attempt_id=?1)
             AND NOT EXISTS(SELECT 1 FROM events WHERE card_id=?2 AND kind='auto_review.stopped'
                AND json_extract(detail,'$.attempt_id')=?1 AND json_extract(detail,'$.candidate_revision')=?3
                AND json_extract(detail,'$.reason_code') IN ('sensitive_evidence','reviewer_unavailable')))",
        params![admission.attempt_id, admission.card_id, admission.candidate_revision],
        |row| row.get(0),
    ).map_err(board_io)
}

fn live_claim(db: &Connection, claim: &Claim) -> Result<bool, BoardError> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM auto_review_claims WHERE attempt_id=?1 AND card_id=?2
           AND session_id=?3 AND admission=?4 AND evidence=?5 AND result IS NULL)",
        params![
            claim.admission.attempt_id,
            claim.admission.card_id,
            claim.session_id,
            encode(&claim.admission)?,
            claim.evidence,
        ],
        |row| row.get(0),
    )
    .map_err(board_io)
}

fn contract_allows_route(
    db: &Connection,
    card: &Card,
    checks: &Value,
    policy: Policy,
) -> Result<bool, BoardError> {
    let passed: Vec<_> = ["regression", "base"]
        .into_iter()
        .filter(|name| checks[*name] == "passed")
        .map(str::to_owned)
        .collect();
    if policy != Policy::PatchOnly {
        // Forge checks cannot exist yet. They remain mandatory in the existing
        // publisher before merge/Done; only check known local requirements here.
        let required: Option<String> = db
            .query_row(
                "SELECT required_checks FROM completion_contracts WHERE card_id=?1",
                [&card.id],
                |row| row.get(0),
            )
            .optional()
            .map_err(board_io)?;
        if let Some(required) = required {
            return Ok(decode::<Vec<String>>(&required)?
                .into_iter()
                .filter(|check| matches!(check.as_str(), "regression" | "base"))
                .all(|check| passed.contains(&check)));
        }
        return Ok(true);
    }
    match Board::check_completion_contract(db, &card.id, &passed) {
        Ok(()) => Ok(true),
        Err(BoardError::MissingCompletionChecks(_)) => Ok(false),
        Err(error) => Err(error),
    }
}

impl Board {
    pub(crate) fn rework_dispatch_enabled_in(
        db: &Connection,
        project: &str,
        settings: &crate::sandbox::ProjectSettings,
    ) -> Result<bool, BoardError> {
        Ok(settings.auto_dispatch && Self::read_project_configuration(db, project)?.1 == *settings)
    }

    pub(crate) fn preflight_auto_review(
        &self,
        admission: &Admission,
    ) -> Result<Preflight, BoardError> {
        let mut db = self.lock()?;
        let tx = db.transaction().map_err(board_io)?;
        if already_recorded(&tx, &admission.attempt_id)? {
            return Ok(Preflight::AlreadyRecorded);
        }
        let Some(sealed) = sealed(&tx, admission)? else {
            return Ok(Preflight::Ineligible);
        };
        Ok(match sealed.review_input(&tx)? {
            Some(input) => Preflight::Ready(input),
            None => Preflight::NeedsOperator(StopReason::IncompleteEvidence),
        })
    }

    /// Record a terminal no-request outcome. A competing claim or human
    /// decision wins if it committed first; the card and publication stay put.
    pub(crate) fn stop_auto_review(
        &self,
        admission: &Admission,
        reason: StopReason,
    ) -> Result<bool, BoardError> {
        let mut db = self.lock()?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        if already_recorded(&tx, &admission.attempt_id)? {
            return Ok(false);
        }
        let Some(sealed) = sealed(&tx, admission)? else {
            return Ok(false);
        };
        if sealed.review_input(&tx)?.is_none() != (reason == StopReason::IncompleteEvidence) {
            return Ok(false);
        }
        tx.execute(
            "INSERT INTO auto_review_stops (attempt_id) VALUES (?1)",
            [&admission.attempt_id],
        )
        .map_err(board_io)?;
        Self::event(
            &tx,
            &admission.card_id,
            "auto_review.stopped",
            &json!({
                "attempt_id": admission.attempt_id,
                "candidate_revision": admission.candidate_revision,
                "reviewer_profile": admission.reviewer.profile_id,
                "result": Projection::NeedsOperator,
                "reason": reason.message(),
                "reason_code": reason,
            })
            .to_string(),
        )?;
        tx.commit().map_err(board_io)?;
        Ok(true)
    }

    pub(crate) fn auto_review_policy_stamp(&self, project: &str) -> Result<String, BoardError> {
        Self::auto_review_policy_stamp_in(&*self.lock()?, project)
    }

    pub(crate) fn auto_review_policy_stamp_in(
        db: &Connection,
        project: &str,
    ) -> Result<String, BoardError> {
        Self::read_project_configuration(db, project)?;
        policy_stamp(db, project).map(|(stamp, _)| stamp)
    }

    /// Read-only preflight. Inference must use the input from the actual claim
    /// or confirm it is identical before making a request.
    #[cfg(test)]
    pub(crate) fn auto_review_input(
        &self,
        admission: &Admission,
    ) -> Result<Option<ReviewInput>, BoardError> {
        Ok(match self.preflight_auto_review(admission)? {
            Preflight::Ready(input) => Some(input),
            _ => None,
        })
    }

    /// Recheck the unconsumed claim and its exact evidence before inference.
    pub(crate) fn auto_review_claim_is_current(&self, claim: &Claim) -> Result<bool, BoardError> {
        let mut db = self.lock()?;
        let tx = db.transaction().map_err(board_io)?;
        Ok(live_claim(&tx, claim)?
            && review_checked(&tx, &claim.admission)?
                .is_some_and(|checked| checked.evidence == claim.evidence))
    }

    /// Reserve one reviewer turn for this finished attempt. Only this returned
    /// in-memory claim can finish it; reopening the board never resumes a turn.
    pub(crate) fn claim_auto_review(
        &self,
        admission: &Admission,
        reviewer_session: &Session,
    ) -> Result<Option<Claim>, BoardError> {
        self.claim_review(admission, reviewer_session, None, None)
    }

    pub(crate) fn claim_review(
        &self,
        admission: &Admission,
        reviewer_session: &Session,
        override_by: Option<&str>,
        retry: Option<(&str, &str)>,
    ) -> Result<Option<Claim>, BoardError> {
        if override_by.is_some() && !admission.manual {
            return Ok(None);
        }
        if !admission.accepts_session(reviewer_session) {
            return Ok(None);
        }
        let mut db = self.lock()?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        if review_consumed(&tx, admission, retry.map(|(id, _)| id))? {
            return Ok(None);
        }
        let Some(checked) = review_checked(&tx, admission)? else {
            return Ok(None);
        };
        if reviewer_session.created_at < checked.sealed.finished_at {
            return Ok(None);
        }
        // Under BEGIN IMMEDIATE, move the live slot to a fresh session.
        // Prior claims and outcomes remain in the append-only event history.
        let reserved = if let Some((previous, _)) = retry {
            if previous == reviewer_session.id {
                return Ok(None);
            }
            tx.execute(
                "UPDATE auto_review_claims SET session_id=?4, admission=?5, result=NULL
                 WHERE attempt_id=?1 AND session_id=?2 AND evidence=?3",
                params![
                    admission.attempt_id,
                    previous,
                    checked.evidence,
                    reviewer_session.id,
                    encode(admission)?
                ],
            )
        } else {
            tx.execute(
                "INSERT OR IGNORE INTO auto_review_claims
               (attempt_id, card_id, session_id, admission, evidence) VALUES (?1,?2,?3,?4,?5)",
                params![
                    admission.attempt_id,
                    admission.card_id,
                    reviewer_session.id,
                    encode(admission)?,
                    checked.evidence,
                ],
            )
        }
        .map_err(board_io)?;
        if reserved != 1 {
            return Ok(None);
        }
        let mut detail = json!({
            "attempt_id": admission.attempt_id,
            "candidate_revision": admission.candidate_revision,
            "reviewer_profile": admission.reviewer.profile_id,
            "reviewer_session": reviewer_session.id,
        });
        if let Some(actor) = override_by {
            detail["credential_override_by"] = json!(actor);
        }
        if let Some((previous, actor)) = retry {
            detail["retry_session_id"] = json!(previous);
            detail["retry_by"] = json!(actor);
        }
        Self::event(
            &tx,
            &admission.card_id,
            if admission.manual {
                "manual_review.claimed"
            } else {
                "auto_review.claimed"
            },
            &detail.to_string(),
        )?;
        tx.commit().map_err(board_io)?;
        Ok(Some(Claim {
            admission: admission.clone(),
            session_id: reviewer_session.id.clone(),
            evidence: checked.evidence,
            input: checked.input,
            inference_started: std::cell::Cell::new(false),
        }))
    }

    pub(crate) fn apply_auto_review(
        &self,
        claim: Claim,
        current: &Admission,
        reviewer_session: &Session,
        response: &str,
    ) -> Result<Projection, BoardError> {
        self.apply_review(claim, current, reviewer_session, response, None)
            .map(|(result, _)| result)
    }

    /// Consume the one-shot claim on inference failure without recording
    /// provider text, retrying, or changing the card phase.
    pub(crate) fn abandon_auto_review(&self, claim: Claim) -> Result<Projection, BoardError> {
        self.finish_failed_review(
            claim,
            "The reviewer session or binding could not be finalized.",
        )
    }

    /// Settle each review claim that has no result as needing the operator.
    /// Only call this while no thread or process can still hold a claim.
    /// Returns the card, the reviewer session and whether it was manual.
    pub(crate) fn settle_orphaned_reviews(
        &self,
    ) -> Result<Vec<(String, String, bool)>, BoardError> {
        let claims: Vec<(String, String, String)> = {
            let db = self.lock()?;
            let mut stmt = db
                .prepare(
                    "SELECT session_id, admission, evidence FROM auto_review_claims
                     WHERE result IS NULL",
                )
                .map_err(board_io)?;
            let rows = stmt
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
                .map_err(board_io)?;
            rows.collect::<Result<_, _>>().map_err(board_io)?
        };
        let mut settled = Vec::new();
        for (session, admission, evidence) in claims {
            let result = decode::<Admission>(&admission).and_then(|admission| {
                let mut db = self.lock()?;
                let tx = db
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(board_io)?;
                let current = matches!(
                    review_checked(&tx, &admission),
                    Ok(Some(checked)) if checked.evidence == evidence
                );
                finish(
                    &tx,
                    &admission,
                    &session,
                    if current {
                        Projection::NeedsOperator
                    } else {
                        Projection::Stale
                    },
                    None,
                    if admission.manual {
                        "The controller stopped during the manual review. The request may have run and was not retried."
                    } else {
                        "The controller stopped during the automatic review. The request may have run and was not retried."
                    },
                )?;
                tx.commit().map_err(board_io)?;
                Ok((admission.card_id, session.clone(), admission.manual))
            });
            match result {
                Ok(row) => settled.push(row),
                Err(error) => eprintln!("Could not settle review session {session}: {error}"),
            }
        }
        Ok(settled)
    }

    pub(crate) fn finish_failed_review(
        &self,
        claim: Claim,
        reason: &str,
    ) -> Result<Projection, BoardError> {
        let mut db = self.lock()?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        if !live_claim(&tx, &claim)? {
            return Ok(Projection::Stale);
        }
        let result = if review_checked(&tx, &claim.admission)?
            .is_some_and(|checked| checked.evidence == claim.evidence)
        {
            Projection::NeedsOperator
        } else {
            Projection::Stale
        };
        finish(
            &tx,
            &claim.admission,
            &claim.session_id,
            result,
            None,
            reason,
        )?;
        tx.commit().map_err(board_io)?;
        Ok(result)
    }

    /// Staged, read-only gate for an explicit operator review run. It reports
    /// one honest reason and never consumes the claim or changes the card.
    #[cfg(test)]
    pub(crate) fn manual_review_preflight(
        &self,
        admission: &Admission,
    ) -> Result<ManualPreflight, BoardError> {
        self.manual_review_gate(admission, None)
    }

    pub(crate) fn manual_review_gate(
        &self,
        admission: &Admission,
        retry: Option<&str>,
    ) -> Result<ManualPreflight, BoardError> {
        let mut db = self.lock()?;
        let tx = db.transaction().map_err(board_io)?;
        if review_consumed(&tx, admission, retry)? {
            return Ok(ManualPreflight::Blocked(ManualGate::AlreadyRecorded));
        }
        let card = Board::card_in(&tx, &admission.card_id)?;
        if card.status != CardStatus::Review {
            return Ok(ManualPreflight::Blocked(ManualGate::NotInReview));
        }
        if super::current_attempt(&tx, &admission.card_id)?.as_deref()
            != Some(admission.attempt_id.as_str())
        {
            return Ok(ManualPreflight::Blocked(ManualGate::Superseded));
        }
        let snapshot = match require_review(&tx, &card, Some(&admission.attempt_id)) {
            Ok(snapshot) => snapshot,
            Err(BoardError::ReviewConflict(_)) => {
                return Ok(ManualPreflight::Blocked(ManualGate::NotInReview));
            }
            Err(error) => return Err(error),
        };
        if snapshot.revision != admission.candidate_revision {
            return Ok(ManualPreflight::Blocked(ManualGate::RevisionChanged));
        }
        let Some(sealed) = manual_sealed(&tx, admission)? else {
            return Ok(ManualPreflight::Blocked(ManualGate::Ineligible));
        };
        Ok(match sealed.manual_review_input(&tx)? {
            Some(input) => ManualPreflight::Ready(input),
            None => ManualPreflight::Blocked(ManualGate::Evidence),
        })
    }

    /// Apply the manual reviewer's verdict under the exact claim, the current
    /// binding and the caller's expected publication policy. A changed policy,
    /// candidate or binding is stale and never issues an action.
    pub(crate) fn apply_review(
        &self,
        claim: Claim,
        current: &Admission,
        reviewer_session: &Session,
        response: &str,
        expected_policy: Option<Policy>,
    ) -> Result<(Projection, &'static str), BoardError> {
        let verdict = claim.input.parse_verdict(response).map(|mut verdict| {
            let redact = crate::traces::TraceStore::redact;
            verdict.rationale = redact(&verdict.rationale);
            verdict
                .findings
                .iter_mut()
                .for_each(|finding| *finding = redact(finding));
            verdict
        });
        let destination = {
            let project = self.project(&claim.admission.project_id)?;
            if project.git_url.is_some() && project.default_branch.is_some() {
                crate::forge::Destination::from_project(&project)
            } else {
                None
            }
        };
        // Git for an experiment card runs before the lock.
        let git = match &verdict {
            Ok(verdict) if verdict.decision == Decision::Approve => {
                crate::experiments::review_git(self, &claim.admission.card_id)
                    .map_err(BoardError::ReviewConflict)?
            }
            _ => None,
        };
        let mut db = self.lock()?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        if !live_claim(&tx, &claim)? {
            return Ok((Projection::Stale, "The claim is no longer live."));
        }
        if claim.admission.manual != expected_policy.is_some()
            || (expected_policy.is_some()
                && Some(super::publication_mode(&tx, &claim.admission.project_id)?)
                    != expected_policy)
        {
            let reason = "The publication policy changed before the decision was recorded.";
            finish(
                &tx,
                &claim.admission,
                &claim.session_id,
                Projection::Stale,
                None,
                reason,
            )?;
            tx.commit().map_err(board_io)?;
            return Ok((Projection::Stale, reason));
        }
        let checked = if claim.matches_session_identity(current, reviewer_session)
            && reviewer_session.status == SessionStatus::Completed
        {
            review_checked(&tx, current)?.filter(|checked| {
                checked.evidence == claim.evidence
                    && reviewer_session.created_at >= checked.sealed.finished_at
            })
        } else {
            None
        };
        let (projection, reason) = match (checked, &verdict) {
            (None, _) => (
                Projection::Stale,
                "The candidate or review binding changed.",
            ),
            (Some(_), Err(_)) => (
                Projection::NeedsOperator,
                "The reviewer did not return a valid verdict.",
            ),
            (Some(checked), Ok(verdict)) => project_verdict(
                &tx,
                checked.sealed,
                &claim,
                verdict,
                destination,
                git.as_ref(),
            )?,
        };
        finish(
            &tx,
            &claim.admission,
            &claim.session_id,
            projection,
            if projection == Projection::Stale {
                None
            } else {
                verdict.as_ref().ok()
            },
            reason,
        )?;
        tx.commit().map_err(board_io)?;
        Ok((projection, reason))
    }

    /// True while the exact manual candidate is still the current verified
    /// review candidate. Used to fence a manual claim or verdict.
    pub(crate) fn manual_review_candidate_current(
        &self,
        admission: &Admission,
    ) -> Result<bool, BoardError> {
        Ok(manual_checked(&*self.lock()?, admission)?.is_some())
    }

    /// Backfill a pre-Ready verdict only after revalidating the original
    /// evidence. A repeat pass, stale claim or stopped intent is a no-op.
    pub(crate) fn queue_pending_rework(&self, admission: &Admission) -> Result<(), BoardError> {
        let mut db = self.lock()?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let mut card = Self::card_in(&tx, &admission.card_id)?;
        if card.status == CardStatus::Review
            && !super::rework::settled_in(&tx, &admission.attempt_id)?
        {
            if let Some(snapshot) = rework_snapshot_in(&tx, admission)? {
                queue_changes(
                    &tx,
                    &mut card,
                    admission,
                    &snapshot.rationale,
                    &snapshot.findings,
                )?;
            }
        }
        tx.commit().map_err(board_io)
    }

    /// Inspect a pending rework intent without authorizing a new dispatch.
    /// Any consumer must atomically compare the same admission and source
    /// attempt with the like-identity replacement reservation.
    pub(crate) fn pending_auto_review_rework(
        &self,
        id: &str,
    ) -> Result<Option<Admission>, BoardError> {
        let db = self.lock()?;
        let Some(attempt) = super::current_attempt(&db, id)? else {
            return Ok(None);
        };
        let source =
            super::rework::retry_in(&db, id)?.map_or_else(|| attempt.clone(), |r| r.source);
        let saved: Option<(String, String)> = db
            .query_row(
                "SELECT admission, evidence FROM auto_review_claims
             WHERE card_id=?1 AND attempt_id=?2 AND result='\"rework_pending\"'",
                params![id, source],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(board_io)?;
        let Some((admission, evidence)) = saved else {
            return Ok(None);
        };
        let admission = decode(&admission)?;
        if review_checked(&db, &admission)?.is_some_and(|checked| checked.evidence == evidence)
            && !super::rework::settled_in(&db, &attempt)?
        {
            Ok(Some(admission))
        } else {
            Ok(None)
        }
    }
}

pub(super) fn rework_snapshot_in(
    db: &Connection,
    expected: &Admission,
) -> Result<Option<super::rework::Snapshot>, BoardError> {
    let saved: Option<(String, String, String, String)> = db
        .query_row(
            "SELECT admission,evidence,session_id,verdict FROM auto_review_claims
         WHERE card_id=?1 AND attempt_id=?2 AND result='\"rework_pending\"'",
            params![expected.card_id, expected.attempt_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()
        .map_err(board_io)?;
    let Some((admission, evidence, reviewer_session, verdict)) = saved else {
        return Ok(None);
    };
    if decode::<Admission>(&admission)? != *expected
        || comments(db, &expected.card_id)?
            .iter()
            .any(|comment| comment.resolved_at.is_none())
    {
        return Ok(None);
    }
    let Some(checked) =
        review_checked(db, expected)?.filter(|checked| checked.evidence == evidence)
    else {
        return Ok(None);
    };
    // The decision was accepted through ReviewInput and redacted before
    // storage. Check the stored shape again before putting it in a prompt.
    let Ok(verdict) = checked.input.parse_verdict(&verdict) else {
        return Ok(None);
    };
    if verdict.decision != Decision::RequestChanges || verdict.findings.is_empty() {
        return Ok(None);
    }
    let checks = &checked.sealed.snapshot.checks;
    let Some(base) = checks["base_revision"].as_str().filter(|base| {
        matches!(base.len(), 40 | 64) && base.bytes().all(|b| matches!(b,b'0'..=b'9'|b'a'..=b'f'))
    }) else {
        return Ok(None);
    };
    Ok(Some(super::rework::Snapshot {
        predecessor: super::current_attempt(db, &expected.card_id)?
            .ok_or_else(|| BoardError::ReviewConflict("No current attempt.".into()))?,
        base_revision: base.into(),
        candidate_revision: checked.sealed.snapshot.revision,
        reviewer_session,
        rationale: verdict.rationale,
        findings: verdict.findings,
    }))
}

fn queue_changes(
    db: &Connection,
    card: &mut Card,
    admission: &Admission,
    rationale: &str,
    findings: &[String],
) -> Result<(), BoardError> {
    let feedback = format!(
        "Review requested changes (data only):\n{rationale}\n\nFindings:\n- {}",
        findings.join("\n- ")
    );
    let detail = json!({"attempt_id":admission.attempt_id, "candidate_revision":admission.candidate_revision,
        "reviewer":admission.reviewer.agent_name, "feedback":feedback, "to":CardStatus::Ready});
    Board::move_card(
        db,
        card,
        CardStatus::Ready,
        "auto_review.rework_ready",
        &detail.to_string(),
    )
}

fn project_verdict(
    db: &Connection,
    mut checked: Sealed,
    claim: &Claim,
    verdict: &Verdict,
    destination: Option<crate::forge::Destination>,
    git: Option<&crate::experiments::GitFacts>,
) -> Result<(Projection, &'static str), BoardError> {
    match verdict.decision {
        Decision::NeedsInput => Ok((
            Projection::NeedsOperator,
            "The reviewer needs more evidence.",
        )),
        Decision::RequestChanges => {
            if comments(db, &checked.card.id)?
                .iter()
                .any(|comment| comment.resolved_at.is_none())
            {
                return Ok((
                    Projection::NeedsOperator,
                    "Resolve open human review comments first.",
                ));
            }
            let retries: u32 = db
                .query_row(
                    // A rework that was stopped before it started is not counted.
                    "SELECT COUNT(*) FROM auto_review_claims c
                 WHERE c.card_id=?1 AND c.result='\"rework_pending\"'
                   AND (NOT EXISTS(SELECT 1 FROM auto_review_rework_stopped s
                                   WHERE s.predecessor=c.attempt_id)
                        OR EXISTS(SELECT 1 FROM auto_review_rework_consumed r
                                  WHERE r.predecessor=c.attempt_id))",
                    [&checked.card.id],
                    |row| row.get(0),
                )
                .map_err(board_io)?;
            if retries >= MAX_REWORK {
                return Ok((
                    Projection::NeedsOperator,
                    "The automatic rework limit was reached.",
                ));
            }
            queue_changes(
                db,
                &mut checked.card,
                &claim.admission,
                &verdict.rationale,
                &verdict.findings,
            )?;
            Ok((Projection::ReworkPending, "The reviewer requested changes. The card returned to Ready with the review feedback."))
        }
        Decision::Approve => {
            let policy = checked.policy.effective_mode(None);
            if comments(db, &checked.card.id)?
                .iter()
                .any(|comment| comment.resolved_at.is_none())
            {
                return Ok((
                    Projection::NeedsOperator,
                    "Resolve open human review comments first.",
                ));
            }
            if !contract_allows_route(db, &checked.card, &checked.snapshot.checks, policy)? {
                return Ok((
                    Projection::NeedsOperator,
                    "A local completion check did not pass.",
                ));
            }
            if policy != Policy::PatchOnly && destination.is_none() {
                return Ok((
                    Projection::NeedsOperator,
                    "No explicit forge destination is available.",
                ));
            }
            if policy != Policy::PatchOnly && checked.network_forbidden {
                return Ok((
                    Projection::NeedsOperator,
                    "Project policy prohibits forge publication.",
                ));
            }
            // A refusal here must settle the claim, not leave it without a result.
            if crate::experiments::publication_binding(
                db,
                &checked.card.project_id,
                &checked.card.id,
                &checked.snapshot.revision,
                &checked.snapshot.checks,
                git,
                true,
            )
            .is_err()
            {
                return Ok((
                    Projection::NeedsOperator,
                    "The experiment does not permit publication of this candidate.",
                ));
            }
            let note = &verdict.rationale;
            let source = if claim.admission.manual {
                "Manual"
            } else {
                "Autonomous"
            };
            let detail = json!({
                "attempt_id": checked.snapshot.attempt,
                "candidate_revision": checked.snapshot.revision,
                "reviewer": format!("{source} reviewer ({})", claim.admission.reviewer.agent_name),
                "reviewer_profile": claim.admission.reviewer.profile_id,
                "reviewer_session": claim.session_id,
                "policy": policy.key(),
                "note": note,
            });
            route_approved(
                db,
                &mut checked.card,
                policy,
                &detail,
                note,
                &checked.snapshot,
                destination,
                None,
                git,
            )?;
            Ok((
                if policy == Policy::PatchOnly {
                    Projection::Done
                } else {
                    Projection::PublicationRequested
                },
                if claim.admission.manual {
                    "Reviewer sign-off recorded."
                } else {
                    "Autonomous sign-off recorded."
                },
            ))
        }
    }
}

#[cfg(test)]
mod tests;
