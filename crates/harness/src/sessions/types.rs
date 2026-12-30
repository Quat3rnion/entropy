use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionStatus {
    Running,
    Waiting,
    Stopped,
    Completed,
    Failed,
    /// A turn ended without a trustworthy outcome. Never replay implicitly.
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InjectionKind {
    Steer,
    Queue,
    Stop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InjectionState {
    Pending,
    Delivered,
    Rejected,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Injection {
    pub id: String,
    pub session_id: String,
    pub kind: InjectionKind,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub state: InjectionState,
    pub created_at: DateTime<Utc>,
    pub delivered_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_index: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub parent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card_id: Option<String>,
    pub agent: String,
    pub project: String,
    #[serde(default = "crate::profiles::general_id")]
    pub profile_id: String,
    pub goal: String,
    /// Operator-visible name, set once by the naming model. Never overwrites
    /// `goal`, and absent for sessions saved before this field existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub status: SessionStatus,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

pub(super) const AUTO_REVIEW_ID_PREFIX: &str = "ses-review-";

/// A stable exclusive continuation of a paged session search: the last
/// `(updated_at, id)` of the previous page. The next page holds only rows that
/// sort strictly after this pair in `updated_at DESC, id DESC` order, so equal
/// timestamps and new arrivals neither repeat nor skip a row.
#[derive(Debug, Clone)]
pub struct SessionSearchCursor {
    pub at: DateTime<Utc>,
    pub id: String,
}

impl SessionSearchCursor {
    /// Parses the `updated_at|id` form the search API hands back to clients.
    pub fn parse(raw: &str) -> Option<Self> {
        let (at, id) = raw.split_once('|')?;
        if at.is_empty() || id.is_empty() {
            return None;
        }
        Some(Self {
            at: at.parse().ok()?,
            id: id.to_owned(),
        })
    }
}

/// One bounded page of search results: `limit` rows, continued exclusively
/// after `before` when a previous page exists.
#[derive(Debug, Clone)]
pub struct SessionSearchPage {
    pub limit: usize,
    pub before: Option<SessionSearchCursor>,
}

/// Grouped session activity for one project, read by the project summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectActivity {
    pub project: String,
    /// Sessions currently running or waiting.
    pub active: usize,
    /// Newest `updated_at` across the project's sessions, if any exist.
    pub last_activity: Option<DateTime<Utc>>,
}

/// One recorded compaction of a session, from its transcript notice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Compaction {
    pub id: String,
    pub at: DateTime<Utc>,
    pub before_tokens: u64,
    pub after_tokens: u64,
}

/// The compactions of one run of a card, with those of its subagents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RunCompactions {
    pub session_id: String,
    pub started_at: DateTime<Utc>,
    pub count: u64,
}

/// The compactions of all runs of a card, oldest run first. Runs without a
/// compaction are absent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct CardCompactions {
    pub total: u64,
    pub runs: Vec<RunCompactions>,
}

/// Compactions per card and run in one project. A subagent session counts in
/// the run at the top of its parent chain. The partial index
/// `transcript_notices` keeps ordinary transcript rows out of the read.
pub(super) const CARD_COMPACTIONS: &str = "WITH RECURSIVE counts(id, n) AS (
        SELECT session_id, count(*) FROM transcript
        WHERE role = 'harness_notice' AND rewind_id IS NULL
          AND CASE WHEN json_valid(text) THEN json_extract(text, '$.kind') = 'compaction' ELSE 0 END
        GROUP BY session_id
    ), chain(card, id, parent, started, n) AS (
        SELECT c.card_id, s.id, s.parent_id, s.created_at, k.n
        FROM counts k JOIN sessions s ON s.id = k.id
        JOIN card_sessions c ON c.session_id = k.id WHERE s.project = ?1
        UNION ALL
        SELECT chain.card, s.id, s.parent_id, s.created_at, chain.n
        FROM chain JOIN sessions s ON s.id = chain.parent
    )
    SELECT card, id, started, sum(n) FROM chain WHERE parent IS NULL
    GROUP BY card, id ORDER BY started, id";

pub(crate) const AUTO_REVIEW_READ_ONLY: &str = "Automatic review sessions are read-only.";

impl Session {
    pub(crate) fn is_auto_review(&self) -> bool {
        is_auto_review_id(&self.id)
    }
}

pub(super) fn is_auto_review_id(id: &str) -> bool {
    id.starts_with(AUTO_REVIEW_ID_PREFIX)
}

pub(super) fn require_operator_session(id: &str) -> Result<(), SessionError> {
    if is_auto_review_id(id) {
        return Err(SessionError::Io(AUTO_REVIEW_READ_ONLY.into()));
    }
    Ok(())
}

pub(super) enum NewSession<'a> {
    Chat,
    AutoReview,
    Card(&'a str),
    Child {
        parent: &'a str,
        card: Option<&'a str>,
        call_id: &'a str,
        description: &'a str,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptEntry {
    pub index: i64,
    pub at: DateTime<Utc>,
    pub role: String,
    pub text: String,
    pub reverted: bool,
    pub redoable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionError {
    NotFound(String),
    Stopped(String),
    Io(String),
}

/// The durable part of a stop has committed. `cleanup_error` reports a
/// failed resource release: the stop stays visible, cleanup stays
/// recoverable, and nothing repeats the stop or replays unknown work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StopReport {
    pub cleanup_error: Option<String>,
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(id) => write!(f, "no session {id}"),
            Self::Stopped(id) => write!(f, "session {id} is stopped"),
            Self::Io(msg) => write!(f, "session error: {msg}"),
        }
    }
}
impl std::error::Error for SessionError {}

impl<'a> NewSession<'a> {
    // Public session creation always uses the normal namespace. Only the
    // controller's reviewer creation path selects the reserved namespace.
    pub(super) fn new_id(&self) -> String {
        let prefix = match self {
            Self::AutoReview => AUTO_REVIEW_ID_PREFIX,
            _ => "ses-",
        };
        format!("{prefix}{}", Uuid::new_v4())
    }

    pub(super) fn links(&self) -> (Option<(&'a str, &'a str, &'a str)>, Option<&'a str>) {
        match *self {
            Self::Child {
                parent,
                card,
                call_id,
                description,
            } => (Some((parent, call_id, description)), card),
            Self::Card(card) => (None, Some(card)),
            Self::Chat | Self::AutoReview => (None, None),
        }
    }
}
