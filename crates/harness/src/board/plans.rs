//! Ultra-plan mode (card t_91ba88ec): the plan-artifact store and its review
//! state machine. The artifact lives in the board database so a later slice
//! can create cards transactionally with the approve transition.
//!
//! Storage follows the knowledge KV + content-hash revision pattern
//! (crate::knowledge): structured content is JSON, and `revision` is a SHA-256
//! content hash that every mutation checks optimistically. Transitions follow
//! the card-plan state machine (crate::board::plan): one IMMEDIATE
//! transaction per change, stale revisions refused, decisions recorded with a
//! reviewer.

use super::{board_io, Board, BoardError};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// The lifecycle of a plan artifact. `drafting` is the only state a draft run
/// may write from; `approved` is terminal for now (card generation attaches
/// to it in a later slice).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanState {
    Drafting,
    ReadyForReview,
    Approved,
    Rejected,
    RevisionRequested,
}

impl PlanState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Drafting => "drafting",
            Self::ReadyForReview => "ready_for_review",
            Self::Approved => "approved",
            Self::Rejected => "rejected",
            Self::RevisionRequested => "revision_requested",
        }
    }

    fn parse(value: &str) -> Result<Self, BoardError> {
        match value {
            "drafting" => Ok(Self::Drafting),
            "ready_for_review" => Ok(Self::ReadyForReview),
            "approved" => Ok(Self::Approved),
            "rejected" => Ok(Self::Rejected),
            "revision_requested" => Ok(Self::RevisionRequested),
            other => Err(BoardError::Corrupt(format!("unknown plan state {other}"))),
        }
    }
}

/// Structured sections of the deliverable. A slice-1 draft leaves them empty;
/// later swarm roles fill them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sections {
    pub research_refs: Vec<String>,
    pub stats: Vec<String>,
    pub acceptance_criteria: Vec<String>,
}

/// One planned work step. Stored, never turned into a card in slice 1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanStep {
    pub id: String,
    pub title: String,
    pub description: String,
    pub deps: Vec<String>,
}

/// How one draft run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DraftOutcome {
    Completed,
    Failed,
    StoppedAtCostCeiling,
}

/// Durable evidence of one draft run: the run card and session that produced
/// it, the model used, and how it ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftRun {
    pub card: String,
    pub session: String,
    pub model: String,
    /// The swarm role the run performed. `None` for runs recorded before the
    /// swarm slice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    pub outcome: DraftOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Set when the run used a model without a price on record: the usage is
    /// tracked, but it does not count toward the run's dollar ceiling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    pub at: DateTime<Utc>,
}

/// One operator-defined extra role launched with a draft. The four built-in
/// roles (builder, critic, acceptance, researcher) are code and are not
/// stored; the coordinating planner is not a role choice. The roster records
/// the extras so a later revision can re-run a role the feedback names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanRole {
    pub name: String,
    pub prompt: String,
    /// The stored agent identity the role runs as.
    pub agent: String,
}

/// The merged deliverable of a completed swarm draft, with one evidence run
/// per role and the aggregated spend of the whole launch.
pub struct DraftCompletion {
    pub markdown: String,
    pub sections: Sections,
    pub steps: Vec<PlanStep>,
    pub runs: Vec<DraftRun>,
    pub spend: SpendSnapshot,
}

/// The most recent review decision. The reviewer always comes from the
/// authenticated operator, never from a request body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewDecision {
    pub action: ReviewAction,
    pub reviewer: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rationale: Option<String>,
    /// The content revision the decision was made against.
    pub revision: String,
    pub at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewAction {
    Approve,
    Reject,
    RequestRevision,
}

/// A spend snapshot of the latest draft run, priced like Stats.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct SpendSnapshot {
    pub known_usd: f64,
    pub priced_calls: u64,
    pub unpriced_calls: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanArtifact {
    pub id: String,
    pub project_id: String,
    pub title: String,
    pub source_prompt: String,
    /// The deliverable document.
    pub markdown: String,
    /// SHA-256 content hash of (title, markdown).
    pub revision: String,
    pub state: PlanState,
    pub sections: Sections,
    pub steps: Vec<PlanStep>,
    /// The operator-defined extra roles of the most recent full draft.
    pub roles: Vec<PlanRole>,
    pub provenance: Vec<DraftRun>,
    pub review: Option<ReviewDecision>,
    pub cost_ceiling_usd: Option<f64>,
    pub spend: Option<SpendSnapshot>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// An operator review decision requested by the API.
#[derive(Debug, Clone)]
pub enum ReviewChange {
    Approve(Option<String>),
    Reject(String),
    RequestRevision(String),
}

pub(super) fn initialize(conn: &Connection) -> Result<(), BoardError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS plan_artifacts (
             id TEXT PRIMARY KEY,
             project_id TEXT NOT NULL,
             title TEXT NOT NULL,
             source_prompt TEXT NOT NULL,
             markdown TEXT NOT NULL,
             revision TEXT NOT NULL,
             state TEXT NOT NULL,
             sections TEXT NOT NULL CHECK (json_valid(sections)),
             steps TEXT NOT NULL CHECK (json_valid(steps)),
             roles TEXT NOT NULL DEFAULT '[]',
             provenance TEXT NOT NULL CHECK (json_valid(provenance)),
             review TEXT,
             cost_ceiling_usd REAL,
             spend TEXT,
             created_at TEXT NOT NULL,
             updated_at TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS plan_artifacts_project
             ON plan_artifacts (project_id, state);",
    )
    .map_err(board_io)?;
    // Databases created before the swarm slice predate the roles column.
    // Keep them readable; a fresh database already has the column.
    let _ = conn.execute(
        "ALTER TABLE plan_artifacts ADD COLUMN roles TEXT NOT NULL DEFAULT '[]'",
        [],
    );
    Ok(())
}

fn content_digest(content: impl Serialize) -> Result<String, BoardError> {
    let bytes = serde_json::to_vec(&content).map_err(|e| BoardError::Corrupt(e.to_string()))?;
    Ok(Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn json_column<T: Serialize>(value: &T) -> Result<String, BoardError> {
    serde_json::to_string(value).map_err(|e| BoardError::Corrupt(e.to_string()))
}

fn parse_json<T: serde::de::DeserializeOwned>(text: &str) -> Result<T, BoardError> {
    serde_json::from_str(text).map_err(|e| BoardError::Corrupt(e.to_string()))
}

fn parse_optional_json<T: serde::de::DeserializeOwned>(
    value: Option<String>,
) -> Result<Option<T>, BoardError> {
    value.map(|text| parse_json(&text)).transpose()
}

/// Raw column values, still in the rusqlite error domain.
struct RawPlan {
    id: String,
    project_id: String,
    title: String,
    source_prompt: String,
    markdown: String,
    revision: String,
    state: String,
    sections: String,
    steps: String,
    roles: String,
    provenance: String,
    review: Option<String>,
    cost_ceiling_usd: Option<f64>,
    spend: Option<String>,
    created_at: String,
    updated_at: String,
}

fn read_row(row: &rusqlite::Row<'_>) -> Result<RawPlan, rusqlite::Error> {
    Ok(RawPlan {
        id: row.get(0)?,
        project_id: row.get(1)?,
        title: row.get(2)?,
        source_prompt: row.get(3)?,
        markdown: row.get(4)?,
        revision: row.get(5)?,
        state: row.get(6)?,
        sections: row.get(7)?,
        steps: row.get(8)?,
        roles: row.get(9)?,
        provenance: row.get(10)?,
        review: row.get(11)?,
        cost_ceiling_usd: row.get(12)?,
        spend: row.get(13)?,
        created_at: row.get(14)?,
        updated_at: row.get(15)?,
    })
}

fn timestamp(value: &str) -> Result<DateTime<Utc>, BoardError> {
    DateTime::parse_from_rfc3339(value)
        .map(|at| at.with_timezone(&Utc))
        .map_err(|e| BoardError::Corrupt(e.to_string()))
}

impl RawPlan {
    fn into_artifact(self) -> Result<PlanArtifact, BoardError> {
        Ok(PlanArtifact {
            id: self.id,
            project_id: self.project_id,
            title: self.title,
            source_prompt: self.source_prompt,
            markdown: self.markdown,
            revision: self.revision,
            state: PlanState::parse(&self.state)?,
            sections: parse_json(&self.sections)?,
            steps: parse_json(&self.steps)?,
            roles: parse_json(&self.roles)?,
            provenance: parse_json(&self.provenance)?,
            review: parse_optional_json(self.review)?,
            cost_ceiling_usd: self.cost_ceiling_usd,
            spend: parse_optional_json(self.spend)?,
            created_at: timestamp(&self.created_at)?,
            updated_at: timestamp(&self.updated_at)?,
        })
    }
}

const COLUMNS: &str = "id, project_id, title, source_prompt, markdown, revision, state,
    sections, steps, roles, provenance, review, cost_ceiling_usd, spend, created_at,
    updated_at";

fn save(conn: &Connection, plan: &PlanArtifact) -> Result<(), BoardError> {
    conn.execute(
        &format!(
            "INSERT INTO plan_artifacts ({COLUMNS})
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)
             ON CONFLICT (id) DO UPDATE SET
                 title=excluded.title, source_prompt=excluded.source_prompt,
                 markdown=excluded.markdown, revision=excluded.revision,
                 state=excluded.state, sections=excluded.sections,
                 steps=excluded.steps, roles=excluded.roles,
                 provenance=excluded.provenance,
                 review=excluded.review, cost_ceiling_usd=excluded.cost_ceiling_usd,
                 spend=excluded.spend, updated_at=excluded.updated_at"
        ),
        params![
            plan.id,
            plan.project_id,
            plan.title,
            plan.source_prompt,
            plan.markdown,
            plan.revision,
            plan.state.as_str(),
            json_column(&plan.sections)?,
            json_column(&plan.steps)?,
            json_column(&plan.roles)?,
            json_column(&plan.provenance)?,
            plan.review.as_ref().map(json_column).transpose()?,
            plan.cost_ceiling_usd,
            plan.spend.as_ref().map(json_column).transpose()?,
            plan.created_at.to_rfc3339(),
            plan.updated_at.to_rfc3339(),
        ],
    )
    .map_err(board_io)?;
    Ok(())
}

fn load(conn: &Connection, id: &str) -> Result<Option<PlanArtifact>, BoardError> {
    conn.query_row(
        &format!("SELECT {COLUMNS} FROM plan_artifacts WHERE id = ?1"),
        [id],
        read_row,
    )
    .optional()
    .map_err(board_io)?
    .map(RawPlan::into_artifact)
    .transpose()
}

fn require(conn: &Connection, id: &str) -> Result<PlanArtifact, BoardError> {
    load(conn, id)?.ok_or_else(|| BoardError::NotFound(format!("plan artifact {id}")))
}

fn conflict(message: &str) -> BoardError {
    BoardError::PlanConflict(format!("{message} Reload the plan and try again."))
}

fn check_comment(comment: &str, required: bool) -> Result<(), BoardError> {
    let comment = comment.trim();
    if comment.is_empty() {
        return if required {
            Err(BoardError::Io(
                "Give a reason of 1 to 2048 bytes for this decision.".into(),
            ))
        } else {
            Ok(())
        };
    }
    if comment.len() > 2048 || comment.contains('\0') {
        return Err(BoardError::Io(
            "Use at most 2048 bytes without NUL for a decision comment.".into(),
        ));
    }
    Ok(())
}

impl Board {
    /// Create a plan artifact. It starts in `drafting` with no content; the
    /// revision is the content hash of the empty deliverable.
    pub fn create_plan_artifact(
        &self,
        project: &str,
        title: &str,
        source_prompt: &str,
        cost_ceiling_usd: Option<f64>,
    ) -> Result<PlanArtifact, BoardError> {
        let title = title.trim();
        let source_prompt = source_prompt.trim();
        if title.is_empty() || title.len() > 512 || title.contains('\0') {
            return Err(BoardError::Io(
                "Give a plan title of 1 to 512 bytes.".into(),
            ));
        }
        if source_prompt.is_empty() || source_prompt.len() > 65_536 || source_prompt.contains('\0')
        {
            return Err(BoardError::Io(
                "Give a source prompt of 1 to 65536 bytes.".into(),
            ));
        }
        if let Err(err) = crate::spending::valid(cost_ceiling_usd) {
            return Err(BoardError::Io(err));
        }
        let now = Utc::now();
        let plan = PlanArtifact {
            id: Uuid::new_v4().to_string(),
            project_id: project.into(),
            title: title.into(),
            source_prompt: source_prompt.into(),
            markdown: String::new(),
            revision: content_digest((title, ""))?,
            state: PlanState::Drafting,
            sections: Sections::default(),
            steps: Vec::new(),
            roles: Vec::new(),
            provenance: Vec::new(),
            review: None,
            cost_ceiling_usd,
            spend: None,
            created_at: now,
            updated_at: now,
        };
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        save(&tx, &plan)?;
        tx.commit().map_err(board_io)?;
        Ok(plan)
    }

    pub fn plan_artifact(&self, id: &str) -> Result<Option<PlanArtifact>, BoardError> {
        let conn = self.lock()?;
        load(&conn, id)
    }

    pub fn plan_artifacts(&self, project: &str) -> Result<Vec<PlanArtifact>, BoardError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {COLUMNS} FROM plan_artifacts WHERE project_id = ?1
                 ORDER BY created_at, id"
            ))
            .map_err(board_io)?;
        let rows = stmt.query_map([project], read_row).map_err(board_io)?;
        let mut plans = Vec::new();
        for row in rows {
            plans.push(row.map_err(board_io)?.into_artifact()?);
        }
        Ok(plans)
    }

    /// Edit the deliverable while it waits for review. The revision is the
    /// content hash of the new document; a stale revision is refused.
    pub fn edit_plan_markdown(
        &self,
        id: &str,
        markdown: &str,
        expected_revision: &str,
    ) -> Result<PlanArtifact, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let mut plan = require(&tx, id)?;
        if plan.revision != expected_revision {
            return Err(conflict("The plan revision is stale."));
        }
        if plan.state != PlanState::ReadyForReview {
            return Err(conflict("Only a plan ready for review can be edited."));
        }
        if plan.markdown != markdown {
            plan.revision = content_digest((&plan.title, markdown))?;
            plan.markdown = markdown.into();
            plan.updated_at = Utc::now();
            save(&tx, &plan)?;
        }
        tx.commit().map_err(board_io)?;
        Ok(plan)
    }

    /// Record the intent to draft before any model call. Allowed from the
    /// initial `drafting` state and from both post-decision states, so a
    /// revision loop re-runs the draft with a fresh run. `roles` replaces the
    /// stored extra-role roster on a full draft; `None` keeps the roster a
    /// revision reuses.
    pub fn begin_plan_draft(
        &self,
        id: &str,
        roles: Option<&[PlanRole]>,
    ) -> Result<PlanArtifact, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let mut plan = require(&tx, id)?;
        if !matches!(
            plan.state,
            PlanState::Drafting | PlanState::RevisionRequested | PlanState::Rejected
        ) {
            return Err(conflict("This plan is not waiting for a draft."));
        }
        plan.state = PlanState::Drafting;
        if let Some(roles) = roles {
            plan.roles = roles.to_vec();
        }
        plan.updated_at = Utc::now();
        save(&tx, &plan)?;
        tx.commit().map_err(board_io)?;
        Ok(plan)
    }

    /// A completed swarm draft: the merged deliverable, its sections and
    /// steps, and one evidence run per role. Requires the `drafting` state so
    /// a stale run cannot overwrite a decided plan.
    pub fn complete_plan_draft(
        &self,
        id: &str,
        completion: DraftCompletion,
    ) -> Result<PlanArtifact, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let mut plan = require(&tx, id)?;
        if plan.state != PlanState::Drafting {
            return Err(conflict(
                "The plan is no longer drafting; this draft was not recorded.",
            ));
        }
        plan.revision = content_digest((&plan.title, &completion.markdown))?;
        plan.markdown = completion.markdown;
        plan.sections = completion.sections;
        plan.steps = completion.steps;
        plan.state = PlanState::ReadyForReview;
        plan.provenance.extend(completion.runs);
        plan.spend = Some(completion.spend);
        plan.updated_at = Utc::now();
        save(&tx, &plan)?;
        tx.commit().map_err(board_io)?;
        Ok(plan)
    }

    /// A draft that did not produce a deliverable. The plan stays in
    /// `drafting` and every role run is recorded as provenance.
    pub fn fail_plan_draft(
        &self,
        id: &str,
        runs: Vec<DraftRun>,
        spend: SpendSnapshot,
    ) -> Result<PlanArtifact, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let mut plan = require(&tx, id)?;
        if plan.state != PlanState::Drafting {
            return Err(conflict(
                "The plan is no longer drafting; this draft was not recorded.",
            ));
        }
        plan.provenance.extend(runs);
        plan.spend = Some(spend);
        plan.updated_at = Utc::now();
        save(&tx, &plan)?;
        tx.commit().map_err(board_io)?;
        Ok(plan)
    }

    /// An operator decision against the current revision. Only
    /// `ready_for_review` content is decidable, and the reviewer is supplied
    /// by the caller from the authenticated principal.
    pub fn review_plan_artifact(
        &self,
        id: &str,
        expected_revision: &str,
        change: ReviewChange,
        reviewer: &str,
    ) -> Result<PlanArtifact, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let mut plan = require(&tx, id)?;
        if plan.revision != expected_revision {
            return Err(conflict("The plan revision is stale."));
        }
        if plan.state != PlanState::ReadyForReview {
            return Err(conflict("Only a plan ready for review can be decided."));
        }
        let (action, rationale) = match change {
            ReviewChange::Approve(comment) => {
                let comment = comment.as_deref().map(str::trim).filter(|c| !c.is_empty());
                if let Some(comment) = comment {
                    check_comment(comment, false)?;
                }
                (ReviewAction::Approve, comment.map(str::to_owned))
            }
            ReviewChange::Reject(comment) => {
                check_comment(&comment, true)?;
                (ReviewAction::Reject, Some(comment.trim().into()))
            }
            ReviewChange::RequestRevision(comment) => {
                check_comment(&comment, true)?;
                (ReviewAction::RequestRevision, Some(comment.trim().into()))
            }
        };
        plan.state = match action {
            ReviewAction::Approve => PlanState::Approved,
            ReviewAction::Reject => PlanState::Rejected,
            ReviewAction::RequestRevision => PlanState::RevisionRequested,
        };
        plan.review = Some(ReviewDecision {
            action,
            reviewer: reviewer.into(),
            rationale,
            revision: plan.revision.clone(),
            at: Utc::now(),
        });
        plan.updated_at = Utc::now();
        save(&tx, &plan)?;
        tx.commit().map_err(board_io)?;
        Ok(plan)
    }
}
