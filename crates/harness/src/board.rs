//! Persistent board: projects, cards, dependency edges, attempts and an
//! ordered event history. Creating or inspecting a card never dispatches it.

use crate::types::scratch_root;
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, Weak};
use uuid::Uuid;

pub(crate) mod agent_writes;
pub(crate) mod auto_retry;
pub(crate) mod auto_triage;
pub(crate) mod best_of;
mod build_logs;
mod delegation;
mod operator_moves;
pub mod plan;
pub mod plans;
mod publication;
mod recipe_runs;
pub(crate) mod review;
pub(crate) mod run_binding;
mod specialists;
mod spending;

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

    fn satisfies_dependency(self) -> bool {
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

    fn can_block(self, active: bool) -> bool {
        !active
            && matches!(
                self,
                Self::Todo | Self::Ready | Self::Running | Self::Paused | Self::Review
            )
    }

    fn can_unblock(self, active: bool) -> bool {
        self == Self::Blocked || (self == Self::Todo && active)
    }

    fn can_complete(self, allow_running: bool) -> bool {
        self == Self::Review || (allow_running && self == Self::Running)
    }

    fn can_specify(self) -> bool {
        self == Self::Triage
    }

    fn can_request_changes(self) -> bool {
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

fn project_instructions(row: &rusqlite::Row<'_>) -> rusqlite::Result<Vec<String>> {
    row.get::<_, Option<String>>(6)?
        .map(|payload| serde_json::from_str(&payload).map_err(|_| rusqlite::Error::InvalidQuery))
        .transpose()
        .map(Option::unwrap_or_default)
}

fn project_ssh_location(row: &rusqlite::Row<'_>) -> rusqlite::Result<Option<SshLocation>> {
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
    fn for_card(status: CardStatus, blocked_todo: bool) -> Self {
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

#[cfg(test)]
mod move_hint_tests {
    use super::*;
    use crate::{controller::Controller, server::Api};
    use serde_json::{json, Map, Value};
    use std::sync::Arc;

    #[test]
    fn workflow_hints_match_the_phase_transitions() {
        use CardStatus::*;
        let statuses = [
            Draft, Ready, Running, PlanReady, Paused, Blocked, Review, Done, Canceled, Triage,
            Todo, Archived,
        ];
        let controller =
            Arc::new(Controller::open_fixture(&Controller::scratch("card-moves"), 1).unwrap());
        let api = Api::new(controller.clone());
        let board = &controller.board;
        let project = board.create_project("move hint parity").unwrap();
        let card = board.create_card(&project.id, "card", "", 0, &[]).unwrap();
        let view = |id: &str| {
            let (status, body) = api.handle("GET", &format!("/api/cards/{id}"), "");
            assert_eq!(status, 200, "{body}");
            serde_json::from_str::<Value>(&body).unwrap()
        };
        let mut fixture = Map::new();
        for from in statuses {
            for to in statuses {
                let mut setup = card.clone();
                setup.status = from;
                Board::save(&*board.lock().unwrap(), &setup).unwrap();
                let report = view(&card.id);
                let accepted = report["allowed_moves"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(to));
                assert_eq!(
                    accepted,
                    board.transition(&card.id, to, "card.moved").is_ok(),
                    "{from:?} -> {to:?}"
                );
                fixture.insert(from.as_str().into(), json!({
                    "status": from, "allowed_moves": report["allowed_moves"], "allowed_actions": report["allowed_actions"],
                }));
            }
        }

        let parent = board
            .create_card(&project.id, "open parent", "", 0, &[])
            .unwrap();
        let mut waiting = card;
        waiting.status = Todo;
        Board::save(&*board.lock().unwrap(), &waiting).unwrap();
        board.add_dependency(&waiting.id, &parent.id).unwrap();
        assert_eq!(
            board
                .block_card(&waiting.id, BlockKind::Dependency, "wait for parent")
                .unwrap()
                .status,
            Todo
        );
        let report = view(&waiting.id);
        assert_eq!(
            report["allowed_actions"],
            json!(["cancel", "unblock", "promote", "archive"])
        );
        assert!(board.unblock_card(&waiting.id).is_ok());
        fixture.insert("blocked_todo".into(), json!({
            "status": Todo, "allowed_moves": report["allowed_moves"], "allowed_actions": report["allowed_actions"],
        }));

        let mut fixture = Value::Object(fixture);
        fixture.sort_all_objects();
        if std::env::var("ENTROPY_GENERATE_PANEL").as_deref() == Ok("1") {
            crate::contract_output::write(
                "controller-card-moves.json",
                &format!("{}\n", serde_json::to_string_pretty(&fixture).unwrap()),
            )
            .unwrap();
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
const BLOCK_RECURRENCE_LIMIT: u32 = 2;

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
    fn as_str(self) -> &'static str {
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

/// A board backed by one SQLite database. Every lifecycle change writes its
/// card row and an event in the same transaction, so event order is durable.
#[derive(Debug)]
pub struct Board {
    conn: Mutex<Connection>,
    project_locations: Mutex<()>,
    child_sessions: OnceLock<Weak<crate::sessions::SessionRegistry>>,
    pub(crate) formatter_notices: crate::formatters::MissingNotices,
}

thread_local! {
    // MutexGuard cannot move between threads. The borrow keeps each board
    // at a stable address until its guard is dropped.
    static HELD_BOARDS: std::cell::RefCell<Vec<*const Board>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Exclusive board access. Drop this guard before calling another board method.
#[derive(Debug)]
pub struct BoardConnection<'a> {
    board: &'a Board,
    guard: std::sync::MutexGuard<'a, Connection>,
}

impl std::ops::Deref for BoardConnection<'_> {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        &self.guard
    }
}

impl std::ops::DerefMut for BoardConnection<'_> {
    fn deref_mut(&mut self) -> &mut Connection {
        &mut self.guard
    }
}

impl Drop for BoardConnection<'_> {
    fn drop(&mut self) {
        let _ = HELD_BOARDS.try_with(|held| {
            held.borrow_mut()
                .retain(|&ptr| !std::ptr::eq(ptr, self.board));
        });
    }
}

/// Every dispatch decision input for one project, captured in one
/// transaction (audit 1.12 follow-up, t_250a2649). A read-only board
/// projection is evaluated from this snapshot alone, so no decision can
/// mix two board states and the read writes nothing.
pub(crate) struct DispatchSnapshot {
    pub(crate) cards: Vec<Card>,
    pub(crate) active_slots: usize,
    pub(crate) awaiting_autonomous: HashSet<String>,
    pub(crate) best_of_active: HashSet<String>,
    pub(crate) running_attempts: HashSet<String>,
    pub(crate) pending_children: HashMap<String, Vec<String>>,
}

type ProjectConfiguration = (
    Vec<String>,
    crate::sandbox::ProjectSettings,
    crate::formatters::Settings,
);

impl Board {
    pub fn open_in_memory() -> Result<Self, BoardError> {
        Self::open(Path::new(":memory:"))
    }

    pub fn open(path: &Path) -> Result<Self, BoardError> {
        let conn = Connection::open(path).map_err(|e| BoardError::Io(e.to_string()))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA busy_timeout=5000;
             CREATE TABLE IF NOT EXISTS projects (
                 id TEXT PRIMARY KEY, name TEXT NOT NULL, created_at TEXT NOT NULL,
                 directory TEXT, git_url TEXT, default_branch TEXT, instructions TEXT
             );
             CREATE TABLE IF NOT EXISTS cards (
                 id TEXT PRIMARY KEY,
                 project_id TEXT NOT NULL,
                 status TEXT NOT NULL,
                 priority INTEGER NOT NULL,
                 created_at TEXT NOT NULL,
                 payload TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS deps (
                 card_id TEXT NOT NULL, dep_id TEXT NOT NULL,
                 PRIMARY KEY (card_id, dep_id)
             );
             CREATE TABLE IF NOT EXISTS attempts (
                 id TEXT PRIMARY KEY, card_id TEXT NOT NULL,
                 status TEXT NOT NULL, payload TEXT NOT NULL
             );
              CREATE TABLE IF NOT EXISTS events (
                 seq INTEGER PRIMARY KEY AUTOINCREMENT,
                 at TEXT NOT NULL, card_id TEXT NOT NULL,
                 kind TEXT NOT NULL, detail TEXT NOT NULL
              );
              -- Per-card event reads must not scan the whole log.
              CREATE INDEX IF NOT EXISTS events_card ON events(card_id, seq);
              CREATE TABLE IF NOT EXISTS card_specs (
                  card_id TEXT PRIMARY KEY, goal TEXT NOT NULL,
                  approach TEXT NOT NULL, acceptance TEXT NOT NULL
              );
              CREATE TABLE IF NOT EXISTS verification_logs (
                  attempt_id TEXT NOT NULL, phase TEXT NOT NULL, status TEXT NOT NULL,
                  preview TEXT NOT NULL, bytes INTEGER NOT NULL, output TEXT NOT NULL,
                  PRIMARY KEY(attempt_id, phase)
              );
              CREATE TABLE IF NOT EXISTS card_handoffs (
                  card_id TEXT PRIMARY KEY, summary TEXT NOT NULL,
                  metadata_json TEXT NOT NULL, created_at TEXT NOT NULL
              );
              CREATE TABLE IF NOT EXISTS completion_contracts (
                  card_id TEXT PRIMARY KEY, required_checks TEXT NOT NULL
              );
              CREATE TABLE IF NOT EXISTS delegated_card_links (
                  card_id TEXT PRIMARY KEY, parent_id TEXT NOT NULL, assignee TEXT NOT NULL
              );
              CREATE INDEX IF NOT EXISTS delegated_card_links_parent
                  ON delegated_card_links(parent_id);
              CREATE TABLE IF NOT EXISTS blocks (
                  card_id TEXT NOT NULL, kind TEXT NOT NULL, reason TEXT NOT NULL,
                  count INTEGER NOT NULL, source_phase TEXT NOT NULL,
                  created_at TEXT NOT NULL, active INTEGER NOT NULL,
                  PRIMARY KEY (card_id, kind, reason)
              );",
        )
        .map_err(|e| BoardError::Io(e.to_string()))?;
        agent_writes::initialize(&conn)?;
        best_of::initialize(&conn)?;
        publication::initialize(&conn)?;
        conn.execute_batch("CREATE TABLE IF NOT EXISTS forge_rework_events (id TEXT PRIMARY KEY);")
            .map_err(board_io)?;
        delegation::initialize(&conn)?;
        spending::initialize(&conn)?;
        recipe_runs::initialize(&conn)?;
        plans::initialize(&conn)?;
        crate::card_run_lifecycle::initialize(&conn)?;
        crate::publish::initialize_policy(&conn).map_err(board_io)?;
        for column in [
            "directory",
            "git_url",
            "default_branch",
            "instructions",
            "worker_settings",
            "formatter_settings",
            "ssh_location",
        ] {
            let exists = conn
                .prepare("SELECT 1 FROM pragma_table_info('projects') WHERE name = ?1")
                .and_then(|mut stmt| stmt.exists(params![column]))
                .unwrap_or(true);
            if !exists {
                conn.execute(
                    &format!("ALTER TABLE projects ADD COLUMN {column} TEXT"),
                    [],
                )
                .map_err(|e| BoardError::Io(e.to_string()))?;
            }
        }
        review::initialize(&conn)?;
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS attempts_card ON attempts(card_id);
             CREATE INDEX IF NOT EXISTS attempts_open ON attempts(card_id)
                 WHERE status='reserved';",
        )
        .map_err(board_io)?;
        auto_retry::initialize(&conn)?;
        auto_triage::initialize(&conn)?;
        run_binding::initialize(&conn)?;
        crate::card_run_lifecycle::initialize_run_record(&conn)?;
        auto_retry::migrate(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
            project_locations: Mutex::new(()),
            child_sessions: OnceLock::new(),
            formatter_notices: Default::default(),
        })
    }

    pub(crate) fn bind_child_sessions(
        &self,
        sessions: &std::sync::Arc<crate::sessions::SessionRegistry>,
    ) {
        let _ = self.child_sessions.set(std::sync::Arc::downgrade(sessions));
    }

    pub(crate) fn register_delegated_child(
        &self,
        parent: &str,
        child: &str,
        assignee: &str,
    ) -> Result<(), BoardError> {
        self.lock()?
            .execute(
                "INSERT OR IGNORE INTO delegated_card_links (card_id, parent_id, assignee)
             VALUES (?1, ?2, ?3)",
                params![child, parent, assignee],
            )
            .map_err(board_io)?;
        if let Some(sessions) = self.child_sessions.get().and_then(Weak::upgrade) {
            // The board link is authoritative. Transcript reads can retry a failed projection.
            let _ = sessions.sync_child_cards(parent);
        }
        Ok(())
    }

    pub(crate) fn delegated_cards(
        &self,
        parent: &str,
    ) -> Result<Vec<(Card, String, Option<String>)>, BoardError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT c.payload, l.assignee, COALESCE(NULLIF(h.summary,''), json_extract(a.result,'$.summary'))
             FROM delegated_card_links l JOIN cards c ON c.id = l.card_id
             JOIN cards p ON p.id = l.parent_id AND p.project_id = c.project_id
             LEFT JOIN card_handoffs h ON h.card_id = c.id
             LEFT JOIN delegated_assignments a ON a.card_id = c.id
             WHERE l.parent_id = ?1 ORDER BY c.created_at, c.rowid",
            )
            .map_err(board_io)?;
        let rows = stmt
            .query_map([parent], |row| {
                Ok((row.get::<_, String>(0)?, row.get(1)?, row.get(2)?))
            })
            .map_err(board_io)?;
        rows.map(|row| {
            let (payload, assignee, summary) = row.map_err(board_io)?;
            Ok((
                serde_json::from_str(&payload)
                    .map_err(|err| BoardError::Corrupt(err.to_string()))?,
                assignee,
                summary,
            ))
        })
        .collect()
    }

    /// Event-writing connection for integration adapters such as the Discord
    /// bridge. Callers must insert through the same schema as `Self::event`.
    pub fn conn_for_events(&self) -> Result<BoardConnection<'_>, BoardError> {
        self.lock()
    }

    pub fn projects(&self) -> Result<Vec<Project>, BoardError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, name, created_at, directory, git_url, default_branch, instructions, ssh_location
                 FROM projects ORDER BY created_at",
            )
            .map_err(|e| BoardError::Io(e.to_string()))?;
        let rows = stmt
            .query_map([], |row| {
                let created: String = row.get(2)?;
                Ok(Project {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    created_at: created.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
                    directory: row.get(3)?,
                    git_url: row.get(4)?,
                    default_branch: row.get(5)?,
                    instructions: project_instructions(row)?,
                    ssh_location: project_ssh_location(row)?,
                })
            })
            .map_err(|e| BoardError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| BoardError::Io(e.to_string()))
    }

    pub fn scratch_db(name: &str) -> PathBuf {
        let root = scratch_root();
        std::fs::create_dir_all(&root).ok();
        root.join(format!("board-{name}-{}.db", Uuid::new_v4()))
    }

    fn lock(&self) -> Result<BoardConnection<'_>, BoardError> {
        let ptr = std::ptr::from_ref(self);
        if HELD_BOARDS.with(|held| held.borrow().contains(&ptr)) {
            return Err(BoardError::Io(
                "This thread already holds the board lock. End the transaction and drop the conn_for_events() guard before calling another board method.".into(),
            ));
        }
        // A panic drops its transaction, which rolls back. The connection
        // holds no half-written state, so a poisoned lock stays usable.
        let guard = self
            .conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        HELD_BOARDS.with(|held| held.borrow_mut().push(ptr));
        Ok(BoardConnection { board: self, guard })
    }

    fn event(conn: &Connection, card_id: &str, kind: &str, detail: &str) -> Result<(), BoardError> {
        conn.execute(
            "INSERT INTO events (at, card_id, kind, detail) VALUES (?1, ?2, ?3, ?4)",
            params![Utc::now().to_rfc3339(), card_id, kind, detail],
        )
        .map_err(|e| BoardError::Io(format!("event: {e}")))?;
        Ok(())
    }

    fn save(conn: &Connection, card: &Card) -> Result<(), BoardError> {
        let payload =
            serde_json::to_string(card).map_err(|e| BoardError::Corrupt(e.to_string()))?;
        conn.execute(
            "UPDATE cards SET status = ?1, priority = ?2, payload = ?3 WHERE id = ?4",
            params![card.status.as_str(), card.priority, payload, card.id],
        )
        .map_err(|e| BoardError::Io(format!("save card: {e}")))?;
        Ok(())
    }

    pub fn create_project(&self, name: &str) -> Result<Project, BoardError> {
        let conn = self.lock()?;
        let project = Project {
            id: format!("prj-{}", Uuid::new_v4()),
            name: name.to_string(),
            created_at: Utc::now(),
            directory: None,
            git_url: None,
            default_branch: None,
            instructions: Vec::new(),
            ssh_location: None,
        };
        conn.execute(
            "INSERT INTO projects (id, name, created_at) VALUES (?1, ?2, ?3)",
            params![project.id, project.name, project.created_at.to_rfc3339()],
        )
        .map_err(|e| BoardError::Io(format!("create project: {e}")))?;
        Ok(project)
    }

    pub fn project(&self, id: &str) -> Result<Project, BoardError> {
        let conn = self.lock()?;
        Self::project_in(&conn, id)
    }

    pub(crate) fn project_in(conn: &Connection, id: &str) -> Result<Project, BoardError> {
        let mut stmt = conn
            .prepare(
                "SELECT id, name, created_at, directory, git_url, default_branch, instructions, ssh_location
                 FROM projects WHERE id = ?1",
            )
            .map_err(|e| BoardError::Io(e.to_string()))?;
        stmt.query_row(params![id], |row| {
            let created: String = row.get(2)?;
            Ok(Project {
                id: row.get(0)?,
                name: row.get(1)?,
                created_at: created.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
                directory: row.get(3)?,
                git_url: row.get(4)?,
                default_branch: row.get(5)?,
                instructions: project_instructions(row)?,
                ssh_location: project_ssh_location(row)?,
            })
        })
        .map_err(|_| BoardError::NotFound(id.to_string()))
    }

    /// Change the operator-configured list of checkout-relative guidance patterns.
    pub fn set_project_instructions(
        &self,
        id: &str,
        instructions: &[String],
    ) -> Result<(), BoardError> {
        self.update_project_configuration(id, |paths, _, _| {
            *paths = instructions.to_vec();
            Ok(())
        })
        .map(|_| ())
    }

    pub fn project_settings(
        &self,
        id: &str,
    ) -> Result<crate::sandbox::ProjectSettings, BoardError> {
        let conn = self.lock()?;
        Self::project_settings_in(&conn, id)
    }

    pub(crate) fn project_settings_in(
        conn: &rusqlite::Connection,
        id: &str,
    ) -> Result<crate::sandbox::ProjectSettings, BoardError> {
        let settings: Option<String> = conn
            .query_row(
                "SELECT worker_settings FROM projects WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
            .map_err(|err| match err {
                rusqlite::Error::QueryReturnedNoRows => BoardError::NotFound(id.into()),
                _ => BoardError::Io(err.to_string()),
            })?;
        let mut settings: crate::sandbox::ProjectSettings = settings
            .map(|json| serde_json::from_str(&json).map_err(|err| BoardError::Io(err.to_string())))
            .transpose()
            .map(Option::unwrap_or_default)?;
        auto_retry::read_setting_in(&conn, id, &mut settings)?;
        Ok(settings)
    }

    pub fn set_project_settings(
        &self,
        id: &str,
        settings: &crate::sandbox::ProjectSettings,
    ) -> Result<(), BoardError> {
        self.update_project_configuration(id, |_, current, _| {
            *current = settings.clone();
            Ok(())
        })
        .map(|_| ())
    }

    pub(crate) fn read_project_configuration(
        conn: &Connection,
        id: &str,
    ) -> Result<ProjectConfiguration, BoardError> {
        let (paths, settings, formatters): (Option<String>, Option<String>, Option<String>) = conn
            .query_row(
                "SELECT instructions, worker_settings, formatter_settings FROM projects WHERE id = ?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(board_io)?
            .ok_or_else(|| BoardError::NotFound(id.into()))?;
        let paths = serde_json::from_str(paths.as_deref().unwrap_or("[]"))
            .map_err(|err| BoardError::Corrupt(err.to_string()))?;
        let mut settings = serde_json::from_str(settings.as_deref().unwrap_or("{}"))
            .map_err(|err| BoardError::Corrupt(err.to_string()))?;
        auto_retry::read_setting_in(conn, id, &mut settings)?;
        let formatters = serde_json::from_str(formatters.as_deref().unwrap_or("{}"))
            .map_err(|err| BoardError::Corrupt(err.to_string()))?;
        Ok((paths, settings, formatters))
    }

    pub(crate) fn project_configuration(
        &self,
        id: &str,
    ) -> Result<ProjectConfiguration, BoardError> {
        Self::read_project_configuration(&*self.lock()?, id)
    }

    pub(crate) fn publication_mode(
        &self,
        project: &str,
    ) -> Result<crate::policy::Policy, BoardError> {
        review::publication_mode(&*self.lock()?, project)
    }

    /// Apply a settings change against one row version, with no partial write
    /// if validation fails or a concurrent PATCH updates another field.
    pub(crate) fn update_project_configuration(
        &self,
        id: &str,
        update: impl FnOnce(
            &mut Vec<String>,
            &mut crate::sandbox::ProjectSettings,
            &mut crate::formatters::Settings,
        ) -> Result<(), BoardError>,
    ) -> Result<ProjectConfiguration, BoardError> {
        self.update_project_configuration_and_policy(id, None, update)
    }

    pub(crate) fn update_project_configuration_and_policy(
        &self,
        id: &str,
        policy: Option<crate::policy::Policy>,
        update: impl FnOnce(
            &mut Vec<String>,
            &mut crate::sandbox::ProjectSettings,
            &mut crate::formatters::Settings,
        ) -> Result<(), BoardError>,
    ) -> Result<ProjectConfiguration, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let (mut paths, mut settings, mut formatters) = Self::read_project_configuration(&tx, id)?;
        let previous = (settings.auto_retry, settings.auto_retry_mark);
        let columns = |paths: &Vec<String>,
                       settings: &crate::sandbox::ProjectSettings,
                       formatters: &crate::formatters::Settings|
         -> Result<[String; 3], BoardError> {
            let encode = |err: serde_json::Error| BoardError::Io(err.to_string());
            // `auto_retry` has its own table: the previous release refuses
            // unknown fields here.
            let mut stored = settings.clone();
            stored.auto_retry = false;
            stored.auto_retry_mark = None;
            Ok([
                serde_json::to_string(paths).map_err(encode)?,
                serde_json::to_string(&stored).map_err(encode)?,
                serde_json::to_string(formatters).map_err(encode)?,
            ])
        };
        let before = columns(&paths, &settings, &formatters)?;
        update(&mut paths, &mut settings, &mut formatters)?;
        // The controller owns the mark: it moves each time the setting turns
        // on, so only later blocks are retried.
        settings.auto_retry_mark = match (settings.auto_retry, previous) {
            (false, _) => None,
            (true, (true, mark @ Some(_))) => mark,
            (true, _) => Some(auto_retry::last_event_in(&tx)?),
        };
        if paths
            .iter()
            .any(|path| !crate::instructions::valid_pattern(path))
        {
            return Err(BoardError::Io(
                "instructions must be valid relative file or glob patterns".into(),
            ));
        }
        crate::browser_proxy::validate_allowlist(&settings.sandbox.browser_allowlist)
            .map_err(BoardError::Io)?;
        let after = columns(&paths, &settings, &formatters)?;
        // A change of `auto_retry` alone is not a project change: it must not
        // fire the triggers on these columns.
        if before != after || previous.0 == settings.auto_retry {
            tx.execute(
                "UPDATE projects SET instructions = ?1, worker_settings = ?2, formatter_settings = ?3 WHERE id = ?4",
                params![after[0], after[1], after[2], id],
            )
            .map_err(board_io)?;
        }
        auto_retry::write_setting_in(&tx, id, settings.auto_retry_mark)?;
        if let Some(mode) = policy {
            crate::publish::set_project_mode(&tx, id, mode)
                .map_err(|err| BoardError::Io(err.to_string()))?;
        }
        tx.commit().map_err(board_io)?;
        Ok((paths, settings, formatters))
    }

    pub(crate) fn record_sandbox_event(
        &self,
        card_id: &str,
        detail: &str,
    ) -> Result<(), BoardError> {
        Self::event(&*self.lock()?, card_id, "sandbox.unconfined", detail)
    }

    /// A card comment that says one thing about its runs one time.
    pub(crate) fn record_notice_once(&self, card_id: &str, text: &str) -> Result<(), BoardError> {
        if self
            .events(card_id)?
            .iter()
            .any(|event| event.detail == text)
        {
            return Ok(());
        }
        Self::event(&*self.lock()?, card_id, "card.commented", text)
    }

    /// True while the open attempt of a card runs its check.
    pub(crate) fn checking(&self, card: &str) -> Result<bool, BoardError> {
        self.lock()?
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM card_run_states s JOIN attempts a ON a.id=s.attempt_id
                 WHERE a.card_id=?1 AND json_extract(a.payload,'$.finished_at') IS NULL
                   AND json_extract(s.state,'$.stage')='verify')",
                [card],
                |row| row.get(0),
            )
            .map_err(board_io)
    }

    /// The audit of a root request: who approved what and how it ended.
    pub(crate) fn record_root(
        &self,
        card_id: &str,
        kind: &str,
        detail: &str,
    ) -> Result<(), BoardError> {
        Self::event(&*self.lock()?, card_id, kind, detail)
    }

    pub(crate) fn record_schedule_failure(
        &self,
        card_id: &str,
        detail: &str,
    ) -> Result<(), BoardError> {
        Self::event(&*self.lock()?, card_id, "schedule.card_failed", detail)
    }

    /// Keep the background sweep from starting this card until the operator
    /// starts it. Set by "Approve plan only" and by releasing a run.
    pub(crate) fn hold_auto_dispatch(&self, card_id: &str) -> Result<(), BoardError> {
        Self::hold_in(&*self.lock()?, card_id)
    }

    pub(crate) fn hold_in(conn: &Connection, card_id: &str) -> Result<(), BoardError> {
        if Self::auto_dispatch_held_in(conn, card_id)? {
            return Ok(());
        }
        Self::event(
            conn,
            card_id,
            "dispatch.hold",
            "On hold: start it with Run.",
        )
    }

    /// End the hold. A manual start, a move to Ready and a resume do this.
    pub(crate) fn release_auto_dispatch_hold(&self, card_id: &str) -> Result<(), BoardError> {
        Self::release_hold_in(&*self.lock()?, card_id)
    }

    pub fn auto_dispatch_held(&self, card_id: &str) -> Result<bool, BoardError> {
        Self::auto_dispatch_held_in(&*self.lock()?, card_id)
    }

    fn auto_dispatch_held_in(conn: &Connection, card_id: &str) -> Result<bool, BoardError> {
        let last = conn
            .query_row(
                "SELECT kind FROM events WHERE card_id = ?1
                 AND kind IN ('dispatch.hold', 'dispatch.hold_cleared')
                 ORDER BY seq DESC LIMIT 1",
                params![card_id],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(board_io)?;
        Ok(last.as_deref() == Some("dispatch.hold"))
    }

    fn release_hold_in(conn: &Connection, card_id: &str) -> Result<(), BoardError> {
        if Self::auto_dispatch_held_in(conn, card_id)? {
            Self::event(
                conn,
                card_id,
                "dispatch.hold_cleared",
                "The operator started it.",
            )?;
        }
        Ok(())
    }

    /// Remove a project that was created but never enrolled successfully.
    /// Used to roll back a failed clone; only empty projects are eligible.
    pub fn delete_project(&self, id: &str) -> Result<(), BoardError> {
        let conn = self.lock()?;
        let cards: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM cards WHERE project_id = ?1",
                params![id],
                |row| row.get(0),
            )
            .map_err(|e| BoardError::Io(e.to_string()))?;
        if cards > 0 {
            return Err(BoardError::InvalidTransition {
                from: CardStatus::Draft,
                to: CardStatus::Canceled,
            });
        }
        conn.execute("DELETE FROM events WHERE card_id = ?1", params![id])
            .map_err(|e| BoardError::Io(e.to_string()))?;
        auto_retry::write_setting_in(&conn, id, None)?;
        conn.execute("DELETE FROM projects WHERE id = ?1", params![id])
            .map_err(|e| BoardError::Io(e.to_string()))?;
        Ok(())
    }

    /// Associate a project with a working directory and optional SSH remote.
    /// A project enrolled on an SSH remote has no local checkout; writing a
    /// local directory here would bypass that state, so it is refused.
    pub fn set_project_location(
        &self,
        id: &str,
        directory: &str,
        git_url: Option<&str>,
        default_branch: Option<&str>,
    ) -> Result<Project, BoardError> {
        let _location = self.lock_project_locations()?;
        let conn = self.lock()?;
        let ssh: Option<Option<String>> = conn
            .query_row(
                "SELECT ssh_location FROM projects WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| BoardError::Io(e.to_string()))?;
        if ssh.flatten().is_some() {
            return Err(BoardError::LocationConflict(
                "This project is enrolled on an SSH remote. Detach it or relocate the remote location instead of setting a local directory.".into(),
            ));
        }
        let changed = conn
            .execute(
                "UPDATE projects SET directory = ?1, git_url = ?2, default_branch = ?3 WHERE id = ?4",
                params![directory, git_url, default_branch, id],
            )
            .map_err(|e| BoardError::Io(e.to_string()))?;
        if changed == 0 {
            return Err(BoardError::NotFound(id.to_string()));
        }
        Self::event_static(&conn, id, "project.location", directory)
            .map_err(|e| BoardError::Io(e.to_string()))?;
        drop(conn);
        self.project(id)
    }

    /// Enroll the project checkout on a remote SSH host. The local
    /// `directory` becomes NULL and the remote path is stored only in
    /// `ssh_location`. Fails while the project has an active run.
    pub fn attach_ssh_location(
        &self,
        id: &str,
        location: &SshLocation,
    ) -> Result<Project, BoardError> {
        let _guard = self.lock_project_locations()?;
        {
            let mut conn = self.lock()?;
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(board_io)?;
            Self::require_project_idle_in(&tx, id)?;
            match Self::ssh_state_in(&tx, id)? {
                None => return Err(BoardError::NotFound(id.to_string())),
                Some(Some(_)) => {
                    return Err(BoardError::LocationConflict(
                        "This project is already enrolled on an SSH remote. Relocate the remote location instead.".into(),
                    ));
                }
                Some(None) => {}
            }
            let payload =
                serde_json::to_string(location).map_err(|e| BoardError::Corrupt(e.to_string()))?;
            tx.execute(
                "UPDATE projects SET ssh_location = ?1, directory = NULL WHERE id = ?2",
                params![payload, id],
            )
            .map_err(board_io)?;
            Self::event_static(
                &tx,
                id,
                "project.ssh_attached",
                &format!("{}:{}", location.profile_id, location.directory),
            )
            .map_err(|e| BoardError::Io(e))?;
            tx.commit().map_err(board_io)?;
        }
        self.project(id)
    }

    /// Clear the SSH enrollment. The project keeps no local checkout until
    /// one is enrolled. Fails while the project has an active run.
    pub fn detach_ssh_location(&self, id: &str) -> Result<Project, BoardError> {
        let _guard = self.lock_project_locations()?;
        {
            let mut conn = self.lock()?;
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(board_io)?;
            Self::require_project_idle_in(&tx, id)?;
            match Self::ssh_state_in(&tx, id)? {
                None => return Err(BoardError::NotFound(id.to_string())),
                Some(Some(current)) => {
                    tx.execute(
                        "UPDATE projects SET ssh_location = NULL WHERE id = ?1",
                        params![id],
                    )
                    .map_err(board_io)?;
                    Self::event_static(
                        &tx,
                        id,
                        "project.ssh_detached",
                        &format!("{}:{}", current.profile_id, current.directory),
                    )
                    .map_err(|e| BoardError::Io(e))?;
                }
                Some(None) => {
                    return Err(BoardError::LocationConflict(
                        "This project has no SSH remote to detach.".into(),
                    ));
                }
            }
            tx.commit().map_err(board_io)?;
        }
        self.project(id)
    }

    /// Move an SSH project to another remote location. Admin authorization
    /// belongs to the caller; this method requires the current location to
    /// match `expected` and the project to be idle. Cards, events and
    /// history are preserved and nothing is copied.
    pub fn relocate_ssh_location(
        &self,
        id: &str,
        expected: &SshLocation,
        next: &SshLocation,
    ) -> Result<Project, BoardError> {
        let _guard = self.lock_project_locations()?;
        {
            let mut conn = self.lock()?;
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(board_io)?;
            Self::require_project_idle_in(&tx, id)?;
            match Self::ssh_state_in(&tx, id)? {
                None => return Err(BoardError::NotFound(id.to_string())),
                Some(Some(current)) if current == *expected => {}
                Some(Some(_)) => {
                    return Err(BoardError::LocationConflict(
                        "The remote location changed since it was read. Reload it before relocating.".into(),
                    ));
                }
                Some(None) => {
                    return Err(BoardError::LocationConflict(
                        "This project has no SSH remote to relocate.".into(),
                    ));
                }
            }
            let payload =
                serde_json::to_string(next).map_err(|e| BoardError::Corrupt(e.to_string()))?;
            tx.execute(
                "UPDATE projects SET ssh_location = ?1 WHERE id = ?2",
                params![payload, id],
            )
            .map_err(board_io)?;
            Self::event_static(
                &tx,
                id,
                "project.ssh_relocated",
                &format!(
                    "{}:{} -> {}:{}",
                    expected.profile_id, expected.directory, next.profile_id, next.directory
                ),
            )
            .map_err(|e| BoardError::Io(e))?;
            tx.commit().map_err(board_io)?;
        }
        self.project(id)
    }

    /// One atomic compare-and-set of the project checkout location: inside
    /// a single immediate transaction the idle guard, the exact expected
    /// local directory and the exact expected SSH location are verified
    /// before the write. Cards, events and history are preserved and
    /// nothing is copied.
    pub fn transition_ssh_location(
        &self,
        id: &str,
        expected: &LocationExpectation,
        target: LocationTarget,
    ) -> Result<Project, BoardError> {
        let _guard = self.lock_project_locations()?;
        {
            let mut conn = self.lock()?;
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(board_io)?;
            Self::require_project_idle_in(&tx, id)?;
            let row: Option<(Option<String>, Option<String>)> = tx
                .query_row(
                    "SELECT directory, ssh_location FROM projects WHERE id = ?1",
                    params![id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
                .map_err(|e| BoardError::Io(e.to_string()))?;
            let Some((directory, ssh_payload)) = row else {
                return Err(BoardError::NotFound(id.to_string()));
            };
            let current: Option<SshLocation> = match ssh_payload {
                Some(payload) => serde_json::from_str(&payload)
                    .map_err(|_| BoardError::Corrupt("ssh_location does not parse".into()))?,
                None => None,
            };
            if directory != expected.directory {
                return Err(BoardError::LocationConflict(
                    "The local checkout changed since it was read. Reload it before changing the location.".into(),
                ));
            }
            if current != expected.ssh_location {
                return Err(BoardError::LocationConflict(
                    "The remote location changed since it was read. Reload it before relocating."
                        .into(),
                ));
            }
            match (&target, current) {
                (LocationTarget::Detach, Some(current)) => {
                    tx.execute(
                        "UPDATE projects SET ssh_location = NULL WHERE id = ?1",
                        params![id],
                    )
                    .map_err(board_io)?;
                    Self::event_static(
                        &tx,
                        id,
                        "project.ssh_detached",
                        &format!("{}:{}", current.profile_id, current.directory),
                    )
                    .map_err(|e| BoardError::Io(e))?;
                }
                (LocationTarget::Detach, None) => {
                    return Err(BoardError::LocationConflict(
                        "This project has no SSH remote to detach.".into(),
                    ));
                }
                (LocationTarget::Ssh(next), _) => {
                    let payload = serde_json::to_string(next)
                        .map_err(|e| BoardError::Corrupt(e.to_string()))?;
                    let event = if expected.ssh_location.is_some() {
                        "project.ssh_relocated"
                    } else {
                        "project.ssh_attached"
                    };
                    let detail = match &expected.ssh_location {
                        Some(previous) => format!(
                            "{}:{} -> {}:{}",
                            previous.profile_id,
                            previous.directory,
                            next.profile_id,
                            next.directory
                        ),
                        None => format!("{}:{}", next.profile_id, next.directory),
                    };
                    tx.execute(
                        "UPDATE projects SET ssh_location = ?1, directory = NULL WHERE id = ?2",
                        params![payload, id],
                    )
                    .map_err(board_io)?;
                    Self::event_static(&tx, id, event, &detail).map_err(|e| BoardError::Io(e))?;
                }
            }
            tx.commit().map_err(board_io)?;
        }
        self.project(id)
    }

    /// `Ok(None)` is no such project; `Some(None)` is a project without an
    /// SSH remote; `Some(Some(_))` is the enrolled remote location.
    fn ssh_state_in(
        conn: &Connection,
        id: &str,
    ) -> Result<Option<Option<SshLocation>>, BoardError> {
        let row: Option<Option<String>> = conn
            .query_row(
                "SELECT ssh_location FROM projects WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| BoardError::Io(e.to_string()))?;
        match row {
            None => Ok(None),
            Some(None) => Ok(Some(None)),
            Some(Some(payload)) => serde_json::from_str(&payload)
                .map(Some)
                .map_err(|_| BoardError::Corrupt("ssh_location does not parse".into())),
        }
    }

    /// True while any card of the project runs or holds an unfinished
    /// attempt. A location transition must not race a live worker.
    fn require_project_idle_in(conn: &Connection, project_id: &str) -> Result<(), BoardError> {
        let running: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM cards WHERE project_id = ?1 AND status = 'running'",
                params![project_id],
                |row| row.get(0),
            )
            .map_err(board_io)?;
        let unfinished: i64 = if running > 0 {
            running
        } else {
            conn.query_row(
                "SELECT COUNT(*) FROM attempts a JOIN cards c ON c.id = a.card_id
                 WHERE c.project_id = ?1 AND json_extract(a.payload, '$.finished_at') IS NULL",
                params![project_id],
                |row| row.get(0),
            )
            .map_err(board_io)?
        };
        if unfinished > 0 {
            return Err(BoardError::ProjectBusy(format!(
                "Project {project_id} has an active run. Wait for it to finish before changing the checkout location."
            )));
        }
        Ok(())
    }

    /// Serialize enrollment with operations that check the recorded location
    /// and then make local writes. Acquire before the board connection lock.
    pub(crate) fn lock_project_locations(
        &self,
    ) -> Result<std::sync::MutexGuard<'_, ()>, BoardError> {
        // The lock guards no value.
        Ok(self
            .project_locations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner))
    }

    fn event_static(
        conn: &Connection,
        card_id: &str,
        kind: &str,
        detail: &str,
    ) -> Result<(), String> {
        conn.execute(
            "INSERT INTO events (at, card_id, kind, detail) VALUES (?1, ?2, ?3, ?4)",
            params![Utc::now().to_rfc3339(), card_id, kind, detail],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Create a Draft card. Dependencies are validated for cycles at creation.
    pub fn create_card(
        &self,
        project_id: &str,
        title: &str,
        body: &str,
        priority: i32,
        dependencies: &[&str],
    ) -> Result<Card, BoardError> {
        self.create_card_in_phase(
            None,
            None,
            project_id,
            title,
            body,
            priority,
            dependencies,
            CardStatus::Draft,
        )
    }

    pub fn create_triage_card(
        &self,
        project_id: &str,
        title: &str,
        body: &str,
        priority: i32,
    ) -> Result<Card, BoardError> {
        self.create_card_in_phase(
            None,
            None,
            project_id,
            title,
            body,
            priority,
            &[],
            CardStatus::Triage,
        )
    }

    /// Same Draft creation path as operator cards, with a durable effect ID.
    pub(crate) fn create_goal_card(
        &self,
        id: &str,
        project_id: &str,
        title: &str,
        body: &str,
    ) -> Result<Card, BoardError> {
        self.create_card_in_phase(
            Some(id),
            None,
            project_id,
            title,
            body,
            0,
            &[],
            CardStatus::Draft,
        )
    }

    pub(crate) fn create_recipe_card(
        &self,
        id: Option<&str>,
        project: &str,
        snapshot: &crate::recipes::Snapshot,
        description: &str,
    ) -> Result<Card, BoardError> {
        self.create_card_in_phase(
            id,
            Some(snapshot),
            project,
            &format!("Recipe: {}", snapshot.pin.name),
            description,
            0,
            &[],
            CardStatus::Draft,
        )
    }

    /// A typed host runbook has its own operator gates. Its controller
    /// worker projects evidence and phase onto the recipe card.
    pub(crate) fn runbook_phase(
        &self,
        id: &str,
        status: CardStatus,
        detail: &str,
    ) -> Result<(), BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let mut card = Self::card_in(&tx, id)?;
        if card.recipe.is_none()
            || matches!(
                card.status,
                CardStatus::Done | CardStatus::Archived | CardStatus::Canceled
            )
        {
            return Err(BoardError::InvalidTransition {
                from: card.status,
                to: status,
            });
        }
        Self::move_card(&tx, &mut card, status, "runbook.phase", detail)?;
        tx.commit().map_err(board_io)
    }

    #[allow(clippy::too_many_arguments)]
    fn create_card_in_phase(
        &self,
        id: Option<&str>,
        recipe: Option<&crate::recipes::Snapshot>,
        project_id: &str,
        title: &str,
        body: &str,
        priority: i32,
        dependencies: &[&str],
        status: CardStatus,
    ) -> Result<Card, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let card = Self::insert_card_in(
            &tx,
            id,
            recipe,
            project_id,
            title,
            body,
            priority,
            dependencies,
            status,
            title,
        )?;
        tx.commit().map_err(board_io)?;
        Ok(card)
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_card_in(
        conn: &Connection,
        id: Option<&str>,
        recipe: Option<&crate::recipes::Snapshot>,
        project_id: &str,
        title: &str,
        body: &str,
        priority: i32,
        dependencies: &[&str],
        status: CardStatus,
        detail: &str,
    ) -> Result<Card, BoardError> {
        let exists = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM projects WHERE id = ?1)",
                [project_id],
                |row| row.get::<_, bool>(0),
            )
            .map_err(board_io)?;
        if !exists {
            return Err(BoardError::NotFound(project_id.into()));
        }
        if let Some(id) = id {
            match Self::card_in(conn, id) {
                Ok(card)
                    if card.project_id == project_id
                        && card.recipe.as_ref() == recipe.map(|r| &r.pin) =>
                {
                    return Ok(card)
                }
                Err(BoardError::NotFound(_)) => {}
                Ok(_) => {
                    return Err(BoardError::Corrupt(
                        "Goal card ID belongs to another project.".into(),
                    ))
                }
                Err(err) => return Err(err),
            }
        }
        // Every dependency must be an existing card of this project: a missing
        // parent would keep the new card permanently unready with no way to
        // release it. The check runs before the insert, so a refusal leaves no
        // card and no events behind.
        for dep in dependencies {
            let exists = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM cards WHERE id = ?1 AND project_id = ?2)",
                    params![dep, project_id],
                    |row| row.get::<_, bool>(0),
                )
                .map_err(board_io)?;
            if !exists {
                return Err(BoardError::NotFound(dep.to_string()));
            }
        }
        let card = Card {
            id: id
                .map(str::to_owned)
                .unwrap_or_else(|| format!("card-{}", Uuid::new_v4())),
            project_id: project_id.to_string(),
            owner_profile: crate::profiles::general_id(),
            title: title.to_string(),
            body: body.to_string(),
            status,
            priority,
            dependencies: dependencies.iter().map(|s| s.to_string()).collect(),
            created_at: Utc::now(),
            plan: None,
            recipe: recipe.map(|r| r.pin.clone()),
        };
        let payload =
            serde_json::to_string(&card).map_err(|e| BoardError::Corrupt(e.to_string()))?;
        conn.execute(
            "INSERT INTO cards (id, project_id, status, priority, created_at, payload)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                card.id,
                card.project_id,
                card.status.as_str(),
                card.priority,
                card.created_at.to_rfc3339(),
                payload
            ],
        )
        .map_err(|e| BoardError::Io(format!("insert card: {e}")))?;
        if let Some(snapshot) = recipe {
            recipe_runs::insert(conn, &card.id, snapshot)?;
        }
        for dep in dependencies {
            conn.execute(
                "INSERT INTO deps (card_id, dep_id) VALUES (?1, ?2)",
                params![card.id, dep],
            )
            .map_err(|e| BoardError::Io(format!("insert dep: {e}")))?;
        }
        Self::event(conn, &card.id, "card.created", detail)?;
        Ok(card)
    }

    pub fn specify_card(
        &self,
        id: &str,
        goal: &str,
        approach: &str,
        acceptance: &str,
    ) -> Result<Card, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let mut card = Self::card_in(&tx, id)?;
        if !card.status.can_specify() {
            return Err(BoardError::InvalidTransition {
                from: card.status,
                to: CardStatus::Todo,
            });
        }
        if auto_triage::is_tracker(&tx, id)? {
            return Err(BoardError::PlanConflict(
                "This card already tracks an automatic triage split.".into(),
            ));
        }
        tx.execute(
            "INSERT INTO card_specs (card_id, goal, approach, acceptance) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(card_id) DO UPDATE SET
                 goal=excluded.goal, approach=excluded.approach, acceptance=excluded.acceptance",
            params![id, goal, approach, acceptance],
        )
        .map_err(board_io)?;
        Self::move_card(&tx, &mut card, CardStatus::Todo, "card.specified", goal)?;
        tx.commit().map_err(board_io)?;
        Ok(card)
    }

    fn move_card(
        conn: &Connection,
        card: &mut Card,
        to: CardStatus,
        kind: &str,
        detail: &str,
    ) -> Result<(), BoardError> {
        if matches!(card.status, CardStatus::Triage | CardStatus::Done)
            && !matches!(
                to,
                CardStatus::Triage | CardStatus::Done | CardStatus::Canceled | CardStatus::Archived
            )
            && auto_triage::is_tracker(conn, &card.id)?
        {
            return Err(BoardError::PlanConflict(
                "A split tracker cannot move into a worker phase.".into(),
            ));
        }
        card.status = to;
        Self::save(conn, card)?;
        Self::event(conn, &card.id, kind, detail)
    }

    fn has_open_parent(conn: &Connection, card_id: &str) -> Result<bool, BoardError> {
        conn.query_row(
            "SELECT EXISTS (
                 SELECT 1 FROM deps LEFT JOIN cards AS parent ON parent.id = deps.dep_id
                 WHERE deps.card_id = ?1
                   AND (parent.status IS NULL OR parent.status NOT IN ('done', 'archived'))
             )",
            params![card_id],
            |row| row.get(0),
        )
        .map_err(board_io)
    }

    fn promote_if_clear(conn: &Connection, card: &mut Card) -> Result<bool, BoardError> {
        if card.status != CardStatus::Todo
            || Self::has_open_parent(conn, &card.id)?
            || review::held_for_manual_rework(conn, &card.id)?
        {
            return Ok(false);
        }
        if Self::clear_active_block(conn, &card.id)? {
            Self::event(conn, &card.id, "card.unblocked", "dependency cleared")?;
        }
        Self::move_card(conn, card, CardStatus::Ready, "card.promoted", "ready")?;
        Ok(true)
    }

    pub fn promote_ready(&self, project_id: &str) -> Result<Vec<Card>, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        auto_triage::settle_trackers_in(&tx, project_id)?;
        let ids = {
            let mut stmt = tx
                .prepare(
                    "SELECT id FROM cards WHERE project_id = ?1 AND status = 'todo'
                 ORDER BY priority DESC, created_at ASC, id",
                )
                .map_err(board_io)?;
            let rows = stmt
                .query_map(params![project_id], |row| row.get::<_, String>(0))
                .map_err(board_io)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(board_io)?
        };
        let mut promoted = Vec::new();
        for id in ids {
            let mut card = Self::card_in(&tx, &id)?;
            if Self::promote_if_clear(&tx, &mut card)? {
                promoted.push(card);
            }
        }
        tx.commit().map_err(board_io)?;
        Ok(promoted)
    }

    fn card_in(conn: &Connection, id: &str) -> Result<Card, BoardError> {
        let payload: String = conn
            .query_row(
                "SELECT payload FROM cards WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .map_err(|_| BoardError::NotFound(id.to_string()))?;
        serde_json::from_str(&payload).map_err(|e| BoardError::Corrupt(e.to_string()))
    }

    pub fn card(&self, id: &str) -> Result<Card, BoardError> {
        let conn = self.lock()?;
        Self::card_in(&conn, id)
    }

    pub(crate) fn card_moves(&self, card: &Card) -> Result<CardMoves, BoardError> {
        let conn = self.lock()?;
        let blocked_todo = card.status == CardStatus::Todo
            && Self::active_block_source(&conn, &card.id)?.is_some();
        let mut moves = CardMoves::for_card(card.status, blocked_todo);
        if matches!(
            card.status,
            CardStatus::Draft | CardStatus::Triage | CardStatus::Todo
        ) && Self::require_early_close_allowed(&conn, card).is_err()
        {
            moves.allowed_moves = if card.status == CardStatus::Draft {
                &[CardStatus::Ready]
            } else {
                &[]
            };
            moves
                .allowed_actions
                .retain(|&action| !matches!(action, "cancel" | "archive"));
        }
        if card.status == CardStatus::Triage && auto_triage::is_tracker(&conn, &card.id)? {
            moves.allowed_actions.retain(|action| *action != "specify");
        }
        Ok(moves)
    }

    pub(crate) fn set_owner_profile(&self, id: &str, profile: &str) -> Result<Card, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let mut card = Self::card_in(&tx, id)?;
        let delegated: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM delegated_assignments WHERE card_id=?1 OR parent_id=?1)",
            [id], |row| row.get(0),
        ).map_err(board_io)?;
        Self::reject_queued_model(&tx, id)?;
        if !matches!(
            card.status,
            CardStatus::Draft
                | CardStatus::Triage
                | CardStatus::Todo
                | CardStatus::Blocked
                | CardStatus::Ready
        ) || card.recipe.is_some()
            || delegated
        {
            return Err(BoardError::Io(
                "Only an idle, standalone card can change its owner profile.".into(),
            ));
        }
        card.owner_profile = profile.into();
        Self::save(&tx, &card)?;
        Self::event(&tx, id, "card.owner_profile", profile)?;
        tx.commit().map_err(board_io)?;
        Ok(card)
    }

    /// Inspect a card. This records an event but reserves no attempt and
    /// changes no status: viewing must never start work.
    pub fn inspect(&self, id: &str) -> Result<Card, BoardError> {
        let conn = self.lock()?;
        let card = Self::card_in(&conn, id)?;
        Self::event(&conn, id, "card.inspected", card.status.as_str())?;
        Ok(card)
    }

    fn transition(&self, id: &str, to: CardStatus, kind: &str) -> Result<Card, BoardError> {
        self.transition_checked(id, to, kind, false)
    }

    fn transition_checked(
        &self,
        id: &str,
        to: CardStatus,
        kind: &str,
        require_idle: bool,
    ) -> Result<Card, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let mut card = Self::card_in(&tx, id)?;
        Self::transition_in(&tx, &mut card, to, kind, require_idle, None)?;
        tx.commit().map_err(board_io)?;
        Ok(card)
    }

    fn require_early_close_allowed(conn: &Connection, card: &Card) -> Result<(), BoardError> {
        auto_triage::require_early_close_allowed(conn, card)?;
        delegation::require_early_close_allowed(conn, card)
    }

    fn transition_in(
        conn: &Connection,
        card: &mut Card,
        to: CardStatus,
        kind: &str,
        require_idle: bool,
        actor: Option<&agent_writes::Actor<'_>>,
    ) -> Result<(), BoardError> {
        let id = card.id.clone();
        let id = id.as_str();
        best_of::require_idle(conn, id)?;
        if require_idle && card.status == CardStatus::Running {
            return Err(BoardError::InvalidTransition {
                from: card.status,
                to,
            });
        }
        if require_idle && card.status == to {
            return Ok(());
        }
        // A blocked Todo can retain an attempt. The early-close transitions
        // must not close a card while its worker still owns that attempt.
        if matches!(
            card.status,
            CardStatus::Draft | CardStatus::Triage | CardStatus::Todo
        ) && matches!(to, CardStatus::Canceled | CardStatus::Archived)
        {
            Self::require_early_close_allowed(conn, card)?;
        }
        publication::require_idle(conn, id)?;
        let manual_rework = card.status == CardStatus::Todo
            && to == CardStatus::Ready
            && review::held_for_manual_rework(conn, id)?
            && !Self::has_open_parent(conn, id)?;
        let allowed = manual_rework || card.status.move_targets().contains(&to);
        if !allowed {
            return Err(BoardError::InvalidTransition {
                from: card.status,
                to,
            });
        }
        if to == CardStatus::Ready {
            Self::release_hold_in(conn, id)?;
        }
        let source = if card.status == CardStatus::Blocked && to == CardStatus::Ready {
            Self::reject_spending_unblock(conn, id)?;
            let source = Self::active_block_source(conn, id)?;
            Self::reject_queued_model(conn, id)?;
            source
        } else {
            None
        };
        if let Some(source) = source {
            if actor.is_some() && Self::unblocked_target(conn, id, Some(&source))? != to {
                return Err(BoardError::Io(
                    "This card cannot move to ready while its review or dependency blocks it."
                        .into(),
                ));
            }
            Self::unblock_in(conn, card, Some(&source), kind)?;
        } else {
            Self::move_card(conn, card, to, kind, to.as_str())?;
        }
        if let Some(actor) = actor {
            Self::event(
                conn,
                id,
                "board.agent_move",
                &actor.detail(&format!("Moved to {}", card.status.as_str())),
            )?;
        }
        if manual_rework {
            conn.execute("DELETE FROM review_manual_queue WHERE card_id = ?1", [id])
                .map_err(board_io)?;
        }
        if matches!(to, CardStatus::Archived | CardStatus::Canceled) {
            Self::clear_active_block(conn, id)?;
        }
        if to == CardStatus::Archived {
            Self::release_children_in(conn, id, actor)?;
        }
        Ok(())
    }

    pub fn ready(&self, id: &str) -> Result<Card, BoardError> {
        self.transition(id, CardStatus::Ready, "card.ready")
    }

    /// A schedule may admit a Draft but cannot clear a hold. Check the
    /// current phase in the write transaction so a concurrent block wins.
    pub(crate) fn ready_scheduled_card(
        &self,
        id: &str,
    ) -> Result<(), crate::card_run_lifecycle::AdmissionRefusal> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let mut card = Self::card_in(&tx, id)?;
        let hold = tx
            .query_row(
                "SELECT kind, reason FROM blocks WHERE card_id = ?1 AND active
                 ORDER BY created_at DESC LIMIT 1",
                [id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(board_io)?;
        if let Some((kind, reason)) = hold {
            return Err(
                if matches!(
                    kind.as_str(),
                    "waiting_on_model"
                        | "waiting_on_children"
                        | "waiting_on_forge"
                        | "spending_limit"
                        | "spending_limit_with_edits"
                ) {
                    crate::card_run_lifecycle::AdmissionRefusal::waiting(reason)
                } else {
                    crate::card_run_lifecycle::AdmissionRefusal::permanent(reason)
                },
            );
        }
        match card.status {
            CardStatus::Ready => {}
            CardStatus::Draft => {
                Self::transition_in(&tx, &mut card, CardStatus::Ready, "card.ready", true, None)?;
            }
            CardStatus::Running => {
                return Err(crate::card_run_lifecycle::AdmissionRefusal::waiting(
                    "already running",
                ));
            }
            status => {
                return Err(crate::card_run_lifecycle::AdmissionRefusal::permanent(
                    format!("card is not ready: {status:?}"),
                ));
            }
        }
        tx.commit().map_err(board_io)?;
        Ok(())
    }

    pub fn mark_running(&self, id: &str) -> Result<Card, BoardError> {
        self.transition(id, CardStatus::Running, "card.dispatched")
    }

    pub(crate) fn move_goal_card(&self, id: &str, status: CardStatus) -> Result<Card, BoardError> {
        self.transition_checked(id, status, "card.moved", true)
    }

    pub fn block(&self, id: &str) -> Result<Card, BoardError> {
        self.transition(id, CardStatus::Blocked, "card.blocked")
    }

    pub fn block_card(&self, id: &str, kind: BlockKind, reason: &str) -> Result<Card, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        best_of::require_idle(&tx, id)?;
        publication::require_idle(&tx, id)?;
        let card = Self::block_in(&tx, id, kind, reason)?;
        tx.commit().map_err(board_io)?;
        Ok(card)
    }

    pub(crate) fn block_queued_refusal(&self, id: &str, reason: &str) -> Result<(), BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        match Self::card_in(&tx, id) {
            Ok(card)
                if card.status == CardStatus::Ready
                    && Self::active_block_source(&tx, id)?.is_none()
                    && !best_of::active(&tx, id)? =>
            {
                Self::block_in(&tx, id, BlockKind::Capability, reason)?;
            }
            Ok(_) | Err(BoardError::NotFound(_)) => {}
            Err(error) => return Err(error),
        }
        tx.commit().map_err(board_io)
    }

    fn block_in(
        conn: &Connection,
        id: &str,
        kind: BlockKind,
        reason: &str,
    ) -> Result<Card, BoardError> {
        Self::block_with_recurrence(conn, id, kind, reason, true)
    }

    fn block_with_recurrence(
        conn: &Connection,
        id: &str,
        kind: BlockKind,
        reason: &str,
        triage_repeats: bool,
    ) -> Result<Card, BoardError> {
        let mut card = Self::card_in(conn, id)?;
        if !card.status.can_block(false) || Self::active_block_source(conn, id)?.is_some() {
            return Err(BoardError::InvalidTransition {
                from: card.status,
                to: CardStatus::Blocked,
            });
        }
        let previous: Option<u32> = conn
            .query_row(
                "SELECT count FROM blocks WHERE card_id = ?1 AND kind = ?2 AND reason = ?3",
                params![id, kind.as_str(), reason],
                |row| row.get(0),
            )
            .optional()
            .map_err(board_io)?;
        let block = Block {
            card_id: id.to_string(),
            kind,
            reason: reason.to_string(),
            count: previous.unwrap_or(0).saturating_add(1),
            source_phase: card.status,
            created_at: Utc::now(),
        };
        let (to, event) = if triage_repeats
            && block.count >= BLOCK_RECURRENCE_LIMIT
            && !matches!(
                kind,
                BlockKind::SpendingLimit
                    | BlockKind::SpendingLimitWithEdits
                    | BlockKind::ProviderQuota
            ) {
            (CardStatus::Triage, "block.recurrence_triage")
        } else if kind == BlockKind::Dependency && Self::has_open_parent(conn, id)? {
            (CardStatus::Todo, "dependency_wait")
        } else {
            (CardStatus::Blocked, "card.blocked")
        };
        conn.execute(
            "INSERT INTO blocks (card_id, kind, reason, count, source_phase, created_at, active)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(card_id, kind, reason) DO UPDATE SET
                 count=excluded.count, source_phase=excluded.source_phase,
                 created_at=excluded.created_at, active=excluded.active",
            params![
                id,
                kind.as_str(),
                reason,
                block.count,
                block.source_phase.as_str(),
                block.created_at.to_rfc3339(),
                to != CardStatus::Triage
            ],
        )
        .map_err(board_io)?;
        let detail =
            serde_json::to_string(&block).map_err(|e| BoardError::Corrupt(e.to_string()))?;
        Self::move_card(conn, &mut card, to, event, &detail)?;
        Ok(card)
    }

    /// Record a terminal block from the circuit breaker, whatever phase the
    /// card sits in (a recurring failure can have triaged it). Unlike
    /// block_card this never demotes to Triage: the breaker's block is the
    /// card's resting state until the operator unblocks it.
    pub fn force_block(&self, id: &str, kind: BlockKind, reason: &str) -> Result<Card, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let mut card = Self::card_in(&tx, id)?;
        best_of::require_idle(&tx, id)?;
        Self::force_block_in(&tx, &mut card, kind, reason)?;
        tx.commit().map_err(board_io)?;
        Ok(card)
    }

    fn force_block_in(
        tx: &Connection,
        card: &mut Card,
        kind: BlockKind,
        reason: &str,
    ) -> Result<(), BoardError> {
        let id = card.id.as_str();
        let previous: Option<u32> = tx
            .query_row(
                "SELECT count FROM blocks WHERE card_id = ?1 AND kind = ?2 AND reason = ?3",
                params![id, kind.as_str(), reason],
                |row| row.get(0),
            )
            .optional()
            .map_err(board_io)?;
        let block = Block {
            card_id: id.to_string(),
            kind,
            reason: reason.to_string(),
            count: previous.unwrap_or(0).saturating_add(1),
            source_phase: card.status,
            created_at: Utc::now(),
        };
        let detail =
            serde_json::to_string(&block).map_err(|e| BoardError::Corrupt(e.to_string()))?;
        tx.execute(
            "INSERT INTO blocks (card_id, kind, reason, count, source_phase, created_at, active)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1)
             ON CONFLICT(card_id, kind, reason) DO UPDATE SET
                 count=excluded.count, source_phase=excluded.source_phase,
                 created_at=excluded.created_at, active=1",
            params![
                id,
                kind.as_str(),
                reason,
                block.count,
                block.source_phase.as_str(),
                block.created_at.to_rfc3339(),
            ],
        )
        .map_err(board_io)?;
        if card.status != CardStatus::Blocked {
            Self::move_card(tx, card, CardStatus::Blocked, "card.blocked", &detail)?;
        }
        Ok(())
    }

    pub fn unblock_card(&self, id: &str) -> Result<Card, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let card = Self::unblock_card_in(&tx, id)?;
        tx.commit().map_err(board_io)?;
        Ok(card)
    }

    /// The operator's unblock and its preconditions.
    fn unblock_card_in(conn: &Connection, id: &str) -> Result<Card, BoardError> {
        let mut card = Self::card_in(conn, id)?;
        publication::require_idle(conn, id)?;
        Self::reject_spending_unblock(conn, id)?;
        Self::reject_queued_model(conn, id)?;
        let source = Self::active_block_source(conn, id)?;
        if !card.status.can_unblock(source.is_some()) {
            return Err(BoardError::InvalidTransition {
                from: card.status,
                to: CardStatus::Ready,
            });
        }
        Self::unblock_in(conn, &mut card, source.as_deref(), "card.unblocked")?;
        Ok(card)
    }

    /// Resolve only the active block owned by this interaction, not another
    /// operator block that may have superseded it.
    pub(crate) fn unblock_interaction(&self, id: &str, reason: &str) -> Result<bool, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let Some(source) = Self::interaction_block(&tx, id, reason)? else {
            return Ok(false);
        };
        let mut card = Self::card_in(&tx, id)?;
        Self::unblock_in(&tx, &mut card, Some(&source), "card.unblocked")?;
        tx.commit().map_err(board_io)?;
        Ok(true)
    }

    pub(crate) fn owns_interaction_block(
        &self,
        id: &str,
        reason: &str,
    ) -> Result<bool, BoardError> {
        Ok(Self::interaction_block(&*self.lock()?, id, reason)?.is_some())
    }

    fn interaction_block(
        conn: &Connection,
        id: &str,
        reason: &str,
    ) -> Result<Option<String>, BoardError> {
        conn.query_row(
            "SELECT blocks.source_phase FROM blocks JOIN cards ON cards.id=blocks.card_id
             WHERE cards.status='blocked' AND card_id=?1 AND kind='needs_input' AND reason=?2 AND active",
            params![id, reason], |row| row.get(0),
        ).optional().map_err(board_io)
    }

    fn active_block_source(conn: &Connection, id: &str) -> Result<Option<String>, BoardError> {
        conn.query_row(
            "SELECT source_phase FROM blocks WHERE card_id = ?1 AND active",
            params![id],
            |row| row.get(0),
        )
        .optional()
        .map_err(board_io)
    }

    fn clear_active_block(conn: &Connection, id: &str) -> Result<bool, BoardError> {
        conn.execute(
            "UPDATE blocks SET active = 0 WHERE card_id = ?1 AND active",
            params![id],
        )
        .map(|changed| changed != 0)
        .map_err(board_io)
    }

    fn unblock_in(
        conn: &Connection,
        card: &mut Card,
        source: Option<&str>,
        event: &str,
    ) -> Result<(), BoardError> {
        let to = Self::unblocked_target(conn, &card.id, source)?;
        Self::clear_active_block(conn, &card.id)?;
        Self::move_card(conn, card, to, event, to.as_str())
    }

    fn unblocked_target(
        conn: &Connection,
        id: &str,
        source: Option<&str>,
    ) -> Result<CardStatus, BoardError> {
        Ok(if source == Some(CardStatus::Review.as_str()) {
            CardStatus::Review
        } else if Self::has_open_parent(conn, id)? {
            CardStatus::Todo
        } else {
            CardStatus::Ready
        })
    }

    pub fn pause(&self, id: &str) -> Result<Card, BoardError> {
        self.transition(id, CardStatus::Paused, "card.paused")
    }
    pub fn cancel(&self, id: &str) -> Result<Card, BoardError> {
        self.transition(id, CardStatus::Canceled, "card.canceled")
    }
    pub fn resume(&self, id: &str) -> Result<Card, BoardError> {
        self.transition(id, CardStatus::Ready, "card.resumed")
    }
    pub fn request_review(&self, id: &str) -> Result<Card, BoardError> {
        self.transition(id, CardStatus::Review, "card.review")
    }

    pub fn mark_done(&self, id: &str) -> Result<Card, BoardError> {
        self.complete(id, "", "{}", false)
    }

    pub fn request_changes(
        &self,
        id: &str,
        reviewer: &str,
        rationale: &str,
    ) -> Result<Card, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let mut card = Self::card_in(&tx, id)?;
        if !card.status.can_request_changes() {
            return Err(BoardError::InvalidTransition {
                from: card.status,
                to: CardStatus::Ready,
            });
        }
        review::require_not_pending(&tx, id)?;
        let to = if Self::has_open_parent(&tx, id)? {
            CardStatus::Todo
        } else {
            CardStatus::Ready
        };
        let detail = serde_json::json!({"reviewer": reviewer, "rationale": rationale, "to": to});
        Self::move_card(
            &tx,
            &mut card,
            to,
            "review.changes_requested",
            &detail.to_string(),
        )?;
        tx.commit().map_err(board_io)?;
        Ok(card)
    }

    pub fn reopen_review(&self, id: &str) -> Result<Card, BoardError> {
        self.transition(id, CardStatus::Review, "review.reopened")
    }

    pub fn archive(&self, id: &str) -> Result<Card, BoardError> {
        self.transition(id, CardStatus::Archived, "card.archived")
    }

    pub fn set_completion_contract(
        &self,
        id: &str,
        required_checks: &[&str],
    ) -> Result<(), BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        Self::card_in(&tx, id)?;
        publication::require_idle(&tx, id)?;
        let checks = serde_json::json!(required_checks).to_string();
        tx.execute(
            "INSERT INTO completion_contracts (card_id, required_checks) VALUES (?1, ?2)
             ON CONFLICT(card_id) DO UPDATE SET required_checks=excluded.required_checks",
            params![id, checks],
        )
        .map_err(board_io)?;
        Self::event(&tx, id, "completion.contract_set", &checks)?;
        tx.commit().map_err(board_io)
    }

    pub fn complete_card(
        &self,
        id: &str,
        summary: &str,
        metadata_json: &str,
    ) -> Result<Card, BoardError> {
        self.complete(id, summary, metadata_json, true)
    }

    fn complete(
        &self,
        id: &str,
        summary: &str,
        metadata_json: &str,
        allow_running: bool,
    ) -> Result<Card, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let mut card = Self::card_in(&tx, id)?;
        best_of::require_idle(&tx, id)?;
        if !card.status.can_complete(allow_running) {
            return Err(BoardError::InvalidTransition {
                from: card.status,
                to: CardStatus::Done,
            });
        }
        if card.status == CardStatus::Review {
            review::require_legacy_review(&tx, id)?;
        }
        Self::complete_in(&tx, &mut card, summary, metadata_json)?;
        tx.commit().map_err(board_io)?;
        Ok(card)
    }

    fn complete_in(
        conn: &Connection,
        card: &mut Card,
        summary: &str,
        metadata_json: &str,
    ) -> Result<(), BoardError> {
        let id = &card.id;
        let metadata: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(metadata_json)
                .map_err(|e| BoardError::InvalidCompletionMetadata(e.to_string()))?;
        let passed: Vec<String> = match metadata.get("checks_passed") {
            None => Vec::new(),
            Some(value) => serde_json::from_value(value.clone()).map_err(|e| {
                BoardError::InvalidCompletionMetadata(format!("checks_passed: {e}"))
            })?,
        };
        Self::check_completion_contract(conn, id, &passed)?;
        // A card that an older version requeued can still hold a handoff.
        Self::retire_handoff(conn, id, None)?;
        conn.execute(
            "INSERT INTO card_handoffs (card_id, summary, metadata_json, created_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![id, summary, metadata_json, Utc::now().to_rfc3339()],
        )
        .map_err(board_io)?;
        conn.execute("DELETE FROM blocks WHERE card_id = ?1", params![id])
            .map_err(board_io)?;
        // Releasing children depends on the persisted parent being done.
        Self::move_card(conn, card, CardStatus::Done, "card.done", "done")?;
        Self::close_open_attempts(conn, card)?;
        Self::release_children(conn, &card.id)
    }

    /// Keep the old handoff as history, not as proof for a new run. `from`
    /// records the reopen of a card that has no handoff.
    fn retire_handoff(
        conn: &Connection,
        card_id: &str,
        from: Option<CardStatus>,
    ) -> Result<(), BoardError> {
        let handoff: Option<String> = conn
            .query_row(
                "SELECT json_object('summary',summary,'metadata_json',metadata_json,'created_at',created_at) FROM card_handoffs WHERE card_id=?1",
                [card_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(board_io)?;
        if let Some(detail) = handoff.as_deref().or(from.map(CardStatus::as_str)) {
            Self::event(conn, card_id, "card.reopened", detail)?;
            conn.execute("DELETE FROM card_handoffs WHERE card_id=?1", [card_id])
                .map_err(board_io)?;
        }
        Ok(())
    }

    /// Completion is a terminal handoff for any run that still holds the card
    /// (ADR 0004): close its open attempts so the completed card has no
    /// running attempt. A late worker handoff is then refused by the existing
    /// finished_at checks; nothing replays.
    fn close_open_attempts(conn: &Connection, card: &Card) -> Result<(), BoardError> {
        let card_id = &card.id;
        let mut stmt = conn
            .prepare(
                "SELECT id, payload FROM attempts
                 WHERE card_id = ?1 AND json_extract(payload, '$.finished_at') IS NULL",
            )
            .map_err(board_io)?;
        let rows = stmt
            .query_map(params![card_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(board_io)?;
        let open = rows.collect::<Result<Vec<_>, _>>().map_err(board_io)?;
        use crate::card_run_lifecycle::Exit;
        for (id, payload) in open {
            let mut attempt: Attempt =
                serde_json::from_str(&payload).map_err(|e| BoardError::Corrupt(e.to_string()))?;
            attempt.finished_at = Some(Utc::now());
            let payload =
                serde_json::to_string(&attempt).map_err(|e| BoardError::Corrupt(e.to_string()))?;
            conn.execute(
                "UPDATE attempts SET status = 'released', payload = ?1 WHERE id = ?2",
                params![payload, id],
            )
            .map_err(board_io)?;
            Self::event(conn, card_id, "attempt.released", &id)?;
            crate::card_run_lifecycle::close_in(conn, &id, Exit::Released, card.status)?;
        }
        Ok(())
    }

    fn check_completion_contract(
        conn: &Connection,
        id: &str,
        passed: &[String],
    ) -> Result<(), BoardError> {
        let required: Option<String> = conn
            .query_row(
                "SELECT required_checks FROM completion_contracts WHERE card_id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()
            .map_err(board_io)?;
        if let Some(required) = required {
            let required: Vec<String> =
                serde_json::from_str(&required).map_err(|e| BoardError::Corrupt(e.to_string()))?;
            let missing: Vec<_> = required
                .into_iter()
                .filter(|check| !passed.contains(check))
                .collect();
            if !missing.is_empty() {
                return Err(BoardError::MissingCompletionChecks(missing));
            }
        }
        Ok(())
    }

    pub fn events(&self, id: &str) -> Result<Vec<Event>, BoardError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT seq, at, card_id, kind, detail FROM events
                 WHERE card_id = ?1 ORDER BY seq ASC",
            )
            .map_err(|e| BoardError::Io(e.to_string()))?;
        let rows = stmt
            .query_map(params![id], |row| {
                let at: String = row.get(1)?;
                Ok(Event {
                    seq: row.get(0)?,
                    at: at.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
                    card_id: row.get(2)?,
                    kind: row.get(3)?,
                    detail: row.get(4)?,
                })
            })
            .map_err(|e| BoardError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| BoardError::Io(e.to_string()))
    }

    /// The time of the newest card event of each project, in one read that
    /// takes one indexed row for each card.
    pub(crate) fn latest_card_events(
        &self,
    ) -> Result<std::collections::HashMap<String, DateTime<Utc>>, BoardError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT c.project_id, MAX((SELECT at FROM events e WHERE e.card_id = c.id
                                           ORDER BY e.seq DESC LIMIT 1))
                 FROM cards c GROUP BY c.project_id",
            )
            .map_err(board_io)?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
            })
            .map_err(board_io)?;
        let mut latest = std::collections::HashMap::new();
        for row in rows {
            let (project, at) = row.map_err(board_io)?;
            if let Some(at) = at {
                let at = at.parse().map_err(|_| BoardError::Corrupt(at.clone()))?;
                latest.insert(project, at);
            }
        }
        Ok(latest)
    }

    /// Stored card limits and recipe budgets by card id, in two reads.
    #[allow(clippy::type_complexity)]
    pub(crate) fn all_card_limits(
        &self,
    ) -> Result<
        (
            std::collections::BTreeMap<String, String>,
            std::collections::BTreeMap<String, f64>,
        ),
        BoardError,
    > {
        let conn = self.lock()?;
        let cards = conn
            .prepare("SELECT id, config FROM spending_cards")
            .map_err(board_io)?
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(board_io)?
            .collect::<Result<_, _>>()
            .map_err(board_io)?;
        let recipes = conn
            .prepare("SELECT card_id, limit_usd FROM recipe_runs WHERE limit_usd IS NOT NULL")
            .map_err(board_io)?
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, f64>(1)?))
            })
            .map_err(board_io)?
            .collect::<Result<_, _>>()
            .map_err(board_io)?;
        Ok((cards, recipes))
    }

    pub fn all_events(&self) -> Result<Vec<Event>, BoardError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare("SELECT seq, at, card_id, kind, detail FROM events ORDER BY seq ASC")
            .map_err(|e| BoardError::Io(e.to_string()))?;
        let rows = stmt
            .query_map([], |row| {
                let at: String = row.get(1)?;
                Ok(Event {
                    seq: row.get(0)?,
                    at: at.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
                    card_id: row.get(2)?,
                    kind: row.get(3)?,
                    detail: row.get(4)?,
                })
            })
            .map_err(|e| BoardError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| BoardError::Io(e.to_string()))
    }

    /// A page of project events around a seq cursor. `after` returns events
    /// with a higher seq (forward polling); `before` returns the highest-seq
    /// events below the cursor (backfill); neither returns the newest page.
    /// The window never spans cards of another project.
    pub fn project_events(
        &self,
        project_id: &str,
        after: Option<i64>,
        before: Option<i64>,
        limit: i64,
    ) -> Result<ActivityPage, BoardError> {
        let conn = self.lock()?;
        let scope = "FROM events e JOIN cards c ON c.id = e.card_id WHERE c.project_id = ?1";
        let total: i64 = conn
            .query_row(
                &format!("SELECT COUNT(*) {scope}"),
                params![project_id],
                |row| row.get(0),
            )
            .map_err(|e| BoardError::Io(e.to_string()))?;
        let (bound, desc) = match (after, before) {
            (Some(cursor), _) => (format!(" AND e.seq > {cursor}"), false),
            (None, Some(cursor)) => (format!(" AND e.seq < {cursor}"), true),
            (None, None) => (String::new(), true),
        };
        let mut stmt = conn
            .prepare(&format!(
                "SELECT e.seq, e.at, e.card_id, e.kind, e.detail {scope}{bound}
                 ORDER BY e.seq {} LIMIT {limit}",
                if desc { "DESC" } else { "ASC" }
            ))
            .map_err(|e| BoardError::Io(e.to_string()))?;
        let rows = stmt
            .query_map(params![project_id], |row| {
                let at: String = row.get(1)?;
                Ok(Event {
                    seq: row.get(0)?,
                    at: at.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
                    card_id: row.get(2)?,
                    kind: row.get(3)?,
                    detail: row.get(4)?,
                })
            })
            .map_err(|e| BoardError::Io(e.to_string()))?;
        let mut events: Vec<Event> = rows
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| BoardError::Io(e.to_string()))?;
        if desc {
            events.reverse();
        }
        // Window bounds: the returned events, or the cursor when the page is empty.
        // Saturating keeps i64::MAX / 0 cursors from wrapping.
        let lo = events
            .first()
            .map(|e| e.seq)
            .or(after.map(|a| a.saturating_add(1)))
            .unwrap_or(i64::MIN);
        let hi = events
            .last()
            .map(|e| e.seq)
            .or(before.map(|b| b.saturating_sub(1)))
            .unwrap_or(i64::MAX);
        let exists = |bound_sql: &str, edge: i64| -> Result<bool, BoardError> {
            let found: bool = conn
                .query_row(
                    &format!("SELECT EXISTS(SELECT 1 {scope} AND {bound_sql})"),
                    params![project_id, edge],
                    |row| row.get(0),
                )
                .map_err(|e| BoardError::Io(e.to_string()))?;
            Ok(found)
        };
        Ok(ActivityPage {
            events,
            total,
            has_older: exists("e.seq < ?2", lo)?,
            has_newer: exists("e.seq > ?2", hi)?,
        })
    }

    /// All cards in a project, newest first.
    pub fn cards(&self, project_id: &str) -> Result<Vec<Card>, BoardError> {
        Self::cards_in(&*self.lock()?, project_id)
    }

    fn cards_in(conn: &Connection, project_id: &str) -> Result<Vec<Card>, BoardError> {
        let mut stmt = conn
            .prepare(
                "SELECT payload FROM cards WHERE project_id = ?1
                 ORDER BY priority DESC, created_at ASC",
            )
            .map_err(|e| BoardError::Io(e.to_string()))?;
        let rows = stmt
            .query_map(params![project_id], |row| {
                let payload: String = row.get(0)?;
                serde_json::from_str(&payload).map_err(|_| rusqlite::Error::InvalidQuery)
            })
            .map_err(|e| BoardError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| BoardError::Io(e.to_string()))
    }

    /// Read cards and every per-card decision input in one transaction.
    pub(crate) fn dispatch_snapshot(
        &self,
        project_id: &str,
        target: Option<&str>,
        manual: bool,
    ) -> Result<DispatchSnapshot, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(board_io)?;
        let cards = Self::cards_in(&tx, project_id)?;
        let finished: HashSet<_> = cards
            .iter()
            .filter(|c| matches!(c.status, CardStatus::Done | CardStatus::Archived))
            .map(|c| c.id.as_str())
            .collect();
        let mut candidates = Vec::new();
        let active_slots = best_of::active_slots(&tx, project_id)?;
        let mut awaiting_autonomous = HashSet::new();
        let mut best_of_active = HashSet::new();
        let mut pending_children = HashMap::new();
        for card in &cards {
            if target.is_some_and(|id| id != card.id)
                || card.recipe.is_some()
                || !matches!(card.status, CardStatus::Todo | CardStatus::Ready)
            {
                continue;
            }
            let children = Self::pending_children_in(&tx, &card.id)?;
            if !children.is_empty() {
                pending_children.insert(card.id.clone(), children);
                continue;
            }
            if card.status != CardStatus::Ready
                || card
                    .dependencies
                    .iter()
                    .any(|id| !finished.contains(id.as_str()))
            {
                continue;
            }
            if !manual && Self::awaits_autonomous_dispatch_in(&tx, project_id, &card.id)? {
                awaiting_autonomous.insert(card.id.clone());
            } else if best_of::active(&tx, &card.id)? {
                best_of_active.insert(card.id.clone());
            } else {
                candidates.push(&card.id);
            }
        }
        // Validate completion evidence only for eligible candidates. A bad
        // timestamp must not turn an unknown outcome into permission to run.
        let mut running_attempts = HashSet::new();
        if !candidates.is_empty() {
            let mut stmt = tx
                .prepare("SELECT card_id, payload FROM attempts WHERE card_id IN (SELECT value FROM json_each(?1))")
                .map_err(board_io)?;
            let mut rows = stmt
                .query([serde_json::json!(candidates).to_string()])
                .map_err(board_io)?;
            while let Some(row) = rows.next().map_err(board_io)? {
                let payload: String = row.get(1).map_err(board_io)?;
                let attempt: Attempt = serde_json::from_str(&payload)
                    .map_err(|_| BoardError::Io("invalid attempt record".into()))?;
                if attempt.finished_at.is_none() {
                    running_attempts.insert(row.get(0).map_err(board_io)?);
                }
            }
        }
        tx.commit().map_err(board_io)?;
        Ok(DispatchSnapshot {
            cards,
            active_slots,
            awaiting_autonomous,
            best_of_active,
            running_attempts,
            pending_children,
        })
    }

    fn reaches(conn: &Connection, from: &str, target: &str, seen: &mut Vec<String>) -> bool {
        if from == target {
            return true;
        }
        if seen.iter().any(|s| s == from) {
            return false;
        }
        seen.push(from.to_string());
        let mut stmt = match conn.prepare(
            "SELECT dep_id FROM deps WHERE card_id=?1
             UNION ALL SELECT card_id FROM auto_triage_children WHERE source_id=?1",
        ) {
            Ok(stmt) => stmt,
            Err(_) => return false,
        };
        let deps: Vec<String> = stmt
            .query_map(params![from], |row| row.get(0))
            .ok()
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .collect();
        deps.into_iter()
            .any(|dep| Self::reaches(conn, &dep, target, seen))
    }

    /// Add an edge only when it cannot close a dependency cycle.
    pub fn add_dependency(&self, card_id: &str, dep_id: &str) -> Result<(), BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction()
            .map_err(|e| BoardError::Io(e.to_string()))?;
        best_of::require_idle(&tx, card_id)?;
        if Self::reaches(&tx, dep_id, card_id, &mut Vec::new()) {
            return Err(BoardError::Cycle(format!("{card_id} -> {dep_id}")));
        }
        tx.execute(
            "INSERT OR IGNORE INTO deps (card_id, dep_id) VALUES (?1, ?2)",
            params![card_id, dep_id],
        )
        .map_err(|e| BoardError::Io(e.to_string()))?;
        let mut card = Self::card_in(&tx, card_id)?;
        if !card.dependencies.iter().any(|d| d == dep_id) {
            card.dependencies.push(dep_id.to_string());
            Self::save(&tx, &card)?;
        }
        Self::event(&tx, card_id, "dependency.added", dep_id)?;
        tx.commit().map_err(|e| BoardError::Io(e.to_string()))?;
        Ok(())
    }

    /// Add a parent-to-child edge and gate ready work until the parent closes.
    pub fn link(&self, parent: &str, child: &str) -> Result<(), BoardError> {
        self.link_child(parent, child, false)
    }

    pub fn decompose(&self, parent_id: &str, child_id: &str) -> Result<(), BoardError> {
        self.link_child(parent_id, child_id, true)
    }

    fn link_child(&self, parent: &str, child: &str, decomposition: bool) -> Result<(), BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let parent_card = Self::card_in(&tx, parent)?;
        let mut card = Self::card_in(&tx, child)?;
        Self::link_child_in(&tx, &parent_card, &mut card, decomposition, None)?;
        tx.commit().map_err(board_io)
    }

    fn link_child_in(
        conn: &Connection,
        parent_card: &Card,
        card: &mut Card,
        decomposition: bool,
        actor: Option<&agent_writes::Actor<'_>>,
    ) -> Result<(), BoardError> {
        let parent = parent_card.id.as_str();
        let child = card.id.clone();
        let child = child.as_str();
        best_of::require_idle(conn, child)?;
        if card.status == CardStatus::Running {
            return Err(BoardError::RunningChild(child.to_string()));
        }
        if Self::reaches(conn, parent, child, &mut Vec::new()) {
            return Err(BoardError::Cycle(format!("{child} -> {parent}")));
        }
        let detail = actor.map(|a| a.detail(&format!("dependency {parent}")));
        let detail = detail.as_deref().unwrap_or(parent);
        let inserted = conn
            .execute(
                "INSERT OR IGNORE INTO deps (card_id, dep_id) VALUES (?1, ?2)",
                params![child, parent],
            )
            .map_err(board_io)?
            != 0;
        if inserted {
            card.dependencies.push(parent.to_string());
            Self::event(conn, child, "dependency.added", detail)?;
        }
        if decomposition {
            Self::event(conn, child, "dependency.decomposed", detail)?;
        }
        let waits = !parent_card.status.satisfies_dependency();
        let demote =
            card.status == CardStatus::Ready || (decomposition && card.status == CardStatus::Draft);
        if waits && demote {
            Self::move_card(conn, card, CardStatus::Todo, "dependency_wait", detail)?;
        } else if inserted {
            Self::save(conn, card)?;
            if waits {
                Self::event(conn, child, "dependency_wait", detail)?;
            }
        }
        Ok(())
    }

    pub fn unlink(&self, parent: &str, child: &str) -> Result<(), BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let mut card = Self::card_in(&tx, child)?;
        Self::unlink_in(&tx, parent, &mut card, None)?;
        tx.commit().map_err(board_io)
    }

    fn unlink_in(
        conn: &Connection,
        parent: &str,
        card: &mut Card,
        actor: Option<&agent_writes::Actor<'_>>,
    ) -> Result<(), BoardError> {
        let child = card.id.clone();
        let removed = conn
            .execute(
                "DELETE FROM deps WHERE card_id = ?1 AND dep_id = ?2",
                params![child, parent],
            )
            .map_err(board_io)?;
        if removed != 0 {
            card.dependencies.retain(|dep| dep != parent);
            let detail = actor.map(|a| a.detail(&format!("dependency {parent}")));
            Self::event(
                conn,
                &child,
                "dependency.removed",
                detail.as_deref().unwrap_or(parent),
            )?;
            if !Self::promote_if_clear(conn, card)? {
                Self::save(conn, card)?;
            }
        }
        Ok(())
    }

    fn release_children(conn: &Connection, parent: &str) -> Result<(), BoardError> {
        Self::release_children_in(conn, parent, None)
    }

    fn release_children_in(
        conn: &Connection,
        parent: &str,
        actor: Option<&agent_writes::Actor<'_>>,
    ) -> Result<(), BoardError> {
        let ids = {
            let mut stmt = conn
                .prepare(
                    "SELECT cards.id FROM deps JOIN cards ON cards.id = deps.card_id
                 WHERE deps.dep_id = ?1 AND cards.status = 'todo'
                 ORDER BY cards.priority DESC, cards.created_at ASC, cards.id",
                )
                .map_err(board_io)?;
            let rows = stmt
                .query_map(params![parent], |row| row.get::<_, String>(0))
                .map_err(board_io)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(board_io)?
        };
        for id in ids {
            let mut child = Self::card_in(conn, &id)?;
            if let Some(actor) = actor {
                if child.project_id != actor.project {
                    continue;
                }
                agent_writes::require_idle(conn, &child)?;
            }
            if Self::promote_if_clear(conn, &mut child)? {
                if let Some(actor) = actor {
                    Self::event(
                        conn,
                        &id,
                        "board.agent_move",
                        &actor.detail(&format!("promoted after archiving dependency {parent}")),
                    )?;
                }
            }
        }
        Ok(())
    }

    pub fn ready_cards(&self, project_id: &str) -> Result<Vec<Card>, BoardError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT payload FROM cards WHERE project_id = ?1 AND status = 'ready'
                 ORDER BY priority DESC, created_at ASC",
            )
            .map_err(|e| BoardError::Io(e.to_string()))?;
        let rows = stmt
            .query_map(params![project_id], |row| {
                let payload: String = row.get(0)?;
                serde_json::from_str(&payload).map_err(|_| rusqlite::Error::InvalidQuery)
            })
            .map_err(|e| BoardError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| BoardError::Io(e.to_string()))
    }

    /// Persist an attempt row without changing card status.
    pub fn insert_attempt(&self, attempt: &Attempt) -> Result<(), BoardError> {
        let conn = self.lock()?;
        let payload =
            serde_json::to_string(attempt).map_err(|e| BoardError::Corrupt(e.to_string()))?;
        conn.execute(
            "INSERT INTO attempts (id, card_id, status, payload) VALUES (?1, ?2, ?3, ?4)",
            params![attempt.id, attempt.card_id, "reserved", payload],
        )
        .map_err(|e| BoardError::Io(format!("insert attempt: {e}")))?;
        Self::event(&conn, &attempt.card_id, "attempt.reserved", &attempt.id)?;
        Ok(())
    }

    /// Recorded blocks for a card, oldest first. The count field of an
    /// identical recurring block is how the circuit breaker bounds retries.
    pub fn blocks(&self, card_id: &str) -> Result<Vec<Block>, BoardError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT kind, reason, count, source_phase, created_at
                 FROM blocks WHERE card_id = ?1 ORDER BY created_at, kind",
            )
            .map_err(|e| BoardError::Io(e.to_string()))?;
        let rows = stmt
            .query_map(params![card_id], |row| {
                Ok(Block {
                    card_id: card_id.to_string(),
                    kind: row.get::<_, String>(0).and_then(|k| match k.as_str() {
                        "dependency" => Ok(BlockKind::Dependency),
                        "needs_input" => Ok(BlockKind::NeedsInput),
                        "capability" => Ok(BlockKind::Capability),
                        "transient" => Ok(BlockKind::Transient),
                        "provider_quota" => Ok(BlockKind::ProviderQuota),
                        "waiting_on_forge" => Ok(BlockKind::WaitingOnForge),
                        "waiting_on_model" => Ok(BlockKind::WaitingOnModel),
                        "forge_needs_input" => Ok(BlockKind::ForgeNeedsInput),
                        "waiting_on_children" => Ok(BlockKind::WaitingOnChildren),
                        "spending_limit" => Ok(BlockKind::SpendingLimit),
                        "spending_limit_with_edits" => Ok(BlockKind::SpendingLimitWithEdits),
                        _ => Err(rusqlite::Error::InvalidColumnType(
                            0,
                            "kind".into(),
                            rusqlite::types::Type::Text,
                        )),
                    })?,
                    reason: row.get(1)?,
                    count: row.get(2)?,
                    source_phase: {
                        let phase: String = row.get(3)?;
                        [
                            CardStatus::Draft,
                            CardStatus::Ready,
                            CardStatus::Running,
                            CardStatus::PlanReady,
                            CardStatus::Paused,
                            CardStatus::Blocked,
                            CardStatus::Review,
                            CardStatus::Done,
                            CardStatus::Canceled,
                            CardStatus::Triage,
                            CardStatus::Todo,
                            CardStatus::Archived,
                        ]
                        .into_iter()
                        .find(|status| status.as_str() == phase)
                        .ok_or(rusqlite::Error::InvalidColumnType(
                            3,
                            "source_phase".into(),
                            rusqlite::types::Type::Text,
                        ))?
                    },
                    created_at: row.get::<_, String>(4)?.parse().map_err(|_| {
                        rusqlite::Error::InvalidColumnType(
                            4,
                            "created_at".into(),
                            rusqlite::types::Type::Text,
                        )
                    })?,
                })
            })
            .map_err(|e| BoardError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| BoardError::Io(e.to_string()))
    }

    pub(crate) fn has_active_block(
        &self,
        card_id: &str,
        kind: BlockKind,
    ) -> Result<bool, BoardError> {
        self.lock()?
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM blocks WHERE card_id=?1 AND kind=?2 AND active)",
                params![card_id, kind.as_str()],
                |row| row.get(0),
            )
            .map_err(board_io)
    }

    pub fn attempts(&self, card_id: &str) -> Result<Vec<Attempt>, BoardError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare("SELECT payload FROM attempts WHERE card_id = ?1 ORDER BY id")
            .map_err(|e| BoardError::Io(e.to_string()))?;
        let rows = stmt
            .query_map(params![card_id], |row| {
                let payload: String = row.get(0)?;
                serde_json::from_str(&payload).map_err(|_| rusqlite::Error::InvalidQuery)
            })
            .map_err(|e| BoardError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| BoardError::Io(e.to_string()))
    }

    /// Persist the outcome and close its owning reservation before a retry
    /// can start. Failure evidence and the board transition are one write.
    pub(crate) fn finish_card_run(
        &self,
        attempt_id: &str,
        detail: &str,
        failure: Option<&str>,
        candidate: Option<review::Candidate<'_>>,
    ) -> Result<CardStatus, BoardError> {
        self.finish_delegated_run(attempt_id, detail, failure, candidate, None)
    }

    pub(crate) fn finish_delegated_run(
        &self,
        attempt_id: &str,
        detail: &str,
        failure: Option<&str>,
        candidate: Option<review::Candidate<'_>>,
        result: Option<&crate::delegation::Deliverable>,
    ) -> Result<CardStatus, BoardError> {
        self.finish_card_run_in(
            attempt_id,
            detail,
            failure.map(|reason| (BlockKind::Transient, reason)),
            candidate,
            result,
        )
    }

    pub(crate) fn finish_card_run_in(
        &self,
        attempt_id: &str,
        detail: &str,
        failure: Option<(BlockKind, &str)>,
        candidate: Option<review::Candidate<'_>>,
        result: Option<&crate::delegation::Deliverable>,
    ) -> Result<CardStatus, BoardError> {
        self.finish_run_with_projection(attempt_id, detail, failure, candidate, result, None, None)
    }

    pub(crate) fn finish_dispatch_failure(
        &self,
        attempt_id: &str,
        detail: &str,
        reason: &str,
        session: Option<&str>,
    ) -> Result<CardStatus, BoardError> {
        self.finish_run_with_projection(
            attempt_id,
            detail,
            Some((BlockKind::Transient, reason)),
            None,
            None,
            Some(session),
            None,
        )
    }

    /// Keep the session that runs a tracked attempt. A resumed phase reuses a
    /// session that is older than its attempt.
    pub(crate) fn record_run_session(
        &self,
        attempt: &str,
        session: &str,
    ) -> Result<(), BoardError> {
        crate::card_run_lifecycle::record_session_in(&*self.lock()?, attempt, session)
    }

    pub(crate) fn run_session(&self, attempt: &str) -> Result<Option<String>, BoardError> {
        crate::card_run_lifecycle::session_in(&*self.lock()?, attempt)
    }

    pub(crate) fn record_run_directory(
        &self,
        attempt: &str,
        directory: &std::path::Path,
    ) -> Result<(), BoardError> {
        // A path that is not UTF-8 stays unrecorded: no proof for it.
        let Some(directory) = directory.to_str() else {
            return Ok(());
        };
        crate::card_run_lifecycle::record_directory_in(&*self.lock()?, attempt, directory)
    }

    pub(crate) fn run_directory(&self, attempt: &str) -> Result<Option<PathBuf>, BoardError> {
        Ok(crate::card_run_lifecycle::directory_in(&*self.lock()?, attempt)?.map(PathBuf::from))
    }

    /// Every open attempt and its card, in one query on the open-attempt index.
    pub(crate) fn open_attempts(&self) -> Result<Vec<(Card, Attempt)>, BoardError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT c.payload, a.payload FROM attempts a JOIN cards c ON c.id=a.card_id
                 WHERE a.status='reserved' AND json_extract(a.payload,'$.finished_at') IS NULL",
            )
            .map_err(board_io)?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(board_io)?;
        rows.map(|row| {
            let (card, attempt) = row.map_err(board_io)?;
            let corrupt = |e: serde_json::Error| BoardError::Corrupt(e.to_string());
            Ok((
                serde_json::from_str(&card).map_err(corrupt)?,
                serde_json::from_str(&attempt).map_err(corrupt)?,
            ))
        })
        .collect()
    }

    /// The operator stopped a session of this card. Automation reads this in
    /// its own board transaction.
    pub(crate) fn record_session_stop(&self, card: &str, session: &str) -> Result<(), BoardError> {
        Self::event(
            &*self.lock()?,
            card,
            SESSION_STOPPED,
            &serde_json::json!({ "session_id": session }).to_string(),
        )
    }

    /// The recorded confinement of a tracked attempt, if it has a record.
    pub(crate) fn run_confined(&self, attempt: &str) -> Result<Option<bool>, BoardError> {
        crate::card_run_lifecycle::confined_in(&*self.lock()?, attempt)
    }

    pub(crate) fn weaken_run_confinement(&self, attempt: &str) -> Result<(), BoardError> {
        crate::card_run_lifecycle::weaken_in(&*self.lock()?, attempt)
    }

    /// True when the operator was already told that this attempt stays open.
    pub(crate) fn unresolved_attempt_reported(
        &self,
        card: &str,
        attempt: &str,
    ) -> Result<bool, BoardError> {
        self.lock()?
            .prepare(
                "SELECT 1 FROM events WHERE card_id=?1 AND kind='attempt.unresolved' AND detail=?2",
            )
            .and_then(|mut stmt| stmt.exists([card, attempt]))
            .map_err(board_io)
    }

    /// Call only after the notification was stored.
    pub(crate) fn record_unresolved_attempt(
        &self,
        card: &str,
        attempt: &str,
    ) -> Result<(), BoardError> {
        Self::event(&*self.lock()?, card, "attempt.unresolved", attempt)
    }

    pub(crate) fn has_open_tracked_attempt(&self, attempt: &str) -> Result<bool, BoardError> {
        crate::card_run_lifecycle::open_in(&*self.lock()?, attempt)
    }

    /// Close an attempt whose worker can no longer write and left no result.
    /// An operator stop of one of `sessions`, the sessions of the attempt,
    /// keeps it open. The card is Blocked. The failure does not count toward recurrence
    /// triage. Returns false when the attempt or card already moved on.
    pub(crate) fn settle_unknown_attempt(
        &self,
        attempt: &Attempt,
        session: Option<&str>,
        reason: &str,
        error: Option<&str>,
        sessions: &[String],
    ) -> Result<bool, BoardError> {
        let open = |board: &Self| -> Result<bool, BoardError> {
            Ok(board.card(&attempt.card_id)?.status == CardStatus::Running
                && board
                    .attempts(&attempt.card_id)?
                    .iter()
                    .any(|a| a.id == attempt.id && a.finished_at.is_none()))
        };
        if !open(self)? {
            return Ok(false);
        }
        let detail = serde_json::json!({
            "attempt_id": attempt.id,
            "instructions": [],
            "error": reason,
            "files_changed": "",
            "failed_checks": [],
            "failure_stage": "infrastructure",
            "outcome": "unknown",
            "worker_error": error,
        });
        match self.finish_run_with_projection(
            &attempt.id,
            &detail.to_string(),
            Some((BlockKind::Transient, reason)),
            None,
            None,
            None,
            Some((session, sessions)),
        ) {
            // A settled card is never Running.
            Ok(status) => Ok(status != CardStatus::Running),
            Err(_) if !open(self)? => Ok(false),
            Err(error) => Err(error),
        }
    }

    fn finish_run_with_projection(
        &self,
        attempt_id: &str,
        detail: &str,
        failure: Option<(BlockKind, &str)>,
        candidate: Option<review::Candidate<'_>>,
        result: Option<&crate::delegation::Deliverable>,
        dispatch_failure: Option<Option<&str>>,
        unknown: Option<(Option<&str>, &[String])>,
    ) -> Result<CardStatus, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        if let Some((session, sessions)) = unknown {
            let stopped: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM events e, attempts a
                     WHERE a.id=?1 AND e.card_id=a.card_id AND e.kind=?2
                       AND json_extract(e.detail,'$.session_id') IN (SELECT value FROM json_each(?3)))",
                    params![
                        attempt_id,
                        SESSION_STOPPED,
                        serde_json::json!(sessions).to_string()
                    ],
                    |row| row.get(0),
                )
                .map_err(board_io)?;
            if stopped {
                return Ok(CardStatus::Running);
            }
            crate::card_run_lifecycle::project_unknown_in(&tx, attempt_id, session)?;
        }
        if let Some((_, reason)) = failure {
            if let Some(status) = best_of::finish_in(
                &tx,
                attempt_id,
                "failed",
                Some(reason),
                &serde_json::json!({}),
                None,
                false,
            )? {
                tx.commit().map_err(board_io)?;
                return Ok(status);
            }
        }
        let payload: String = tx
            .query_row(
                "SELECT payload FROM attempts WHERE id = ?1",
                [attempt_id],
                |row| row.get(0),
            )
            .map_err(board_io)?;
        let mut attempt: Attempt = serde_json::from_str(&payload)
            .map_err(|error| BoardError::Corrupt(error.to_string()))?;
        let mut card = Self::card_in(&tx, &attempt.card_id)?;
        // An operator stop moves the card away from Running whatever state it
        // ends in (a repeated Block parks it in Triage). Close the exact open
        // attempt in every such state so re-readying cannot hit AlreadyRunning.
        let stopped = dispatch_failure.is_some() && card.status != CardStatus::Running;
        if attempt.finished_at.is_some() || (card.status != CardStatus::Running && !stopped) {
            return Err(BoardError::Io(
                "card run no longer owns its reservation".into(),
            ));
        }
        if let Some(session) = dispatch_failure {
            crate::card_run_lifecycle::project_dispatch_failure_in(&tx, attempt_id, session)?;
        }
        attempt.finished_at = Some(Utc::now());
        let payload = serde_json::to_string(&attempt)
            .map_err(|error| BoardError::Corrupt(error.to_string()))?;
        tx.execute(
            "UPDATE attempts SET status = ?1, payload = ?2 WHERE id = ?3",
            params![
                if failure.is_some() {
                    "released"
                } else {
                    "finished"
                },
                payload,
                attempt_id
            ],
        )
        .map_err(board_io)?;
        let evidence_event = if stopped {
            "attempt.operator_stopped"
        } else {
            "attempt.run_outcome"
        };
        Self::event(&tx, &card.id, evidence_event, detail)?;
        if let Some((kind, reason)) = failure {
            Self::event(&tx, &card.id, "attempt.released", attempt_id)?;
            if !stopped {
                // Worker inaction and unavailable verification are not
                // repeated test failures. Keep the card actionable in Blocked.
                // The attempt limit ends a series that is retried.
                let retry = auto_retry::retryable_in(&tx, &card.project_id, attempt_id, detail)?;
                let triage_repeats = retry.is_none()
                    && !serde_json::from_str::<serde_json::Value>(detail).is_ok_and(|v| {
                        matches!(
                            v["failure_stage"].as_str(),
                            Some("implementation" | "infrastructure" | "verification_setup")
                        )
                    });
                card = Self::block_with_recurrence(&tx, &card.id, kind, reason, triage_repeats)?;
                if let Some(class) = retry.filter(|_| card.status == CardStatus::Blocked) {
                    auto_retry::record_in(&tx, &card.id, attempt_id, class)?;
                }
            }
        } else {
            if let Some(result) = result {
                delegation::record_deliverable(&tx, &card.id, result)?;
            }
            if let Some(candidate) = candidate {
                review::record_candidate(&tx, &card.id, attempt_id, candidate)?;
            }
            if let Ok(outcome) = serde_json::from_str::<serde_json::Value>(detail) {
                if let Some(claim) = outcome["no_change"].as_str() {
                    Self::event(&tx, &card.id, "card.commented", &format!("Human review required. The worker reported no changes. No checks ran.\n{claim}"))?;
                }
            }
            Self::move_card(&tx, &mut card, CardStatus::Review, "card.review", "review")?;
        }
        use crate::card_run_lifecycle::Exit;
        crate::card_run_lifecycle::close_in(
            &tx,
            attempt_id,
            if failure.is_some() {
                Exit::Failed
            } else {
                Exit::Review
            },
            card.status,
        )?;
        tx.commit().map_err(board_io)?;
        Ok(card.status)
    }

    /// Atomically close an owning attempt and restore its card for retry.
    /// Returns false when the attempt is already finished, so a stale worker
    /// cannot requeue a successor's run.
    pub fn retry_attempt(&self, attempt_id: &str) -> Result<bool, BoardError> {
        self.release_attempt_with_block(attempt_id, None)
    }

    /// Release the attempt and park the card in one transaction. A ready
    /// card must not be reserved between these two effects.
    pub(crate) fn release_for_interaction(
        &self,
        attempt_id: &str,
        reason: &str,
    ) -> Result<bool, BoardError> {
        self.release_attempt_with_block(attempt_id, Some((BlockKind::NeedsInput, reason)))
    }

    pub(crate) fn release_for_forge(
        &self,
        attempt_id: &str,
        wait: &crate::forge_wait::Parked,
    ) -> Result<bool, BoardError> {
        let reason =
            serde_json::to_string(wait).map_err(|error| BoardError::Corrupt(error.to_string()))?;
        self.release_attempt_with_block(attempt_id, Some((BlockKind::WaitingOnForge, &reason)))
    }

    pub(crate) fn parked_forge_waits(&self) -> Result<Vec<(String, String)>, BoardError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT blocks.card_id, reason FROM blocks JOIN cards ON cards.id=blocks.card_id
             WHERE cards.status='blocked' AND kind='waiting_on_forge' AND active ORDER BY blocks.card_id",
        ).map_err(board_io)?;
        let rows = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(board_io)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(board_io)
    }

    pub(crate) fn active_forge_block(
        &self,
        id: &str,
    ) -> Result<Option<(String, String)>, BoardError> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT kind, reason FROM blocks JOIN cards ON cards.id=blocks.card_id
             WHERE cards.status='blocked' AND card_id=?1 AND active
             AND kind IN ('waiting_on_forge', 'forge_needs_input')",
            params![id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(board_io)
    }

    pub(crate) fn release_for_model_phase(
        &self,
        attempt: &str,
        handoff: &str,
    ) -> Result<bool, BoardError> {
        self.release_attempt_with_block(attempt, Some((BlockKind::WaitingOnModel, handoff)))
    }

    pub(crate) fn model_phase_wait(&self, card: &str) -> Result<Option<String>, BoardError> {
        self.lock()?
            .query_row(
                "SELECT reason FROM blocks JOIN cards ON cards.id=blocks.card_id
             WHERE card_id=?1 AND cards.status='blocked' AND kind='waiting_on_model' AND active",
                [card],
                |row| row.get(0),
            )
            .optional()
            .map_err(board_io)
    }

    fn reject_queued_model(conn: &Connection, card: &str) -> Result<(), BoardError> {
        let waiting: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM blocks WHERE card_id=?1 AND kind='waiting_on_model' AND active)",
            [card], |row| row.get(0),
        ).map_err(board_io)?;
        if waiting {
            return Err(BoardError::Io(
                "This card is waiting in its model provider queue.".into(),
            ));
        }
        Ok(())
    }

    pub(crate) fn cancel_model_phase(
        &self,
        card: &str,
        handoff: &str,
        reason: &str,
    ) -> Result<(), BoardError> {
        self.lock()?
            .execute(
                "UPDATE OR REPLACE blocks SET kind='needs_input', reason=?3
             WHERE card_id=?1 AND kind='waiting_on_model' AND reason=?2 AND active",
                params![card, handoff, reason],
            )
            .map_err(board_io)?;
        Ok(())
    }

    pub(crate) fn update_forge_wait(
        &self,
        card: &str,
        previous: &str,
        next: &str,
    ) -> Result<bool, BoardError> {
        self.lock()?.execute(
            "UPDATE blocks SET reason=?3 WHERE card_id=?1 AND kind='waiting_on_forge' AND reason=?2
             AND active AND EXISTS(SELECT 1 FROM cards WHERE id=?1 AND status='blocked')",
            params![card, previous, next],
        ).map(|count| count != 0).map_err(board_io)
    }

    pub(crate) fn resolve_forge_wait(
        &self,
        id: &str,
        previous: &str,
        reason: &str,
        needs_operator: bool,
    ) -> Result<bool, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let mut card = Self::card_in(&tx, id)?;
        if card.status != CardStatus::Blocked || tx.execute(
            "UPDATE blocks SET active=0 WHERE card_id=?1 AND kind='waiting_on_forge' AND reason=?2 AND active",
            params![id, previous],
        ).map_err(board_io)? == 0 {
            return Ok(false);
        }
        if needs_operator {
            tx.execute(
                "INSERT INTO blocks (card_id, kind, reason, count, source_phase, created_at, active)
                 VALUES (?1, 'forge_needs_input', ?2, 1, 'running', ?3, 1)
                 ON CONFLICT(card_id, kind, reason) DO UPDATE SET created_at=excluded.created_at, active=1",
                params![id, reason, Utc::now().to_rfc3339()],
            ).map_err(board_io)?;
            Self::event(&tx, id, "forge.wait_blocked", reason)?;
        } else {
            Self::event(&tx, id, "forge.wait_resolved", reason)?;
            Self::unblock_in(&tx, &mut card, None, "card.unblocked")?;
        }
        tx.commit().map_err(board_io)?;
        Ok(true)
    }

    fn release_attempt_with_block(
        &self,
        attempt_id: &str,
        reason: Option<(BlockKind, &str)>,
    ) -> Result<bool, BoardError> {
        self.release_attempt_with_checkout(attempt_id, reason, None, false)
    }

    /// An operator release: requeue the card and hold it back from automatic
    /// dispatch in the same transaction, so the sweep cannot start it between
    /// the two writes.
    pub(crate) fn release_attempt_and_hold(&self, attempt_id: &str) -> Result<bool, BoardError> {
        self.release_attempt_with_checkout(attempt_id, None, None, true)
    }

    fn release_attempt_with_checkout(
        &self,
        attempt_id: &str,
        reason: Option<(BlockKind, &str)>,
        checkout: Option<&crate::delegation::PausedCheckout>,
        hold: bool,
    ) -> Result<bool, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(board_io)?;
        let payload: Option<String> = tx
            .query_row(
                "SELECT payload FROM attempts WHERE id = ?1",
                params![attempt_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(board_io)?;
        let Some(payload) = payload else {
            return Ok(false);
        };
        let mut attempt: Attempt =
            serde_json::from_str(&payload).map_err(|e| BoardError::Corrupt(e.to_string()))?;
        best_of::require_idle(&tx, &attempt.card_id)?;
        if attempt.finished_at.is_some() {
            return Ok(false);
        }
        attempt.finished_at = Some(Utc::now());
        let updated =
            serde_json::to_string(&attempt).map_err(|e| BoardError::Corrupt(e.to_string()))?;
        tx.execute(
            "UPDATE attempts SET status = 'released', payload = ?1 WHERE id = ?2",
            params![updated, attempt_id],
        )
        .map_err(board_io)?;
        let mut card = Self::card_in(&tx, &attempt.card_id)?;
        if card.status != CardStatus::Running {
            return Err(BoardError::InvalidTransition {
                from: card.status,
                to: CardStatus::Ready,
            });
        }
        if let Some(checkout) = checkout {
            delegation::save_paused_checkout(&tx, &card.id, checkout)?;
        }
        Self::event(&tx, &card.id, "attempt.released", attempt_id)?;
        if let Some((kind, reason)) = reason {
            let block = Block {
                card_id: card.id.clone(),
                kind,
                reason: reason.into(),
                count: 1,
                source_phase: card.status,
                created_at: Utc::now(),
            };
            tx.execute(
                "INSERT INTO blocks (card_id, kind, reason, count, source_phase, created_at, active)
                 VALUES (?1, ?2, ?3, 1, ?4, ?5, 1)
                 ON CONFLICT(card_id, kind, reason) DO UPDATE SET created_at=excluded.created_at, active=1",
                params![card.id, kind.as_str(), reason, block.source_phase.as_str(), block.created_at.to_rfc3339()],
            ).map_err(board_io)?;
            let detail =
                serde_json::to_string(&block).map_err(|e| BoardError::Corrupt(e.to_string()))?;
            Self::move_card(&tx, &mut card, CardStatus::Blocked, "card.blocked", &detail)?;
        } else {
            card.status = if Self::has_open_parent(&tx, &card.id)? {
                CardStatus::Todo
            } else {
                CardStatus::Ready
            };
            Self::save(&tx, &card)?;
            Self::event(&tx, &card.id, "card.requeued", card.status.as_str())?;
            if hold {
                Self::hold_in(&tx, &card.id)?;
            }
        }
        use crate::card_run_lifecycle::Exit;
        let exit = match reason.map(|(kind, _)| kind) {
            Some(BlockKind::WaitingOnModel) => Exit::Model,
            Some(BlockKind::SpendingLimit | BlockKind::SpendingLimitWithEdits) => Exit::Spend,
            Some(BlockKind::WaitingOnForge) => Exit::Forge,
            Some(BlockKind::NeedsInput) => Exit::Operator,
            Some(BlockKind::WaitingOnChildren) => Exit::Children,
            Some(_) => Exit::Failed,
            None => Exit::Released,
        };
        crate::card_run_lifecycle::close_in(&tx, attempt_id, exit, card.status)?;
        tx.commit().map_err(board_io)?;
        Ok(true)
    }
}

fn board_io(error: rusqlite::Error) -> BoardError {
    BoardError::Io(error.to_string())
}

#[cfg(test)]
mod poison_tests {
    use super::*;

    fn poison(run: impl FnOnce() + Send) {
        std::thread::scope(|scope| assert!(scope.spawn(run).join().is_err()));
    }

    #[test]
    fn a_panic_under_the_store_lock_leaves_the_store_usable() {
        let board = Board::open_in_memory().unwrap();

        board
            .lock()
            .unwrap()
            .execute_batch("CREATE TABLE poison_probe(x)")
            .unwrap();
        poison(|| {
            let mut conn = board.lock().unwrap();
            let tx = conn.transaction().unwrap();
            tx.execute("INSERT INTO poison_probe VALUES (1)", [])
                .unwrap();
            panic!("injected panic");
        });
        assert!(board.projects().unwrap().is_empty());
        board.create_project("after").unwrap();
        assert_eq!(board.projects().unwrap().len(), 1);
        poison(|| {
            let _location = board.lock_project_locations().unwrap();
            panic!("injected panic");
        });
        drop(board.lock_project_locations().unwrap());
        let rows: i64 = board
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM poison_probe", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 0);
    }
}

#[cfg(test)]
mod event_index_tests {
    use super::*;

    #[test]
    fn per_card_event_reads_use_the_card_index() {
        let dir = crate::controller::Controller::scratch("events-card-index");
        std::fs::create_dir_all(&dir).unwrap();
        let board = Board::open(&dir.join("board.db")).unwrap();
        let conn = board.lock().unwrap();
        for query in [
            // The dispatch hold, read for every card of the board.
            "SELECT kind FROM events WHERE card_id = ?1
             AND kind IN ('dispatch.hold', 'dispatch.hold_cleared') ORDER BY seq DESC LIMIT 1",
            "SELECT detail FROM events WHERE card_id=?1 AND kind='attempt.run_outcome'
             ORDER BY seq DESC LIMIT 1",
            "SELECT kind, detail FROM events WHERE card_id=?1 ORDER BY seq",
            "SELECT MAX(seq) FROM events WHERE card_id=?1 AND kind='attempt.reserved'",
        ] {
            let plan: Vec<String> = conn
                .prepare(&format!("EXPLAIN QUERY PLAN {query}"))
                .unwrap()
                .query_map(["card"], |row| row.get(3))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            assert!(
                plan.iter().any(|step| step.contains("events_card")),
                "{query}: {plan:?}"
            );
        }
    }
}
