use super::*;
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use std::sync::{Mutex, MutexGuard};

pub struct Gateway {
    db: Mutex<Connection>,
}

pub(super) struct ConnectionConfig {
    pub generation: String,
    pub config: Connect,
    pub cursor: Option<String>,
    pub since: i64,
}

#[derive(Serialize)]
pub struct PairingCode {
    pub code: String,
    pub expires_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mail_proof: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) enum Action {
    Approval { id: String, approve: bool },
    Decline(String),
    Answer { id: String, index: usize },
    Reply(String),
    Profile { id: String, text: String },
}

#[derive(Clone, Copy)]
pub(super) enum Audience {
    General,
    Operator,
    Requests,
    Cards,
    Forge,
    Spending,
    Hosts,
    Chat,
}

impl Audience {
    fn key(self) -> &'static str {
        match self {
            Self::General => "general",
            Self::Operator => "operator",
            Self::Requests => "requests",
            Self::Cards => "cards",
            Self::Forge => "forge",
            Self::Spending => "spending",
            Self::Hosts => "hosts",
            Self::Chat => "chat",
        }
    }
}

fn sql(error: rusqlite::Error) -> String {
    format!("Messaging storage failed: {error}")
}

fn decode<T: serde::de::DeserializeOwned>(raw: String) -> rusqlite::Result<T> {
    serde_json::from_str(&raw).map_err(|_| rusqlite::Error::InvalidQuery)
}

const PEER_FIELDS: &str = "id, user, route, settings, email_hash, session, generation, since";

fn peer(p: Platform, row: &rusqlite::Row<'_>) -> rusqlite::Result<Peer> {
    Ok(Peer {
        id: row.get(0)?,
        platform: p,
        user: row.get(1)?,
        route: row.get(2)?,
        settings: decode(row.get(3)?)?,
        email_hash: row.get(4)?,
        session: row.get(5)?,
        generation: row.get(6)?,
        since: row.get(7)?,
    })
}

impl Gateway {
    pub(crate) fn open(dir: &Path) -> Result<Self, String> {
        let db = Connection::open(dir.join("messaging-gateway.db")).map_err(sql)?;
        db.busy_timeout(Duration::from_secs(5)).map_err(sql)?;
        db.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = FULL;
             CREATE TABLE IF NOT EXISTS connections (
               platform TEXT PRIMARY KEY, generation TEXT NOT NULL, config TEXT NOT NULL,
               since INTEGER NOT NULL, cursor TEXT, state TEXT NOT NULL DEFAULT 'connecting',
               retry_at INTEGER NOT NULL DEFAULT 0
             );
             CREATE TABLE IF NOT EXISTS peers (
               id TEXT PRIMARY KEY, generation TEXT NOT NULL, user TEXT NOT NULL, route TEXT NOT NULL,
               settings TEXT NOT NULL, email_hash BLOB, session TEXT, since INTEGER NOT NULL,
               UNIQUE(generation, user)
             );
             CREATE TABLE IF NOT EXISTS pair_codes (
               hash BLOB PRIMARY KEY, generation TEXT NOT NULL, role TEXT NOT NULL, expires INTEGER NOT NULL,
               email_hash BLOB
             );
             CREATE TABLE IF NOT EXISTS seen (
               generation TEXT NOT NULL, event TEXT NOT NULL, PRIMARY KEY(generation, event)
             );
             CREATE TABLE IF NOT EXISTS outbox (
               id TEXT PRIMARY KEY, generation TEXT NOT NULL, peer TEXT, route TEXT NOT NULL,
               text TEXT NOT NULL, buttons TEXT NOT NULL, audience TEXT NOT NULL,
               state TEXT NOT NULL DEFAULT 'queued',
               attempts INTEGER NOT NULL DEFAULT 0, due INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS outbox_delivery ON outbox(generation, state, due);
             CREATE TABLE IF NOT EXISTS actions (
               code TEXT PRIMARY KEY, peer TEXT NOT NULL, payload TEXT NOT NULL, expires INTEGER NOT NULL
             );",
        ).map_err(sql)?;
        Ok(Self { db: Mutex::new(db) })
    }

    fn db(&self) -> MutexGuard<'_, Connection> {
        self.db.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn connect(
        &self,
        secrets: &SecretStore,
        platform: Platform,
        project: &str,
    ) -> Result<(), String> {
        // Submitting an unchanged configuration is harmless; changing the destination
        // or project starts a new pairing and outbox namespace.
        let values = credentials(secrets, platform)?;
        let config = Connect::for_host(project, platform, &values)?;
        // Bind every credential to the destination being approved before any
        // network I/O: a binding that no longer matches fails closed and needs
        // a fresh credential; a credential stored before any destination existed
        // is bound by this approval. A credential never follows a destination.
        for (field, destination) in credential_destinations(platform, &config) {
            match secrets.messaging_binding(platform.key(), field)? {
                Some(bound) if bound != destination => {
                    return Err(format!(
                        "The {} {} was stored for a different destination. Remove it and store it again under the current destination.",
                        platform.key(),
                        field
                    ));
                }
                _ => secrets.messaging_binding_write(platform.key(), field, &destination)?,
            }
        }
        let config = serde_json::to_string(&config).map_err(|_| "Invalid connection settings.")?;
        let mut db = self.db();
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql)?;
        let old: Option<(String, String)> = tx
            .query_row(
                "SELECT generation,config FROM connections WHERE platform=?1",
                [platform.key()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(sql)?;
        if let Some((generation, old)) = old {
            if old == config {
                return Ok(());
            }
            clear_connection(&tx, &generation).map_err(sql)?;
        }
        tx.execute(
            "INSERT INTO connections(platform,generation,config,since) VALUES(?1,?2,?3,?4)",
            params![platform.key(), opaque(), config, Utc::now().timestamp()],
        )
        .map_err(sql)?;
        tx.commit().map_err(sql)
    }

    pub(crate) fn update_credential(
        &self,
        secrets: &SecretStore,
        platform: Platform,
        field: &str,
        value: Option<&str>,
    ) -> Result<(), CredentialError> {
        let setting = platform.host_settings().contains(&field);
        if !(platform.credentials().contains(&field) || setting) {
            return Err(CredentialError::Invalid);
        }
        if let Some(value) = value {
            validate_credential_value(value).map_err(|_| CredentialError::Invalid)?;
            if setting {
                validate_setting(platform, field, value).map_err(CredentialError::Unusable)?;
            }
        }
        // Exclude connect/disconnect until the separate encrypted store has
        // finished. This transaction does not change any gateway state.
        let mut db = self.db();
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| CredentialError::Storage)?;
        let connected: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM connections WHERE platform=?1)",
                [platform.key()],
                |row| row.get(0),
            )
            .map_err(|_| CredentialError::Storage)?;
        if connected {
            return Err(CredentialError::Connected);
        }
        let name = platform.secret_name(field);
        match value {
            Some(value) => {
                secrets
                    .save_named(SECRET_SCOPE, &name, value)
                    .map_err(|_| CredentialError::Storage)?;
                if !setting {
                    // Re-bind the credential to the destination currently stored.
                    bind_stored_credential(platform, secrets, field)
                        .map_err(|_| CredentialError::Storage)?;
                }
            }
            None => {
                secrets
                    .remove_named(SECRET_SCOPE, &name)
                    .map_err(|_| CredentialError::Storage)?;
                if !setting {
                    secrets
                        .messaging_binding_remove(platform.key(), field)
                        .map_err(|_| CredentialError::Storage)?;
                }
            }
        }
        Ok(())
    }

    pub fn disconnect(&self, platform: Platform) -> Result<(), String> {
        let mut db = self.db();
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql)?;
        let generation: Option<String> = tx
            .query_row(
                "SELECT generation FROM connections WHERE platform=?1",
                [platform.key()],
                |r| r.get(0),
            )
            .optional()
            .map_err(sql)?;
        if let Some(generation) = generation {
            clear_connection(&tx, &generation).map_err(sql)?;
        }
        tx.commit().map_err(sql)
    }

    pub(super) fn connection(&self, p: Platform) -> Result<Option<ConnectionConfig>, String> {
        self.db()
            .query_row(
                "SELECT generation, config, cursor, since FROM connections WHERE platform=?1",
                [p.key()],
                |row| {
                    Ok(ConnectionConfig {
                        generation: row.get(0)?,
                        config: decode(row.get(1)?)?,
                        cursor: row.get(2)?,
                        since: row.get(3)?,
                    })
                },
            )
            .optional()
            .map_err(sql)
    }

    pub(crate) fn snapshot(&self, secrets: &SecretStore) -> Result<Value, String> {
        let mut platforms = Vec::new();
        for p in Platform::ALL {
            let row: Option<(String, String, Connect, i64)> = self
                .db()
                .query_row(
                    "SELECT generation, state, config, retry_at FROM connections WHERE platform=?1",
                    [p.key()],
                    |r| Ok((r.get(0)?, r.get(1)?, decode(r.get(2)?)?, r.get(3)?)),
                )
                .optional()
                .map_err(sql)?;
            // Host settings are nonsecret destination configuration: readable.
            // Credentials stay presence-only. A stored credential whose binding
            // no longer matches the current destination is honestly marked
            // stale: connecting fails closed until it is stored again.
            let bound = !p.host_settings().is_empty();
            let destinations: Vec<(&str, Option<String>)> = if bound {
                current_credential_destinations(p, secrets)
            } else {
                Vec::new()
            };
            let mut fields = Vec::new();
            for field in p.credentials() {
                let stored = secrets
                    .resolve_named(SECRET_SCOPE, &p.secret_name(field))
                    .is_ok();
                let mut entry = json!({"name":field, "stored":stored});
                if bound {
                    let current = destinations
                        .iter()
                        .find(|(name, _)| *name == *field)
                        .and_then(|(_, destination)| destination.clone());
                    let stale = stored
                        && match secrets.messaging_binding(p.key(), field)? {
                            Some(destination) => {
                                !current.is_some_and(|candidate| candidate == destination)
                            }
                            None => false,
                        };
                    entry["stale"] = json!(stale);
                }
                fields.push(entry);
            }
            for field in p.host_settings() {
                let value = secrets
                    .resolve_named(SECRET_SCOPE, &p.secret_name(field))
                    .ok();
                fields.push(json!({"name":field, "stored":value.is_some(), "value":value}));
            }
            let mut view = json!({"platform":p, "credentials":fields, "state":"disconnected",
                "config":null, "paired_users":[], "failed_deliveries":0, "unknown_deliveries":0,
                "retry_at":null});
            if let Some((generation, state, config, retry_at)) = row {
                view["state"] = json!(state);
                view["config"] = json!({"project_id":config.project_id});
                view["paired_users"] = json!(self.peers(p, &generation)?);
                view["retry_at"] = json!((retry_at > Utc::now().timestamp()).then_some(retry_at));
                // Rejections are known: the platform refused the message. A row left in
                // 'unknown' by a 5xx, or in 'sending' by a dead process, has an unknown
                // outcome: the platform may have accepted it. The two must not merge.
                let failed: i64 = self
                    .db()
                    .query_row(
                        "SELECT count(*) FROM outbox WHERE generation=?1 AND state='failed'",
                        [generation.as_str()],
                        |r| r.get(0),
                    )
                    .map_err(sql)?;
                let unknown: i64 = self
                    .db()
                    .query_row(
                        "SELECT count(*) FROM outbox WHERE generation=?1 AND
                     (state='unknown' OR (state='sending' AND due < ?2))",
                        params![generation.as_str(), Utc::now().timestamp() - 90],
                        |r| r.get(0),
                    )
                    .map_err(sql)?;
                view["failed_deliveries"] = json!(failed);
                view["unknown_deliveries"] = json!(unknown);
            }
            platforms.push(view);
        }
        Ok(json!({"platforms":platforms}))
    }

    pub fn issue(&self, platform: Platform, role: Role) -> Result<PairingCode, String> {
        check_role(role)?;
        let conn = self
            .connection(platform)?
            .ok_or("Connect the platform first.")?;
        let code = opaque();
        let expires_at = Utc::now().timestamp() + 600;
        let mail_proof = (platform == Platform::Email).then(opaque);
        let db = self.db();
        db.execute(
            "DELETE FROM pair_codes WHERE expires < ?1",
            [Utc::now().timestamp()],
        )
        .map_err(sql)?;
        db.execute(
            "INSERT INTO pair_codes VALUES(?1, ?2, ?3, ?4, ?5)",
            params![
                hash(&code),
                conn.generation,
                role.key(),
                expires_at,
                mail_proof.as_deref().map(hash)
            ],
        )
        .map_err(sql)?;
        Ok(PairingCode {
            code,
            expires_at,
            mail_proof,
        })
    }

    pub(super) fn pair(
        &self,
        conn: &ConnectionConfig,
        user: &str,
        route: &str,
        code: &str,
        proof: Option<&str>,
    ) -> Result<bool, String> {
        let now = Utc::now().timestamp();
        let mut db = self.db();
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql)?;
        let matched: Option<String> = tx.query_row(
            "DELETE FROM pair_codes WHERE hash=?1 AND generation=?2 AND expires>=?3 AND email_hash IS ?4
             AND EXISTS(SELECT 1 FROM connections WHERE generation=?2) RETURNING role",
            params![hash(code), conn.generation, now, proof.map(hash)], |r| r.get(0),
        ).optional().map_err(sql)?;
        let Some(role) = matched else {
            return Ok(false);
        };
        let settings = UserSettings {
            role: if role == "operator" {
                Role::Operator
            } else {
                Role::Viewer
            },
            allowed: false,
            preferences: Preferences::default(),
        };
        tx.execute(
            "INSERT INTO peers VALUES(?1,?2,?3,?4,?5,?6,NULL,?7)
             ON CONFLICT(generation,user) DO UPDATE SET
               id=excluded.id, route=excluded.route, settings=excluded.settings,
               email_hash=excluded.email_hash, session=NULL, since=excluded.since",
            params![
                opaque(),
                conn.generation,
                user,
                route,
                json!(settings).to_string(),
                proof.map(hash),
                Utc::now().timestamp_millis()
            ],
        )
        .map_err(sql)?;
        tx.commit().map_err(sql)?;
        Ok(true)
    }

    pub fn set_user(&self, p: Platform, id: &str, settings: UserSettings) -> Result<Peer, String> {
        check_role(settings.role)?;
        let db = self.db();
        db.query_row(
            &format!(
                "UPDATE peers SET settings=?3 WHERE id=?2 AND generation=
                (SELECT generation FROM connections WHERE platform=?1) RETURNING {PEER_FIELDS}"
            ),
            params![p.key(), id, json!(settings).to_string()],
            |r| peer(p, r),
        )
        .optional()
        .map_err(sql)?
        .ok_or_else(|| "Paired user not found.".into())
    }

    pub(super) fn peers(&self, p: Platform, generation: &str) -> Result<Vec<Peer>, String> {
        let db = self.db();
        let mut stmt = db
            .prepare(&format!(
                "SELECT {PEER_FIELDS} FROM peers WHERE generation=?1 ORDER BY user"
            ))
            .map_err(sql)?;
        let rows = stmt.query_map([generation], |r| peer(p, r)).map_err(sql)?;
        rows.collect::<Result<_, _>>().map_err(sql)
    }

    pub(super) fn save_session(&self, id: &str, session: &str) -> Result<(), String> {
        self.db()
            .execute("UPDATE peers SET session=?2 WHERE id=?1", [id, session])
            .map_err(sql)?;
        Ok(())
    }

    pub(super) fn first_event(&self, generation: &str, event: &str) -> Result<bool, String> {
        self.db().execute(
            "INSERT OR IGNORE INTO seen SELECT ?1, ?2 WHERE EXISTS(SELECT 1 FROM connections WHERE generation=?1)",
            [generation, event],
        ).map(|n| n != 0).map_err(sql)
    }

    pub(super) fn cursor(&self, generation: &str, cursor: &str) -> Result<(), String> {
        self.db()
            .execute(
                "UPDATE connections SET cursor=?2 WHERE generation=?1",
                [generation, cursor],
            )
            .map_err(sql)?;
        Ok(())
    }

    pub(super) fn status(&self, generation: &str, status: &str) -> Result<(), String> {
        self.db()
            .execute(
                "UPDATE connections SET state=?2 WHERE generation=?1",
                [generation, status],
            )
            .map_err(sql)?;
        Ok(())
    }

    pub(super) fn key(
        &self,
        generation: &str,
        peer: Option<&Peer>,
        route: &str,
        event: &str,
    ) -> Result<Option<String>, String> {
        let key = crate::types::revision_of(
            &serde_json::to_vec(&(generation, peer.map(|p| &p.id), route, event))
                .map_err(|_| "Invalid messaging effect key.")?,
        );
        let exists: bool = self
            .db()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM outbox WHERE id=?1)",
                [&key],
                |r| r.get(0),
            )
            .map_err(sql)?;
        Ok((!exists).then_some(key))
    }

    pub(super) fn enqueue(
        &self,
        key: &str,
        generation: &str,
        peer: Option<&Peer>,
        route: &str,
        text: &str,
        choices: &[(String, Action)],
        audience: Audience,
    ) -> Result<bool, String> {
        let mut db = self.db();
        let tx = db.transaction().map_err(sql)?;
        let now = Utc::now().timestamp();
        let buttons: Vec<_> = choices
            .iter()
            .map(|(label, action)| Button {
                label: label.chars().take(60).collect(),
                code: opaque(),
                text_input: matches!(action, Action::Reply(_)),
            })
            .collect();
        let inserted = tx
            .execute(
                "INSERT OR IGNORE INTO outbox(id,generation,peer,route,text,buttons,due,audience)
             SELECT ?1,?2,?3,?4,?5,?6,?7,?8 WHERE EXISTS(SELECT 1 FROM connections WHERE generation=?2)",
                params![
                    key,
                    generation,
                    peer.map(|p| &p.id),
                    route,
                    text,
                    json!(buttons).to_string(),
                    now,
                    audience.key()
                ],
            )
            .map_err(sql)?
            > 0;
        if inserted && !choices.is_empty() {
            tx.execute("DELETE FROM actions WHERE expires < ?1", [now])
                .map_err(sql)?;
            let peer = peer.ok_or("A paired user is required for buttons.")?;
            for ((_, action), button) in choices.iter().zip(&buttons) {
                tx.execute(
                    "INSERT INTO actions VALUES(?1,?2,?3,?4)",
                    params![
                        button.code,
                        peer.id,
                        json!(action).to_string(),
                        now + 86_400
                    ],
                )
                .map_err(sql)?;
            }
        }
        tx.commit().map_err(sql)?;
        Ok(inserted)
    }

    pub(super) fn action(
        &self,
        peer: &Peer,
        code: &str,
        has_text: bool,
    ) -> Result<Option<Action>, String> {
        self.db()
            .query_row(
                "DELETE FROM actions WHERE code=?1 AND peer=?2 AND expires>=?3
                 AND (?4 OR json_type(payload,'$.Reply') IS NULL)
                 AND EXISTS (SELECT 1 FROM peers u JOIN connections c ON c.generation=u.generation
                   WHERE u.id=?2 AND json_extract(u.settings,'$.allowed')
                   AND json_extract(u.settings,'$.role')='operator'
                   AND (json_type(actions.payload,'$.Profile') IS NOT NULL
                        OR json_extract(u.settings,'$.preferences.requests')))
                 RETURNING payload",
                params![code, peer.id, Utc::now().timestamp(), has_text],
                |r| decode(r.get(0)?),
            )
            .optional()
            .map_err(sql)
    }

    /// Mark the effect before network I/O. A process that dies in 'sending'
    /// cannot know if the platform accepted it. Never deliver that row again.
    pub(super) fn deliver(
        &self,
        generation: &str,
        adapter: &mut dyn Adapter,
        now: i64,
    ) -> Result<usize, String> {
        let row: Option<(Delivery, u32)> = self.db().query_row(
                "UPDATE outbox SET state='sending', attempts=attempts+1, due=?2 WHERE id = (
                   SELECT o.id FROM outbox o JOIN connections c ON c.generation=o.generation
                   WHERE c.generation=?1 AND c.retry_at<=?2 AND o.state='queued' AND o.due<=?2 AND
                     (o.peer IS NULL OR EXISTS (SELECT 1 FROM peers u WHERE u.id=o.peer AND
                       u.generation=o.generation AND json_extract(u.settings,'$.allowed') AND
                       (o.audience NOT IN ('operator','requests','chat') OR json_extract(u.settings,'$.role')='operator') AND
                       (o.audience IN ('general','operator') OR json_extract(u.settings,'$.preferences.'||o.audience))))
                   ORDER BY o.due, o.rowid LIMIT 1
                 ) RETURNING id, route, text, buttons, attempts",
                params![generation, now], |r| Ok((Delivery {
                    key: r.get(0)?, route: r.get(1)?, text: r.get(2)?, buttons: decode(r.get(3)?)?,
                }, r.get(4)?)),
            ).optional().map_err(sql)?;
        let Some((delivery, attempts)) = row else {
            return Ok(0);
        };
        let (state, due, backoff) = match adapter.send(&delivery) {
            Ok(()) => ("sent", now, None),
            Err(Failure::Retry(pause)) => {
                let delay = (pause.as_secs().clamp(1, 86400) as i64).max(1 << attempts.min(8));
                let until = now + delay;
                (
                    if attempts < 8 { "queued" } else { "failed" },
                    until,
                    Some(until),
                )
            }
            Err(Failure::Rejected) => ("failed", now, None),
            Err(Failure::Unknown) => ("unknown", now, None),
        };
        let mut db = self.db();
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql)?;
        if let Some(until) = backoff {
            tx.execute(
                "UPDATE connections SET retry_at=max(retry_at,?2) WHERE generation=?1",
                params![generation, until],
            )
            .map_err(sql)?;
        }
        tx.execute(
            "UPDATE outbox SET state=?2,due=?3 WHERE id=?1",
            params![delivery.key, state, due],
        )
        .map_err(sql)?;
        tx.commit().map_err(sql)?;
        // Only one send per cycle, including a successful burst.
        Ok(1)
    }
}

fn check_role(role: Role) -> Result<(), String> {
    if matches!(role, Role::Viewer | Role::Operator) {
        Ok(())
    } else {
        Err("A paired user must have the viewer or operator role.".into())
    }
}

fn clear_connection(tx: &rusqlite::Transaction<'_>, generation: &str) -> rusqlite::Result<()> {
    tx.execute(
        "DELETE FROM actions WHERE peer IN (SELECT id FROM peers WHERE generation=?1)",
        [generation],
    )?;
    for sql in [
        "DELETE FROM peers WHERE generation=?1",
        "DELETE FROM pair_codes WHERE generation=?1",
        "DELETE FROM outbox WHERE generation=?1",
        "DELETE FROM seen WHERE generation=?1",
        "DELETE FROM connections WHERE generation=?1",
    ] {
        tx.execute(sql, [generation])?;
    }
    Ok(())
}
