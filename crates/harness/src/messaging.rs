//! Durable, project-scoped worker mail. Wake hints never control delivery.

use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::Digest;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub mod gateway;
mod transfer;
pub use transfer::{TransferSettings, TransferStats, TransferredFile};
pub(crate) use transfer::{Upload, MAX_FILES};

mod types;
mod worker;

pub use self::types::{
    membership_key, room_key_parts, Channel, Delivery, Message, MessageKind, MessagingTool,
    SenderKind, SettleReply, Unread,
};
pub(crate) use self::types::{Address, ListedMessage, MessageFilter, ThreadSummary};
use self::types::{MessageRead, ThreadRoot};
pub use self::worker::{
    ChannelListing, ChannelOverview, DeliveryReceipt, OutboxWake, ReactionSummary, Worker,
};
/// SQLite store shared by worker sessions.
pub struct Messaging {
    db: std::sync::Mutex<Connection>,
    transfers: Option<PathBuf>,
}

/// Settings of each connection to the message store. A writer waits for a
/// slow commit of another connection.
pub(crate) fn configure(conn: &Connection) -> Result<(), String> {
    conn.busy_timeout(Duration::from_secs(30)).map_err(db)?;
    conn.pragma_update(None, "journal_mode", "WAL").map_err(db)
}

impl Messaging {
    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.db
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Open or restore a messaging store.
    pub fn open(path: &Path) -> Result<Self, String> {
        Self::init(Connection::open(path).map_err(db)?, None)
    }

    pub(crate) fn open_with_transfers(state: &Path) -> Result<Self, String> {
        let root = state.join("transfers");
        #[cfg(target_os = "linux")]
        crate::workstation::private_dir(&root.join("staging")).map_err(|err| err.to_string())?;
        #[cfg(not(target_os = "linux"))]
        std::fs::create_dir_all(root.join("staging")).map_err(|err| err.to_string())?;
        Self::init(
            Connection::open(state.join("messaging.db")).map_err(db)?,
            Some(root),
        )
    }

    /// Open an isolated store for an ephemeral run.
    pub fn open_in_memory() -> Result<Self, String> {
        Self::init(Connection::open_in_memory().map_err(db)?, None)
    }

    fn init(conn: Connection, transfers: Option<PathBuf>) -> Result<Self, String> {
        configure(&conn)?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS m4_workers (
                project TEXT NOT NULL, name TEXT NOT NULL, cursor INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (project, name)
             );
             CREATE TABLE IF NOT EXISTS m4_memberships (
                project TEXT NOT NULL, channel TEXT NOT NULL, worker TEXT NOT NULL,
                PRIMARY KEY (project, channel, worker)
             );
             CREATE TABLE IF NOT EXISTS m4_messages (
                id INTEGER PRIMARY KEY, payload TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS m4_inbox (
                project TEXT NOT NULL, worker TEXT NOT NULL, id INTEGER NOT NULL,
                wake_at INTEGER, wake_taken_at INTEGER,
                PRIMARY KEY (project, worker, id)
             );
             CREATE INDEX IF NOT EXISTS m4_wakes ON m4_inbox(project, worker, wake_at);
             CREATE INDEX IF NOT EXISTS m4_inbox_by_message ON m4_inbox(id, project);
             CREATE TABLE IF NOT EXISTS m4_broadcasts (
                 dedupe_key TEXT PRIMARY KEY, message_id INTEGER NOT NULL,
                 sender TEXT NOT NULL, project TEXT NOT NULL,
                 channel TEXT NOT NULL, created_at TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS m4_broadcast_receipts (
                 dedupe_key TEXT NOT NULL, recipient TEXT NOT NULL,
                 state TEXT NOT NULL, PRIMARY KEY (dedupe_key, recipient)
             );
             CREATE INDEX IF NOT EXISTS m4_broadcasts_by_message ON m4_broadcasts(message_id);
             CREATE TABLE IF NOT EXISTS message_scope (
                 id INTEGER PRIMARY KEY, project TEXT NOT NULL, card TEXT, session TEXT,
                 channel TEXT, created_at TEXT
             );
             CREATE INDEX IF NOT EXISTS message_scope_project ON message_scope(project, id);
             CREATE TABLE IF NOT EXISTS message_reads (
                 id INTEGER NOT NULL, worker TEXT NOT NULL, read_at TEXT, PRIMARY KEY (id, worker)
             );
             CREATE TABLE IF NOT EXISTS message_observations (
                 id INTEGER NOT NULL, project TEXT NOT NULL, session TEXT NOT NULL, card TEXT,
                 PRIMARY KEY (id, session)
             );
             CREATE INDEX IF NOT EXISTS message_observations_scope
                 ON message_observations(project, session, card);
             CREATE TABLE IF NOT EXISTS message_outbox (
                 message_id INTEGER NOT NULL, project TEXT NOT NULL, recipient TEXT NOT NULL,
                 sender_kind TEXT NOT NULL CHECK (sender_kind IN ('operator','agent')),
                 causal_depth INTEGER NOT NULL DEFAULT 0,
                 wake INTEGER NOT NULL DEFAULT 0 CHECK (wake IN (0,1)),
                 created_at TEXT NOT NULL, dispatched_at TEXT,
                 PRIMARY KEY (message_id, project, recipient)
             );
             CREATE INDEX IF NOT EXISTS message_outbox_pending
                 ON message_outbox(dispatched_at, wake, created_at);
             CREATE TABLE IF NOT EXISTS message_reactions (
                 id INTEGER NOT NULL, project TEXT NOT NULL, reactor TEXT NOT NULL,
                 emoji TEXT NOT NULL, created_at TEXT NOT NULL,
                 PRIMARY KEY (id, project, reactor, emoji)
             );
             CREATE INDEX IF NOT EXISTS message_reactions_by_message
                 ON message_reactions(project, id);
             CREATE TABLE IF NOT EXISTS message_channels (
                 project TEXT NOT NULL, name TEXT NOT NULL, created_at TEXT NOT NULL,
                 PRIMARY KEY (project, name)
             );
             CREATE TABLE IF NOT EXISTS message_settled (
                 project TEXT NOT NULL, worker TEXT NOT NULL, message_id INTEGER NOT NULL,
                 reply_id INTEGER NOT NULL, settled_at TEXT NOT NULL,
                 PRIMARY KEY (project, worker, message_id)
             );
             CREATE TABLE IF NOT EXISTS m4_migrations (
                 name TEXT PRIMARY KEY, applied_at TEXT NOT NULL
             );",
        )
        .map_err(db)?;
        let tx = Worker::transaction(&conn)?;
        if !tx
            .prepare("SELECT 1 FROM pragma_table_info('message_reads') WHERE name = 'read_at'")
            .and_then(|mut stmt| stmt.exists([]))
            .map_err(db)?
        {
            tx.execute("ALTER TABLE message_reads ADD COLUMN read_at TEXT", [])
                .map_err(db)?;
        }
        // HEAD wrote raw feature and broadcast channel IDs into memberships.
        // Namespace them once, atomically: the marker and the snapshot-based
        // remap commit together, so later broadcasts can never re-trigger the
        // remap against typed keys. A raw key with project-local broadcast
        // evidence is a broadcast room (new broadcasts are named); every
        // other raw key was a feature join, since named channels did not
        // exist at HEAD — including joins before any post. Conflicts keep
        // the existing namespaced row.
        let migrated: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM m4_migrations WHERE name = 'legacy-memberships')",
                [],
                |row| row.get(0),
            )
            .map_err(db)?;
        if !migrated {
            // A destination can itself be a legacy source (foo, named:foo).
            // Compute all destinations before replacing any source row.
            tx.execute_batch(
                "CREATE TEMP TABLE remapped_memberships AS
             SELECT m.project,
                    CASE WHEN EXISTS (SELECT 1 FROM m4_broadcasts b
                          WHERE b.project = m.project AND b.channel = m.channel)
                         AND m.channel != '' THEN 'named:' || m.channel
                         WHEN m.channel = '' OR m.channel LIKE 'card:%' OR m.channel LIKE 'named:%'
                         THEN m.channel ELSE 'card:' || m.channel END AS channel,
                    m.worker
             FROM m4_memberships m;
             DELETE FROM m4_memberships;
             INSERT INTO m4_memberships (project, channel, worker)
             SELECT DISTINCT project, channel, worker FROM temp.remapped_memberships;
             DROP TABLE temp.remapped_memberships;",
            )
            .map_err(db)?;
            tx.execute(
                "INSERT INTO m4_migrations (name, applied_at) VALUES ('legacy-memberships', ?1)",
                params![Utc::now().to_rfc3339()],
            )
            .map_err(db)?;
        }
        tx.commit().map_err(db)?;
        conn.execute_batch(transfer::SCHEMA).map_err(db)?;
        Ok(Self {
            db: std::sync::Mutex::new(conn),
            transfers,
        })
    }

    pub(crate) fn send(
        &self,
        address: Address<'_>,
        sender: &str,
        sender_kind: SenderKind,
        recipients: &[&str],
        body: &str,
        upload: &Upload<'_>,
        reply_to: Option<i64>,
    ) -> Result<i64, String> {
        if recipients.is_empty()
            || recipients.len() > 256
            || recipients
                .iter()
                .any(|name| name.trim().is_empty() || name.len() > 96)
            || (body.trim().is_empty() && upload.files.is_empty())
        {
            return Err("a recipient and a message or file are required".into());
        }
        let worker = self.worker(address.project, sender)?;
        let conn = self.conn();
        let tx = Worker::transaction(&conn)?;
        let kind = if let Some(question) = reply_to {
            if Self::thread_parent(&tx, address.project, question)?.is_none() {
                return Err("reply_to must identify a message in this project".into());
            }
            if !Self::reply_fits_depth(&tx, address.project, question)? {
                return Err(format!("thread is deeper than {MAX_THREAD_DEPTH} replies"));
            }
            MessageKind::Reply { question }
        } else {
            MessageKind::Direct
        };
        let id = worker.insert_scoped(
            &tx,
            kind,
            body,
            vec![],
            transfer::file_refs(&upload.files),
            address,
        )?;
        self.persist_files(&tx, id, &upload.files, upload.limits)?;
        let recipients: BTreeSet<_> = recipients.iter().copied().collect();
        // A direct message is always addressed to its recipient, so every
        // recipient gets a wake row. Depth grows along a reply chain.
        let depth = Self::causal_depth(&tx, address.project, reply_to)?;
        for name in &recipients {
            worker.enqueue(&tx, name, id, true)?;
            worker.enqueue_outbox(&tx, id, name, sender_kind, depth, true)?;
        }
        tx.commit().map_err(db)?;
        Ok(id)
    }

    /// Causal depth for hop accounting: zero for a fresh thread, otherwise one
    /// past the deepest outbox row already recorded for the replied-to message.
    fn causal_depth(
        conn: &Transaction<'_>,
        project: &str,
        parent: Option<i64>,
    ) -> Result<i64, String> {
        let Some(parent) = parent else {
            return Ok(0);
        };
        let depth: i64 = conn
            .query_row(
                "SELECT coalesce(max(causal_depth), 0) FROM message_outbox
                 WHERE project = ?1 AND message_id = ?2",
                params![project, parent],
                |row| row.get(0),
            )
            .map_err(db)?;
        Ok(depth + 1)
    }

    pub(crate) fn list(
        &self,
        address: Address<'_>,
        filter: MessageFilter<'_>,
    ) -> Result<Vec<ListedMessage>, String> {
        let mut messages = self.list_inner(address, None)?;
        if let Some(thread) = filter.thread {
            let roots = self.roots(address.project, &messages)?;
            messages.retain(|message| roots[&message.id].id == thread);
        }
        messages.retain(|message| {
            filter.participant.is_none_or(|name| {
                message.sender == name
                    || message.recipients.iter().any(|recipient| recipient == name)
            }) && filter
                .unread_for
                .is_none_or(|name| message.unread_for(name))
                && !(filter.dms_only && message.channel_message)
                && filter
                    .room_key
                    .as_ref()
                    .is_none_or(|want| message.room_key.as_deref() == Some(want.as_str()))
        });
        // Attach reaction aggregates so the Conversations surface can show them.
        // `mine` is resolved against the authenticated viewer when present.
        for message in &mut messages {
            message.reactions = self.reactions(address.project, message.id, filter.viewer)?;
        }
        Ok(messages)
    }

    pub(crate) fn threads(&self, address: Address<'_>) -> Result<Vec<ThreadSummary>, String> {
        let messages = self.list_inner(address, None)?;
        let roots = self.roots(address.project, &messages)?;
        let mut groups: Vec<ThreadSummary> = Vec::new();
        let mut positions = HashMap::new();
        // Message IDs preserve insertion order, including entries with unknown dates.
        for message in messages {
            let root = &roots[&message.id];
            let position = positions.entry(root.id).or_insert_with(|| {
                let position = groups.len();
                groups.push(ThreadSummary {
                    root_id: root.id,
                    channel: root.channel.clone(),
                    participants: BTreeSet::new(),
                    last_at: message.created_at.clone(),
                    count: 0,
                    unread_count: 0,
                    subject: root.subject.clone(),
                });
                position
            });
            let summary = &mut groups[*position];
            summary.count += 1;
            summary.unread_count += usize::from(message.recipients.len() > message.read_by.len());
            summary.participants.insert(message.sender);
            summary.participants.extend(message.recipients);
        }
        Ok(groups)
    }

    fn roots(
        &self,
        project: &str,
        messages: &[ListedMessage],
    ) -> Result<HashMap<i64, ThreadRoot>, String> {
        let conn = self.conn();
        let mut roots: HashMap<i64, ThreadRoot> = HashMap::new();
        for message in messages.iter().rev() {
            let mut root = ThreadRoot {
                id: message.id,
                channel: message.channel.clone(),
                subject: first_line(&message.body),
            };
            let mut reply_to = message.reply_to;
            let mut visited = Vec::new();
            // IDs increase on send. A corrupt forward reference cannot form a loop.
            while let Some(id) = reply_to.filter(|id| *id < root.id) {
                if let Some(found) = roots.get(&id) {
                    root = found.clone();
                    break;
                }
                let found = Self::thread_parent(&conn, project, id)?;
                let Some((payload, channel)) = found else {
                    break;
                };
                let previous = decode(id, &payload)?;
                let (channel, parent_id) = message_route(channel, &previous.kind);
                root = ThreadRoot {
                    id,
                    channel,
                    subject: first_line(&previous.body),
                };
                visited.push(id);
                reply_to = parent_id;
            }
            for id in visited {
                roots.insert(id, root.clone());
            }
            roots.insert(message.id, root);
        }
        Ok(roots)
    }

    fn thread_parent(
        conn: &Connection,
        project: &str,
        id: i64,
    ) -> Result<Option<(String, Option<String>)>, String> {
        conn.prepare_cached(
            "SELECT m.payload, coalesce(s.channel, b.channel) FROM m4_messages m
             LEFT JOIN message_scope s ON s.id = m.id
             LEFT JOIN m4_broadcasts b ON b.message_id = m.id
             WHERE m.id = ?2 AND (s.project = ?1 OR (s.id IS NULL AND (b.project = ?1
               OR EXISTS (SELECT 1 FROM m4_inbox i WHERE i.id = m.id AND i.project = ?1))))",
        )
        .map_err(db)?
        .query_row(params![project, id], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()
        .map_err(db)
    }

    pub(crate) fn observe(&self, address: Address<'_>, id: i64) -> Result<ListedMessage, String> {
        self.list_inner(
            Address {
                card: None,
                session: None,
                channel: None,
                ..address
            },
            Some(id),
        )?
        .pop()
        .ok_or_else(|| "message not found in the caller's project".into())
        .and_then(|message| {
            if let Some(session) = address.session {
                self.conn()
                    .execute(
                        "INSERT OR IGNORE INTO message_observations (id, project, session, card)
                         VALUES (?1, ?2, ?3, ?4)",
                        params![id, address.project, session, address.card],
                    )
                    .map_err(db)?;
            }
            Ok(message)
        })
    }

    fn list_inner(
        &self,
        address: Address<'_>,
        id: Option<i64>,
    ) -> Result<Vec<ListedMessage>, String> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT m.id, m.payload, coalesce(s.channel, b.channel), coalesce(s.created_at, b.created_at),
                    s.card, s.session, b.message_id IS NOT NULL
             FROM m4_messages m
             LEFT JOIN message_scope s ON s.id = m.id
             LEFT JOIN m4_broadcasts b ON b.message_id = m.id
             WHERE (s.project = ?1 OR (s.id IS NULL AND (b.project = ?1 OR EXISTS
                 (SELECT 1 FROM m4_inbox i WHERE i.id = m.id AND i.project = ?1))))
               AND (((?2 IS NULL OR s.card = ?2
                      OR (s.id IS NULL AND json_extract(m.payload, '$.kind.Post.channel.feature') = ?2))
                     AND (?3 IS NULL OR s.session = ?3))
                    OR EXISTS (SELECT 1 FROM message_observations o
                         WHERE o.id = m.id AND o.project = ?1
                           AND (?2 IS NULL OR o.card = ?2) AND (?3 IS NULL OR o.session = ?3)))
               AND (?4 IS NULL OR m.id = ?4)
             ORDER BY m.id DESC",
        ).map_err(db)?;
        let rows = stmt
            .query_map(
                params![address.project, address.card, address.session, id],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, Option<String>>(5)?,
                        row.get::<_, bool>(6)?,
                    ))
                },
            )
            .map_err(db)?;
        let mut audience = conn
            .prepare(
                "SELECT i.worker, (r.worker IS NOT NULL OR coalesce(w.cursor >= i.id, 0)), r.read_at
             FROM m4_inbox i LEFT JOIN m4_workers w ON w.project = i.project AND w.name = i.worker
             LEFT JOIN message_reads r ON r.id = i.id AND r.worker = i.worker
             WHERE i.project = ?1 AND i.id = ?2 ORDER BY i.worker",
            )
            .map_err(db)?;
        let mut out = Vec::new();
        for row in rows {
            let (id, payload, scope_channel, created_at, card, session, broadcast) =
                row.map_err(db)?;
            let msg = decode(id, &payload)?;
            // The room decides DM-ness, not the channel scope: a direct
            // message that carries a card or channel link is still direct,
            // and a nested reply in a channel is still a channel message.
            let (room, unresolvable) = match self.room_of(&conn, address.project, id, &msg.kind) {
                Ok(room) => (room, false),
                // An over-deep legacy row cannot resolve its room: keep it
                // out of the DM timeline instead of breaking unrelated reads.
                Err(_) => (None, true),
            };
            let channel_message = room.is_some() || unresolvable;
            let room_key = match &room {
                Some(channel) => Some(channel.key()?),
                None => None,
            };
            let (channel, reply_to) = message_route(scope_channel, &msg.kind);
            if address
                .channel
                .is_some_and(|filter| channel.as_deref() != Some(filter))
            {
                continue;
            }
            let mut recipients = Vec::new();
            let mut read_by = Vec::new();
            let readers = audience
                .query_map(params![address.project, id], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, bool>(1)?,
                        row.get(2)?,
                    ))
                })
                .map_err(db)?;
            for reader in readers {
                let (name, read, read_at) = reader.map_err(db)?;
                if read {
                    read_by.push(MessageRead {
                        address: name.clone(),
                        read_at,
                    });
                }
                recipients.push(name);
            }
            out.push(ListedMessage {
                id,
                project: address.project.into(),
                sender: msg.sender,
                recipients,
                channel,
                room_key,
                card,
                session,
                reply_to,
                body: msg.body,
                files: msg.files,
                created_at,
                read_by,
                channel_message,
                reactions: Vec::new(),
            });
        }
        Ok(out)
    }

    /// Bind a session to a controller-assigned address; keep its prior cursor.
    pub fn worker<'a>(&'a self, project: &str, name: &str) -> Result<Worker<'a>, String> {
        if project.trim().is_empty() || name.trim().is_empty() {
            return Err("project and worker name are required".into());
        }
        self.conn()
            .execute(
                "INSERT OR IGNORE INTO m4_workers(project, name) VALUES (?1, ?2)",
                params![project, name],
            )
            .map_err(db)?;
        Ok(Worker {
            mail: self,
            project: project.into(),
            name: name.into(),
            card: None,
            session: None,
        })
    }

    /// Broadcast one durable message to named agents in a project channel.
    /// The message ID is stable: the same broadcast is never posted twice,
    /// and every recipient gets a receipt with an explicit delivery state.
    pub fn broadcast(
        &self,
        sender: &str,
        project: &str,
        channel: &str,
        body: &str,
        recipients: &[&str],
    ) -> Result<Vec<DeliveryReceipt>, String> {
        if sender.trim().is_empty()
            || project.trim().is_empty()
            || channel.trim().is_empty()
            || body.trim().is_empty()
        {
            return Err("sender, project, channel and body are required".into());
        }
        if recipients.is_empty() {
            return Err("at least one recipient is required".into());
        }
        let mut sorted: Vec<&str> = recipients.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        let material = format!(
            "{}|{}|{}|{}|{}",
            sender,
            project,
            channel,
            body,
            sorted.join(",")
        );
        let dedupe_key =
            sha2::Sha256::digest(material.as_bytes())
                .iter()
                .fold(String::new(), |mut out, b| {
                    out.push_str(&format!("{b:02x}"));
                    out
                });

        // Bind first: an `if let` scrutinee would hold the lock into receipts().
        let existing = self
            .conn()
            .query_row(
                "SELECT message_id FROM m4_broadcasts WHERE dedupe_key = ?1",
                params![dedupe_key],
                |row| row.get::<_, i64>(0),
            )
            .optional()
            .map_err(db)?;
        if let Some(existing) = existing {
            return self.receipts(&dedupe_key, existing);
        }

        let channel_id = if channel == "project" {
            Channel::Project
        } else {
            Channel::Named(channel.to_string())
        };
        // An addressed broadcast makes its recipients members of the channel
        // so mentions are structured routing, not unchecked text.
        for recipient in &sorted {
            self.worker(project, recipient)?.join(&channel_id)?;
        }
        let owner = self.worker(project, sender)?;
        owner.join(&channel_id)?;
        let message_id = owner.post_with_kind(&channel_id, body, &sorted, SenderKind::Operator)?;
        self.conn()
            .execute(
                "INSERT INTO m4_broadcasts (dedupe_key, message_id, sender, project, channel, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![dedupe_key, message_id, sender, project, channel, Utc::now().to_rfc3339()],
            )
            .map_err(db)?;
        for recipient in &sorted {
            self.conn()
                .execute(
                    "INSERT OR IGNORE INTO m4_broadcast_receipts (dedupe_key, recipient, state) VALUES (?1, ?2, 'delivered')",
                    params![dedupe_key, recipient],
                )
                .map_err(db)?;
        }
        self.receipts(&dedupe_key, message_id)
    }

    fn receipts(&self, dedupe_key: &str, message_id: i64) -> Result<Vec<DeliveryReceipt>, String> {
        let conn = self.conn();
        let mut stmt = conn
            .prepare(
                "SELECT recipient, state FROM m4_broadcast_receipts
                 WHERE dedupe_key = ?1 ORDER BY recipient",
            )
            .map_err(db)?;
        let rows = stmt
            .query_map(params![dedupe_key], |row| {
                Ok(DeliveryReceipt {
                    message_id,
                    recipient: row.get(0)?,
                    state: row.get(1)?,
                })
            })
            .map_err(db)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(db)
    }

    /// True when a worker already exists in a project. Unlike `worker` this
    /// never registers, so it can validate a name without creating it.
    pub fn has_worker(&self, project: &str, name: &str) -> Result<bool, String> {
        self.conn()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM m4_workers WHERE project = ?1 AND name = ?2)",
                params![project, name],
                |row| row.get(0),
            )
            .map_err(db)
    }

    /// Create a named channel in a project. Idempotent: creating an existing
    /// channel is not an error.
    pub fn create_channel(&self, project: &str, name: &str) -> Result<(), String> {
        if project.trim().is_empty() || name.trim().is_empty() {
            return Err("project and channel name are required".into());
        }
        self.conn()
            .execute(
                "INSERT OR IGNORE INTO message_channels (project, name, created_at)
                 VALUES (?1, ?2, ?3)",
                params![project, name, Utc::now().to_rfc3339()],
            )
            .map_err(db)?;
        Ok(())
    }

    /// Every named channel that exists in a project, plus channels that only
    /// have memberships, sorted by name. An empty membership key is the
    /// project channel.
    pub fn list_channels(&self, project: &str) -> Result<Vec<String>, String> {
        let conn = self.conn();
        let mut stmt = conn
            .prepare(
                "SELECT name FROM (
                     SELECT name FROM message_channels WHERE project = ?1
                     UNION SELECT CASE WHEN channel = '' THEN 'project'
                          ELSE substr(channel, instr(channel, ':') + 1) END
                     FROM m4_memberships WHERE project = ?1
                 ) ORDER BY name",
            )
            .map_err(db)?;
        let rows = stmt
            .query_map(params![project], |row| row.get::<_, String>(0))
            .map_err(db)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(db)
    }

    /// Every channel in a project with its display name and membership key,
    /// so a room is never confused with another room sharing its name.
    pub fn channel_listings(&self, project: &str) -> Result<Vec<ChannelListing>, String> {
        let conn = self.conn();
        let mut stmt = conn
            .prepare(
                "SELECT channel FROM m4_memberships WHERE project = ?1
                 UNION SELECT name FROM message_channels WHERE project = ?1
                 ORDER BY 1",
            )
            .map_err(db)?;
        let rows = stmt
            .query_map(params![project], |row| row.get::<_, String>(0))
            .map_err(db)?;
        let mut seen = std::collections::BTreeSet::new();
        let mut out = Vec::new();
        for row in rows {
            let key = row.map_err(db)?;
            // Registered channel names are display names, not keys: namespace
            // them the same way the HTTP surface would.
            let key = if key.is_empty() || key == "project" {
                String::new()
            } else if key.starts_with("card:") || key.starts_with("named:") {
                key
            } else {
                format!("named:{key}")
            };
            if !seen.insert(key.clone()) {
                continue;
            }
            out.push(ChannelListing {
                name: listing_display_name(&key),
                key,
            });
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    /// Members of a channel by exact membership key, sorted.
    pub fn channel_members_of(&self, project: &str, key: &str) -> Result<Vec<String>, String> {
        let conn = self.conn();
        let mut stmt = conn
            .prepare(
                "SELECT worker FROM m4_memberships WHERE project = ?1 AND channel = ?2
                 ORDER BY worker",
            )
            .map_err(db)?;
        let rows = stmt
            .query_map(params![project, key], |row| row.get::<_, String>(0))
            .map_err(db)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(db)
    }

    /// Members of a channel, sorted. The channel is addressed by display
    /// name; the project channel uses the empty key.
    pub fn channel_members(&self, project: &str, channel: &str) -> Result<Vec<String>, String> {
        let conn = self.conn();
        let mut stmt = conn
            .prepare(
                "SELECT worker FROM m4_memberships WHERE project = ?1 AND channel = ?2
                 ORDER BY worker",
            )
            .map_err(db)?;
        let rows = stmt
            .query_map(params![project, membership_key(channel)], |row| {
                row.get::<_, String>(0)
            })
            .map_err(db)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(db)
    }

    /// Add a member to a channel. Idempotent.
    pub fn add_channel_member(
        &self,
        project: &str,
        channel: &str,
        member: &str,
    ) -> Result<(), String> {
        if member.trim().is_empty() {
            return Err("member is required".into());
        }
        self.conn()
            .execute(
                "INSERT OR IGNORE INTO m4_memberships (project, channel, worker)
                 VALUES (?1, ?2, ?3)",
                params![project, membership_key(channel), member],
            )
            .map_err(db)?;
        Ok(())
    }

    /// Remove a member from a channel. Removing a non-member is not an error.
    pub fn remove_channel_member(
        &self,
        project: &str,
        channel: &str,
        member: &str,
    ) -> Result<(), String> {
        self.conn()
            .execute(
                "DELETE FROM m4_memberships WHERE project = ?1 AND channel = ?2 AND worker = ?3",
                params![project, membership_key(channel), member],
            )
            .map_err(db)?;
        Ok(())
    }

    /// Toggle a reaction. Returns the updated aggregate for that emoji.
    pub fn react(
        &self,
        project: &str,
        id: i64,
        reactor: &str,
        emoji: &str,
    ) -> Result<ReactionSummary, String> {
        if emoji.trim().is_empty() || reactor.trim().is_empty() {
            return Err("reactor and emoji are required".into());
        }
        {
            let conn = self.conn();
            // Ownership is project-scoped: an ID from another project must be
            // refused, not recorded as an invisible reaction.
            if Self::thread_parent(&conn, project, id)?.is_none() {
                return Err("message not found".into());
            }
            let already: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM message_reactions
                     WHERE id = ?1 AND project = ?2 AND reactor = ?3 AND emoji = ?4)",
                    params![id, project, reactor, emoji],
                    |row| row.get(0),
                )
                .map_err(db)?;
            if already {
                conn.execute(
                    "DELETE FROM message_reactions
                     WHERE id = ?1 AND project = ?2 AND reactor = ?3 AND emoji = ?4",
                    params![id, project, reactor, emoji],
                )
                .map_err(db)?;
            } else {
                conn.execute(
                    "INSERT INTO message_reactions (id, project, reactor, emoji, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![id, project, reactor, emoji, Utc::now().to_rfc3339()],
                )
                .map_err(db)?;
            }
        }
        self.reaction_summary(project, id, emoji, Some(reactor))
    }

    fn reaction_summary(
        &self,
        project: &str,
        id: i64,
        emoji: &str,
        viewer: Option<&str>,
    ) -> Result<ReactionSummary, String> {
        let conn = self.conn();
        let count: i64 = conn
            .query_row(
                "SELECT count(*) FROM message_reactions
                 WHERE id = ?1 AND project = ?2 AND emoji = ?3",
                params![id, project, emoji],
                |row| row.get(0),
            )
            .map_err(db)?;
        let mine = viewer.is_some_and(|viewer| {
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM message_reactions
                 WHERE id = ?1 AND project = ?2 AND reactor = ?3 AND emoji = ?4)",
                params![id, project, viewer, emoji],
                |row| row.get(0),
            )
            .map_err(db)
            .unwrap_or(false)
        });
        Ok(ReactionSummary {
            emoji: emoji.into(),
            count,
            mine,
        })
    }

    /// All reactions on a message, sorted by emoji. `viewer` marks `mine`.
    pub fn reactions(
        &self,
        project: &str,
        id: i64,
        viewer: Option<&str>,
    ) -> Result<Vec<ReactionSummary>, String> {
        let emojis = {
            let conn = self.conn();
            let mut stmt = conn
                .prepare(
                    "SELECT emoji FROM message_reactions WHERE id = ?1 AND project = ?2
                     GROUP BY emoji ORDER BY emoji",
                )
                .map_err(db)?;
            let rows = stmt
                .query_map(params![id, project], |row| row.get::<_, String>(0))
                .map_err(db)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(db)?
        };
        emojis
            .into_iter()
            .map(|emoji| self.reaction_summary(project, id, &emoji, viewer))
            .collect()
    }

    /// Messages in a channel actually delivered to the viewer's inbox that the
    /// viewer has not read. Zero without a viewer or without delivery.
    pub fn channel_unread(
        &self,
        project: &str,
        room_key: &str,
        viewer: Option<&str>,
    ) -> Result<usize, String> {
        let Some(viewer) = viewer else {
            return Ok(0);
        };
        let conn = self.conn();
        let mut stmt = conn
            .prepare(
                "SELECT i.id, m.payload FROM m4_inbox i
                 JOIN m4_messages m ON m.id = i.id
                 LEFT JOIN m4_workers w ON w.project = i.project AND w.name = i.worker
                 WHERE i.project = ?1 AND i.worker = ?2
                   AND NOT EXISTS (SELECT 1 FROM message_reads r
                        WHERE r.id = i.id AND r.worker = i.worker)
                   AND coalesce(w.cursor, 0) < i.id",
            )
            .map_err(db)?;
        let rows = stmt
            .query_map(params![project, viewer], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(db)?;
        let mut count = 0;
        for row in rows {
            let (id, payload) = row.map_err(db)?;
            let msg = decode(id, &payload)?;
            // The room is resolved per message, so same-name rooms never
            // merge; an unresolvable deep row lights no badge.
            match self.room_of(&conn, project, id, &msg.kind) {
                Ok(Some(channel)) if channel.key()? == room_key => count += 1,
                _ => {}
            }
        }
        Ok(count)
    }

    /// Messages actually delivered to an agent's inbox that the agent has not
    /// read. Uses the same read predicate as the listing surface.
    pub fn agent_unread(&self, project: &str, agent: &str) -> Result<usize, String> {
        let conn = self.conn();
        let mut stmt = conn
            .prepare(
                "SELECT i.id, m.payload FROM m4_inbox i
                 JOIN m4_messages m ON m.id = i.id
                 LEFT JOIN m4_workers w ON w.project = i.project AND w.name = i.worker
                 WHERE i.project = ?1 AND i.worker = ?2
                   AND NOT EXISTS (SELECT 1 FROM message_reads r
                        WHERE r.id = i.id AND r.worker = i.worker)
                   AND coalesce(w.cursor, 0) < i.id
                   AND json_extract(m.payload, '$.kind.Post') IS NULL",
            )
            .map_err(db)?;
        let rows = stmt
            .query_map(params![project, agent], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(db)?;
        let mut count = 0;
        for row in rows {
            let (id, payload) = row.map_err(db)?;
            let msg = decode(id, &payload)?;
            // The room decides: a nested channel reply is not a DM, and an
            // unresolvable deep row is skipped, never counted as one.
            match self.room_of(&conn, project, id, &msg.kind) {
                Ok(None) => count += 1,
                Ok(Some(_)) => {}
                Err(_) => {}
            }
        }
        Ok(count)
    }

    /// The room a message lives in: the channel of the post its reply chain
    /// reaches, or None for a direct thread. Nested replies resolve to the
    /// same room as their root, so listing, counting and settlement agree.
    fn room_of(
        &self,
        conn: &Connection,
        project: &str,
        id: i64,
        kind: &MessageKind,
    ) -> Result<Option<Channel>, String> {
        let mut current = match kind {
            MessageKind::Post { channel } => return Self::room_post(conn, project, id, channel),
            MessageKind::Reply { question } => *question,
            _ => return Ok(None),
        };
        for _ in 0..MAX_THREAD_DEPTH {
            let Some((payload, _)) = Self::thread_parent(conn, project, current)? else {
                return Ok(None);
            };
            let parent = decode(current, &payload)?;
            match &parent.kind {
                MessageKind::Post { channel } => {
                    return Self::room_post(conn, project, current, channel)
                }
                MessageKind::Reply { question } => current = *question,
                _ => return Ok(None),
            }
        }
        Err(format!("thread is deeper than {MAX_THREAD_DEPTH} replies"))
    }

    /// True when a reply to `parent` fits the depth bound: the parent's
    /// chain must leave room for one more hop. Write paths call this before
    /// inserting anything, so an over-deep reply is refused, never stored.
    fn reply_fits_depth(conn: &Connection, project: &str, parent: i64) -> Result<bool, String> {
        let mut current = parent;
        let mut hops = 0;
        loop {
            let Some((payload, _)) = Self::thread_parent(conn, project, current)? else {
                return Ok(hops < MAX_THREAD_DEPTH);
            };
            let msg = decode(current, &payload)?;
            match &msg.kind {
                MessageKind::Reply { question } => {
                    hops += 1;
                    if hops > MAX_THREAD_DEPTH {
                        return Ok(false);
                    }
                    current = *question;
                }
                _ => return Ok(hops < MAX_THREAD_DEPTH),
            }
        }
    }

    /// HEAD recorded broadcasts with the Feature kind; a post that also has a
    /// broadcasts row was a broadcast room, which new code names.
    fn room_post(
        conn: &Connection,
        project: &str,
        id: i64,
        channel: &Channel,
    ) -> Result<Option<Channel>, String> {
        let broadcast: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM m4_broadcasts
                 WHERE message_id = ?1 AND project = ?2)",
                params![id, project],
                |row| row.get(0),
            )
            .map_err(db)?;
        if broadcast && matches!(channel, Channel::Feature(_)) {
            return Ok(Some(Channel::Named(channel_name(channel).to_owned())));
        }
        Ok(Some(channel.clone()))
    }

    /// The destination must match the parent room. Only a direct thread
    /// can have a direct reply, because wake routing follows the ancestry.
    pub fn validate_reply_room(
        &self,
        project: &str,
        reply_to: i64,
        room_key: Option<&str>,
    ) -> Result<(), String> {
        let room = self.message_room(project, reply_to)?;
        match (room, room_key) {
            (Some(channel), Some(want)) => {
                let (_, key) = room_key_parts(want)?;
                if channel.key()? != key {
                    return Err("reply_to belongs to a different room".into());
                }
                Ok(())
            }
            (Some(_), None) | (None, Some(_)) => Err("reply_to belongs to a different room".into()),
            (None, None) => Ok(()),
        }
    }

    /// The room a message lives in, resolved by walking its reply chain:
    /// the channel of the post the chain reaches, or None for a direct
    /// thread. Shared lookup for the dispatcher: Err when the thread is too
    /// deep to resolve, so a channel wake can never be misrouted as a direct
    /// reply.
    pub fn message_room(&self, project: &str, id: i64) -> Result<Option<Channel>, String> {
        let conn = self.conn();
        let (payload, _) =
            Self::thread_parent(&conn, project, id)?.ok_or("message not found in this project")?;
        let msg = decode(id, &payload)?;
        self.room_of(&conn, project, id, &msg.kind)
    }

    /// Pending wake rows for the dispatch worker, oldest first. Only rows the
    /// worker has not claimed and that are allowed to wake are returned.
    pub fn pending_wakes(&self, limit: u32) -> Result<Vec<OutboxWake>, String> {
        let conn = self.conn();
        let mut stmt = conn
            .prepare(
                "SELECT message_id, project, recipient, sender_kind, causal_depth
                 FROM message_outbox
                 WHERE dispatched_at IS NULL AND wake = 1
                 ORDER BY created_at, message_id LIMIT ?1",
            )
            .map_err(db)?;
        let rows = stmt
            .query_map(params![i64::from(limit.min(256))], |row| {
                Ok(OutboxWake {
                    message_id: row.get(0)?,
                    project: row.get(1)?,
                    recipient: row.get(2)?,
                    sender_kind: match row.get::<_, String>(3)?.as_str() {
                        "operator" => SenderKind::Operator,
                        _ => SenderKind::Agent,
                    },
                    causal_depth: row.get(4)?,
                })
            })
            .map_err(db)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(db)
    }

    /// Stamp an outbox row as dispatched so a wake is never handed off twice.
    pub fn mark_dispatched(
        &self,
        message_id: i64,
        project: &str,
        recipient: &str,
    ) -> Result<(), String> {
        self.conn()
            .execute(
                "UPDATE message_outbox SET dispatched_at = ?4
                 WHERE message_id = ?1 AND project = ?2 AND recipient = ?3
                   AND dispatched_at IS NULL",
                params![message_id, project, recipient, Utc::now().to_rfc3339()],
            )
            .map_err(db)?;
        Ok(())
    }

    /// Reply inside a channel: the reply keeps the replied-to post's channel
    /// and is delivered to every member of that channel. Addressed wake
    /// targets (the author being replied to) get wake rows; every other
    /// member is inbox-only. A mention-only reply therefore reaches the whole
    /// channel without waking an unmentioned member.
    pub fn reply_in_channel(
        &self,
        project: &str,
        sender: &str,
        sender_kind: SenderKind,
        wake: &[&str],
        body: &str,
        reply_to: i64,
    ) -> Result<i64, String> {
        if body.trim().is_empty() {
            return Err("a message is required".into());
        }
        // Bind the worker before the connection lock: worker() locks the
        // store itself, and a nested lock would deadlock.
        let worker = self.worker(project, sender)?;
        let conn = self.conn();
        let tx = Worker::transaction(&conn)?;
        let (payload, _) = Self::thread_parent(&tx, project, reply_to)?
            .ok_or("reply_to must identify a message in this project")?;
        let parent = decode(reply_to, &payload)?;
        let channel = self
            .room_of(&conn, project, reply_to, &parent.kind)?
            .ok_or("reply_in_channel requires a channel post")?;
        if !Self::reply_fits_depth(&conn, project, reply_to)? {
            return Err(format!("thread is deeper than {MAX_THREAD_DEPTH} replies"));
        }
        let key = channel.key()?;
        let members: Vec<String> = {
            let mut stmt = tx
                .prepare("SELECT worker FROM m4_memberships WHERE project = ?1 AND channel = ?2")
                .map_err(db)?;
            let rows = stmt
                .query_map(params![project, key], |row| row.get::<_, String>(0))
                .map_err(db)?;
            rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db)?
        };
        if !members.iter().any(|member| member == sender) {
            return Err("sender must join the channel first".into());
        }
        if wake
            .iter()
            .any(|name| !members.iter().any(|member| member == name))
        {
            return Err("wake targets must be members of this channel".into());
        }
        let id = worker.insert_scoped(
            &tx,
            MessageKind::Reply { question: reply_to },
            body,
            wake.iter().map(|name| (*name).into()).collect(),
            vec![],
            Address {
                project,
                card: None,
                session: None,
                channel: Some(channel_name(&channel)),
            },
        )?;
        let depth = Self::causal_depth(&tx, project, Some(reply_to))?;
        for member in members.iter().filter(|member| **member != sender) {
            let wake_member = wake.contains(&member.as_str());
            worker.enqueue(&tx, member, id, wake_member)?;
            worker.enqueue_outbox(&tx, id, member, sender_kind, depth, wake_member)?;
        }
        tx.commit().map_err(db)?;
        Ok(id)
    }

    /// Consume a delivery exactly once: record the read and advance the
    /// cursor only when the message is the next unread delivery, so an
    /// answered question is never presented again and earlier unread mail is
    /// never skipped.
    pub fn acknowledge(&self, project: &str, worker_name: &str, id: i64) -> Result<(), String> {
        let worker = self.worker(project, worker_name)?;
        let conn = self.conn();
        let tx = Worker::transaction(&conn)?;
        worker.record_read(&tx, id)?;
        let blocked: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM m4_inbox
                 WHERE project = ?1 AND worker = ?2
                   AND id < ?3
                   AND id > coalesce((SELECT cursor FROM m4_workers
                        WHERE project = ?1 AND name = ?2), 0))",
                params![project, worker_name, id],
                |row| row.get(0),
            )
            .map_err(db)?;
        if !blocked {
            tx.execute(
                "UPDATE m4_workers SET cursor = max(cursor, ?3)
                 WHERE project = ?1 AND name = ?2",
                params![project, worker_name, id],
            )
            .map_err(db)?;
        }
        tx.commit().map_err(db)?;
        Ok(())
    }

    /// Commit one wake reply and the inbox consumption that answers it in a
    /// single transaction. The settled marker is the duplicate guard shared
    /// with `Worker::process`: a delivery settles exactly once, by whichever
    /// path reaches it first, and a failure rolls the whole thing back.
    pub fn settle_reply(
        &self,
        project: &str,
        worker: &str,
        id: i64,
        body: &str,
        reply: SettleReply<'_>,
    ) -> Result<i64, String> {
        if body.trim().is_empty() {
            return Err("a message is required".into());
        }
        let worker_handle = self.worker(project, worker)?;
        let conn = self.conn();
        let tx = Worker::transaction(&conn)?;
        // Duplicate guard shared with Worker::process.
        assert_unsettled(&tx, project, worker, id)?;
        let delivered: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM m4_inbox WHERE project = ?1 AND worker = ?2 AND id = ?3)",
                params![project, worker, id],
                |row| row.get(0),
            )
            .map_err(db)?;
        if !delivered {
            return Err(NOT_DELIVERED_HERE.into());
        }
        let cursor: i64 = tx
            .query_row(
                "SELECT coalesce((SELECT cursor FROM m4_workers WHERE project = ?1 AND name = ?2), 0)",
                params![project, worker],
                |row| row.get(0),
            )
            .map_err(db)?;
        if cursor >= id {
            return Err("delivery already processed".into());
        }
        let reply_id = match reply {
            SettleReply::Direct {
                recipients,
                card,
                session,
                channel,
            } => {
                if recipients.is_empty() {
                    return Err("a recipient is required".into());
                }
                if !Self::reply_fits_depth(&tx, project, id)? {
                    return Err(format!("thread is deeper than {MAX_THREAD_DEPTH} replies"));
                }
                let reply_id = worker_handle.insert_scoped(
                    &tx,
                    MessageKind::Reply { question: id },
                    body,
                    vec![],
                    vec![],
                    Address {
                        project,
                        card,
                        session,
                        channel,
                    },
                )?;
                let depth = Self::causal_depth(&tx, project, Some(id))?;
                for name in recipients {
                    worker_handle.enqueue(&tx, name, reply_id, true)?;
                    worker_handle.enqueue_outbox(
                        &tx,
                        reply_id,
                        name,
                        SenderKind::Agent,
                        depth,
                        true,
                    )?;
                }
                reply_id
            }
            SettleReply::Channel { card, session } => {
                let (payload, _) = Self::thread_parent(&tx, project, id)?
                    .ok_or("reply_to must identify a message in this project")?;
                let parent = decode(id, &payload)?;
                // A nested reply settles into the room its chain reaches.
                let channel = self
                    .room_of(&conn, project, id, &parent.kind)?
                    .ok_or("a channel settle requires a channel post")?;
                if !Self::reply_fits_depth(&tx, project, id)? {
                    return Err(format!("thread is deeper than {MAX_THREAD_DEPTH} replies"));
                }
                let key = channel.key()?;
                let members: Vec<String> = {
                    let mut stmt = tx
                        .prepare(
                            "SELECT worker FROM m4_memberships WHERE project = ?1 AND channel = ?2",
                        )
                        .map_err(db)?;
                    let rows = stmt
                        .query_map(params![project, key], |row| row.get::<_, String>(0))
                        .map_err(db)?;
                    rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db)?
                };
                if !members.iter().any(|member| member == worker) {
                    return Err("sender must join the channel first".into());
                }
                let scope_channel = channel_name(&channel).to_owned();
                let reply_id = worker_handle.insert_scoped(
                    &tx,
                    MessageKind::Reply { question: id },
                    body,
                    vec![],
                    vec![],
                    Address {
                        project,
                        card,
                        session,
                        channel: Some(&scope_channel),
                    },
                )?;
                let depth = Self::causal_depth(&tx, project, Some(id))?;
                for member in members.iter().filter(|member| **member != worker) {
                    // No implicit mentions: the fanout wakes nobody.
                    worker_handle.enqueue(&tx, member, reply_id, false)?;
                    worker_handle.enqueue_outbox(
                        &tx,
                        reply_id,
                        member,
                        SenderKind::Agent,
                        depth,
                        false,
                    )?;
                }
                reply_id
            }
        };
        worker_handle.record_read(&tx, id)?;
        tx.execute(
            "INSERT INTO message_settled (project, worker, message_id, reply_id, settled_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![project, worker, id, reply_id, Utc::now().to_rfc3339()],
        )
        .map_err(db)?;
        // Advance the cursor only when the delivery is next, so earlier
        // unread mail is never skipped.
        let blocked: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM m4_inbox
                 WHERE project = ?1 AND worker = ?2
                   AND id < ?3
                   AND id > coalesce((SELECT cursor FROM m4_workers
                        WHERE project = ?1 AND name = ?2), 0))",
                params![project, worker, id],
                |row| row.get(0),
            )
            .map_err(db)?;
        if !blocked {
            tx.execute(
                "UPDATE m4_workers SET cursor = max(cursor, ?3)
                 WHERE project = ?1 AND name = ?2",
                params![project, worker, id],
            )
            .map_err(db)?;
        }
        tx.commit().map_err(db)?;
        Ok(reply_id)
    }
}

/// Refusal shared by every consumption path once a delivery has settled.
const SETTLED: &str = "delivery already settled";

/// The duplicate guard: a delivery that has settled may never be replied to
/// or consumed again, by the wake path or by the worker tool path alike.
fn assert_unsettled(conn: &Connection, project: &str, worker: &str, id: i64) -> Result<(), String> {
    let settled: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM message_settled
             WHERE project = ?1 AND worker = ?2 AND message_id = ?3)",
            params![project, worker, id],
            |row| row.get(0),
        )
        .map_err(db)?;
    if settled {
        return Err(SETTLED.into());
    }
    Ok(())
}

fn channel_name(channel: &Channel) -> &str {
    match channel {
        Channel::Project => "project",
        Channel::Feature(card) => card,
        Channel::Named(name) => name,
    }
}

/// The display name a membership key stands for. Unknown legacy keys map to
/// themselves, so a pre-namespacing database still lists its channels.
fn listing_display_name(key: &str) -> String {
    if key.is_empty() {
        "project".to_string()
    } else if let Some(rest) = key.strip_prefix("card:") {
        rest.to_string()
    } else if let Some(rest) = key.strip_prefix("named:") {
        rest.to_string()
    } else {
        key.to_string()
    }
}

fn first_line(body: &str) -> String {
    crate::types::excerpt(body.lines().next().unwrap_or_default(), 2048).to_owned()
}

fn message_route(channel: Option<String>, kind: &MessageKind) -> (Option<String>, Option<i64>) {
    match kind {
        MessageKind::Post { channel: post } => {
            (channel.or_else(|| Some(channel_name(post).into())), None)
        }
        MessageKind::Reply { question } => (channel, Some(*question)),
        _ => (channel, None),
    }
}

fn db(error: rusqlite::Error) -> String {
    error.to_string()
}

/// A question to a worker outside the caller's project. This is a scope
/// refusal, not a mistake the caller can correct, so the tool layer ends the
/// run on it (ToolError::Denied).
const OUTSIDE_PROJECT: &str = "question requires another registered worker in this project";

/// Processing a message that was never delivered to the caller.
const NOT_DELIVERED_HERE: &str = "message was not delivered to this worker";

/// Longest reply chain a stored thread may have; deeper chains are rejected
/// at write time so a room can never silently resolve to a direct message.
const MAX_THREAD_DEPTH: usize = 64;

/// True for mailbox refusals that follow from WHICH scope the caller may
/// touch. Sequencing and addressing mistakes (join before post, mention
/// non-members, ack out of order, reply to a non-question) stay recoverable,
/// like any other argument mistake.
pub(crate) fn is_denial(error: &str) -> bool {
    error == OUTSIDE_PROJECT || error == NOT_DELIVERED_HERE
}

fn decode(id: i64, payload: &str) -> Result<Message, String> {
    let mut msg: Message = serde_json::from_str(payload).map_err(|e| e.to_string())?;
    msg.id = id;
    Ok(msg)
}
