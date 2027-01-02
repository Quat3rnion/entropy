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

#[cfg(test)]
mod poison_tests;
mod sqlite;
mod types;

pub(crate) use self::sqlite::SessionSignals;
use self::sqlite::SqliteSessionRegistry;
#[cfg(test)]
use self::types::AUTO_REVIEW_ID_PREFIX;
pub(crate) use self::types::AUTO_REVIEW_READ_ONLY;
use self::types::{is_auto_review_id, require_operator_session, NewSession, CARD_COMPACTIONS};
pub use self::types::{
    CardCompactions, Compaction, Injection, InjectionKind, InjectionState, ProjectActivity,
    RunCompactions, Session, SessionError, SessionSearchCursor, SessionSearchPage, SessionStatus,
    StopReport, TranscriptEntry,
};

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
        fn finish_subagent(&self, parent: &str, index: i64, text: &str, child: &Session, thinking: &str, instructions: Option<&crate::instructions::Instructions>, next_status: Option<SessionStatus>) -> Result<(), SessionError>;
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
        next_status: Option<SessionStatus>,
    ) -> Result<(), SessionError> {
        let _order = self.event_guard();
        self.storage.finish_subagent(
            parent,
            index,
            text,
            child,
            thinking,
            instructions,
            next_status,
        )?;
        self.record_message(parent, "subagent", text, Some(index));
        if next_status == Some(SessionStatus::Failed) {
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
