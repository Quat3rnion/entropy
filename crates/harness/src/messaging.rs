//! Durable, project-scoped worker mail. Wake hints never control delivery.

use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::Digest;
use std::path::Path;
use std::time::Duration;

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
}

/// A message with an ID that stays the same across recipient restarts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub id: i64,
    pub sender: String,
    pub kind: MessageKind,
    pub body: String,
    pub mentions: Vec<String>,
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
    TakeWake,
    Process {
        id: i64,
        delivery: Delivery,
    },
}

/// SQLite store shared by worker sessions.
pub struct Messaging(std::sync::Mutex<Connection>);

impl Messaging {
    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Open or restore a messaging store.
    pub fn open(path: &Path) -> Result<Self, String> {
        Self::init(Connection::open(path).map_err(db)?)
    }

    /// Open an isolated store for an ephemeral run.
    pub fn open_in_memory() -> Result<Self, String> {
        Self::init(Connection::open_in_memory().map_err(db)?)
    }

    fn init(conn: Connection) -> Result<Self, String> {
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
             CREATE TABLE IF NOT EXISTS m4_broadcasts (
                 dedupe_key TEXT PRIMARY KEY, message_id INTEGER NOT NULL,
                 sender TEXT NOT NULL, project TEXT NOT NULL,
                 channel TEXT NOT NULL, created_at TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS m4_broadcast_receipts (
                 dedupe_key TEXT NOT NULL, recipient TEXT NOT NULL,
                 state TEXT NOT NULL, PRIMARY KEY (dedupe_key, recipient)
             );",
        )
        .map_err(db)?;
        Ok(Self(std::sync::Mutex::new(conn)))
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
}

impl Worker<'_> {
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
            return Err("question requires another registered worker in this project".into());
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
        let conn = self.mail.conn();
        let mut stmt = conn
            .prepare(
                "SELECT i.id, m.payload, i.wake_at IS NOT NULL
             FROM m4_inbox i JOIN m4_workers w ON w.project = i.project AND w.name = i.worker
             JOIN m4_messages m ON m.id = i.id
             WHERE i.project = ?1 AND i.worker = ?2 AND i.id > w.cursor
             ORDER BY i.id LIMIT ?3",
            )
            .map_err(db)?;
        let rows = stmt
            .query_map(params![self.project, self.name, limit.min(100)], |row| {
                Ok((row.get(0)?, row.get::<_, String>(1)?, row.get(2)?))
            })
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
        let (_, payload) = next
            .filter(|(next_id, _)| *next_id == id)
            .ok_or("message is not the next unread delivery")?;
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
        let msg = Message {
            id: 0,
            sender: self.name.clone(),
            kind,
            body: body.into(),
            mentions,
        };
        let payload = serde_json::to_string(&msg).map_err(|e| e.to_string())?;
        tx.execute("INSERT INTO m4_messages(payload) VALUES (?1)", [payload])
            .map_err(db)?;
        Ok(tx.last_insert_rowid())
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

fn db(error: rusqlite::Error) -> String {
    error.to_string()
}

fn decode(id: i64, payload: &str) -> Result<Message, String> {
    let mut msg: Message = serde_json::from_str(payload).map_err(|e| e.to_string())?;
    msg.id = id;
    Ok(msg)
}
