//! Live session registry and in-flight message injection.
//!
//! A session is an operator-visible record with a durable transcript, an
//! explicit status and an injection queue. Stop is distinct from steer and
//! queue; an injected message is acknowledged only when the worker takes it.

use crate::event_memory::{parse_body, EventLog};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::path::Path;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex, Weak,
};
use uuid::Uuid;

#[cfg(all(feature = "surrealdb", not(target_os = "android")))]
#[path = "storage/sessions.rs"]
mod adapter;
#[cfg(all(feature = "surrealdb", not(target_os = "android")))]
use adapter::SurrealStorage;

#[cfg(test)]
mod compaction_tests;
#[cfg(test)]
mod reviewer_tests;
#[cfg(test)]
mod scale_tests;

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

const AUTO_REVIEW_ID_PREFIX: &str = "ses-review-";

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
const CARD_COMPACTIONS: &str = "WITH RECURSIVE counts(id, n) AS (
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

fn is_auto_review_id(id: &str) -> bool {
    id.starts_with(AUTO_REVIEW_ID_PREFIX)
}

fn require_operator_session(id: &str) -> Result<(), SessionError> {
    if is_auto_review_id(id) {
        return Err(SessionError::Io(AUTO_REVIEW_READ_ONLY.into()));
    }
    Ok(())
}

enum NewSession<'a> {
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

crate::store_facade::store_facade! {
SessionRegistry(SessionStorage, SqliteSessionRegistry) -> SessionError;
    [in_memory open_in_memory;
    field child_cards: std::sync::OnceLock<Mutex<crate::delegation::ChildTranscripts>>;
    field stop_board: std::sync::OnceLock<Arc<crate::board::Board>>;
    field event_log: Option<Arc<EventLog>>;
    field resources: Option<Arc<crate::resource_guard::Store>>;
    field event_order: Mutex<()>;
    field forge_gate: std::sync::OnceLock<Arc<crate::forge_feed::ForgeGate>>;]
    @storage [
        fn switch_profile(&self, id: &str, agent: &str, profile: &str) -> Result<(), SessionError>;
        fn profile_boundary(&self, id: &str) -> Result<i64, SessionError>;
        fn set_status(&self, id: &str, status: SessionStatus) -> Result<(), SessionError>;
        fn fail_running(&self, id: &str) -> Result<(), SessionError>;
        fn stop_with_injection(&self, id: &str, project: Option<&str>, injection: Option<&Injection>) -> Result<(), SessionError>;
        fn append(&self, id: &str, role: &str, text: &str) -> Result<(), SessionError>;
        fn append_chat_user(&self, id: &str, text: &str, ids: &[&str], consume_draft: bool) -> Result<i64, SessionError>;
        fn deliver_injection(&self, id: &str, kind: Option<InjectionKind>, transcript: bool, close_if_empty: bool, held: &[String]) -> Result<Option<Injection>, SessionError>;
        fn finish_subagent(&self, parent: &str, index: i64, text: &str, child: &Session, thinking: &str, instructions: Option<&crate::instructions::Instructions>, failed: bool) -> Result<(), SessionError>;
        fn operator_evidence(&self, project: &str, profile: &str, id: &str) -> Result<Vec<(i64, String)>, String>;
        fn queue_forge_event(&self, card: &str, event: &str, running: bool, text: &str) -> Result<bool, SessionError>;
        fn resume_stopped(&self, id: &str) -> Result<(), SessionError>;
        fn link_card(&self, card_id: &str, session_id: &str) -> Result<(), SessionError>;
        fn inject(&self, session_id: &str, kind: InjectionKind, text: &str) -> Result<Injection, SessionError>;
        fn update_queue(&self, session_id: &str, id: &str, text: Option<&str>, before: Option<Option<&str>>, cancel: bool) -> Result<(), SessionError>;
    ]
    pub fn set_title(&self, id: &str, title: &str) -> Result<(), SessionError>;
    fn create_session(&self, agent: &str, project: &str, goal: &str, profile: &str, kind: NewSession<'_>) -> Result<(Session, Option<i64>), SessionError>;
    pub fn get(&self, id: &str) -> Result<Option<Session>, SessionError>;
    pub(crate) fn chat_draft(&self, id: &str, project: &str) -> Result<Option<String>, SessionError>;
    /// Writes `text` only under its guard: `None` is unconditional, `Some(None)`
    /// requires no draft to be present and `Some(Some(t))` requires the stored
    /// draft to be absent or exactly `t`. A guard that does not hold returns
    /// `false` and leaves the stored draft untouched.
    pub(crate) fn set_chat_draft(&self, id: &str, project: &str, text: Option<&str>, expected: Option<Option<&str>>) -> Result<bool, SessionError>;
    pub fn list(&self, project: Option<&str>) -> Result<Vec<Session>, SessionError>;
    /// Grouped session activity in ascending project ID order, in one read.
    pub fn project_activity(&self) -> Result<Vec<ProjectActivity>, SessionError>;
    pub(crate) fn cancellation(&self, id: &str) -> Arc<SessionSignals>;
    pub(crate) fn record_verification(&self, id: &str, payload: &serde_json::Value) -> Result<(), SessionError>;
    pub(crate) fn verification(&self, id: &str) -> Result<Option<serde_json::Value>, SessionError>;
    pub(crate) fn instructions(&self, id: &str) -> Result<Option<crate::instructions::Instructions>, String>;
    pub(crate) fn save_instructions(&self, id: &str, instructions: &crate::instructions::Instructions) -> Result<(), String>;
    pub(crate) fn rewind(&self, session: &str) -> Result<Option<(String, Option<i64>, String)>, SessionError>;
    pub(crate) fn mark_reverted(&self, session: &str, id: &str, boundary: Option<i64>, plan: &str) -> Result<(), SessionError>;
    pub(crate) fn mark_redone(&self, session: &str, id: &str) -> Result<(), SessionError>;
    pub(crate) fn card_for_session(&self, session_id: &str) -> Result<Option<String>, SessionError>;
    /// Run sessions of a card, newest first.
    pub fn card_sessions(&self, card_id: &str) -> Result<Vec<String>, SessionError>;
    pub(crate) fn put_child_card(&self, parent: &str, child: &crate::board::Card, text: &str) -> Result<(), SessionError>;
    pub(crate) fn link_delegation_chat(&self, parent: &str, session: &str, children: &[serde_json::Value]) -> Result<(), SessionError>;
    pub(crate) fn last_assistant(&self, id: &str) -> Result<Option<String>, SessionError>;
    fn delegation_parents(&self, id: &str) -> Result<Vec<String>, SessionError>;
    /// Read recorded entries without materializing delegated-card updates.
    pub(crate) fn recorded_transcript(&self, id: &str) -> Result<Vec<TranscriptEntry>, SessionError>;
    /// The time and text of the harness notices of a session that no rewind took back.
    fn notices(&self, id: &str) -> Result<Vec<(DateTime<Utc>, String)>, SessionError>;
    /// The recorded compactions of the cards of one project. Cards without one are absent.
    pub(crate) fn card_compactions(&self, project: &str) -> Result<BTreeMap<String, CardCompactions>, SessionError>;
    #[cfg(target_os = "linux")]
    pub(crate) fn recent_shell_commands(&self, id: &str, terminal: &str) -> Result<Vec<String>, SessionError>;
    pub fn injections(&self, session_id: &str) -> Result<Vec<Injection>, SessionError>;
    /// Search goals and transcript text in one project. Results carry the
    /// session id so the operator can open the exact context.
    ///
    /// The needle is a substring match that folds ASCII case only. `%` matches
    /// any run of characters and `_` exactly one character; both backends apply
    /// the same wildcards and return the same rows in the same order.
    /// `None` reads every match; a [`SessionSearchPage`] bounds one page and
    /// continues exclusively after a previous page's last row.
    pub fn search_page(
        &self,
        project: &str,
        needle: &str,
        page: Option<SessionSearchPage>,
    ) -> Result<Vec<Session>, SessionError>;
}

impl SessionRegistry {
    /// Search all matching sessions without pagination.
    pub fn search(&self, project: &str, needle: &str) -> Result<Vec<Session>, SessionError> {
        self.search_page(project, needle, None)
    }

    /// The recorded compactions of one session, oldest first.
    pub fn compactions(&self, id: &str) -> Result<Vec<Compaction>, SessionError> {
        Ok(self
            .notices(id)?
            .into_iter()
            .filter_map(|(at, text)| {
                let notice: Value = serde_json::from_str(&text).ok()?;
                (notice["kind"] == "compaction").then_some(())?;
                Some(Compaction {
                    id: notice["id"].as_str()?.into(),
                    at,
                    before_tokens: notice["before_tokens"].as_u64()?,
                    after_tokens: notice["after_tokens"].as_u64()?,
                })
            })
            .collect())
    }

    pub(crate) fn with_resources(mut self, store: Arc<crate::resource_guard::Store>) -> Self {
        self.resources = Some(store);
        self
    }

    pub(crate) fn with_event_log(mut self, log: Arc<EventLog>) -> Self {
        if log.enabled() {
            self.event_log = Some(log);
        }
        self
    }

    // Preserve commit order and the profile at the write only when recording.
    fn event_guard(&self) -> Option<std::sync::MutexGuard<'_, ()>> {
        self.event_log
            .as_ref()
            .map(|_| self.event_order.lock().unwrap_or_else(|e| e.into_inner()))
    }

    pub(crate) fn set_forge_gate(&self, gate: Arc<crate::forge_feed::ForgeGate>) {
        let _ = self.forge_gate.set(gate);
    }

    pub(crate) fn forge_gate(&self) -> Option<&crate::forge_feed::ForgeGate> {
        self.forge_gate.get().map(Arc::as_ref)
    }

    pub(crate) fn shared_forge_gate(&self) -> Option<Arc<crate::forge_feed::ForgeGate>> {
        self.forge_gate.get().cloned()
    }

    /// Insert once across sessions and restarts, without interrupting a turn.
    pub(crate) fn queue_forge_event(
        &self,
        card: &str,
        event: &str,
        running: bool,
        text: &str,
    ) -> Result<bool, SessionError> {
        let _turn = self.forge_gate().map(|gate| gate.hold());
        self.storage.queue_forge_event(card, event, running, text)
    }

    /// Take back each forge entry that is next for a model and that the
    /// present settings refuse. Returns the entries that wait for an access
    /// answer: the delivery passes over them.
    fn check_forge_entries(
        &self,
        id: &str,
        kind: Option<InjectionKind>,
        transcript: bool,
        gate: &crate::forge_feed::ForgeGate,
    ) -> Result<Vec<String>, SessionError> {
        let mut held: Vec<String> = Vec::new();
        loop {
            // The same choice as the delivery makes.
            let next = self
                .storage
                .injections(id)?
                .into_iter()
                .filter(|item| {
                    item.state == InjectionState::Pending
                        && kind.is_none_or(|kind| kind == item.kind)
                        && !held.contains(&item.id)
                })
                .min_by_key(|item| match (transcript, item.kind) {
                    (false, _) | (_, InjectionKind::Stop) => 0,
                    (_, InjectionKind::Steer) => 1,
                    (_, InjectionKind::Queue) => 2,
                });
            let Some(next) = next else { return Ok(held) };
            let Some(event) = next.id.strip_prefix("forge-") else {
                return Ok(held);
            };
            match gate.admit(event).map_err(SessionError::Io)? {
                crate::forge_feed::Handover::Read => return Ok(held),
                crate::forge_feed::Handover::Wait => held.push(next.id),
                crate::forge_feed::Handover::Refused => self.take_back(id, &next.id)?,
            }
        }
    }

    /// Cancel a forge entry. The caller holds the turn of the gate.
    pub(crate) fn take_back(&self, session_id: &str, id: &str) -> Result<(), SessionError> {
        self.storage.update_queue(session_id, id, None, None, true)
    }

    pub(crate) fn switch_profile(
        &self,
        id: &str,
        agent: &str,
        profile: &str,
    ) -> Result<(), SessionError> {
        require_operator_session(id)?;
        let _order = self.event_guard();
        self.storage.switch_profile(id, agent, profile)
    }

    pub fn append(&self, id: &str, role: &str, text: &str) -> Result<(), SessionError> {
        let _order = self.event_guard();
        self.storage.append(id, role, text)?;
        self.record_message(id, role, text, None);
        Ok(())
    }

    pub(crate) fn append_chat_user(
        &self,
        id: &str,
        text: &str,
        ids: &[&str],
    ) -> Result<i64, SessionError> {
        require_operator_session(id)?;
        self.append_chat_turn(id, text, ids, false)
    }

    pub(crate) fn append_chat_turn(
        &self,
        id: &str,
        text: &str,
        ids: &[&str],
        consume_draft: bool,
    ) -> Result<i64, SessionError> {
        let _order = self.event_guard();
        let seq = self
            .storage
            .append_chat_user(id, text, ids, consume_draft)?;
        self.record_message(id, "user", text, Some(seq));
        if !ids.is_empty() {
            self.record_message(id, "attachments", &json!({"ids":ids}).to_string(), None);
        }
        Ok(seq)
    }

    pub fn set_status(&self, id: &str, status: SessionStatus) -> Result<(), SessionError> {
        if status == SessionStatus::Stopped {
            return self.stop_with_injection(id, None, None).map(|_| ());
        }
        let _order = self.event_guard();
        self.storage.set_status(id, status)?;
        self.record_terminal(id);
        Ok(())
    }

    pub(crate) fn fail_running(&self, id: &str) -> Result<(), SessionError> {
        let _order = self.event_guard();
        self.storage.fail_running(id)?;
        self.record_terminal(id);
        Ok(())
    }

    pub(crate) fn stop_with_injection(
        &self,
        id: &str,
        project: Option<&str>,
        injection: Option<&Injection>,
    ) -> Result<StopReport, SessionError> {
        if injection.is_some() {
            require_operator_session(id)?;
        }
        // Record the stop on the board before the session changes. The board
        // lock is taken and freed here, before any session lock: board
        // transactions can take session locks, never the reverse.
        let unrecorded = self.record_card_stop(id, project).err();
        let _order = self.event_guard();
        // The durable stop commits here. A resource release failure after it
        // is a cleanup failure: report it, never repeat the stop.
        self.storage.stop_with_injection(id, project, injection)?;
        let cleanup_error = self
            .release_stopped_resources(id)
            .err()
            .map(|error| error.to_string())
            .or(unrecorded);
        // The release above already attempted this session's cleanup; terminal
        // logging must not repeat it and wait on the database a second time.
        self.terminal(id, false);
        Ok(StopReport { cleanup_error })
    }

    /// Write a board record for each card session that this stop ends.
    fn record_card_stop(&self, id: &str, project: Option<&str>) -> Result<(), String> {
        let Some(board) = self.stop_board.get() else {
            return Ok(());
        };
        let failed = |error: &dyn std::fmt::Display| {
            let text = format!("could not record the stop on the board: {error}");
            eprintln!("Session {id}: {text}");
            text
        };
        // A session that the stop will refuse needs no record.
        let Some(session) = self.get(id).map_err(|e| failed(&e))? else {
            return Ok(());
        };
        if project.is_some_and(|project| project != session.project) {
            return Ok(());
        }
        let rows = self.list(Some(&session.project)).map_err(|e| failed(&e))?;
        let mut family = vec![session];
        let mut index = 0;
        while index < family.len() {
            let parent = family[index].id.clone();
            family.extend(
                rows.iter()
                    .filter(|child| {
                        matches!(
                            child.status,
                            SessionStatus::Running | SessionStatus::Waiting
                        ) && child.parent_id.as_deref() == Some(&parent)
                    })
                    .cloned(),
            );
            index += 1;
        }
        for session in family {
            if let Some(card) = &session.card_id {
                board
                    .record_session_stop(card, &session.id)
                    .map_err(|e| failed(&e))?;
            }
        }
        Ok(())
    }

    fn release_stopped_resources(&self, id: &str) -> Result<(), SessionError> {
        let Some(store) = &self.resources else {
            return Ok(());
        };
        // A read failure skips the family cleanup: report it, never call it
        // clean while the durable stop has already committed.
        let session = match self.get(id) {
            Ok(Some(session)) => session,
            Ok(None) => return Ok(()),
            Err(err) => {
                return Err(SessionError::Io(format!(
                    "resource cleanup could not read the stopped session: {err}"
                )))
            }
        };
        let mut ids = vec![id.to_owned()];
        // The store marks the running family stopped atomically.
        let rows = self.list(Some(&session.project))?;
        let mut index = 0;
        while index < ids.len() {
            let parent = ids[index].clone();
            ids.extend(
                rows.iter()
                    .filter(|child| {
                        child.status == SessionStatus::Stopped
                            && child.parent_id.as_deref() == Some(&parent)
                    })
                    .map(|child| child.id.clone()),
            );
            index += 1;
        }
        store.stop_sessions(&ids).map_err(SessionError::Io)
    }

    pub(crate) fn deliver_injection(
        &self,
        id: &str,
        kind: Option<InjectionKind>,
        transcript: bool,
        close_if_empty: bool,
    ) -> Result<Option<Injection>, SessionError> {
        require_operator_session(id)?;
        // Forge entries are queue entries. The turn is held until the delivery
        // commits, so no settings change falls between the check and the read.
        let gate = self
            .forge_gate()
            .filter(|_| kind.is_none_or(|kind| kind == InjectionKind::Queue));
        let _turn = gate.map(|gate| gate.hold());
        let held = match gate {
            Some(gate) => self.check_forge_entries(id, kind, transcript, gate)?,
            None => Vec::new(),
        };
        let _order = self.event_guard();
        let item = self
            .storage
            .deliver_injection(id, kind, transcript, close_if_empty, &held)?;
        if let Some(injection) = item.as_ref().filter(|i| i.message_index.is_some()) {
            let role = if injection.source.is_some() {
                "forge_event"
            } else if injection.kind == InjectionKind::Steer {
                "steer"
            } else {
                "queued"
            };
            self.record_message(id, role, &injection.text, injection.message_index);
        } else if item.is_none() && close_if_empty {
            self.record_terminal(id);
        }
        Ok(item)
    }

    pub(crate) fn finish_subagent(
        &self,
        parent: &str,
        index: i64,
        text: &str,
        child: &Session,
        thinking: &str,
        instructions: Option<&crate::instructions::Instructions>,
        failed: bool,
    ) -> Result<(), SessionError> {
        let _order = self.event_guard();
        self.storage
            .finish_subagent(parent, index, text, child, thinking, instructions, failed)?;
        self.record_message(parent, "subagent", text, Some(index));
        if failed {
            self.record_terminal(&child.id);
        }
        Ok(())
    }

    fn record_message(&self, id: &str, role: &str, text: &str, index: Option<i64>) {
        if is_auto_review_id(id) || role == crate::harness_notice::ROLE {
            return;
        }
        let Some(log) = &self.event_log else { return };
        let Ok(Some(session)) = self.get(id) else {
            log.degraded("A transcript event had no trusted session identity.");
            return;
        };
        let source = index.map(|seq| format!("transcript:{id}:{seq}"));
        match role {
            "tool" => {
                let Value::Object(mut body) = parse_body(text) else {
                    log.record(
                        (&session).into(),
                        "tool.result",
                        json!({"output":text}),
                        source.as_deref(),
                    );
                    return;
                };
                let name = body.remove("name").unwrap_or_default();
                // Do not keep credentials handled by a private interaction or
                // recursive copies of earlier memory in the event log.
                let omit = name.as_str().is_some_and(|name| {
                    name == "secret_request" || name.starts_with("event_memory_")
                });
                log.record_batch((&session).into(), [("tool.call", json!({
                         "name":name,"arguments": if omit { json!("[redacted]") } else {body.remove("arguments").unwrap_or_default()},
                 }), None), ("tool.result", json!({
                         "name":name,"output": if omit { json!("[redacted]") } else {body.remove("output").unwrap_or_default()},
                 }), source.as_deref())]);
            }
            "forge_event" => log.record(
                (&session).into(),
                "forge.delivered",
                json!({"text":text}),
                source.as_deref(),
            ),
            "thinking" | "tool_approval" => {}
            _ => log.record(
                (&session).into(),
                "message",
                json!({"role":role,"text":text}),
                source.as_deref(),
            ),
        }
    }

    fn record_terminal(&self, id: &str) {
        self.terminal(id, true);
    }

    /// Log the terminal event. `release` also ends any resource ticket for
    /// the session; the stop path passes false because its cleanup already
    /// attempted the release once.
    fn terminal(&self, id: &str, release: bool) {
        // Terminal events can start episode derivation. Keep reviewer status
        // in the session registry, not in ordinary event memory.
        if is_auto_review_id(id) {
            return;
        }
        if self.event_log.is_none() && self.resources.is_none() {
            return;
        }
        let Ok(Some(session)) = self.get(id) else {
            return;
        };
        if !matches!(
            session.status,
            SessionStatus::Running | SessionStatus::Waiting
        ) {
            if release {
                if let Some(store) = &self.resources {
                    if let Err(err) = store.end_session(id) {
                        eprintln!("{err}");
                    }
                }
            }
            let Some(log) = &self.event_log else { return };
            let kind = if session.card_id.is_some() {
                "card_run.ended"
            } else {
                "session.ended"
            };
            let key = format!("session-status:{id}:{}", session.updated_at.to_rfc3339());
            log.record(
                (&session).into(),
                kind,
                json!({"status":session.status}),
                Some(&key),
            );
        }
    }

    pub fn create(&self, agent: &str, project: &str, goal: &str) -> Result<Session, SessionError> {
        self.create_profile(agent, project, goal, crate::profiles::GENERAL)
    }

    pub(crate) fn create_profile(
        &self,
        agent: &str,
        project: &str,
        goal: &str,
        profile: &str,
    ) -> Result<Session, SessionError> {
        self.create_session(agent, project, goal, profile, NewSession::Chat)
            .map(|(session, _)| session)
    }

    pub(crate) fn create_auto_review(
        &self,
        agent: &str,
        project: &str,
        goal: &str,
        profile: &str,
    ) -> Result<Session, SessionError> {
        self.create_session(agent, project, goal, profile, NewSession::AutoReview)
            .map(|(session, _)| session)
    }

    pub(crate) fn create_card_profile(
        &self,
        agent: &str,
        card: &crate::board::Card,
    ) -> Result<Session, SessionError> {
        self.create_session(
            agent,
            &card.project_id,
            &card.title,
            &card.owner_profile,
            NewSession::Card(&card.id),
        )
        .map(|(session, _)| session)
    }

    pub(crate) fn create_child(
        &self,
        agent: &str,
        parent: &Session,
        goal: &str,
        card: Option<&str>,
        call_id: &str,
        description: &str,
    ) -> Result<(Session, i64), SessionError> {
        require_operator_session(&parent.id)?;
        let (session, index) = self.create_session(
            agent,
            &parent.project,
            goal,
            &parent.profile_id,
            NewSession::Child {
                parent: &parent.id,
                card,
                call_id,
                description,
            },
        )?;
        Ok((session, index.expect("child has parent transcript entry")))
    }

    /// Stop this session and its active descendants in one transaction.
    /// The durable stop commits before resource cleanup; a cleanup failure
    /// is reported, never a failed stop.
    pub(crate) fn stop(&self, id: &str, project: Option<&str>) -> Result<StopReport, SessionError> {
        require_operator_session(id)?;
        self.stop_with_injection(id, project, None)
    }

    /// A new, explicit operator message can reopen a stopped root chat.
    /// Neither cancelled tool calls nor child sessions are replayed.
    pub(crate) fn resume_stopped(&self, id: &str) -> Result<(), SessionError> {
        require_operator_session(id)?;
        self.storage.resume_stopped(id)
    }

    /// Record that `session_id` is a run of `card_id`.
    pub fn link_card(&self, card_id: &str, session_id: &str) -> Result<(), SessionError> {
        require_operator_session(session_id)?;
        self.storage.link_card(card_id, session_id)
    }

    /// The last transcript row before the latest profile change, or 0.
    pub(crate) fn profile_boundary(&self, id: &str) -> Result<i64, SessionError> {
        self.storage.profile_boundary(id)
    }

    pub(crate) fn operator_evidence(
        &self,
        project: &str,
        profile: &str,
        id: &str,
    ) -> Result<Vec<(i64, String)>, String> {
        if is_auto_review_id(id) {
            return Err("Choose an operator session in this profile.".into());
        }
        self.storage.operator_evidence(project, profile, id)
    }

    /// Start recording the current chat turn when its first durable tool runs.
    pub(crate) fn ensure_chat(
        &self,
        parent: &std::sync::Mutex<Option<Session>>,
        agent: &str,
        project: &str,
        input: &str,
        attachments: &[&str],
        profile: &str,
    ) -> Result<Session, SessionError> {
        let mut slot = parent
            .lock()
            .map_err(|_| SessionError::Io("parent session unavailable".into()))?;
        if let Some(session) = slot.as_ref() {
            return Ok(session.clone());
        }
        let session = self.create_profile(agent, project, input, profile)?;
        self.append_chat_user(&session.id, input, attachments)?;
        *slot = Some(session.clone());
        Ok(session)
    }

    /// Whether a session is a card run.
    pub fn is_card_run(&self, session_id: &str) -> Result<bool, SessionError> {
        self.card_for_session(session_id).map(|card| card.is_some())
    }

    pub(crate) fn bind_child_cards(
        &self,
        board: Arc<crate::board::Board>,
        usage: Arc<crate::usage::UsageLedger>,
    ) {
        let _ = self.stop_board.set(board.clone());
        let _ = self
            .child_cards
            .set(Mutex::new(crate::delegation::ChildTranscripts {
                board,
                usage,
            }));
    }

    pub(crate) fn sync_child_cards(&self, parent: &str) -> Result<(), SessionError> {
        if let Some(cards) = self.child_cards.get() {
            // The value holds only shared stores, with no state of its own.
            cards
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .sync(self, parent)
                .map_err(SessionError::Io)?;
        }
        Ok(())
    }

    pub fn transcript(&self, id: &str) -> Result<Vec<TranscriptEntry>, SessionError> {
        if self.child_cards.get().is_some() {
            if let Some(card) = self.card_for_session(id)? {
                self.sync_child_cards(&card)?;
            }
            let parents = self.delegation_parents(id)?;
            for parent in parents {
                self.sync_child_cards(&parent)?;
            }
        }
        self.recorded_transcript(id)
    }

    pub fn take_injection(&self, session_id: &str) -> Result<Option<Injection>, SessionError> {
        self.deliver_injection(session_id, None, false, false)
    }

    /// Queue an injection and return its stable ID for delivery checks.
    pub fn inject(
        &self,
        session_id: &str,
        kind: InjectionKind,
        text: &str,
    ) -> Result<Injection, SessionError> {
        require_operator_session(session_id)?;
        self.storage.inject(session_id, kind, text)
    }

    /// Edit, move before another pending entry (or to the end), or cancel.
    /// All changes are serialized with delivery.
    pub(crate) fn update_queue(
        &self,
        session_id: &str,
        id: &str,
        text: Option<&str>,
        before: Option<Option<&str>>,
        cancel: bool,
    ) -> Result<(), SessionError> {
        require_operator_session(session_id)?;
        // A move or cancel cannot fall between the check and the delivery.
        let _turn = self.forge_gate().map(|gate| gate.hold());
        self.storage
            .update_queue(session_id, id, text, before, cancel)
    }

    /// An unknown turn is resolved only by an explicit operator decision.
    pub fn reconcile(
        &self,
        session_id: &str,
        status: SessionStatus,
    ) -> Result<Option<String>, SessionError> {
        if matches!(
            status,
            SessionStatus::Running | SessionStatus::Waiting | SessionStatus::Unknown
        ) {
            return Err(SessionError::Io(
                "reconciliation must choose completed, failed or stopped".to_string(),
            ));
        }
        let current = self
            .get(session_id)?
            .ok_or_else(|| SessionError::NotFound(session_id.to_string()))?;
        // Completed proves that the reviewer returned a result. An operator
        // can close interrupted work but cannot supply that proof.
        if current.is_auto_review() && status == SessionStatus::Completed {
            return Err(SessionError::Io(
                "An interrupted review can only be reconciled as failed or stopped.".into(),
            ));
        }
        if current.status != SessionStatus::Unknown {
            return Err(SessionError::Io(format!(
                "session {} is {:?}, not unknown",
                session_id, current.status
            )));
        }
        if status == SessionStatus::Stopped {
            // Keep the cleanup warning: the stop commits and the receipt
            // reports it, so the operator can recover without repeating it.
            let report = self.stop_with_injection(session_id, None, None)?;
            return Ok(report.cleanup_error);
        }
        self.set_status(session_id, status)?;
        Ok(None)
    }

    pub fn is_stopped(&self, session_id: &str) -> bool {
        self.get(session_id)
            .ok()
            .flatten()
            .is_some_and(|s| s.status == SessionStatus::Stopped)
    }
}

impl<'a> NewSession<'a> {
    // Public session creation always uses the normal namespace. Only the
    // controller's reviewer creation path selects the reserved namespace.
    fn new_id(&self) -> String {
        let prefix = match self {
            Self::AutoReview => AUTO_REVIEW_ID_PREFIX,
            _ => "ses-",
        };
        format!("{prefix}{}", Uuid::new_v4())
    }

    fn links(&self) -> (Option<(&'a str, &'a str, &'a str)>, Option<&'a str>) {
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

#[derive(Debug)]
struct SqliteSessionRegistry {
    conn: Mutex<Connection>,
    cancels: Mutex<HashMap<String, Weak<SessionSignals>>>,
}

#[derive(Debug, Default)]
pub(crate) struct SessionSignals {
    pub stopped: AtomicBool,
    pub steering: AtomicBool,
    pub generation: AtomicU64,
}

impl SqliteSessionRegistry {
    fn open_in_memory() -> Result<Self, SessionError> {
        Self::open(Path::new(":memory:"))
    }

    fn open(path: &Path) -> Result<Self, SessionError> {
        let conn = Connection::open(path).map_err(|e| SessionError::Io(e.to_string()))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=FULL;
             CREATE TABLE IF NOT EXISTS sessions (
                 id TEXT PRIMARY KEY, agent TEXT NOT NULL, project TEXT NOT NULL,
                 goal TEXT NOT NULL, status TEXT NOT NULL,
                 created_at TEXT NOT NULL, updated_at TEXT NOT NULL, parent_id TEXT,
                 profile_id TEXT NOT NULL DEFAULT 'general', chat_draft TEXT
             );
             CREATE TABLE IF NOT EXISTS transcript (
                 id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL,
                 at TEXT NOT NULL, role TEXT NOT NULL, text TEXT NOT NULL,
                 rewind_id TEXT
             );
             CREATE TABLE IF NOT EXISTS session_rewinds (
                 session_id TEXT PRIMARY KEY, id TEXT NOT NULL, boundary INTEGER,
                 plan TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS session_instructions (
                 session_id TEXT PRIMARY KEY, payload TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS session_verifications (
                 session_id TEXT PRIMARY KEY, payload TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS card_sessions (
                 card_id TEXT NOT NULL, session_id TEXT NOT NULL PRIMARY KEY,
                 created_at TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS child_card_entries (
                 card_id TEXT PRIMARY KEY, transcript_id INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS delegation_chat_entries (
                 parent_id TEXT NOT NULL, session_id TEXT NOT NULL, card_id TEXT NOT NULL,
                 transcript_id INTEGER NOT NULL, PRIMARY KEY(session_id, card_id)
             );
             CREATE TABLE IF NOT EXISTS injections (
                 id TEXT PRIMARY KEY, session_id TEXT NOT NULL, kind TEXT NOT NULL,
                 text TEXT NOT NULL, state TEXT NOT NULL,
                 created_at TEXT NOT NULL, delivered_at TEXT
             );",
        )
        .map_err(|e| SessionError::Io(e.to_string()))?;
        // A pre-M99 transcript does not identify which prior profile owned
        // each turn. Do not reassign its messages to its currently active one.
        let tx =
            rusqlite::Transaction::new_unchecked(&conn, rusqlite::TransactionBehavior::Immediate)
                .map_err(|e| SessionError::Io(e.to_string()))?;
        let had_evidence = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='operator_evidence_boundaries')",
            [], |row| row.get::<_, bool>(0),
        ).map_err(|e| SessionError::Io(e.to_string()))?;
        if !had_evidence {
            tx.execute_batch(
                "CREATE TABLE operator_evidence_boundaries (
                   session_id TEXT PRIMARY KEY, after_message INTEGER NOT NULL
                 );
                 INSERT INTO operator_evidence_boundaries
                 SELECT session_id,max(id) FROM transcript GROUP BY session_id;",
            )
            .map_err(|e| SessionError::Io(e.to_string()))?;
        }
        if tx
            .query_row(
                "SELECT count(*) FROM pragma_table_info('sessions') WHERE name='chat_draft'",
                [],
                |row| row.get::<_, u32>(0),
            )
            .map_err(|e| SessionError::Io(e.to_string()))?
            == 0
        {
            // Keep the draft on the session row so deletion cannot orphan it.
            tx.execute("ALTER TABLE sessions ADD COLUMN chat_draft TEXT", [])
                .map_err(|e| SessionError::Io(e.to_string()))?;
        }
        tx.commit().map_err(|e| SessionError::Io(e.to_string()))?;
        if conn
            .query_row(
                "SELECT count(*) FROM pragma_table_info('sessions') WHERE name='profile_id'",
                [],
                |row| row.get::<_, u32>(0),
            )
            .map_err(|e| SessionError::Io(e.to_string()))?
            == 0
        {
            conn.execute(
                "ALTER TABLE sessions ADD COLUMN profile_id TEXT NOT NULL DEFAULT 'general'",
                [],
            )
            .map_err(|e| SessionError::Io(e.to_string()))?;
        }
        if conn
            .query_row(
                "SELECT count(*) FROM pragma_table_info('injections') WHERE name='position'",
                [],
                |row| row.get::<_, u32>(0),
            )
            .map_err(|e| SessionError::Io(e.to_string()))?
            == 0
        {
            conn.execute("ALTER TABLE injections ADD COLUMN position INTEGER", [])
                .map_err(|e| SessionError::Io(e.to_string()))?;
        }
        let has_rewind = conn
            .query_row(
                "SELECT count(*) FROM pragma_table_info('transcript') WHERE name='rewind_id'",
                [],
                |row| row.get::<_, u32>(0),
            )
            .map_err(|e| SessionError::Io(e.to_string()))?;
        if has_rewind == 0 {
            conn.execute("ALTER TABLE transcript ADD COLUMN rewind_id TEXT", [])
                .map_err(|e| SessionError::Io(e.to_string()))?;
        }
        if conn
            .query_row(
                "SELECT count(*) FROM pragma_table_info('sessions') WHERE name='parent_id'",
                [],
                |row| row.get::<_, u32>(0),
            )
            .map_err(|e| SessionError::Io(e.to_string()))?
            == 0
        {
            conn.execute("ALTER TABLE sessions ADD COLUMN parent_id TEXT", [])
                .map_err(|e| SessionError::Io(e.to_string()))?;
        }
        if conn
            .query_row(
                "SELECT count(*) FROM pragma_table_info('sessions') WHERE name='title'",
                [],
                |row| row.get::<_, u32>(0),
            )
            .map_err(|e| SessionError::Io(e.to_string()))?
            == 0
        {
            conn.execute("ALTER TABLE sessions ADD COLUMN title TEXT", [])
                .map_err(|e| SessionError::Io(e.to_string()))?;
        }
        conn.execute(
            "CREATE INDEX IF NOT EXISTS sessions_parent ON sessions (parent_id)",
            [],
        )
        .map_err(|e| SessionError::Io(e.to_string()))?;
        conn.execute(
            "CREATE INDEX IF NOT EXISTS sessions_project ON sessions (project)",
            [],
        )
        .map_err(|e| SessionError::Io(e.to_string()))?;
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS transcript_session ON transcript (session_id, id);
             CREATE INDEX IF NOT EXISTS transcript_notices ON transcript (session_id)
                 WHERE role = 'harness_notice';
             CREATE INDEX IF NOT EXISTS injections_session ON injections (session_id);
             CREATE INDEX IF NOT EXISTS card_sessions_card ON card_sessions (card_id);",
        )
        .map_err(|e| SessionError::Io(e.to_string()))?;
        Ok(Self {
            conn: Mutex::new(conn),
            cancels: Mutex::new(HashMap::new()),
        })
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, SessionError> {
        // A transaction rolls back when a panic drops it, so a poisoned
        // connection stays usable.
        Ok(self
            .conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner))
    }

    /// The map holds weak tokens and each change is one call, so a panic
    /// cannot leave it half-updated.
    fn cancel_tokens(&self) -> std::sync::MutexGuard<'_, HashMap<String, Weak<SessionSignals>>> {
        self.cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn parse_session(row: &rusqlite::Row<'_>) -> Result<Session, rusqlite::Error> {
        let created: String = row.get(5)?;
        let updated: String = row.get(6)?;
        let status: String = row.get(4)?;
        Ok(Session {
            id: row.get(0)?,
            parent_id: row.get(7)?,
            card_id: row.get(8)?,
            agent: row.get(1)?,
            project: row.get(2)?,
            profile_id: row.get(9)?,
            goal: row.get(3)?,
            title: row.get(10)?,
            status: match status.as_str() {
                "running" => SessionStatus::Running,
                "waiting" => SessionStatus::Waiting,
                "stopped" => SessionStatus::Stopped,
                "completed" => SessionStatus::Completed,
                "failed" => SessionStatus::Failed,
                "unknown" => SessionStatus::Unknown,
                _ => SessionStatus::Failed,
            },
            created_at: created.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
            updated_at: updated.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
        })
    }

    fn switch_profile(&self, id: &str, agent: &str, profile: &str) -> Result<(), SessionError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction()
            .map_err(|e| SessionError::Io(e.to_string()))?;
        let count = tx
            .execute(
                "UPDATE sessions SET profile_id=?1, agent=?2, updated_at=?3
             WHERE id=?4 AND parent_id IS NULL
               AND (status != 'running' OR NOT EXISTS (SELECT 1 FROM transcript WHERE session_id=?4))
               AND NOT EXISTS (SELECT 1 FROM card_sessions WHERE session_id=?4)",
                params![profile, agent, Utc::now().to_rfc3339(), id],
            )
            .map_err(|e| SessionError::Io(e.to_string()))?;
        if count != 1 {
            return Err(SessionError::Io(
                "Only an idle chat can switch profiles.".into(),
            ));
        }
        tx.execute("DELETE FROM session_instructions WHERE session_id=?1", [id])
            .map_err(|e| SessionError::Io(e.to_string()))?;
        tx.execute(
            "INSERT INTO operator_evidence_boundaries
             SELECT ?1, coalesce(max(id),0) FROM transcript WHERE session_id=?1
             ON CONFLICT(session_id) DO UPDATE SET after_message=excluded.after_message",
            [id],
        )
        .map_err(|e| SessionError::Io(e.to_string()))?;
        tx.commit().map_err(|e| SessionError::Io(e.to_string()))
    }

    /// The last transcript row before the latest profile change, or 0.
    fn profile_boundary(&self, id: &str) -> Result<i64, SessionError> {
        self.lock()?
            .query_row(
                "SELECT coalesce((SELECT after_message FROM operator_evidence_boundaries WHERE session_id=?1),0)",
                [id],
                |row| row.get(0),
            )
            .map_err(|e| SessionError::Io(e.to_string()))
    }

    fn operator_evidence(
        &self,
        project: &str,
        profile: &str,
        id: &str,
    ) -> Result<Vec<(i64, String)>, String> {
        use crate::user_model::error;
        let conn = self.lock().map_err(error)?;
        let matches: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sessions
             WHERE project=? AND profile_id=? AND id=? AND parent_id IS NULL
               AND NOT EXISTS(SELECT 1 FROM card_sessions WHERE session_id=sessions.id))",
                params![project, profile, id],
                |row| row.get(0),
            )
            .map_err(error)?;
        if !matches {
            return Err("Choose an operator session in this profile.".into());
        }
        let mut query = conn.prepare(
            "SELECT id,text FROM transcript
             WHERE session_id=?1 AND role IN ('user','queued','steer') AND rewind_id IS NULL
               AND id>coalesce((SELECT after_message FROM operator_evidence_boundaries WHERE session_id=?1),0)
             ORDER BY id DESC LIMIT 5",
        ).map_err(error)?;
        let mut rows = query
            .query_map([id], |row| {
                let text: String = row.get(1)?;
                Ok((
                    row.get(0)?,
                    crate::traces::TraceStore::redact(&text)
                        .chars()
                        .take(500)
                        .collect(),
                ))
            })
            .map_err(error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(error)?;
        rows.reverse();
        Ok(rows)
    }

    fn create_session(
        &self,
        agent: &str,
        project: &str,
        goal: &str,
        profile: &str,
        kind: NewSession<'_>,
    ) -> Result<(Session, Option<i64>), SessionError> {
        let (parent, card) = kind.links();
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| SessionError::Io(e.to_string()))?;
        if let Some((parent, ..)) = parent {
            let status: String = tx
                .query_row(
                    "SELECT status FROM sessions WHERE id = ?1",
                    [parent],
                    |row| row.get(0),
                )
                .map_err(|e| SessionError::Io(e.to_string()))?;
            if status == "stopped" {
                return Err(SessionError::Stopped(parent.into()));
            }
            let running: i64 = tx
                .query_row(
                    "SELECT count(*) FROM sessions WHERE parent_id = ?1 AND status = 'running'",
                    [parent],
                    |row| row.get(0),
                )
                .map_err(|e| SessionError::Io(e.to_string()))?;
            if running >= crate::subagents::MAX_RUNNING {
                return Err(SessionError::Io(format!(
                    "at most {} subagents can run per parent",
                    crate::subagents::MAX_RUNNING
                )));
            }
        }
        let now = Utc::now();
        let session = Session {
            id: kind.new_id(),
            parent_id: parent.map(|(id, ..)| id.to_string()),
            card_id: card.map(str::to_string),
            agent: agent.to_string(),
            project: project.to_string(),
            profile_id: profile.into(),
            goal: goal.to_string(),
            title: None,
            status: SessionStatus::Running,
            created_at: now,
            updated_at: now,
        };
        tx.execute(
            "INSERT INTO sessions (id, agent, project, goal, status, created_at, updated_at, parent_id, profile_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                session.id,
                session.agent,
                session.project,
                session.goal,
                "running",
                now.to_rfc3339(),
                now.to_rfc3339(),
                session.parent_id,
                session.profile_id,
            ],
        )
        .map_err(|e| SessionError::Io(format!("create: {e}")))?;
        if let Some(card) = card {
            tx.execute(
                "INSERT INTO card_sessions (card_id, session_id, created_at) VALUES (?1, ?2, ?3)",
                params![card, session.id, now.to_rfc3339()],
            )
            .map_err(|e| SessionError::Io(format!("link child to card: {e}")))?;
        }
        let index = parent.map(|(id, call_id, description)| {
            let text = serde_json::json!({
                "id":call_id, "session_id":session.id, "agent":agent, "description":description,
                "status":"running", "result_excerpt":"",
            }).to_string();
            tx.execute(
                "INSERT INTO transcript (session_id, at, role, text) VALUES (?1, ?2, 'subagent', ?3)",
                params![id, now.to_rfc3339(), text],
            ).map(|_| tx.last_insert_rowid()).map_err(|e| SessionError::Io(e.to_string()))
        }).transpose()?;
        tx.commit().map_err(|e| SessionError::Io(e.to_string()))?;
        Ok((session, index))
    }

    /// Set the title only while it is still absent; never overwrite.
    fn set_title(&self, id: &str, title: &str) -> Result<(), SessionError> {
        let changed = self
            .lock()?
            .execute(
                "UPDATE sessions SET title = ?1 WHERE id = ?2 AND title IS NULL",
                params![title, id],
            )
            .map_err(|e| SessionError::Io(e.to_string()))?;
        if changed == 0 {
            return Err(SessionError::Io(
                "Session not found or already titled.".into(),
            ));
        }
        Ok(())
    }

    fn get(&self, id: &str) -> Result<Option<Session>, SessionError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT s.id, s.agent, s.project, s.goal, s.status, s.created_at, s.updated_at,
                        s.parent_id, c.card_id, s.profile_id, s.title
                 FROM sessions s LEFT JOIN card_sessions c ON c.session_id = s.id WHERE s.id = ?1",
            )
            .map_err(|e| SessionError::Io(e.to_string()))?;
        let found = stmt
            .query_row(params![id], Self::parse_session)
            .optional()
            .map_err(|e| SessionError::Io(e.to_string()))?;
        Ok(found)
    }

    fn chat_draft(&self, id: &str, project: &str) -> Result<Option<String>, SessionError> {
        self.lock()?
            .query_row(
                "SELECT chat_draft FROM sessions WHERE id=?1 AND project=?2 AND parent_id IS NULL
                 AND NOT EXISTS (SELECT 1 FROM card_sessions WHERE session_id=?1)",
                params![id, project],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| SessionError::Io(e.to_string()))?
            .ok_or_else(|| SessionError::NotFound(id.into()))
    }

    fn set_chat_draft(
        &self,
        id: &str,
        project: &str,
        text: Option<&str>,
        expected: Option<Option<&str>>,
    ) -> Result<bool, SessionError> {
        let (expected, unconditional) = match expected {
            None => (None, true),
            Some(inner) => (inner, false),
        };
        self.lock()?
            .query_row(
                "UPDATE sessions
                 SET chat_draft=CASE WHEN ?5 THEN ?3
                                     WHEN chat_draft IS NULL THEN ?3
                                     WHEN ?4 IS NOT NULL AND chat_draft=?4 THEN ?3
                                     ELSE chat_draft END
                 WHERE id=?1 AND project=?2 AND parent_id IS NULL
                 AND NOT EXISTS (SELECT 1 FROM card_sessions WHERE session_id=?1)
                 RETURNING chat_draft IS ?3",
                params![id, project, text, expected, unconditional],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| SessionError::Io(e.to_string()))?
            .ok_or_else(|| SessionError::NotFound(id.into()))
    }

    fn list(&self, project: Option<&str>) -> Result<Vec<Session>, SessionError> {
        let conn = self.lock()?;
        // The project filter runs in SQLite on the sessions_project index, so a
        // filtered listing reads one project's rows instead of the whole table.
        let sql = match project {
            Some(_) => {
                "SELECT s.id, s.agent, s.project, s.goal, s.status, s.created_at, s.updated_at,
                        s.parent_id, c.card_id, s.profile_id, s.title
                 FROM sessions s LEFT JOIN card_sessions c ON c.session_id = s.id
                 WHERE s.project = ?1"
            }
            None => {
                "SELECT s.id, s.agent, s.project, s.goal, s.status, s.created_at, s.updated_at,
                     s.parent_id, c.card_id, s.profile_id, s.title
              FROM sessions s LEFT JOIN card_sessions c ON c.session_id = s.id"
            }
        };
        let mut stmt = conn
            .prepare(sql)
            .map_err(|e| SessionError::Io(e.to_string()))?;
        let rows = match project {
            Some(p) => stmt.query_map(params![p], Self::parse_session),
            None => stmt.query_map([], Self::parse_session),
        }
        .map_err(|e| SessionError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| SessionError::Io(e.to_string()))
    }

    /// One grouped read of session activity for every project: the count of
    /// running or waiting sessions and the newest `updated_at`. Callers that
    /// summarise all projects use this instead of listing each project.
    fn project_activity(&self) -> Result<Vec<ProjectActivity>, SessionError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT project, SUM(status IN ('running','waiting')), MAX(updated_at)
                 FROM sessions GROUP BY project",
            )
            .map_err(|e| SessionError::Io(e.to_string()))?;
        let rows = stmt
            .query_map([], |row| {
                let updated: Option<String> = row.get(2)?;
                let last_activity = match updated {
                    Some(text) => {
                        let parsed: DateTime<Utc> =
                            text.parse().map_err(|_| rusqlite::Error::InvalidQuery)?;
                        Some(parsed)
                    }
                    None => None,
                };
                Ok(ProjectActivity {
                    project: row.get(0)?,
                    active: row.get::<_, i64>(1)? as usize,
                    last_activity,
                })
            })
            .map_err(|e| SessionError::Io(e.to_string()))?;
        let mut out = rows
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| SessionError::Io(e.to_string()))?;
        out.sort_by(|a, b| a.project.cmp(&b.project));
        Ok(out)
    }

    fn set_status(&self, id: &str, status: SessionStatus) -> Result<(), SessionError> {
        if status == SessionStatus::Stopped {
            return self.stop_with_injection(id, None, None);
        }
        let conn = self.lock()?;
        let label = match status {
            SessionStatus::Running => "running",
            SessionStatus::Waiting => "waiting",
            SessionStatus::Stopped => "stopped",
            SessionStatus::Completed => "completed",
            SessionStatus::Failed => "failed",
            SessionStatus::Unknown => "unknown",
        };
        let changed = conn
            .execute(
                "UPDATE sessions SET status = ?1, updated_at = ?2 WHERE id = ?3 AND status != 'stopped'",
                params![label, Utc::now().to_rfc3339(), id],
            )
            .map_err(|e| SessionError::Io(e.to_string()))?;
        if changed == 0
            && !conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sessions WHERE id = ?1)",
                    [id],
                    |row| row.get::<_, bool>(0),
                )
                .map_err(|e| SessionError::Io(e.to_string()))?
        {
            return Err(SessionError::NotFound(id.to_string()));
        }
        Ok(())
    }

    fn fail_running(&self, id: &str) -> Result<(), SessionError> {
        self.lock()?.execute(
            "UPDATE sessions SET status = 'failed', updated_at = ?2 WHERE id = ?1 AND status = 'running'",
            params![id, Utc::now().to_rfc3339()],
        ).map_err(|e| SessionError::Io(e.to_string()))?;
        Ok(())
    }

    fn resume_stopped(&self, id: &str) -> Result<(), SessionError> {
        let conn = self.lock()?;
        let changed = conn
            .execute(
                "UPDATE sessions SET status = 'running', updated_at = ?2
             WHERE id = ?1 AND status = 'stopped' AND parent_id IS NULL
               AND NOT EXISTS (SELECT 1 FROM card_sessions WHERE session_id = ?1)",
                params![id, Utc::now().to_rfc3339()],
            )
            .map_err(|e| SessionError::Io(e.to_string()))?;
        if changed != 0 {
            self.cancel_tokens().remove(id);
        }
        Ok(())
    }

    fn stop_with_injection(
        &self,
        id: &str,
        project: Option<&str>,
        injection: Option<&Injection>,
    ) -> Result<(), SessionError> {
        let now = Utc::now().to_rfc3339();
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(Self::injection_error)?;
        let changed = tx
            .prepare(
                "WITH RECURSIVE family(id) AS (
                 SELECT id FROM sessions WHERE id = ?1 AND (?2 IS NULL OR project = ?2)
                 UNION ALL
                 SELECT s.id FROM sessions s JOIN family f ON s.parent_id = f.id
             )
             UPDATE sessions SET status = 'stopped', updated_at = ?3
             WHERE id IN (SELECT id FROM family)
               AND (id = ?1 OR status IN ('running', 'waiting'))
             RETURNING id",
            )
            .and_then(|mut stmt| {
                stmt.query_map(params![id, project, now], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()
            })
            .map_err(|e| SessionError::Io(e.to_string()))?;
        if changed.is_empty() {
            return Err(SessionError::NotFound(id.to_string()));
        }
        if let Some(injection) = injection {
            tx.execute(
                "UPDATE injections SET state='delivered', delivered_at=?2 WHERE id=?1",
                params![injection.id, now],
            )
            .map_err(Self::injection_error)?;
        }
        for id in &changed {
            tx.execute(
                "UPDATE injections SET state='rejected' WHERE session_id=?1 AND state='pending'",
                [id],
            )
            .map_err(Self::injection_error)?;
        }
        tx.commit().map_err(Self::injection_error)?;
        {
            let cancels = self.cancel_tokens();
            for id in changed {
                if let Some(token) = cancels.get(&id).and_then(Weak::upgrade) {
                    token.stopped.store(true, Ordering::Release);
                }
            }
        }
        Ok(())
    }

    fn cancellation(&self, id: &str) -> Arc<SessionSignals> {
        // Match stop's lock order to avoid losing a Stop between the durable
        // state read and token registration.
        self.lock()
            .ok()
            .and_then(|conn| {
                let mut cancels = self.cancel_tokens();
                cancels.retain(|_, token| token.strong_count() > 0);
                if let Some(token) = cancels.get(id).and_then(Weak::upgrade) {
                    return Some(token);
                }
                let stopped = conn
                    .query_row(
                        "SELECT status = 'stopped' FROM sessions WHERE id = ?1",
                        [id],
                        |row| row.get(0),
                    )
                    .unwrap_or(true);
                let token = Arc::new(SessionSignals {
                    stopped: AtomicBool::new(stopped),
                    steering: AtomicBool::new(Self::has_steer(&conn, id)),
                    generation: AtomicU64::new(0),
                });
                cancels.insert(id.to_string(), Arc::downgrade(&token));
                Some(token)
            })
            .unwrap_or_else(|| {
                Arc::new(SessionSignals {
                    stopped: AtomicBool::new(true),
                    ..SessionSignals::default()
                })
            })
    }

    fn append(&self, id: &str, role: &str, text: &str) -> Result<(), SessionError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(Self::injection_error)?;
        let now = Utc::now().to_rfc3339();
        tx.execute(
            "INSERT INTO transcript (session_id, at, role, text) VALUES (?1, ?2, ?3, ?4)",
            params![id, now, role, text],
        )
        .map_err(|e| SessionError::Io(format!("append: {e}")))?;
        tx.execute(
            "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
            params![now, id],
        )
        .map_err(|e| SessionError::Io(e.to_string()))?;
        tx.commit().map_err(Self::injection_error)
    }

    fn record_verification(
        &self,
        id: &str,
        payload: &serde_json::Value,
    ) -> Result<(), SessionError> {
        self.lock()?
            .execute(
                "INSERT INTO session_verifications VALUES (?1, ?2)
             ON CONFLICT(session_id) DO UPDATE SET payload=excluded.payload",
                params![id, payload.to_string()],
            )
            .map_err(|e| SessionError::Io(e.to_string()))?;
        Ok(())
    }

    fn verification(&self, id: &str) -> Result<Option<serde_json::Value>, SessionError> {
        let raw: Option<String> = self
            .lock()?
            .query_row(
                "SELECT payload FROM session_verifications WHERE session_id=?1",
                [id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| SessionError::Io(e.to_string()))?;
        raw.map(|value| serde_json::from_str(&value).map_err(|e| SessionError::Io(e.to_string())))
            .transpose()
    }

    fn finish_subagent(
        &self,
        parent: &str,
        index: i64,
        text: &str,
        child: &Session,
        thinking: &str,
        instructions: Option<&crate::instructions::Instructions>,
        failed: bool,
    ) -> Result<(), SessionError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(Self::injection_error)?;
        let now = Utc::now().to_rfc3339();
        let changed = tx.execute(
            "UPDATE transcript SET text = ?1 WHERE session_id = ?2 AND id = ?3 AND role = 'subagent'",
            params![text, parent, index],
        ).map_err(|e| SessionError::Io(e.to_string()))?;
        if changed == 0 {
            return Err(SessionError::Io(
                "subagent transcript entry is missing".into(),
            ));
        }
        tx.execute(
            "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
            params![now, parent],
        )
        .map_err(Self::injection_error)?;
        if failed || !thinking.is_empty() {
            tx.execute(
                "UPDATE sessions SET updated_at=?2,
                    status=CASE WHEN ?3 AND status='running' THEN 'failed' ELSE status END
                 WHERE id=?1",
                params![child.id, now, failed],
            )
            .map_err(Self::injection_error)?;
        }
        if !thinking.is_empty() {
            tx.execute(
                "INSERT INTO transcript (session_id, at, role, text) VALUES (?1, ?2, 'thinking', ?3)",
                params![child.id, now, thinking],
            )
            .map_err(Self::injection_error)?;
        }
        if let Some(instructions) = instructions {
            Self::write_instructions(&tx, &child.id, instructions).map_err(SessionError::Io)?;
        }
        tx.commit().map_err(Self::injection_error)
    }

    fn instructions(&self, id: &str) -> Result<Option<crate::instructions::Instructions>, String> {
        let conn = self.lock().map_err(|error| error.to_string())?;
        let payload: Option<String> = conn
            .query_row(
                "SELECT payload FROM session_instructions WHERE session_id = ?1",
                [id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| error.to_string())?;
        payload
            .map(|text| serde_json::from_str(&text))
            .transpose()
            .map_err(|error| error.to_string())
    }

    fn save_instructions(
        &self,
        id: &str,
        instructions: &crate::instructions::Instructions,
    ) -> Result<(), String> {
        let conn = self.lock().map_err(|error| error.to_string())?;
        Self::write_instructions(&conn, id, instructions)
    }

    fn write_instructions(
        conn: &Connection,
        id: &str,
        instructions: &crate::instructions::Instructions,
    ) -> Result<(), String> {
        let payload = serde_json::to_string(instructions).map_err(|error| error.to_string())?;
        conn.execute(
            "INSERT INTO session_instructions (session_id, payload) VALUES (?1, ?2)
             ON CONFLICT (session_id) DO UPDATE SET payload = excluded.payload",
            params![id, payload],
        )
        .map_err(|error| error.to_string())?;
        Ok(())
    }

    fn append_chat_user(
        &self,
        id: &str,
        text: &str,
        ids: &[&str],
        consume_draft: bool,
    ) -> Result<i64, SessionError> {
        let mut conn = self.lock()?;
        (|| -> rusqlite::Result<i64> {
            let tx = conn.transaction()?;
            let at = Utc::now().to_rfc3339();
            tx.execute(
                "INSERT INTO transcript (session_id, at, role, text) VALUES (?1, ?2, 'user', ?3)",
                params![id, at, text],
            )?;
            let index = tx.last_insert_rowid();
            if !ids.is_empty() {
                let refs = serde_json::json!({"ids": ids}).to_string();
                tx.execute("INSERT INTO transcript (session_id, at, role, text) VALUES (?1, ?2, 'attachments', ?3)", params![id, at, refs])?;
            }
            tx.execute("DELETE FROM session_rewinds WHERE session_id=?1", [id])?;
            tx.execute("UPDATE sessions SET updated_at = ?1 WHERE id = ?2", params![at, id])?;
            if consume_draft {
                tx.execute(
                    "UPDATE sessions SET chat_draft=NULL WHERE id=?1 AND chat_draft=?2",
                    params![id, text],
                )?;
            }
            tx.commit()?;
            Ok(index)
        })().map_err(|err| SessionError::Io(format!("append: {err}")))
    }

    fn rewind(&self, session: &str) -> Result<Option<(String, Option<i64>, String)>, SessionError> {
        self.lock()?
            .query_row(
                "SELECT id, boundary, plan FROM session_rewinds WHERE session_id=?1",
                [session],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(|e| SessionError::Io(e.to_string()))
    }

    fn mark_reverted(
        &self,
        session: &str,
        id: &str,
        boundary: Option<i64>,
        plan: &str,
    ) -> Result<(), SessionError> {
        let mut conn = self.lock()?;
        (|| -> rusqlite::Result<()> {
            let tx = conn.transaction()?;
            tx.execute(
                "UPDATE transcript SET rewind_id=?2 WHERE session_id=?1 AND id>=?3 AND rewind_id IS NULL",
                params![session, id, boundary],
            )?;
            tx.execute(
                "INSERT OR REPLACE INTO session_rewinds (session_id,id,boundary,plan) VALUES (?1,?2,?3,?4)",
                params![session, id, boundary, plan],
            )?;
            tx.execute("UPDATE sessions SET updated_at=?2 WHERE id=?1", params![session, Utc::now().to_rfc3339()])?;
            tx.commit()
        })().map_err(|e| SessionError::Io(e.to_string()))
    }

    fn mark_redone(&self, session: &str, id: &str) -> Result<(), SessionError> {
        let mut conn = self.lock()?;
        (|| -> rusqlite::Result<()> {
            let tx = conn.transaction()?;
            tx.execute(
                "UPDATE transcript SET rewind_id=NULL WHERE session_id=?1 AND rewind_id=?2",
                params![session, id],
            )?;
            tx.execute(
                "DELETE FROM session_rewinds WHERE session_id=?1 AND id=?2",
                params![session, id],
            )?;
            tx.execute(
                "UPDATE sessions SET updated_at=?2 WHERE id=?1",
                params![session, Utc::now().to_rfc3339()],
            )?;
            tx.commit()
        })()
        .map_err(|e| SessionError::Io(e.to_string()))
    }

    fn link_card(&self, card_id: &str, session_id: &str) -> Result<(), SessionError> {
        self.lock()?
            .execute(
                "INSERT OR IGNORE INTO card_sessions (card_id, session_id, created_at)
                 VALUES (?1, ?2, ?3)",
                params![card_id, session_id, Utc::now().to_rfc3339()],
            )
            .map_err(|e| SessionError::Io(format!("link card: {e}")))?;
        Ok(())
    }

    fn card_for_session(&self, session_id: &str) -> Result<Option<String>, SessionError> {
        self.lock()?
            .query_row(
                "SELECT card_id FROM card_sessions WHERE session_id = ?1",
                params![session_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| SessionError::Io(e.to_string()))
    }

    fn card_sessions(&self, card_id: &str) -> Result<Vec<String>, SessionError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT c.session_id FROM card_sessions c JOIN sessions s ON s.id = c.session_id
                 WHERE c.card_id = ?1 AND s.parent_id IS NULL
                 ORDER BY c.created_at DESC, c.rowid DESC",
            )
            .map_err(|e| SessionError::Io(e.to_string()))?;
        let rows = stmt
            .query_map(params![card_id], |row| row.get(0))
            .map_err(|e| SessionError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<String>, _>>()
            .map_err(|e| SessionError::Io(e.to_string()))
    }

    fn put_child_card(
        &self,
        parent: &str,
        child: &crate::board::Card,
        text: &str,
    ) -> Result<(), SessionError> {
        let err = |e: rusqlite::Error| SessionError::Io(e.to_string());
        let conn = self.lock()?;
        let tx = conn.unchecked_transaction().map_err(err)?;
        let existing: Option<i64> = tx
            .query_row(
                "SELECT transcript_id FROM child_card_entries WHERE card_id = ?1",
                [&child.id],
                |row| row.get(0),
            )
            .optional()
            .map_err(err)?;
        if let Some(id) = existing {
            tx.execute(
                "UPDATE transcript SET text = ?1 WHERE id = ?2 AND text != ?1",
                params![text, id],
            )
            .map_err(err)?;
        } else {
            let created = child.created_at.to_rfc3339();
            let session: Option<String> = tx.query_row(
                "SELECT c.session_id FROM card_sessions c JOIN sessions s ON s.id = c.session_id
                 WHERE c.card_id = ?1 AND s.project = ?2 AND s.parent_id IS NULL
                 ORDER BY CASE WHEN julianday(c.created_at) <= julianday(?3) THEN 0 ELSE 1 END,
                   CASE WHEN julianday(c.created_at) <= julianday(?3) THEN c.rowid END DESC,
                   c.rowid LIMIT 1",
                 params![parent, child.project_id, created],
                 |row| row.get(0),
            ).optional().map_err(err)?;
            if let Some(session) = session {
                tx.execute(
                    "INSERT INTO transcript (session_id, at, role, text) VALUES (?1, ?2, 'child_card', ?3)",
                    params![session, created, text],
                ).map_err(err)?;
                let transcript_id = tx.last_insert_rowid();
                tx.execute(
                    "INSERT INTO child_card_entries (card_id, transcript_id) VALUES (?1, ?2)",
                    params![child.id, transcript_id],
                )
                .map_err(err)?;
            }
        }
        tx.execute(
            "UPDATE transcript SET text=?2 WHERE id IN
                (SELECT transcript_id FROM delegation_chat_entries WHERE card_id=?1)
             AND text != ?2",
            params![child.id, text],
        )
        .map_err(err)?;
        tx.commit().map_err(err)
    }

    fn link_delegation_chat(
        &self,
        parent: &str,
        session: &str,
        children: &[serde_json::Value],
    ) -> Result<(), SessionError> {
        let err = |e: rusqlite::Error| SessionError::Io(e.to_string());
        let conn = self.lock()?;
        let tx = conn.unchecked_transaction().map_err(err)?;
        for child in children {
            let id = child["card_id"]
                .as_str()
                .ok_or_else(|| SessionError::Io("missing child card id".into()))?;
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM delegation_chat_entries WHERE session_id=?1 AND card_id=?2)",
                params![session, id], |row| row.get(0),
            ).map_err(err)?;
            if !exists {
                let value = crate::delegation::transcript_entry(child);
                tx.execute(
                    "INSERT INTO transcript (session_id, at, role, text) VALUES (?1, ?2, 'child_card', ?3)",
                    params![session, chrono::Utc::now().to_rfc3339(), value.to_string()],
                ).map_err(err)?;
                tx.execute(
                    "INSERT INTO delegation_chat_entries VALUES (?1,?2,?3,?4)",
                    params![parent, session, id, tx.last_insert_rowid()],
                )
                .map_err(err)?;
            }
        }
        tx.commit().map_err(err)
    }

    fn last_assistant(&self, id: &str) -> Result<Option<String>, SessionError> {
        self.lock()?
            .query_row(
                "SELECT text FROM transcript WHERE session_id = ?1 AND role = 'assistant'
             AND rewind_id IS NULL ORDER BY id DESC LIMIT 1",
                [id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|err| SessionError::Io(err.to_string()))
    }

    fn delegation_parents(&self, id: &str) -> Result<Vec<String>, SessionError> {
        let conn = self.lock()?;
        let err = |e: rusqlite::Error| SessionError::Io(e.to_string());
        let mut stmt = conn
            .prepare("SELECT DISTINCT parent_id FROM delegation_chat_entries WHERE session_id=?1")
            .map_err(err)?;
        let rows = stmt
            .query_map([id], |row| row.get::<_, String>(0))
            .map_err(err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(err)
    }

    fn notices(&self, id: &str) -> Result<Vec<(DateTime<Utc>, String)>, SessionError> {
        let err = |e: rusqlite::Error| SessionError::Io(e.to_string());
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT at, text FROM transcript
                 WHERE session_id = ?1 AND role = 'harness_notice' AND rewind_id IS NULL ORDER BY id",
            )
            .map_err(err)?;
        let rows = stmt
            .query_map([id], |row| {
                let at: String = row.get(0)?;
                Ok((
                    at.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
                    row.get(1)?,
                ))
            })
            .map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }

    fn card_compactions(
        &self,
        project: &str,
    ) -> Result<BTreeMap<String, CardCompactions>, SessionError> {
        let err = |e: rusqlite::Error| SessionError::Io(e.to_string());
        let conn = self.lock()?;
        let mut stmt = conn.prepare(CARD_COMPACTIONS).map_err(err)?;
        let rows = stmt
            .query_map([project], |row| {
                let started: String = row.get(2)?;
                Ok((
                    row.get::<_, String>(0)?,
                    RunCompactions {
                        session_id: row.get(1)?,
                        started_at: started.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
                        count: row.get::<_, i64>(3)?.max(0) as u64,
                    },
                ))
            })
            .map_err(err)?;
        let mut out = BTreeMap::<String, CardCompactions>::new();
        for row in rows {
            let (card, run) = row.map_err(err)?;
            let entry = out.entry(card).or_default();
            entry.total += run.count;
            entry.runs.push(run);
        }
        Ok(out)
    }

    fn recorded_transcript(&self, id: &str) -> Result<Vec<TranscriptEntry>, SessionError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT t.at, t.role, t.text, t.id, t.rewind_id IS NOT NULL,
                coalesce(t.rewind_id = r.id, 0)
                FROM transcript t LEFT JOIN session_rewinds r ON r.session_id=t.session_id
                WHERE t.session_id = ?1 ORDER BY t.id",
            )
            .map_err(|e| SessionError::Io(e.to_string()))?;
        let rows = stmt
            .query_map(params![id], |row| {
                let at: String = row.get(0)?;
                Ok(TranscriptEntry {
                    at: at.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
                    role: row.get(1)?,
                    text: row.get(2)?,
                    index: row.get(3)?,
                    reverted: row.get(4)?,
                    redoable: row.get(5)?,
                })
            })
            .map_err(|e| SessionError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| SessionError::Io(e.to_string()))
    }

    #[cfg(target_os = "linux")]
    fn recent_shell_commands(&self, id: &str, terminal: &str) -> Result<Vec<String>, SessionError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT substr(json_extract(text, '$.arguments.command'), 1, 240),
                    json_type(text, '$.arguments.secret_env') IS NOT NULL
             FROM transcript
             WHERE session_id=?1 AND role='tool' AND rewind_id IS NULL
               AND CASE WHEN json_valid(text) THEN json_extract(text, '$.name')='managed_shell'
                    AND coalesce(json_extract(text, '$.arguments.terminal'), 'default')=?2
                    AND json_type(text, '$.arguments.command')='text' ELSE 0 END
             ORDER BY id DESC LIMIT 8",
            )
            .map_err(|err| SessionError::Io(err.to_string()))?;
        let commands = stmt
            .query_map(params![id, terminal], |row| {
                let hidden: bool = row.get(1)?;
                let text: String = row.get(0)?;
                Ok(if hidden {
                    "[REDACTED command]".into()
                } else {
                    crate::terminal::redact(&text, &[])
                })
            })
            .map_err(|err| SessionError::Io(err.to_string()))?;
        let mut commands = commands
            .collect::<Result<Vec<_>, _>>()
            .map_err(|err| SessionError::Io(err.to_string()))?;
        commands.reverse();
        Ok(commands)
    }

    fn inject(
        &self,
        session_id: &str,
        kind: InjectionKind,
        text: &str,
    ) -> Result<Injection, SessionError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(Self::injection_error)?;
        let status: String = tx
            .query_row(
                "SELECT status FROM sessions WHERE id = ?1",
                params![session_id],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(|e| SessionError::Io(e.to_string()))?
            .ok_or_else(|| SessionError::NotFound(session_id.to_string()))?;
        if kind != InjectionKind::Stop && !matches!(status.as_str(), "running" | "waiting") {
            return Err(SessionError::Io("the session is not active".into()));
        }
        let injection = Injection {
            id: format!("inj-{}", Uuid::new_v4()),
            session_id: session_id.to_string(),
            kind,
            text: text.to_string(),
            source: None,
            state: InjectionState::Pending,
            created_at: Utc::now(),
            delivered_at: None,
            message_index: None,
        };
        tx.execute(
            "INSERT INTO injections (id, session_id, kind, text, state, created_at, position)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6,
                (SELECT coalesce(max(coalesce(position, rowid)), 0) + 1 FROM injections WHERE session_id=?2))",
            params![
                injection.id,
                injection.session_id,
                match injection.kind {
                    InjectionKind::Steer => "steer",
                    InjectionKind::Queue => "queue",
                    InjectionKind::Stop => "stop",
                },
                injection.text,
                "pending",
                injection.created_at.to_rfc3339()
            ],
        )
        .map_err(|e| SessionError::Io(format!("inject: {e}")))?;
        tx.commit().map_err(Self::injection_error)?;
        if kind == InjectionKind::Steer {
            let cancels = self.cancel_tokens();
            if let Some(token) = cancels.get(session_id).and_then(Weak::upgrade) {
                token.steering.store(true, Ordering::Release);
                token.generation.fetch_add(1, Ordering::Release);
            }
        }
        Ok(injection)
    }

    fn queue_forge_event(
        &self,
        card: &str,
        event: &str,
        running: bool,
        text: &str,
    ) -> Result<bool, SessionError> {
        let id = format!("forge-{event}");
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(Self::injection_error)?;
        let existing: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM injections WHERE id=?1)",
                [&id],
                |r| r.get(0),
            )
            .map_err(Self::injection_error)?;
        if existing || !running {
            return Ok(existing);
        }
        let added = tx.execute(
            "INSERT INTO injections (id,session_id,kind,text,state,created_at,position)
             SELECT ?1,s.id,'queue',?2,'pending',?3,
               (SELECT coalesce(max(coalesce(position,rowid)),0)+1 FROM injections WHERE session_id=s.id)
             FROM card_sessions c JOIN sessions s ON s.id=c.session_id
             WHERE c.card_id=?4 AND s.parent_id IS NULL AND s.status IN ('running','waiting')
             ORDER BY c.created_at DESC,c.rowid DESC LIMIT 1",
            params![id, text, Utc::now().to_rfc3339(), card],
        ).map_err(Self::injection_error)?;
        tx.commit().map_err(Self::injection_error)?;
        Ok(added > 0)
    }

    fn injections(&self, session_id: &str) -> Result<Vec<Injection>, SessionError> {
        let conn = self.lock()?;
        Self::read_injections(&conn, session_id)
    }

    fn read_injections(
        conn: &Connection,
        session_id: &str,
    ) -> Result<Vec<Injection>, SessionError> {
        let mut stmt = conn
            .prepare(
                "SELECT id, session_id, kind, text, state, created_at, delivered_at
                 FROM injections WHERE session_id = ?1 ORDER BY coalesce(position, rowid), rowid",
            )
            .map_err(|e| SessionError::Io(e.to_string()))?;
        let rows = stmt
            .query_map(params![session_id], |row| {
                let id: String = row.get(0)?;
                let kind: String = row.get(2)?;
                let state: String = row.get(4)?;
                let created: String = row.get(5)?;
                let delivered: Option<String> = row.get(6)?;
                Ok(Injection {
                    source: id.starts_with("forge-").then(|| "forge_event".into()),
                    id,
                    session_id: row.get(1)?,
                    kind: match kind.as_str() {
                        "steer" => InjectionKind::Steer,
                        "queue" => InjectionKind::Queue,
                        _ => InjectionKind::Stop,
                    },
                    text: row.get(3)?,
                    state: match state.as_str() {
                        "delivered" => InjectionState::Delivered,
                        "rejected" => InjectionState::Rejected,
                        _ => InjectionState::Pending,
                    },
                    created_at: created.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
                    delivered_at: delivered
                        .map(|v| v.parse().map_err(|_| rusqlite::Error::InvalidQuery))
                        .transpose()?,
                    message_index: None,
                })
            })
            .map_err(|e| SessionError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| SessionError::Io(e.to_string()))
    }

    fn injection_error(error: rusqlite::Error) -> SessionError {
        SessionError::Io(error.to_string())
    }

    fn has_steer(conn: &Connection, id: &str) -> bool {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM injections WHERE session_id=?1 AND kind='steer' AND state='pending')",
            [id],
            |row| row.get(0),
        )
        .unwrap_or(false)
    }

    fn signal_steer(&self, id: &str, value: bool) {
        let cancels = self.cancel_tokens();
        if let Some(token) = cancels.get(id).and_then(Weak::upgrade) {
            token.steering.store(value, Ordering::Release);
        }
    }

    fn update_queue(
        &self,
        session_id: &str,
        id: &str,
        text: Option<&str>,
        before: Option<Option<&str>>,
        cancel: bool,
    ) -> Result<(), SessionError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(Self::injection_error)?;
        let mut queue: Vec<_> = Self::read_injections(&tx, session_id)?
            .into_iter()
            .filter(|i| i.kind == InjectionKind::Queue && i.state == InjectionState::Pending)
            .map(|i| i.id)
            .collect();
        let from = queue
            .iter()
            .position(|item| item == id)
            .ok_or_else(|| SessionError::Io("the queued message is not pending".into()))?;
        if cancel {
            tx.execute("UPDATE injections SET state='rejected' WHERE id=?1", [id])
                .map_err(Self::injection_error)?;
        }
        if let Some(text) = text {
            if id.starts_with("forge-") {
                return Err(SessionError::Io("Forge event text cannot be edited".into()));
            }
            tx.execute(
                "UPDATE injections SET text=?2 WHERE id=?1",
                params![id, text],
            )
            .map_err(Self::injection_error)?;
        }
        if let Some(before) = before {
            if before != Some(id) {
                let entry = queue.remove(from);
                let to = before
                    .map(|key| {
                        queue.iter().position(|item| item == key).ok_or_else(|| {
                            SessionError::Io("the destination is not pending".into())
                        })
                    })
                    .transpose()?
                    .unwrap_or(queue.len());
                queue.insert(to, entry);
                let base: i64 = tx.query_row(
                    "SELECT coalesce(max(coalesce(position, rowid)), 0) FROM injections WHERE session_id=?1",
                    [session_id],
                    |row| row.get(0),
                ).map_err(Self::injection_error)?;
                for (index, id) in queue.iter().enumerate() {
                    tx.execute(
                        "UPDATE injections SET position=?2 WHERE id=?1",
                        params![id, base + index as i64 + 1],
                    )
                    .map_err(Self::injection_error)?;
                }
            }
        }
        tx.commit().map_err(Self::injection_error)
    }

    fn deliver_injection(
        &self,
        session_id: &str,
        kind: Option<InjectionKind>,
        transcript: bool,
        close_if_empty: bool,
        held: &[String],
    ) -> Result<Option<Injection>, SessionError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(Self::injection_error)?;
        let Some(injection) = Self::read_injections(&tx, session_id)?
            .into_iter()
            .filter(|i| {
                i.state == InjectionState::Pending
                    && kind.is_none_or(|kind| kind == i.kind)
                    && !held.contains(&i.id)
            })
            .min_by_key(|i| {
                if transcript {
                    match i.kind {
                        InjectionKind::Stop => 0,
                        InjectionKind::Steer => 1,
                        InjectionKind::Queue => 2,
                    }
                } else {
                    0
                }
            })
        else {
            if close_if_empty {
                // Close the acceptance window atomically with finding the queue empty.
                tx.execute(
                    "UPDATE sessions SET status='completed', updated_at=?2 WHERE id=?1 AND status='running'",
                    params![session_id, Utc::now().to_rfc3339()],
                ).map_err(Self::injection_error)?;
                tx.commit().map_err(Self::injection_error)?;
            }
            return Ok(None);
        };
        let at = Utc::now();
        tx.execute(
            "UPDATE injections SET state = 'delivered', delivered_at = ?1 WHERE id = ?2",
            params![at.to_rfc3339(), injection.id],
        )
        .map_err(Self::injection_error)?;
        let message_index = if transcript && injection.kind != InjectionKind::Stop {
            tx.execute(
                "INSERT INTO transcript (session_id, at, role, text) VALUES (?1, ?2, ?3, ?4)",
                params![
                    session_id,
                    at.to_rfc3339(),
                    if injection.source.is_some() {
                        "forge_event"
                    } else if injection.kind == InjectionKind::Steer {
                        "steer"
                    } else {
                        "queued"
                    },
                    injection.text
                ],
            )
            .map_err(Self::injection_error)?;
            let index = tx.last_insert_rowid();
            tx.execute(
                "DELETE FROM session_rewinds WHERE session_id=?1",
                [session_id],
            )
            .map_err(Self::injection_error)?;
            Some(index)
        } else {
            None
        };
        tx.commit().map_err(Self::injection_error)?;
        if injection.kind == InjectionKind::Steer {
            self.signal_steer(session_id, Self::has_steer(&conn, session_id));
        }
        Ok(Some(Injection {
            state: InjectionState::Delivered,
            delivered_at: Some(at),
            message_index,
            ..injection
        }))
    }

    fn search_page(
        &self,
        project: &str,
        needle: &str,
        page: Option<SessionSearchPage>,
    ) -> Result<Vec<Session>, SessionError> {
        // Wildcard semantics: `%` any run, `_` one character; ties break on id
        // so the cursor order is total and pages never skip or repeat.
        let conn = self.lock()?;
        let pattern = format!("%{needle}%");
        let (sql, limit) = match &page {
            None => (
                "SELECT DISTINCT s.id, s.agent, s.project, s.goal, s.status, s.created_at, s.updated_at,
                                 s.parent_id, c.card_id, s.profile_id, s.title
                 FROM sessions s LEFT JOIN transcript t ON t.session_id = s.id
                 LEFT JOIN card_sessions c ON c.session_id = s.id
                 WHERE s.project = ?1 AND (s.title LIKE ?2 OR s.goal LIKE ?2 OR t.text LIKE ?2)
                 ORDER BY s.updated_at DESC, s.id DESC",
                None,
            ),
            Some(SessionSearchPage {
                limit,
                before: Some(_),
            }) => (
                "SELECT DISTINCT s.id, s.agent, s.project, s.goal, s.status, s.created_at, s.updated_at,
                                 s.parent_id, c.card_id, s.profile_id, s.title
                 FROM sessions s LEFT JOIN transcript t ON t.session_id = s.id
                 LEFT JOIN card_sessions c ON c.session_id = s.id
                 WHERE s.project = ?1 AND (s.title LIKE ?2 OR s.goal LIKE ?2 OR t.text LIKE ?2)
                   AND (s.updated_at < ?3 OR (s.updated_at = ?3 AND s.id < ?4))
                 ORDER BY s.updated_at DESC, s.id DESC LIMIT ?5",
                Some(*limit),
            ),
            Some(SessionSearchPage { limit, before: None }) => (
                "SELECT DISTINCT s.id, s.agent, s.project, s.goal, s.status, s.created_at, s.updated_at,
                                 s.parent_id, c.card_id, s.profile_id, s.title
                 FROM sessions s LEFT JOIN transcript t ON t.session_id = s.id
                 LEFT JOIN card_sessions c ON c.session_id = s.id
                 WHERE s.project = ?1 AND (s.title LIKE ?2 OR s.goal LIKE ?2 OR t.text LIKE ?2)
                 ORDER BY s.updated_at DESC, s.id DESC LIMIT ?3",
                Some(*limit),
            ),
        };
        let mut stmt = conn
            .prepare(sql)
            .map_err(|e| SessionError::Io(e.to_string()))?;
        let rows = match (&page, limit) {
            (
                Some(SessionSearchPage {
                    before: Some(cursor),
                    ..
                }),
                Some(limit),
            ) => stmt.query_map(
                params![
                    project,
                    pattern,
                    cursor.at.to_rfc3339(),
                    cursor.id,
                    limit as i64
                ],
                Self::parse_session,
            ),
            (_, Some(limit)) => {
                stmt.query_map(params![project, pattern, limit as i64], Self::parse_session)
            }
            _ => stmt.query_map(params![project, pattern], Self::parse_session),
        }
        .map_err(|e| SessionError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| SessionError::Io(e.to_string()))
    }
}

#[cfg(test)]
mod poison_tests {
    use super::*;

    fn poison(run: impl FnOnce() + Send) {
        std::thread::scope(|scope| assert!(scope.spawn(run).join().is_err()));
    }

    #[test]
    fn a_panic_under_the_store_lock_leaves_the_store_usable() {
        let registry = SqliteSessionRegistry::open_in_memory().unwrap();

        registry
            .lock()
            .unwrap()
            .execute_batch("CREATE TABLE poison_probe(x)")
            .unwrap();
        poison(|| {
            let mut conn = registry.lock().unwrap();
            let tx = conn.transaction().unwrap();
            tx.execute("INSERT INTO poison_probe VALUES (1)", [])
                .unwrap();
            panic!("injected panic");
        });
        poison(|| {
            let _cancels = registry.cancel_tokens();
            panic!("injected panic");
        });
        let (session, _) = registry
            .create_session("agent", "project", "goal", "general", NewSession::Chat)
            .unwrap();
        assert!(registry.get(&session.id).unwrap().is_some());
        let first = registry.cancellation("absent");
        assert!(std::sync::Arc::ptr_eq(
            &first,
            &registry.cancellation("absent")
        ));
        let rows: i64 = registry
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM poison_probe", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 0);
    }
}
