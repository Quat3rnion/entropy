use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CardStatus {
    Draft,
    Ready,
    Running,
    #[serde(rename = "plan_ready")]
    PlanReady,
    Paused,
    Blocked,
    Review,
    Done,
    Canceled,
    Triage,
    Todo,
    Archived,
}

impl CardStatus {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Ready => "ready",
            Self::Running => "running",
            Self::PlanReady => "plan_ready",
            Self::Paused => "paused",
            Self::Blocked => "blocked",
            Self::Review => "review",
            Self::Done => "done",
            Self::Canceled => "canceled",
            Self::Triage => "triage",
            Self::Todo => "todo",
            Self::Archived => "archived",
        }
    }

    pub(super) fn satisfies_dependency(self) -> bool {
        matches!(self, Self::Done | Self::Archived)
    }

    pub(crate) fn move_targets(self) -> &'static [Self] {
        use CardStatus::*;
        match self {
            Draft => &[Ready, Canceled, Archived],
            Paused => &[Ready],
            Ready => &[Running, Paused, Canceled],
            PlanReady => &[Canceled],
            Running => &[Blocked, Paused, Canceled, Review],
            Blocked => &[Ready, Archived],
            Review => &[Review],
            Done | Canceled => &[Archived],
            Triage | Todo => &[Canceled, Archived],
            Archived => &[],
        }
    }

    pub(super) fn can_block(self, active: bool) -> bool {
        !active
            && matches!(
                self,
                Self::Todo | Self::Ready | Self::Running | Self::Paused | Self::Review
            )
    }

    pub(super) fn can_unblock(self, active: bool) -> bool {
        self == Self::Blocked || (self == Self::Todo && active)
    }

    pub(super) fn can_complete(self, allow_running: bool) -> bool {
        self == Self::Review || (allow_running && self == Self::Running)
    }

    pub(super) fn can_specify(self) -> bool {
        self == Self::Triage
    }

    pub(super) fn can_request_changes(self) -> bool {
        self == Self::Review
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub created_at: DateTime<Utc>,
    #[serde(default)]
    pub directory: Option<String>,
    #[serde(default)]
    pub git_url: Option<String>,
    #[serde(default)]
    pub default_branch: Option<String>,
    /// Checkout-relative files or glob patterns for repository guidance.
    #[serde(default)]
    pub instructions: Vec<String>,
    /// Remote checkout on an SSH host. While it is set, `directory` is
    /// NULL: the controller holds no local path for this project and never
    /// stores a remote path in `directory`.
    #[serde(default)]
    pub ssh_location: Option<SshLocation>,
}

/// One remote checkout location. `profile_id` is an opaque reference to a
/// profile defined elsewhere; the board never resolves it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshLocation {
    pub profile_id: String,
    pub directory: String,
}

/// The checkout state one guarded transition was read against: the local
/// directory and the SSH remote the caller last saw. Both are compared
/// inside the transition transaction, so a stale simultaneous local/SSH
/// switch can never land. Paired with [`LocationTarget`] in
/// [`Board::transition_ssh_location`].
#[derive(Debug, Clone)]
pub struct LocationExpectation {
    /// The local `directory` the caller last saw; NULL while the project
    /// is enrolled on an SSH remote.
    pub directory: Option<String>,
    /// The SSH location the caller last saw; `None` expects no remote.
    pub ssh_location: Option<SshLocation>,
}

/// The new checkout state of a guarded transition.
#[derive(Debug, Clone)]
pub enum LocationTarget {
    /// Enroll the remote checkout; the local directory becomes NULL.
    Ssh(SshLocation),
    /// Clear the remote enrollment; no local directory is invented.
    Detach,
}

pub(crate) fn project_instructions(row: &rusqlite::Row<'_>) -> rusqlite::Result<Vec<String>> {
    row.get::<_, Option<String>>(6)?
        .map(|payload| serde_json::from_str(&payload).map_err(|_| rusqlite::Error::InvalidQuery))
        .transpose()
        .map(Option::unwrap_or_default)
}

pub(crate) fn project_ssh_location(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Option<SshLocation>> {
    row.get::<_, Option<String>>(7)?
        .map(|payload| serde_json::from_str(&payload).map_err(|_| rusqlite::Error::InvalidQuery))
        .transpose()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Card {
    pub id: String,
    pub project_id: String,
    #[serde(default = "crate::profiles::general_id")]
    pub owner_profile: String,
    pub title: String,
    pub body: String,
    pub status: CardStatus,
    pub priority: i32,
    pub dependencies: Vec<String>,
    pub created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<plan::CardPlan>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipe: Option<crate::recipes::RecipePin>,
}

/// Phase-level hints for the panel. Request handlers still validate locks,
/// dependencies, review and spending rules when they apply a move.
#[derive(Serialize)]
pub(crate) struct CardMoves {
    pub allowed_moves: &'static [CardStatus],
    pub allowed_actions: Vec<&'static str>,
}

impl CardMoves {
    pub(super) fn for_card(status: CardStatus, blocked_todo: bool) -> Self {
        use CardStatus::*;
        let targets = status.move_targets();
        let mut actions = Vec::new();
        // The display order is not the transition policy. Each action uses
        // the same phase check as its board operation.
        let has_move = |target| targets.contains(&target);
        let mut offer = |when, action| {
            if when {
                actions.push(action);
            }
        };
        offer(status.can_specify(), "specify");
        offer(status.can_request_changes(), "changes");
        offer(status == Review && has_move(Review), "reopen");
        offer(status == Running && has_move(Review), "review");
        offer(status.can_complete(true), "complete");
        offer(has_move(Paused), "pause");
        offer(status == Paused && has_move(Ready), "resume");
        offer(status.can_block(blocked_todo), "block");
        // Plan-ready cards already offer Cancel in the section picker and
        // plan UI, not in the workflow tab's phase action list.
        offer(status != PlanReady && has_move(Canceled), "cancel");
        offer(status.can_unblock(blocked_todo), "unblock");
        offer(status == Todo, "promote");
        offer(status == Draft && has_move(Ready), "ready");
        offer(has_move(Archived), "archive");
        Self {
            allowed_moves: targets,
            allowed_actions: actions,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attempt {
    pub id: String,
    pub card_id: String,
    pub reserved_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub seq: i64,
    pub at: DateTime<Utc>,
    pub card_id: String,
    pub kind: String,
    pub detail: String,
}

/// One bounded page of a project's event log for the activity feed (3.03).
/// `events` is always oldest first. `total` counts every event of the
/// project. `has_older` and `has_newer` state honestly whether events
/// exist outside the returned window; they never guess.
pub struct ActivityPage {
    pub events: Vec<Event>,
    pub total: i64,
    pub has_older: bool,
    pub has_newer: bool,
}

// Repeating the same kind and reason this many times requires triage.
pub(super) const BLOCK_RECURRENCE_LIMIT: u32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockKind {
    Dependency,
    NeedsInput,
    Capability,
    Transient,
    ProviderQuota,
    WaitingOnForge,
    WaitingOnModel,
    ForgeNeedsInput,
    WaitingOnChildren,
    SpendingLimit,
    SpendingLimitWithEdits,
}

impl BlockKind {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Dependency => "dependency",
            Self::NeedsInput => "needs_input",
            Self::Capability => "capability",
            Self::Transient => "transient",
            Self::ProviderQuota => "provider_quota",
            Self::WaitingOnForge => "waiting_on_forge",
            Self::WaitingOnModel => "waiting_on_model",
            Self::ForgeNeedsInput => "forge_needs_input",
            Self::WaitingOnChildren => "waiting_on_children",
            Self::SpendingLimit => "spending_limit",
            Self::SpendingLimitWithEdits => "spending_limit_with_edits",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Block {
    pub card_id: String,
    pub kind: BlockKind,
    pub reason: String,
    pub count: u32,
    pub source_phase: CardStatus,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoardError {
    NotFound(String),
    InvalidTransition { from: CardStatus, to: CardStatus },
    Cycle(String),
    AlreadyExists(String),
    RunningChild(String),
    MissingCompletionChecks(Vec<String>),
    InvalidCompletionMetadata(String),
    ReviewConflict(String),
    ReviewForbidden(String),
    PlanConflict(String),
    LocationConflict(String),
    ProjectBusy(String),
    Corrupt(String),
    Io(String),
}

impl fmt::Display for BoardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(id) => write!(f, "not found: {id}"),
            Self::InvalidTransition { from, to } => {
                let actions = CardMoves::for_card(*from, false);
                let moves = actions
                    .allowed_moves
                    .iter()
                    .map(|status| status.as_str())
                    .collect::<Vec<_>>();
                write!(f, "invalid transition {from:?} -> {to:?}. Allowed moves: {}. Use the matching Workflow or card action: {}.",
                    if moves.is_empty() { "none".into() } else { moves.join(", ") },
                    if actions.allowed_actions.is_empty() { "none".into() } else { actions.allowed_actions.join(", ") })
            }
            Self::Cycle(id) => write!(f, "dependency cycle at {id}"),
            Self::AlreadyExists(id) => write!(f, "already exists: {id}"),
            Self::RunningChild(id) => write!(f, "cannot link a running child: {id}"),
            Self::MissingCompletionChecks(checks) => {
                write!(
                    f,
                    "missing required completion checks: {}",
                    checks.join(", ")
                )
            }
            Self::InvalidCompletionMetadata(msg) => write!(f, "invalid completion metadata: {msg}"),
            Self::ReviewConflict(msg)
            | Self::ReviewForbidden(msg)
            | Self::PlanConflict(msg)
            | Self::LocationConflict(msg)
            | Self::ProjectBusy(msg) => f.write_str(msg),
            Self::Corrupt(msg) => write!(f, "corrupt board: {msg}"),
            Self::Io(msg) => write!(f, "board error: {msg}"),
        }
    }
}

impl std::error::Error for BoardError {}

/// The card event of an operator's stop of a card session.
pub(crate) const SESSION_STOPPED: &str = "card.session_stopped";
