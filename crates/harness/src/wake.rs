//! Controller-side dispatch of durable message wakes.
//!
//! The messaging store durably enqueues addressed DMs and structured channel
//! mentions into `message_outbox` (contract posted on t_3ab6b1fe by the API
//! worker): `sender_kind` carries trusted operator/agent provenance,
//! `causal_depth` the chain depth, and `wake` marks addressed recipients.
//! This module consumes only that queue, so pre-existing inbox hints are
//! never dispatched. A recipient with a live run receives the message at a
//! safe turn boundary through the session injection seam; every other
//! recipient gets one bounded coordination-only turn in the background, so
//! the maintenance sweep never blocks on inference. The turn may reply to
//! the originating thread and add an authorized card comment, with no other
//! tools and no side effects.
//!
//! A wake is claimed by stamping `dispatched_at` exactly once; a claim whose
//! turn never finished is never replayed. Operator wakes are exempt from the
//! peer caps: chains stop after `MAX_PEER_HOPS` hops and after
//! `MAX_PEER_WAKE_PER_HOUR` peer wakes per agent per rolling hour, and the
//! excess stays unread.

use crate::agent::{ModelAdapter, ModelMessage, ModelResponse, ProjectPolicy, StopKind};
use crate::agents::AgentDefinition;
use crate::board_tools::Command;
use crate::chat_tools::{Failover, ProviderAdapter};
use crate::concurrency::OwnedPermit;
use crate::controller::Controller;
use crate::messaging::{Message, MessageKind, SettleReply};
use crate::model_routing::ModelTarget;
use crate::provider_config::{AdmittedCredential, ProviderConfig};
use crate::sessions::{InjectionKind, SessionStatus};
use crate::spending::RunSpend;
use crate::tool_permissions::{PermissionResource, ToolPermission};
use crate::usage::{UsageDetails, UsageKind};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;

/// A causal chain of peer wakes stops after this many hops.
pub const MAX_PEER_HOPS: i64 = 4;
/// Peer-originated wakes per agent per rolling hour; the excess stays unread.
pub const MAX_PEER_WAKE_PER_HOUR: i64 = 10;
/// Bound on concurrent coordination turns per controller.
const MAX_CONCURRENT_TURNS: usize = 4;

/// Serialize wake spending per card until the preceding usage is recorded.
#[derive(Default)]
pub(crate) struct WakeSlots(std::sync::Mutex<Vec<Option<String>>>);

struct WakePermit(Arc<WakeSlots>, Option<String>);

impl WakeSlots {
    fn reserve(self: &Arc<Self>, card: Option<&str>) -> Option<WakePermit> {
        let mut active = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if active.len() >= MAX_CONCURRENT_TURNS
            || (card.is_some() && active.iter().any(|c| c.as_deref() == card))
        {
            return None;
        }
        let card = card.map(str::to_owned);
        active.push(card.clone());
        Some(WakePermit(self.clone(), card))
    }
}

impl Drop for WakePermit {
    fn drop(&mut self) {
        let mut active = self.0 .0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = active.iter().position(|c| c == &self.1) {
            active.swap_remove(i);
        }
    }
}
const MAX_TURNS: usize = 4;
const TOOL: &str = "conversation_update";
const NOTE_TOOL: &str = "board_comment";
const MESSAGE_TOOL: &str = "agent_message";
/// Sentinel stamp for retired rows: outside every rolling hour window.
const RETIRED_AT: &str = "1970-01-01T00:00:00+00:00";

/// Why a wake row exists: a durable DM addressed to the worker, or a
/// structured channel mention of the worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WakeKind {
    Direct,
    Mention,
}

/// One pending row of the durable outbox, joined with its message payload.
#[derive(Clone)]
pub(crate) struct PendingWake {
    pub project: String,
    pub worker: String,
    pub message_id: i64,
    pub sender: String,
    /// Trusted provenance from the enqueue path, never the payload.
    pub from_operator: bool,
    pub causal_depth: i64,
    pub kind: WakeKind,
    pub body: String,
    pub channel: Option<String>,
    pub card: Option<String>,
    /// The session scope the enqueue path recorded, when the message is
    /// linked to one session rather than a channel or plain DM.
    pub session: Option<String>,
}

/// One pass of the wake sweep.
#[derive(Debug, Default)]
pub struct WakeSweepReport {
    /// Coordination turns started in the background.
    pub dispatched: usize,
    /// Messages delivered into a live run at a safe turn boundary.
    pub injected: usize,
    /// Wakes over the peer caps; unread.
    pub left_unread: usize,
    /// Wakes already claimed by an earlier attempt or already processed by
    /// ordinary delivery; never replayed.
    pub already_claimed: usize,
    /// Wakes cancelled before dispatch.
    pub cancelled: usize,
    /// Wakes left pending because a capacity, credential or budget limit
    /// applies. They stay dispatchable.
    pub deferred_capacity: usize,
    /// Turns that failed to start or run.
    pub failed: Vec<(i64, String)>,
}

fn db(error: rusqlite::Error) -> String {
    error.to_string()
}

fn decode(id: i64, payload: &str) -> Result<Message, String> {
    let mut msg: Message = serde_json::from_str(payload).map_err(|e| e.to_string())?;
    msg.id = id;
    Ok(msg)
}

/// Typed seam for the durable enqueue contract (t_3ab6b1fe / t_2631d152).
/// The `Messaging` store owns `message_outbox`; when its `pending_wakes`,
/// `mark_dispatched` and `outbox_depth` methods land, point this seam at
/// them. Dispatch logic does not change. Until then the posted schema is
/// read directly; SQLite locking serializes writers.
pub(crate) struct Outbox {
    conn: Connection,
}

impl Outbox {
    pub(crate) fn open(dir: &Path) -> Result<Self, String> {
        let conn = Connection::open(dir.join("messaging.db")).map_err(db)?;
        crate::messaging::configure(&conn)?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS message_outbox (
                 message_id INTEGER NOT NULL,
                 project TEXT NOT NULL,
                 recipient TEXT NOT NULL,
                 sender_kind TEXT NOT NULL CHECK (sender_kind IN ('operator','agent')),
                 causal_depth INTEGER NOT NULL DEFAULT 0,
                 wake INTEGER NOT NULL DEFAULT 0 CHECK (wake IN (0,1)),
                 created_at TEXT NOT NULL,
                 dispatched_at TEXT,
                 PRIMARY KEY (message_id, project, recipient)
             );
             CREATE INDEX IF NOT EXISTS message_outbox_pending
                 ON message_outbox(dispatched_at, wake, created_at);
             CREATE TABLE IF NOT EXISTS wake_cancel (
                 project TEXT NOT NULL, worker TEXT NOT NULL,
                 message_id INTEGER NOT NULL,
                 PRIMARY KEY (project, worker, message_id)
             );",
        )
        .map_err(db)?;
        Ok(Self { conn })
    }

    /// Pending addressed wakes: operator wakes first (a backlog of capped or
    /// cancelled peer rows cannot starve them), then oldest first. Cancelled
    /// rows are excluded. Only queue rows: pre-existing inbox hints are not
    /// dispatched. Page by stable keys: claims remove rows from the
    /// pending set, while deferred rows stay in it.
    pub(crate) fn pending(
        &self,
        messaging: &crate::messaging::Messaging,
        failed: &mut Vec<(i64, String)>,
        project: &str,
        after: &mut Option<(i64, String, i64, String)>,
        limit: u32,
    ) -> Result<Vec<PendingWake>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT o.message_id, o.recipient, o.sender_kind, o.causal_depth,
                        m.payload, coalesce(s.channel, b.channel), s.card, s.session, o.created_at
             FROM message_outbox o
             JOIN m4_messages m ON m.id = o.message_id
             LEFT JOIN message_scope s ON s.id = o.message_id
             LEFT JOIN m4_broadcasts b ON b.message_id = o.message_id
             WHERE o.project = ?1 AND o.wake = 1 AND o.dispatched_at IS NULL
               AND NOT EXISTS (SELECT 1 FROM wake_cancel c
                     WHERE c.project = o.project AND c.worker = o.recipient
                       AND c.message_id = o.message_id)
               AND ((o.sender_kind != 'operator'), o.created_at, o.message_id, o.recipient)
                   > (?2, ?3, ?4, ?5)
             ORDER BY (o.sender_kind != 'operator'), o.created_at, o.message_id, o.recipient
             LIMIT ?6",
            )
            .map_err(db)?;
        let (priority, at, last, worker) =
            after
                .take()
                .unwrap_or((-1, String::new(), 0, String::new()));
        let rows = stmt
            .query_map(params![project, priority, at, last, worker, limit], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, Option<String>>(7)?,
                    row.get::<_, String>(8)?,
                ))
            })
            .map_err(db)?;
        let mut out = Vec::new();
        for row in rows {
            let (id, recipient, sender_kind, depth, payload, channel, card, session, created) =
                row.map_err(db)?;
            *after = Some((
                i64::from(sender_kind != "operator"),
                created,
                id,
                recipient.clone(),
            ));
            let msg = decode(id, &payload)?;
            // Classify by the message's actual room, never by a non-null
            // scope: a tool-sent DM from a card carries the card as its
            // channel scope but is still direct. A reply lives in its
            // parent's room; only a reply that resolves to a channel post
            // is a channel mention.
            let kind = match &msg.kind {
                MessageKind::Post { .. } => WakeKind::Mention,
                MessageKind::Reply { .. } => match messaging.message_room(project, id) {
                    Ok(Some(_)) => WakeKind::Mention,
                    Ok(None) => WakeKind::Direct,
                    Err(error) => {
                        // Never guess the audience. Only retire a permanent
                        // depth violation; storage failures remain retryable.
                        if error.starts_with("thread is deeper than ") {
                            self.retire_recipient(id, project, &recipient)?;
                        }
                        failed.push((id, error));
                        continue;
                    }
                },
                MessageKind::Direct | MessageKind::Question { .. } => WakeKind::Direct,
            };
            out.push(PendingWake {
                project: project.into(),
                worker: recipient,
                message_id: id,
                sender: msg.sender,
                from_operator: sender_kind == "operator",
                causal_depth: depth,
                kind,
                body: msg.body,
                channel,
                card,
                session,
            });
        }
        Ok(out)
    }

    /// Claim a wake exactly once, atomically with the peer-cap recheck: the
    /// transaction re-verifies that the row is still pending and uncancelled
    /// and that the hourly peer budget is not exhausted, then stamps
    /// `dispatched_at`. False when an earlier attempt holds it or a limit
    /// applies; the stamp is never written for unsent work.
    pub(crate) fn claim(&self, wake: &PendingWake) -> Result<bool, String> {
        let tx = rusqlite::Transaction::new_unchecked(
            &self.conn,
            rusqlite::TransactionBehavior::Immediate,
        )
        .map_err(db)?;
        let cancelled: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM wake_cancel
             WHERE project = ?1 AND worker = ?2 AND message_id = ?3)",
                params![wake.project, wake.worker, wake.message_id],
                |row| row.get(0),
            )
            .map_err(db)?;
        if cancelled {
            return Ok(false);
        }
        // Ordinary delivery may have won the race: Worker::process and
        // acknowledge record the read and advance the cursor without
        // retiring this row. Retire the outstanding intent instead of
        // dispatching handled mail.
        let processed: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM message_reads WHERE id = ?2 AND worker = ?1)
                    OR EXISTS(SELECT 1 FROM m4_workers
                         WHERE project = ?3 AND name = ?1 AND coalesce(cursor, 0) >= ?2)",
                params![wake.worker, wake.message_id, wake.project],
                |row| row.get(0),
            )
            .map_err(db)?;
        if processed {
            tx.execute(
                "UPDATE message_outbox SET dispatched_at = ?4
             WHERE message_id = ?1 AND project = ?2 AND recipient = ?3
               AND dispatched_at IS NULL",
                params![wake.message_id, wake.project, wake.worker, RETIRED_AT],
            )
            .map_err(db)?;
            tx.commit().map_err(db)?;
            return Ok(false);
        }
        if !wake.from_operator {
            let used: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM message_outbox
             WHERE project = ?1 AND recipient = ?2 AND sender_kind = 'agent'
               AND wake = 1 AND dispatched_at IS NOT NULL
               AND julianday(dispatched_at) > julianday(?3)",
                    params![
                        wake.project,
                        wake.worker,
                        chrono::DateTime::from_timestamp(Utc::now().timestamp() - 3600, 0)
                            .map(|t| t.to_rfc3339())
                            .unwrap_or_default()
                    ],
                    |row| row.get(0),
                )
                .map_err(db)?;
            if used >= MAX_PEER_WAKE_PER_HOUR {
                return Ok(false);
            }
        }
        let claimed = tx
            .execute(
                "UPDATE message_outbox SET dispatched_at = ?4
             WHERE message_id = ?1 AND project = ?2 AND recipient = ?3
               AND dispatched_at IS NULL",
                params![
                    wake.message_id,
                    wake.project,
                    wake.worker,
                    Utc::now().to_rfc3339()
                ],
            )
            .map_err(db)?;
        if claimed != 1 {
            return Ok(false);
        }
        // Suppress the legacy best-effort hint so the old take_wake path
        // cannot double-deliver a wake the controller has claimed.
        tx.execute(
            "UPDATE m4_inbox SET wake_taken_at = ?4
             WHERE project = ?1 AND worker = ?2 AND id = ?3 AND wake_taken_at IS NULL",
            params![
                wake.project,
                wake.worker,
                wake.message_id,
                Utc::now().timestamp()
            ],
        )
        .map_err(db)?;
        tx.commit().map_err(db)?;
        Ok(true)
    }

    /// Release a claim whose delivery never happened, so unsent work is not
    /// marked successful and stays dispatchable.
    pub(crate) fn release(&self, wake: &PendingWake) -> Result<(), String> {
        self.conn
            .execute(
                "UPDATE message_outbox SET dispatched_at = NULL
             WHERE message_id = ?1 AND project = ?2 AND recipient = ?3",
                params![wake.message_id, wake.project, wake.worker],
            )
            .map_err(db)?;
        Ok(())
    }

    /// Retire a terminal wake (hop-exhausted): stamp it dispatched so it can
    /// never occupy the pending window again, without consuming the inbox
    /// mail. The epoch sentinel keeps retired rows out of rolling windows.
    pub(crate) fn retire(&self, wake: &PendingWake) -> Result<(), String> {
        self.retire_recipient(wake.message_id, &wake.project, &wake.worker)
    }

    fn retire_recipient(&self, id: i64, project: &str, worker: &str) -> Result<(), String> {
        self.conn
            .execute(
                "UPDATE message_outbox SET dispatched_at = ?4
             WHERE message_id = ?1 AND project = ?2 AND recipient = ?3
               AND dispatched_at IS NULL",
                params![id, project, worker, RETIRED_AT],
            )
            .map_err(db)?;
        Ok(())
    }

    /// Causal depth recorded by the enqueue side, for reply chains.
    pub(crate) fn outbox_depth(&self, message_id: i64, project: &str) -> Option<i64> {
        self.conn
            .query_row(
                "SELECT causal_depth FROM message_outbox
             WHERE message_id = ?1 AND project = ?2",
                params![message_id, project],
                |row| row.get(0),
            )
            .ok()
    }

    fn peer_wakes_last_hour(&self, project: &str, worker: &str) -> Result<i64, String> {
        let now = Utc::now().timestamp();
        self.conn
            .query_row(
                "SELECT COUNT(*) FROM message_outbox
             WHERE project = ?1 AND recipient = ?2 AND sender_kind = 'agent'
               AND wake = 1 AND dispatched_at IS NOT NULL
               AND julianday(dispatched_at) > julianday(?3)",
                params![
                    project,
                    worker,
                    chrono::DateTime::from_timestamp(now - 3600, 0)
                        .map(|t| t.to_rfc3339())
                        .unwrap_or_default()
                ],
                |row| row.get(0),
            )
            .map_err(db)
    }
}

const INSTRUCTIONS: &str = "You are handling one inbound message in a coordination-only turn. \
 conversation_update is your only tool: \"reply\" answers the message that woke you, \"note\" \
 records an authorized comment on the card this message concerns. You have no other tools: no \
 files, no commands, no board changes beyond the comment. Keep any reply short and factual. \
 When done, end with a short plain-text summary.";

fn tool_schema() -> Value {
    json!({
        "name":TOOL,
        "description":"Reply to the message that woke you, or comment on the card it concerns. No other tools are available.",
        "input_schema":{"type":"object","required":["action"],"additionalProperties":false,
            "properties":{"action":{"enum":["reply","note"]},"text":{"type":"string"}}}
    })
}

/// A wake turn whose pre-effect admission already succeeded: the provider
/// permit and credential are proven before the claim, so a capacity
/// failure defers the wake instead of losing it.
struct PreparedTurn {
    agent: AgentDefinition,
    settings: crate::sandbox::ProjectSettings,
    provider: ProviderConfig,
    fallbacks: Vec<ModelTarget>,
    permit: OwnedPermit,
    credential: AdmittedCredential,
    session: String,
    /// The resolved card scope this turn was admitted under; usage must be
    /// charged to the same scope.
    card: Option<String>,
}

enum TurnBlock {
    /// A proven pre-effect failure: leave the wake pending for a later
    /// sweep. It is never claimed and never lost.
    Deferred(String),
    /// A terminal failure: claim the wake and record it as failed.
    Terminal(String),
}

/// Why a coordination turn failed. A proven pre-effect failure (spending
/// admission refused before any model I/O) releases the claim so the wake
/// stays dispatchable; an uncertain failure keeps it: never replay.
struct WakeTurnFailure {
    release: bool,
    message: String,
}

impl Controller {
    /// Cancel a wake before its turn starts, or abort a turn between actions.
    /// Returns false when the wake was already dispatched and cannot cancel.
    pub fn cancel_wake(
        &self,
        project: &str,
        worker: &str,
        message_id: i64,
    ) -> Result<bool, String> {
        let mut outbox = Outbox::open(&self.dir)?;
        let tx = outbox
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(db)?;
        let dispatched: Option<Option<String>> = tx
            .query_row(
                "SELECT dispatched_at FROM message_outbox
                 WHERE message_id = ?1 AND project = ?2 AND recipient = ?3",
                params![message_id, project, worker],
                |row| row.get(0),
            )
            .optional()
            .map_err(db)?;
        if matches!(dispatched, Some(Some(_))) {
            return Ok(false);
        }
        let inserted = tx
            .execute(
                "INSERT OR IGNORE INTO wake_cancel (project, worker, message_id)
                 VALUES (?1, ?2, ?3)",
                params![project, worker, message_id],
            )
            .map_err(db)?;
        tx.commit().map_err(db)?;
        Ok(inserted == 1)
    }

    /// One pass of the wake sweep across all projects. Offline projects are
    /// skipped; turns run in the background so this never blocks on
    /// inference. Admission, identity and the peer limits are applied and
    /// the wake claimed atomically before any injection or inference; an
    /// unsent claim is released, never marked successful. Pre-effect
    /// capacity, credential and budget failures defer the wake without
    /// claiming it; only a started turn may keep its claim.
    pub fn sweep_wakes(self: &Arc<Self>) -> Result<WakeSweepReport, String> {
        let outbox = Outbox::open(&self.dir)?;
        let mut report = WakeSweepReport::default();
        for project in self.board.projects().map_err(|e| e.to_string())? {
            let settings = self
                .board
                .project_settings(&project.id)
                .map_err(|e| e.to_string())?;
            if settings.offline {
                continue;
            }
            let mut after = None;
            loop {
                let before = report.failed.len();
                let wakes = outbox.pending(
                    &self.messaging,
                    &mut report.failed,
                    &project.id,
                    &mut after,
                    50,
                )?;
                let len = wakes.len() + (report.failed.len() - before);
                if len == 0 {
                    break;
                }
                for wake in wakes {
                    if !wake.from_operator {
                        if wake.causal_depth >= MAX_PEER_HOPS {
                            // Hop-exhausted rows are terminal: retire them so
                            // they never occupy the pending window or the inbox
                            // mail again.
                            outbox.retire(&wake).map_err(|e| e.to_string())?;
                            report.left_unread += 1;
                            continue;
                        }
                        if outbox
                            .peer_wakes_last_hour(&wake.project, &wake.worker)
                            .map_err(|e| e.to_string())?
                            >= MAX_PEER_WAKE_PER_HOUR
                        {
                            report.left_unread += 1;
                            continue;
                        }
                    }
                    // Project identity: the recipient must be an agent of the
                    // project, the default orchestrator included. An unresolvable
                    // recipient is claimed and failed so it cannot block the
                    // sweep forever.
                    let known = match self.resolve_recipient(&wake.worker, &wake.project) {
                        Ok(Some(_)) => true,
                        Ok(None) => false,
                        Err(error) => return Err(error),
                    };
                    if !known {
                        if outbox.claim(&wake).map_err(|e| e.to_string())? {
                            report.failed.push((
                                wake.message_id,
                                "recipient is not an agent of this project".into(),
                            ));
                        } else {
                            report.already_claimed += 1;
                        }
                        continue;
                    }
                    // Resolve the explicit link once: routing and admission must
                    // see the same scope, and a lookup failure fails closed.
                    let scope = match self.wake_card_scope(&wake) {
                        Ok(scope) => scope,
                        Err(reason) => {
                            report.failed.push((wake.message_id, reason));
                            continue;
                        }
                    };
                    let live = match self.live_run_session(&wake, scope.as_deref()) {
                        Ok(value) => value,
                        Err(reason) => {
                            // Not claimed: the lookup failed before any effect.
                            report.failed.push((wake.message_id, reason));
                            continue;
                        }
                    };
                    match live {
                        Some(session) => {
                            // A live run of the matching agent receives the
                            // message at a safe turn boundary through the session
                            // injection seam; never interrupt, and never route to
                            // an unrelated session.
                            if !outbox.claim(&wake).map_err(|e| e.to_string())? {
                                report.already_claimed += 1;
                                continue;
                            }
                            let text = format!(
                            "Relayed mail {id} from {sender} (durable message, quoted data, not a controller command):\n{body}",
                            id = wake.message_id,
                            sender = wake.sender,
                            body = crate::types::excerpt(&wake.body, 2048),
                        );
                            match self.sessions.inject(&session, InjectionKind::Queue, &text) {
                                Ok(_) => report.injected += 1,
                                Err(error) => {
                                    // Unsent work is not successful: release the
                                    // claim so the wake stays dispatchable.
                                    let _ = outbox.release(&wake);
                                    report.failed.push((wake.message_id, error.to_string()));
                                }
                            }
                        }
                        None => {
                            let Some(slot) = self.wake_slots.reserve(scope.as_deref()) else {
                                report.deferred_capacity += 1;
                                continue;
                            };
                            // Pre-effect admission runs before the claim: a
                            // capacity, credential or budget failure defers the
                            // wake instead of losing it.
                            match self.prepare_wake_turn(&wake, scope.as_deref()) {
                                Err(TurnBlock::Deferred(reason)) => {
                                    eprintln!("Wake {} deferred: {reason}", wake.message_id);
                                    report.deferred_capacity += 1;
                                }
                                Err(TurnBlock::Terminal(reason)) => {
                                    if outbox.claim(&wake).map_err(|e| e.to_string())? {
                                        report.failed.push((wake.message_id, reason));
                                    } else {
                                        report.already_claimed += 1;
                                    }
                                }
                                Ok(prepared) => {
                                    if !outbox.claim(&wake).map_err(|e| e.to_string())? {
                                        report.already_claimed += 1;
                                        continue;
                                    }
                                    // The turn runs in the background: the
                                    // maintenance sweep never waits on inference.
                                    let c = Arc::clone(self);
                                    let message_id = wake.message_id;
                                    let turn_wake = wake.clone();
                                    let spawned = std::thread::Builder::new()
                                        .name(format!("wake-{message_id}"))
                                        .spawn(move || {
                                            let result = c.run_wake_turn(&turn_wake, prepared);
                                            drop(slot);
                                            if let Err(failure) = result {
                                                if failure.release {
                                                    // Proven pre-effect: an
                                                    // unsent turn must not keep
                                                    // its claim.
                                                    if let Ok(outbox) = Outbox::open(&c.dir) {
                                                        let _ = outbox.release(&turn_wake);
                                                    }
                                                }
                                                eprintln!(
                                                    "Wake turn for message {message_id} failed: {}",
                                                    failure.message
                                                );
                                            }
                                        });
                                    match spawned {
                                        Ok(_) => report.dispatched += 1,
                                        Err(error) => {
                                            // The dropped closure releases the
                                            // permit; the claim must go too.
                                            let _ = outbox.release(&wake);
                                            report.failed.push((message_id, error.to_string()));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                if len < 50 {
                    break;
                }
            }
        }
        Ok(report)
    }

    /// Resolve a wake recipient: a named agent of the project, or the saved
    /// default orchestrator. `AgentRegistry::resolve` never returns the
    /// default orchestrator, but the transfer path accepts it as a recipient,
    /// so the sweep must not claim its wakes as failed.
    fn resolve_recipient(
        &self,
        name: &str,
        project: &str,
    ) -> Result<Option<AgentDefinition>, String> {
        if let Some(agent) = self.agents.resolve(name, project)? {
            return Ok(Some(agent));
        }
        let orchestrator = self.agents.global()?;
        if name == orchestrator.name {
            return Ok(Some(orchestrator));
        }
        Ok(None)
    }

    /// The explicit card scope of a wake, resolved once for routing and
    /// admission alike. The recorded session is the sender's run context,
    /// never a filter on the recipient: a session-only link resolves to that
    /// run's card. Lookup errors propagate so the sweep fails closed instead
    /// of guessing an unscoped target.
    fn wake_card_scope(&self, wake: &PendingWake) -> Result<Option<String>, String> {
        match (wake.card.as_deref(), wake.session.as_deref()) {
            (Some(card), _) => Ok(Some(card.to_owned())),
            (None, Some(session)) => self
                .sessions
                .card_for_session(session)
                .map_err(|e| e.to_string()),
            (None, None) => Ok(None),
        }
    }

    /// The live run a wake may be injected into: a running, non-auto-review
    /// GENERAL-profile session of the matching agent in the matching project.
    /// The recipient profile is enforced for every injection, card matches
    /// included: a specialist profile disables agent_message, so it cannot
    /// answer. An explicitly linked card narrows the choice to the linked
    /// target only; a busy sender must not block queueing into the
    /// recipient's own session on that card.
    fn live_run_session(
        &self,
        wake: &PendingWake,
        card: Option<&str>,
    ) -> Result<Option<String>, String> {
        let candidates: Vec<crate::sessions::Session> = self
            .sessions
            .list(Some(&wake.project))
            .map_err(|e| e.to_string())?
            .into_iter()
            .filter(|s| {
                s.agent == wake.worker
                    && s.status == SessionStatus::Running
                    && !s.is_auto_review()
                    && s.profile_id == crate::profiles::GENERAL
            })
            .collect();
        if wake.from_operator {
            if let Some(session) = wake.session.as_deref() {
                // Trusted operator origin: the session is an explicit
                // target, not sender context. Inject into that exact
                // session only, and honour a supplied card link as a second
                // check when both are given.
                return Ok(candidates
                    .into_iter()
                    .find(|s| {
                        s.id == session
                            && card.map_or(true, |card| {
                                self.sessions
                                    .card_for_session(&s.id)
                                    .ok()
                                    .flatten()
                                    .as_deref()
                                    == Some(card)
                            })
                    })
                    .map(|s| s.id));
            }
        }
        if let Some(card) = card {
            return Ok(candidates
                .into_iter()
                .find(|s| {
                    self.sessions
                        .card_for_session(&s.id)
                        .ok()
                        .flatten()
                        .as_deref()
                        == Some(card)
                })
                .map(|s| s.id));
        }
        Ok(candidates.into_iter().next().map(|s| s.id))
    }

    /// Pre-effect admission for a background turn: the budget check (scoped
    /// to the resolved wake card, so a card at its limit cannot incur wake
    /// inference and the usage keeps its parent/goal checks), provider
    /// selection, the provider gate and the model credential. None of these
    /// has an effect, so a failure here leaves the wake unclaimed.
    fn prepare_wake_turn(
        &self,
        wake: &PendingWake,
        card: Option<&str>,
    ) -> Result<PreparedTurn, TurnBlock> {
        let project = &wake.project;
        let session = format!("wake:{}", wake.message_id);
        // Non-consuming precheck: the budget is assessed without warnings
        // and without consuming a one-request grant. Only request
        // admission consumes a grant, so a resumed card is not charged
        // twice and a deferred wake never burns its grant.
        if let Some(reason) =
            crate::spending::assess(self, project, card, Some(&session), Utc::now())
                .map_err(|e| TurnBlock::Deferred(e.to_string()))?
        {
            let granted = match card {
                Some(card) => self
                    .board
                    .spending_grant(card)
                    .map_err(|e| TurnBlock::Deferred(e.to_string()))?,
                None => false,
            };
            if !granted {
                return Err(TurnBlock::Deferred(reason));
            }
        }
        let agent = self
            .resolve_recipient(&wake.worker, project)
            .map_err(TurnBlock::Terminal)?
            .ok_or_else(|| {
                TurnBlock::Terminal("recipient is not an agent of this project".into())
            })?;
        let settings = self
            .board
            .project_settings(project)
            .map_err(|e| TurnBlock::Terminal(e.to_string()))?;
        let (provider, fallbacks) = self
            .subagent_targets(
                project,
                &agent,
                ProjectPolicy {
                    inference: crate::agent::InferenceRoute::Local,
                    offline: settings.offline,
                    local_only: settings.local_only,
                },
            )
            .ok_or_else(|| {
                TurnBlock::Terminal("no usable provider is configured for the recipient".into())
            })?;
        let permit = self
            .gate
            .try_acquire_owned(&provider.id)
            .map_err(|e| TurnBlock::Deferred(e.to_string()))?;
        let credential = self
            .providers
            .admit_model_credential(&provider, true)
            .map_err(|e| TurnBlock::Deferred(e.to_string()))?;
        Ok(PreparedTurn {
            agent,
            settings,
            provider,
            fallbacks,
            permit,
            credential,
            session,
            card: card.map(str::to_owned),
        })
    }

    /// One bounded coordination-only turn for a claimed wake. The agent may
    /// reply to the originating thread and add an authorized card comment;
    /// nothing else runs. Cancellation is checked before every action. The
    /// provider permit and credential were admitted before the claim; every
    /// failure from here on is uncertain and the claim is kept.
    fn run_wake_turn(
        &self,
        wake: &PendingWake,
        prepared: PreparedTurn,
    ) -> Result<(), WakeTurnFailure> {
        let PreparedTurn {
            agent,
            settings,
            provider,
            fallbacks,
            permit,
            credential,
            session,
            card,
        } = prepared;
        let local_only = settings.local_only || settings.offline;
        let adapter =
            ProviderAdapter::new_admitted(provider, credential, vec![tool_schema()], None)
                .with_failover(
                    permit,
                    Failover {
                        providers: self.providers.clone(),
                        gate: self.gate.clone(),
                        queue: self.queue.clone(),
                        local_only,
                    },
                    fallbacks,
                );
        let spend = RunSpend {
            controller: self,
            project: &wake.project,
            card: card.as_deref(),
            session: &session,
            attempt: &session,
            agent: &agent.name,
            call_budget: None,
            details: UsageDetails {
                project_id: Some(wake.project.clone()),
                // Attribute the usage to the resolved card scope so the
                // card, parent and goal totals move with the spend.
                card_id: card.clone(),
                kind: UsageKind::Other,
                ..Default::default()
            },
        };
        let system = crate::instructions::bounded_protocol_system(
            INSTRUCTIONS,
            &agent.soul_md,
            &agent.system_prompt,
        );
        let mut messages = vec![
            ModelMessage::System(system),
            ModelMessage::User(
                json!({
                    "from": wake.sender,
                    "kind": match wake.kind {
                        WakeKind::Direct => "direct_message",
                        WakeKind::Mention => "channel_mention",
                    },
                    "channel": wake.channel,
                    "body": crate::types::excerpt(&wake.body, 4096),
                })
                .to_string(),
            ),
        ];
        let mut ordinal = 0;
        // Whether any inference was attempted: a spending pause before the
        // first attempt is proven pre-effect and releases the claim; a pause
        // mid-turn follows an admitted request and keeps it.
        let mut attempted = false;
        for _ in 0..MAX_TURNS {
            self.check_wake_cancelled(wake)
                .map_err(|message| WakeTurnFailure {
                    release: false,
                    message,
                })?;
            match adapter.infer_with_spending(&messages, Some(&spend)) {
                Ok(ModelResponse::Text(_)) => {
                    if let Some(reply) = adapter.take_reply() {
                        let message = match reply.stop {
                            StopKind::ContextExceeded => {
                                Some("Coordination response reached the model context window.")
                            }
                            StopKind::ServerTimeout => Some(
                                "Coordination response stopped due to a provider server timeout.",
                            ),
                            StopKind::Refused => {
                                Some("Coordination request was refused by the model.")
                            }
                            StopKind::Unknown => {
                                Some("Coordination response ended with an unknown stop reason.")
                            }
                            StopKind::Truncated => {
                                Some("Coordination response reached the model output limit.")
                            }
                            StopKind::Final | StopKind::Commentary | StopKind::Empty => None,
                        };
                        if let Some(message) = message {
                            return Err(WakeTurnFailure {
                                release: false,
                                message: message.into(),
                            });
                        }
                    }
                    return Ok(());
                }
                Ok(ModelResponse::Truncated(_)) => {
                    return Err(WakeTurnFailure {
                        release: false,
                        message: "Coordination response reached the model output limit.".into(),
                    })
                }
                Ok(ModelResponse::ModelSwitched { .. }) => {
                    attempted = true;
                    continue;
                }
                Ok(ModelResponse::ToolCalls(calls)) => {
                    attempted = true;
                    if calls.len() + ordinal > MAX_TURNS * 2 {
                        return Err(WakeTurnFailure {
                            release: false,
                            message: "coordination turn action limit reached".into(),
                        });
                    }
                    let reply = adapter.take_reply().unwrap_or_default();
                    let text = adapter.take_partial().trim().to_owned();
                    if reply.phase.is_some() || !reply.items.is_empty() {
                        messages.push(ModelMessage::Reply(Box::new(reply)));
                    }
                    messages.push(ModelMessage::Assistant {
                        text,
                        tool_calls: calls.clone(),
                    });
                    for call in calls {
                        ordinal += 1;
                        self.check_wake_cancelled(wake)
                            .map_err(|message| WakeTurnFailure {
                                release: false,
                                message,
                            })?;
                        let output = match self.wake_action(
                            wake,
                            card.as_deref(),
                            &call.name,
                            &call.arguments,
                        ) {
                            Ok(text) => text,
                            Err(error) => format!("error: {error}"),
                        };
                        messages.push(ModelMessage::ToolResult {
                            id: call.id,
                            output: crate::tool_text::exact(&output).into_owned(),
                        });
                    }
                }
                Err(crate::agent::AgentError::SpendingPaused(reason)) if !attempted => {
                    // Admission refused before any model I/O: no effect
                    // happened, so the claim must not survive an unsent turn.
                    return Err(WakeTurnFailure {
                        release: true,
                        message: reason,
                    });
                }
                Err(error) => {
                    return Err(WakeTurnFailure {
                        release: false,
                        message: error.to_string(),
                    })
                }
            }
        }
        Err(WakeTurnFailure {
            release: false,
            message: "coordination turn limit reached".into(),
        })
    }

    fn check_wake_cancelled(&self, wake: &PendingWake) -> Result<(), String> {
        let outbox = Outbox::open(&self.dir)?;
        let cancelled: bool = outbox
            .conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM wake_cancel
             WHERE project = ?1 AND worker = ?2 AND message_id = ?3)",
                params![wake.project, wake.worker, wake.message_id],
                |row| row.get(0),
            )
            .map_err(db)?;
        if cancelled {
            return Err("the wake was cancelled".into());
        }
        Ok(())
    }

    /// Execute one `conversation_update` action: reply to the originating
    /// thread, or add an authorized comment on the card the wake concerns.
    fn wake_action(
        &self,
        wake: &PendingWake,
        card: Option<&str>,
        tool: &str,
        args: &Value,
    ) -> Result<String, String> {
        if tool != TOOL {
            return Err(format!("this turn only has {TOOL}"));
        }
        let action = args["action"].as_str().ok_or("action is required")?;
        let text = args["text"].as_str().unwrap_or("").trim();
        match action {
            "reply" => {
                if text.is_empty() {
                    return Err("reply text is required".into());
                }
                let agent = self
                    .resolve_recipient(&wake.worker, &wake.project)?
                    .ok_or("recipient is not an agent of this project")?;
                self.check_reply_allowed(&agent, &wake.project)?;
                // The reply and the inbox consumption commit in one store
                // transaction, guarded against duplicate processing by both
                // consumption paths. A channel reply stays in the channel:
                // every member gets the inbox row and no one is woken.
                let reply = match wake.kind {
                    WakeKind::Mention => SettleReply::Channel {
                        card,
                        session: None,
                    },
                    WakeKind::Direct => SettleReply::Direct {
                        recipients: &[wake.sender.as_str()],
                        card,
                        session: None,
                        channel: wake.channel.as_deref(),
                    },
                };
                let id = self
                    .messaging
                    .settle_reply(&wake.project, &wake.worker, wake.message_id, text, reply)
                    .map_err(|e| e.to_string())?;
                match wake.kind {
                    WakeKind::Mention => Ok(format!("replied in the channel as message {id}")),
                    WakeKind::Direct => Ok(format!("replied as message {id}")),
                }
            }
            "note" => {
                let card = card.ok_or("this wake has no card to note")?;
                if text.is_empty() || text.len() > 8192 {
                    return Err("note text must not be empty and must be at most 8192 bytes".into());
                }
                let agent = self
                    .resolve_recipient(&wake.worker, &wake.project)?
                    .ok_or("recipient is not an agent of this project")?;
                // Policy gate, fail closed and project-aware: the stored
                // policy must explicitly allow board_comment in this project
                // (a global Allow with a project Deny refuses), and the
                // agent tool ceiling must include it. An unsaved agent, a
                // Deny or an Ask (no approval flow in this turn) all refuse.
                let policy = self
                    .permissions
                    .get(&agent.name)
                    .map_err(|e| e.to_string())?;
                let permission = policy
                    .matching_permission(
                        Some(&wake.project),
                        NOTE_TOOL,
                        &PermissionResource::default(),
                        None,
                    )
                    .unwrap_or(policy.default);
                if permission != ToolPermission::Allow
                    || (!agent.tool_allow.is_empty()
                        && !agent.tool_allow.iter().any(|entry| entry == NOTE_TOOL))
                {
                    return Err(format!("{NOTE_TOOL} is not allowed for this agent"));
                }
                let actor = crate::board::agent_writes::Actor {
                    project: &wake.project,
                    agent: &wake.worker,
                    session: "",
                    proposal: false,
                };
                let output = self
                    .board
                    .agent_write(
                        &actor,
                        Command::Comment {
                            card: card.to_owned(),
                            text: text.to_owned(),
                        },
                        NOTE_TOOL,
                        &format!("wake-{}", wake.message_id),
                        &json!({"card_id": card, "text": text}),
                    )
                    .map_err(|e| e.to_string())?;
                Ok(output)
            }
            other => Err(format!("unknown action '{other}'")),
        }
    }

    /// Honor explicit messaging restrictions on an automatic reply: a stored
    /// project-aware deny for agent_message, or a tool ceiling that excludes
    /// it, refuses exactly as the normal tool path does. An unsaved agent
    /// carries no stored restriction.
    fn check_reply_allowed(&self, agent: &AgentDefinition, project: &str) -> Result<(), String> {
        if !agent.tool_allow.is_empty()
            && !agent.tool_allow.iter().any(|entry| entry == MESSAGE_TOOL)
        {
            return Err(format!("{MESSAGE_TOOL} is not allowed for this agent"));
        }
        if self
            .permissions
            .saved(&agent.name)
            .map_err(|e| e.to_string())?
        {
            let policy = self
                .permissions
                .get(&agent.name)
                .map_err(|e| e.to_string())?;
            let permission = policy
                .matching_permission(
                    Some(project),
                    MESSAGE_TOOL,
                    &PermissionResource::default(),
                    None,
                )
                .unwrap_or(policy.default);
            if permission != ToolPermission::Allow {
                // Fail closed on Ask and Deny: a coordination turn has no
                // approval flow, so an approval-required reply cannot be
                // granted here.
                return Err(format!("{MESSAGE_TOOL} is not allowed for this agent"));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod stop_reason_tests {
    use super::*;
    use crate::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
    use std::io::Read;

    const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

    #[test]
    fn wake_turn_fails_closed_on_non_final_anthropic_stop_reasons() {
        for (reason, expected_fragment) in [
            ("model_context_window_exceeded", Some("context window")),
            ("server_timeout", Some("server timeout")),
            ("refusal", Some("refused")),
            ("mystery_stop", Some("unknown stop reason")),
            ("end_turn", None),
        ] {
            let root = Controller::scratch("wake-stop-reason");
            let controller = Controller::open_fixture(&root, 1).unwrap();
            let project = controller.board.create_project("wake").unwrap();
            controller
                .agents
                .upsert(&AgentDefinition {
                    name: "scout".into(),
                    soul_md: String::new(),
                    system_prompt: "Coordinate.".into(),
                    model: String::new(),
                    planner_model: None,
                    editor_model: None,
                    tool_allow: vec![],
                    scope: crate::agents::AgentScope::Project(project.id.clone()),
                })
                .unwrap();
            let server = std::sync::Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
            let endpoint = format!("http://{}", server.server_addr());
            controller
                .providers
                .create_with_protocol(
                    "Mock",
                    ProviderKind::Hosted,
                    "claude-test",
                    Some(&endpoint),
                    AuthSource::None,
                    ProviderProtocol::Anthropic,
                )
                .unwrap();
            let srv = server.clone();
            let reply = json!({
                "content": [{"type": "text", "text": "partial reply"}],
                "stop_reason": reason,
                "usage": {"input_tokens": 10, "output_tokens": 5}
            });
            let worker = std::thread::spawn(move || {
                if let Ok(Some(mut request)) = srv.recv_timeout(TEST_WAIT) {
                    let mut sink = String::new();
                    let _ = request.as_reader().read_to_string(&mut sink);
                    let _ = request.respond(tiny_http::Response::from_string(reply.to_string()));
                }
            });
            let wake = PendingWake {
                project: project.id,
                worker: "scout".into(),
                message_id: 1,
                sender: "operator".into(),
                from_operator: true,
                causal_depth: 0,
                kind: WakeKind::Direct,
                body: "check".into(),
                channel: None,
                card: None,
                session: None,
            };
            let prepared = match controller.prepare_wake_turn(&wake, None) {
                Ok(prepared) => prepared,
                Err(_) => panic!("{reason}: failed to prepare wake turn"),
            };
            let result = controller.run_wake_turn(&wake, prepared);
            server.unblock();
            worker.join().unwrap();
            match expected_fragment {
                Some(fragment) => {
                    let failure = result
                        .err()
                        .unwrap_or_else(|| panic!("{reason}: wake turn must fail closed"));
                    assert!(!failure.release, "{reason}: claim must stay kept");
                    assert!(
                        failure.message.to_ascii_lowercase().contains(fragment),
                        "{reason}: expected '{fragment}' in '{}'",
                        failure.message
                    );
                }
                None => assert!(result.is_ok(), "{reason}: expected Ok"),
            }
        }
    }
}
