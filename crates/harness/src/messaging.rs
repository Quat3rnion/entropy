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

/// A channel within the worker's project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Channel {
    Project,
    Feature(String),
}

impl Channel {
    fn key(&self) -> Result<&str, String> {
        match self {
            Self::Project => Ok(""),
            Self::Feature(id) if !id.is_empty() => Ok(id),
            Self::Feature(_) => Err("feature ID is required".into()),
        }
    }
}

/// The audience or correlation of a durable message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MessageKind {
    Post { channel: Channel },
    Question { recipient: String },
    Reply { question: i64 },
    Direct,
}

/// A message with an ID that stays the same across recipient restarts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub id: i64,
    pub sender: String,
    pub kind: MessageKind,
    pub body: String,
    pub mentions: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<TransferredFile>,
}

/// An unread message and its best-effort wake hint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unread {
    pub message: Message,
    pub wake: bool,
}

/// The effect to commit with the inbox cursor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Delivery {
    Ack,
    Reply(String),
}

/// Local messaging tools. Identity comes from the bound worker, not the call.
#[derive(Debug, Deserialize)]
#[serde(tag = "tool", rename_all = "snake_case")]
pub enum MessagingTool {
    Join {
        channel: Channel,
    },
    Post {
        channel: Channel,
        body: String,
        #[serde(default)]
        mentions: Vec<String>,
    },
    Ask {
        recipient: String,
        body: String,
    },
    Unread {
        limit: u32,
    },
    Send {
        recipient: Option<String>,
        #[serde(default)]
        recipients: Vec<String>,
        #[serde(default)]
        body: String,
        #[serde(default)]
        files: Vec<String>,
    },
    Read {
        #[serde(default)]
        id: Option<i64>,
        #[serde(default = "default_limit")]
        limit: u32,
    },
    TakeWake,
    Process {
        id: i64,
        delivery: Delivery,
    },
}

fn default_limit() -> u32 {
    30
}

/// SQLite store shared by worker sessions.
pub struct Messaging {
    db: std::sync::Mutex<Connection>,
    transfers: Option<PathBuf>,
}

#[derive(Clone, Copy)]
pub(crate) struct Address<'a> {
    pub project: &'a str,
    pub card: Option<&'a str>,
    pub session: Option<&'a str>,
    pub channel: Option<&'a str>,
}

#[derive(Default)]
pub(crate) struct MessageFilter<'a> {
    pub thread: Option<i64>,
    pub participant: Option<&'a str>,
    pub unread_for: Option<&'a str>,
}

#[derive(Serialize)]
pub(crate) struct ListedMessage {
    id: i64,
    project: String,
    sender: String,
    recipients: Vec<String>,
    channel: Option<String>,
    reply_to: Option<i64>,
    body: String,
    files: Vec<TransferredFile>,
    created_at: Option<String>,
    read_by: Vec<MessageRead>,
}

#[derive(Serialize)]
struct MessageRead {
    address: String,
    read_at: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct ThreadSummary {
    root_id: i64,
    channel: Option<String>,
    participants: BTreeSet<String>,
    last_at: Option<String>,
    count: usize,
    unread_count: usize,
    subject: String,
}

#[derive(Clone)]
struct ThreadRoot {
    id: i64,
    channel: Option<String>,
    subject: String,
}

impl ListedMessage {
    fn unread_for(&self, address: &str) -> bool {
        self.recipients.iter().any(|name| name == address)
            && !self.read_by.iter().any(|read| read.address == address)
    }

    pub(crate) fn transcript_event(
        self,
        direction: &str,
        delivered_paths: Option<&serde_json::Value>,
    ) -> serde_json::Value {
        let mut event = serde_json::json!({
            "id": self.id, "direction": direction, "sender": self.sender,
            "recipients": self.recipients, "channel": self.channel, "reply_to": self.reply_to,
            "body_excerpt": crate::types::excerpt(&self.body, 2048), "files": self.files,
        });
        if let Some(paths) = delivered_paths {
            event["delivered_paths"] = paths.clone();
        }
        event
    }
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
        conn.busy_timeout(Duration::from_secs(5)).map_err(db)?;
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
                 ON message_observations(project, session, card);",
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
        for name in recipients {
            worker.enqueue(&tx, name, id, true)?;
        }
        tx.commit().map_err(db)?;
        Ok(id)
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
        });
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
            "SELECT m.id, m.payload, coalesce(s.channel, b.channel), coalesce(s.created_at, b.created_at)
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
            let (id, payload, channel, created_at) = row.map_err(db)?;
            let msg = decode(id, &payload)?;
            let (channel, reply_to) = message_route(channel, &msg.kind);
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
                reply_to,
                body: msg.body,
                files: msg.files,
                created_at,
                read_by,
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

        let channel_id = Channel::Feature(channel.to_string());
        // An addressed broadcast makes its recipients members of the channel
        // so mentions are structured routing, not unchecked text.
        for recipient in &sorted {
            self.worker(project, recipient)?.join(&channel_id)?;
        }
        let owner = self.worker(project, sender)?;
        owner.join(&channel_id)?;
        let message_id = owner.post(&channel_id, body, &sorted)?;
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
}

/// Delivery outcome for one recipient of an operator broadcast.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryReceipt {
    pub message_id: i64,
    pub recipient: String,
    pub state: String,
}

/// Address-bound local tools for one worker session.
pub struct Worker<'a> {
    mail: &'a Messaging,
    project: String,
    name: String,
    card: Option<String>,
    session: Option<String>,
}

impl Worker<'_> {
    pub(crate) fn scoped(mut self, card: Option<&str>, session: Option<&str>) -> Self {
        self.card = card.map(str::to_owned);
        self.session = session.map(str::to_owned);
        self
    }

    pub(crate) fn registered(&self, name: &str) -> Result<bool, String> {
        self.mail
            .conn()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM m4_workers WHERE project = ?1 AND name = ?2)",
                params![self.project, name],
                |row| row.get(0),
            )
            .map_err(db)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn deliver(
        &self,
        id: i64,
        files: &[TransferredFile],
        workstation: &crate::workstation::Workstation,
    ) -> Result<Vec<String>, String> {
        files
            .iter()
            .map(|file| workstation.deliver_file(id, file, &self.mail.blob_path(&file.sha256)?))
            .collect()
    }

    /// Dispatch a built-in mail tool without allowing its arguments to set the sender.
    pub fn call(&self, tool: MessagingTool) -> Result<serde_json::Value, String> {
        use serde_json::json;
        Ok(match tool {
            MessagingTool::Join { channel } => json!(self.join(&channel)?),
            MessagingTool::Post {
                channel,
                body,
                mentions,
            } => {
                let names: Vec<_> = mentions.iter().map(String::as_str).collect();
                json!(self.post(&channel, &body, &names)?)
            }
            MessagingTool::Ask { recipient, body } => json!(self.ask(&recipient, &body)?),
            MessagingTool::Unread { limit } => json!(self.unread(limit)?),
            MessagingTool::Send { .. } | MessagingTool::Read { .. } => {
                return Err("send and read require a tool context".into());
            }
            MessagingTool::TakeWake => json!(self.take_wake()?),
            MessagingTool::Process { id, delivery } => json!(self.process(id, delivery)?),
        })
    }

    /// Take one wake request once, without consuming its inbox entry.
    /// At most ten wake requests can be taken per worker in a rolling hour.
    pub fn take_wake(&self) -> Result<Option<i64>, String> {
        let conn = self.mail.conn();
        let tx = Self::transaction(&conn)?;
        let now = Utc::now().timestamp();
        let taken: u32 = tx
            .query_row(
                "SELECT COUNT(*) FROM m4_inbox
                 WHERE project = ?1 AND worker = ?2 AND wake_taken_at > ?3",
                params![self.project, self.name, now - 3600],
                |row| row.get(0),
            )
            .map_err(db)?;
        if taken >= 10 {
            return Ok(None);
        }
        let wake: Option<i64> = tx
            .query_row(
                "SELECT i.id FROM m4_inbox i
                 JOIN m4_workers w ON w.project = i.project AND w.name = i.worker
                 WHERE i.project = ?1 AND i.worker = ?2 AND i.id > w.cursor
                   AND i.wake_at > ?3 AND i.wake_taken_at IS NULL
                 ORDER BY i.id LIMIT 1",
                params![self.project, self.name, now - 3600],
                |row| row.get(0),
            )
            .optional()
            .map_err(db)?;
        if let Some(id) = wake {
            tx.execute(
                "UPDATE m4_inbox SET wake_taken_at = ?4
                 WHERE project = ?1 AND worker = ?2 AND id = ?3",
                params![self.project, self.name, id, now],
            )
            .map_err(db)?;
        }
        tx.commit().map_err(db)?;
        Ok(wake)
    }

    /// Subscribe to future posts in a project or feature channel.
    pub fn join(&self, channel: &Channel) -> Result<(), String> {
        self.mail
            .conn()
            .execute(
                "INSERT OR IGNORE INTO m4_memberships VALUES (?1, ?2, ?3)",
                params![self.project, channel.key()?, self.name],
            )
            .map_err(db)?;
        Ok(())
    }

    /// Post to current channel members; mentioned members can get wake hints.
    pub fn post(&self, channel: &Channel, body: &str, mentions: &[&str]) -> Result<i64, String> {
        let conn = self.mail.conn();
        let tx = Self::transaction(&conn)?;
        let members = {
            let mut stmt = tx
                .prepare("SELECT worker FROM m4_memberships WHERE project = ?1 AND channel = ?2")
                .map_err(db)?;
            let rows = stmt
                .query_map(params![self.project, channel.key()?], |row| {
                    row.get::<_, String>(0)
                })
                .map_err(db)?;
            rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db)?
        };
        if !members.contains(&self.name) {
            return Err("sender must join the channel first".into());
        }
        if mentions
            .iter()
            .any(|name| !members.iter().any(|member| member == name))
        {
            return Err("mentions must address members of this channel".into());
        }
        let id = self.insert(
            &tx,
            MessageKind::Post {
                channel: channel.clone(),
            },
            body,
            mentions.iter().map(|name| (*name).into()).collect(),
        )?;
        for member in members.iter().filter(|member| **member != self.name) {
            self.enqueue(&tx, member, id, mentions.contains(&member.as_str()))?;
        }
        tx.commit().map_err(db)?;
        Ok(id)
    }

    /// Send a question to a named worker, whether or not the worker is running.
    pub fn ask(&self, recipient: &str, body: &str) -> Result<i64, String> {
        let conn = self.mail.conn();
        let tx = Self::transaction(&conn)?;
        let exists: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM m4_workers WHERE project = ?1 AND name = ?2)",
                params![self.project, recipient],
                |row| row.get(0),
            )
            .map_err(db)?;
        if !exists || recipient == self.name {
            return Err(OUTSIDE_PROJECT.into());
        }
        let id = self.insert(
            &tx,
            MessageKind::Question {
                recipient: recipient.into(),
            },
            body,
            vec![],
        )?;
        self.enqueue(&tx, recipient, id, true)?;
        tx.commit().map_err(db)?;
        Ok(id)
    }

    /// Peek at up to 100 unread messages in delivery order without consuming them.
    pub fn unread(&self, limit: u32) -> Result<Vec<Unread>, String> {
        self.read_messages(None, limit)
    }

    pub(crate) fn read_messages(&self, id: Option<i64>, limit: u32) -> Result<Vec<Unread>, String> {
        let conn = self.mail.conn();
        let mut stmt = conn
            .prepare(
                "SELECT i.id, m.payload, i.wake_at IS NOT NULL
             FROM m4_inbox i JOIN m4_workers w ON w.project = i.project AND w.name = i.worker
             JOIN m4_messages m ON m.id = i.id
             WHERE i.project = ?1 AND i.worker = ?2
               AND ((?4 IS NULL AND i.id > w.cursor) OR i.id = ?4)
             ORDER BY i.id LIMIT ?3",
            )
            .map_err(db)?;
        let rows = stmt
            .query_map(
                params![self.project, self.name, limit.min(100), id],
                |row| Ok((row.get(0)?, row.get::<_, String>(1)?, row.get(2)?)),
            )
            .map_err(db)?;
        rows.map(|row| {
            let (id, payload, wake) = row.map_err(db)?;
            Ok(Unread {
                message: decode(id, &payload)?,
                wake,
            })
        })
        .collect()
    }

    pub(crate) fn mark_read(&self, id: i64) -> Result<(), String> {
        self.record_read(&self.mail.conn(), id)
    }

    fn record_read(&self, conn: &Connection, id: i64) -> Result<(), String> {
        conn.execute(
            "INSERT OR IGNORE INTO message_reads (id, worker, read_at)
             SELECT id, worker, ?4 FROM m4_inbox WHERE id = ?1 AND project = ?2 AND worker = ?3",
            params![id, self.project, self.name, Utc::now().to_rfc3339()],
        )
        .map_err(db)?;
        Ok(())
    }

    /// Commit the next unread delivery once. A reply and cursor advance are
    /// atomic; peeks and external side effects are not part of this transaction.
    pub fn process(&self, id: i64, delivery: Delivery) -> Result<Option<i64>, String> {
        let conn = self.mail.conn();
        let tx = Self::transaction(&conn)?;
        let next: Option<(i64, String)> = tx
            .query_row(
                "SELECT i.id, m.payload
             FROM m4_inbox i JOIN m4_workers w ON w.project = i.project AND w.name = i.worker
             JOIN m4_messages m ON m.id = i.id
             WHERE i.project = ?1 AND i.worker = ?2 AND i.id > w.cursor
             ORDER BY i.id LIMIT 1",
                params![self.project, self.name],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(db)?;
        let Some((_, payload)) = next.filter(|(next_id, _)| *next_id == id) else {
            // A message that was never delivered to this worker is another
            // worker's mail: a scope refusal. One that is in this inbox but not
            // next is an ordering mistake the caller can correct.
            let own: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM m4_inbox WHERE project = ?1 AND worker = ?2 AND id = ?3)",
                    params![self.project, self.name, id],
                    |row| row.get(0),
                )
                .map_err(db)?;
            return Err(if own {
                "message is not the next unread delivery".into()
            } else {
                NOT_DELIVERED_HERE.into()
            });
        };
        let reply = match delivery {
            Delivery::Ack => None,
            Delivery::Reply(body) => {
                let msg = decode(id, &payload)?;
                if !matches!(msg.kind, MessageKind::Question { .. }) {
                    return Err("only a directed question can receive a reply".into());
                }
                let reply = self.insert(&tx, MessageKind::Reply { question: id }, &body, vec![])?;
                self.enqueue(&tx, &msg.sender, reply, true)?;
                Some(reply)
            }
        };
        tx.execute(
            "UPDATE m4_workers SET cursor = ?3 WHERE project = ?1 AND name = ?2",
            params![self.project, self.name, id],
        )
        .map_err(db)?;
        self.record_read(&tx, id)?;
        tx.commit().map_err(db)?;
        Ok(reply)
    }

    fn transaction<'g>(conn: &'g Connection) -> Result<Transaction<'g>, String> {
        // Immediate transactions serialize redelivered replies and wake accounting.
        Transaction::new_unchecked(conn, TransactionBehavior::Immediate).map_err(db)
    }

    fn insert(
        &self,
        tx: &Transaction<'_>,
        kind: MessageKind,
        body: &str,
        mentions: Vec<String>,
    ) -> Result<i64, String> {
        let channel = match &kind {
            MessageKind::Post { channel } => Some(channel_name(channel)),
            _ => None,
        };
        let card = match &kind {
            MessageKind::Post {
                channel: Channel::Feature(card),
            } => Some(card.as_str()),
            _ => self.card.as_deref(),
        };
        let channel = channel.map(str::to_owned);
        let card = card.map(str::to_owned);
        self.insert_scoped(
            tx,
            kind,
            body,
            mentions,
            vec![],
            Address {
                project: &self.project,
                card: card.as_deref(),
                session: self.session.as_deref(),
                channel: channel.as_deref(),
            },
        )
    }

    fn insert_scoped(
        &self,
        tx: &Transaction<'_>,
        kind: MessageKind,
        body: &str,
        mentions: Vec<String>,
        files: Vec<TransferredFile>,
        address: Address<'_>,
    ) -> Result<i64, String> {
        let msg = Message {
            id: 0,
            sender: self.name.clone(),
            kind,
            body: body.into(),
            mentions,
            files,
        };
        let payload = serde_json::to_string(&msg).map_err(|e| e.to_string())?;
        // Scope rows preserve the high-water mark even when maintenance
        // retires the latest message. Never reuse an inbox directory ID.
        tx.execute(
            "INSERT INTO m4_messages(id, payload)
             VALUES (max(coalesce((SELECT max(id) FROM m4_messages), 0),
                         coalesce((SELECT max(id) FROM message_scope), 0)) + 1, ?1)",
            [payload],
        )
        .map_err(db)?;
        let id = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO message_scope VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                id,
                self.project,
                address.card,
                address.session,
                address.channel,
                Utc::now().to_rfc3339()
            ],
        )
        .map_err(db)?;
        Ok(id)
    }

    fn enqueue(
        &self,
        tx: &Transaction<'_>,
        worker: &str,
        id: i64,
        wake: bool,
    ) -> Result<(), String> {
        let now = Utc::now().timestamp();
        let wake_at = if wake {
            let count: u32 = tx
                .query_row(
                    "SELECT COUNT(*) FROM m4_inbox
                 WHERE project = ?1 AND worker = ?2 AND wake_at > ?3",
                    params![self.project, worker, now - 3600],
                    |row| row.get(0),
                )
                .map_err(db)?;
            (count < 10).then_some(now)
        } else {
            None
        };
        tx.execute(
            "INSERT INTO m4_inbox(project, worker, id, wake_at) VALUES (?1, ?2, ?3, ?4)",
            params![self.project, worker, id, wake_at],
        )
        .map_err(db)?;
        Ok(())
    }
}

fn channel_name(channel: &Channel) -> &str {
    match channel {
        Channel::Project => "project",
        Channel::Feature(card) => card,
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
