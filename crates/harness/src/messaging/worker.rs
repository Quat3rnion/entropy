use super::*;

/// A pending wake handed to the dispatch worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutboxWake {
    pub message_id: i64,
    pub project: String,
    pub recipient: String,
    pub sender_kind: SenderKind,
    pub causal_depth: i64,
}

/// One emoji's reaction aggregate on a message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReactionSummary {
    pub emoji: String,
    pub count: i64,
    pub mine: bool,
}

/// A channel with its membership and the caller's unread count.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChannelOverview {
    pub name: String,
    /// Typed room identity: "card:{id}", "named:{name}" or "" for the
    /// built-in project channel.
    pub room_key: String,
    pub members: Vec<String>,
    pub unread: usize,
}

/// A channel as listed for the hub: its display name and its membership key,
/// so a room is never resolved through a name another room also uses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChannelListing {
    pub name: String,
    pub key: String,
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
    pub(super) mail: &'a Messaging,
    pub(super) project: String,
    pub(super) name: String,
    pub(super) card: Option<String>,
    pub(super) session: Option<String>,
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
                   AND NOT EXISTS (SELECT 1 FROM message_settled s
                     WHERE s.project = i.project AND s.worker = i.worker AND s.message_id = i.id)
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
        self.post_with_kind(channel, body, mentions, SenderKind::Agent)
    }

    /// Post to a channel with optional files and an optional thread link.
    /// The sender and every mention must already be members: no silent joins.
    /// Mentioned members wake; everyone else receives inbox-only rows. The
    /// message keeps its channel scope and, for a reply, its thread link.
    pub(crate) fn post_with_attachments(
        &self,
        channel: &Channel,
        body: &str,
        mentions: &[&str],
        upload: &Upload<'_>,
        reply_to: Option<i64>,
        sender_kind: SenderKind,
    ) -> Result<i64, String> {
        if body.trim().is_empty() && upload.files.is_empty() {
            return Err("a message or file is required".into());
        }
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
        if let Some(parent) = reply_to {
            let (payload, _) = Messaging::thread_parent(&tx, &self.project, parent)?
                .ok_or("reply_to must identify a message in this project")?;
            let parent_kind = decode(parent, &payload)?.kind;
            let parent_room = self
                .mail
                .room_of(&tx, &self.project, parent, &parent_kind)?;
            // The reply must land in the room its parent lives in, never in
            // another room of the same project. Over-deep threads are
            // rejected here too, before anything is enqueued.
            if parent_room != Some(channel.clone()) {
                return Err("reply_to belongs to a different room".into());
            }
            if !Messaging::reply_fits_depth(&tx, &self.project, parent)? {
                return Err(format!("thread is deeper than {MAX_THREAD_DEPTH} replies"));
            }
        }
        let kind = match reply_to {
            Some(question) => MessageKind::Reply { question },
            None => MessageKind::Post {
                channel: channel.clone(),
            },
        };
        // Scoped links: the channel scope is always kept; a feature channel
        // keeps its card scope, otherwise the caller's card scope applies.
        let card = match channel {
            Channel::Feature(card) => Some(card.as_str()),
            _ => self.card.as_deref(),
        };
        let scope_channel = channel_name(channel).to_owned();
        let id = self.insert_scoped(
            &tx,
            kind,
            body,
            mentions.iter().map(|name| (*name).into()).collect(),
            transfer::file_refs(&upload.files),
            Address {
                project: &self.project,
                card,
                session: self.session.as_deref(),
                channel: Some(scope_channel.as_str()),
            },
        )?;
        self.mail
            .persist_files(&tx, id, &upload.files, upload.limits)?;
        let depth = Messaging::causal_depth(&tx, &self.project, reply_to)?;
        for member in members.iter().filter(|member| **member != self.name) {
            let wake = mentions.contains(&member.as_str());
            self.enqueue(&tx, member, id, wake)?;
            self.enqueue_outbox(&tx, id, member, sender_kind, depth, wake)?;
        }
        tx.commit().map_err(db)?;
        Ok(id)
    }

    /// Post as a specific sender kind. Mentioned members wake; other members
    /// receive an inbox-only outbox row. The sender kind comes from the call
    /// path, so an agent post can never be recorded as an operator send.
    pub(crate) fn post_with_kind(
        &self,
        channel: &Channel,
        body: &str,
        mentions: &[&str],
        sender_kind: SenderKind,
    ) -> Result<i64, String> {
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
            let wake = mentions.contains(&member.as_str());
            self.enqueue(&tx, member, id, wake)?;
            self.enqueue_outbox(&tx, id, member, sender_kind, 0, wake)?;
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
        self.enqueue_outbox(&tx, id, recipient, SenderKind::Agent, 0, true)?;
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
               AND ((?4 IS NULL AND i.id > w.cursor
                 AND NOT EXISTS (SELECT 1 FROM message_settled s
                   WHERE s.project = i.project AND s.worker = i.worker AND s.message_id = i.id))
                 OR i.id = ?4)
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

    pub(super) fn record_read(&self, conn: &Connection, id: i64) -> Result<(), String> {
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
        // The same duplicate guard the wake settle path uses.
        assert_unsettled(&tx, &self.project, &self.name, id)?;
        let next: Option<(i64, String)> = tx
            .query_row(
                "SELECT i.id, m.payload
             FROM m4_inbox i JOIN m4_workers w ON w.project = i.project AND w.name = i.worker
             JOIN m4_messages m ON m.id = i.id
             WHERE i.project = ?1 AND i.worker = ?2 AND i.id > w.cursor
               AND NOT EXISTS (SELECT 1 FROM message_settled s
                 WHERE s.project = i.project AND s.worker = i.worker AND s.message_id = i.id)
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
                if !Messaging::reply_fits_depth(&tx, &self.project, id)? {
                    return Err(format!("thread is deeper than {MAX_THREAD_DEPTH} replies"));
                }
                let reply = self.insert(&tx, MessageKind::Reply { question: id }, &body, vec![])?;
                self.enqueue(&tx, &msg.sender, reply, true)?;
                // The reply is addressed to the asker, so it wakes them. Its
                // depth grows from the question's recorded depth.
                let depth = Messaging::causal_depth(&tx, &self.project, Some(id))?;
                self.enqueue_outbox(&tx, reply, &msg.sender, SenderKind::Agent, depth, true)?;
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

    pub(super) fn transaction<'g>(conn: &'g Connection) -> Result<Transaction<'g>, String> {
        // Immediate transactions serialize redelivered replies and wake accounting.
        Transaction::new_unchecked(conn, TransactionBehavior::Immediate).map_err(db)
    }

    pub(super) fn insert(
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

    pub(super) fn insert_scoped(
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

    pub(super) fn enqueue(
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

    /// Record one durable wake handoff row. The primary key
    /// (message_id, project, recipient) makes a re-send a no-op, so a wake is
    /// never queued twice for the same delivery. `wake` is true only for an
    /// addressed recipient (a DM recipient or a channel mention).
    pub(super) fn enqueue_outbox(
        &self,
        tx: &Transaction<'_>,
        message_id: i64,
        recipient: &str,
        sender_kind: SenderKind,
        causal_depth: i64,
        wake: bool,
    ) -> Result<(), String> {
        tx.execute(
            "INSERT OR IGNORE INTO message_outbox
                (message_id, project, recipient, sender_kind, causal_depth, wake, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                message_id,
                self.project,
                recipient,
                match sender_kind {
                    SenderKind::Operator => "operator",
                    SenderKind::Agent => "agent",
                },
                causal_depth,
                i64::from(wake),
                Utc::now().to_rfc3339(),
            ],
        )
        .map_err(db)?;
        Ok(())
    }
}
