//! Push subscription lifecycle for a local controller.
//!
//! A registration binds one install's opaque push endpoint to the exact
//! session that created it. The store is transport-independent: it never
//! talks to a provider, never stores a session token in the clear, and never
//! exposes a session hash or a provider credential in a registration.

use super::{storage_error, token_hash, AuthStore};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::time::Duration;
use uuid::Uuid;

/// The longest lifetime a registration may ask for. Longer requests are
/// clamped to this bound, so a client cannot create an immortal
/// registration.
pub const MAX_REGISTRATION_TTL: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// The most project ids one registration may mute.
pub const MAX_MUTED_PROJECTS: usize = 256;

// Reserved local target; cannot equal a configured HTTPS relay origin.
pub(crate) const FOREGROUND: &str = "local:foreground";

/// One install's push registration. Never carries a session token, a
/// session hash, a principal or a provider credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushRegistration {
    /// Server-generated id of this registration. A client never chooses it.
    pub id: String,
    /// The controller this registration is bound to.
    pub controller_id: String,
    /// Opaque delivery target reported by the install, such as an FCM
    /// token or a push endpoint URL.
    pub endpoint: String,
    /// When the install registered. Renewals keep the original value.
    pub created_at: DateTime<Utc>,
    /// When the registration stops being dispatchable.
    pub expires_at: DateTime<Utc>,
    /// Project ids this install mutes, sorted and deduplicated.
    pub muted_projects: Vec<String>,
}

/// Create the push tables and seed the controller id used to bind
/// registrations. The id is generated once and kept forever, so it is
/// stable across restarts and distinct for every controller.
pub(crate) fn ensure_schema(db: &Connection) -> Result<(), String> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS auth_push_registrations (
             id TEXT PRIMARY KEY NOT NULL,
             controller_id TEXT NOT NULL,
             session_token_hash BLOB NOT NULL
             REFERENCES auth_sessions (token_hash) ON DELETE CASCADE,
             endpoint TEXT NOT NULL,
             created_at TEXT NOT NULL,
             expires_at TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS auth_push_mutes (
             registration_id TEXT NOT NULL
             REFERENCES auth_push_registrations (id) ON DELETE CASCADE,
             project_id TEXT NOT NULL,
             PRIMARY KEY (registration_id, project_id)
         );
         CREATE TABLE IF NOT EXISTS auth_foreground_cutoffs (
             registration_id TEXT PRIMARY KEY REFERENCES auth_push_registrations(id) ON DELETE CASCADE,
             visible_since TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS auth_push_bindings (
             registration_id TEXT PRIMARY KEY REFERENCES auth_push_registrations(id) ON DELETE CASCADE,
             encrypted TEXT NOT NULL,
             visible_since TEXT NOT NULL,
             cursor TEXT NOT NULL
         );",
    )
    .map_err(storage_error)?;
    db.execute(
        "INSERT INTO auth_settings (key, value) VALUES ('controller_id', ?1)
         ON CONFLICT (key) DO NOTHING",
        [Uuid::new_v4().to_string()],
    )
    .map_err(storage_error)?;
    Ok(())
}

impl AuthStore {
    pub(crate) fn push_bound(&self, id: &str) -> Result<bool, String> {
        self.conn()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM auth_push_bindings WHERE registration_id=?1)",
                [id],
                |r| r.get(0),
            )
            .map_err(storage_error)
    }

    pub(crate) fn bind_push(
        &self,
        token: &str,
        id: &str,
        origin: &str,
        encrypted: &str,
        expiry: DateTime<Utc>,
    ) -> Result<bool, String> {
        let mut conn = self.conn();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage_error)?;
        let now = Utc::now();
        let Some(reg) = Self::active_registration(&tx, token, id)? else {
            return Ok(false);
        };
        if reg.endpoint == FOREGROUND || reg.endpoint != origin || expiry <= now {
            return Ok(false);
        }
        let inserted = tx
            .execute(
                "INSERT OR IGNORE INTO auth_push_bindings (registration_id,encrypted,visible_since,cursor) VALUES (?1,?2,?3,?3)",
                params![id, encrypted, now.to_rfc3339()],
            )
            .map_err(storage_error)?;
        if inserted == 0 {
            return Ok(false);
        }
        tx.execute(
            "UPDATE auth_push_registrations SET expires_at=?1 WHERE id=?2",
            params![expiry.min(now + MAX_REGISTRATION_TTL).to_rfc3339(), id],
        )
        .map_err(storage_error)?;
        tx.commit().map_err(storage_error)?;
        Ok(true)
    }

    pub(crate) fn push_cursors(
        &self,
        origin: &str,
    ) -> Result<Vec<(String, DateTime<Utc>)>, String> {
        let conn = self.conn();
        let mut stmt = conn
            .prepare(
                "SELECT registration_id,cursor FROM auth_push_bindings
             JOIN auth_push_registrations ON id=registration_id
             WHERE endpoint=?1 AND expires_at>?2
             AND controller_id=(SELECT value FROM auth_settings WHERE key='controller_id')",
            )
            .map_err(storage_error)?;
        let rows = stmt
            .query_map(params![origin, Utc::now().to_rfc3339()], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(storage_error)?;
        rows.map(|r| {
            let (id, time) = r.map_err(storage_error)?;
            Ok((id, parse_timestamp(&time)?))
        })
        .collect()
    }

    /// Read the eligible inbox under the same auth lock that protects logout
    /// and preference changes. The dispatch cursor does not consume the inbox.
    pub(crate) fn push_inbox<T>(
        &self,
        token: &str,
        id: &str,
        origin: &str,
        read: impl FnOnce(DateTime<Utc>, Vec<String>) -> Result<T, String>,
    ) -> Result<Option<T>, String> {
        let conn = self.conn();
        let Some(reg) = Self::active_registration(&conn, token, id)? else {
            return Ok(None);
        };
        if reg.endpoint != origin {
            return Ok(None);
        }
        let since: Option<String> = conn
            .query_row(
                "SELECT visible_since FROM auth_push_bindings WHERE registration_id=?1",
                [id],
                |r| r.get(0),
            )
            .optional()
            .map_err(storage_error)?;
        let Some(since) = since else { return Ok(None) };
        let result = read(parse_timestamp(&since)?, reg.muted_projects)?;
        Ok((reg.expires_at > Utc::now()).then_some(result))
    }

    pub(crate) fn foreground_inbox<T>(
        &self,
        token: &str,
        id: &str,
        read: impl FnOnce(DateTime<Utc>, &PushRegistration) -> Result<T, String>,
    ) -> Result<Option<T>, String> {
        let conn = self.conn();
        let Some(reg) = Self::active_registration(&conn, token, id)? else {
            return Ok(None);
        };
        if reg.endpoint != FOREGROUND {
            return Ok(None);
        }
        let cutoff: Option<String> = conn
            .query_row(
                "SELECT visible_since FROM auth_foreground_cutoffs WHERE registration_id=?1",
                [id],
                |r| r.get(0),
            )
            .optional()
            .map_err(storage_error)?;
        let since = cutoff
            .as_deref()
            .map(parse_timestamp)
            .transpose()?
            .unwrap_or(reg.created_at);
        let result = read(since, &reg)?;
        Ok((reg.expires_at > Utc::now()).then_some(result))
    }

    /// Commit the observation before sending. The short, bounded delivery runs
    /// under the auth lock so logout, mute and revoke cannot race past it.
    pub(crate) fn visit_push(
        &self,
        id: &str,
        origin: &str,
        after: DateTime<Utc>,
        until: DateTime<Utc>,
        visit: impl FnOnce(&PushRegistration, &str) -> Result<bool, String>,
    ) -> Result<(), String> {
        let conn = self.conn();
        let Some(reg) = Self::read_registration(&conn, id)? else {
            return Ok(());
        };
        if reg.endpoint != origin || reg.expires_at <= Utc::now() || until <= after {
            return Ok(());
        }
        if conn
            .execute(
                "UPDATE auth_push_bindings SET cursor=?1 WHERE registration_id=?2 AND cursor=?3",
                params![until.to_rfc3339(), id, after.to_rfc3339()],
            )
            .map_err(storage_error)?
            == 0
        {
            return Ok(());
        }
        let encrypted: String = conn
            .query_row(
                "SELECT encrypted FROM auth_push_bindings WHERE registration_id=?1",
                [id],
                |r| r.get(0),
            )
            .map_err(storage_error)?;
        if visit(&reg, &encrypted)? {
            conn.execute("DELETE FROM auth_push_registrations WHERE id=?1", [id])
                .map_err(storage_error)?;
        }
        Ok(())
    }
    /// The stable random identity of this controller. Generated once when
    /// the store is created; every other controller has its own.
    pub fn controller_id(&self) -> Result<String, String> {
        self.conn()
            .query_row(
                "SELECT value FROM auth_settings WHERE key = 'controller_id'",
                [],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(storage_error)?
            .ok_or_else(|| "The controller id is missing from the store.".to_string())
    }

    /// Bind one install's push endpoint to the session behind the bearer
    /// token. The registration id is generated here; a client never chooses
    /// one. `ttl` is the requested lifetime: `None` asks for the maximum,
    /// and a longer value is clamped to `MAX_REGISTRATION_TTL`.
    /// `Some(Duration::ZERO)` expires the registration immediately.
    pub fn register_push(
        &self,
        session_token: &str,
        endpoint: &str,
        ttl: Option<Duration>,
    ) -> Result<PushRegistration, String> {
        if endpoint.trim().is_empty() {
            return Err("The push endpoint must not be blank.".into());
        }
        let lifetime = clamp_ttl(ttl);
        let registration_id = Uuid::new_v4().to_string();
        let created_at = Utc::now();
        let expires_at = created_at + lifetime;
        let conn = self.conn();
        // The controller id comes from the store, never from the caller, and
        // the session must exist: no inserted row means an invalid session.
        let inserted = conn
            .execute(
                "INSERT INTO auth_push_registrations
                     (id, controller_id, session_token_hash, endpoint, created_at, expires_at)
                 SELECT ?1, settings.value, sessions.token_hash, ?2, ?3, ?4
                 FROM auth_sessions AS sessions
                 JOIN auth_settings AS settings ON settings.key = 'controller_id'
                 WHERE sessions.token_hash = ?5",
                params![
                    registration_id,
                    endpoint,
                    created_at.to_rfc3339(),
                    expires_at.to_rfc3339(),
                    token_hash(session_token).as_slice(),
                ],
            )
            .map_err(storage_error)?;
        if inserted == 0 {
            return Err("Missing or invalid session.".into());
        }
        Self::read_registration(&conn, &registration_id)?
            .ok_or_else(|| "The new registration could not be read back.".to_string())
    }

    /// The named registration, visible only to the session that created it
    /// and only while it has not expired. Another session's registration,
    /// or an expired one, reads as absent.
    pub fn push_registration(
        &self,
        session_token: &str,
        registration_id: &str,
    ) -> Result<Option<PushRegistration>, String> {
        let conn = self.conn();
        require_session(&conn, session_token)?;
        Self::active_registration(&conn, session_token, registration_id)
    }

    /// Extend the named registration's expiry. Renewal keeps the original
    /// registration timestamp and is bounded like registration: `None` asks
    /// for the maximum and longer values are clamped. Only the owning
    /// session can renew, and only an unexpired registration can be
    /// renewed.
    pub fn renew_push(
        &self,
        session_token: &str,
        registration_id: &str,
        ttl: Option<Duration>,
    ) -> Result<Option<PushRegistration>, String> {
        let lifetime = clamp_ttl(ttl);
        let conn = self.conn();
        require_session(&conn, session_token)?;
        let now = Utc::now();
        let updated = conn
            .execute(
                "UPDATE auth_push_registrations
                 SET expires_at = ?1
                 WHERE id = ?2 AND session_token_hash = ?3 AND expires_at > ?4",
                params![
                    (now + lifetime).to_rfc3339(),
                    registration_id,
                    token_hash(session_token).as_slice(),
                    now.to_rfc3339(),
                ],
            )
            .map_err(storage_error)?;
        if updated == 0 {
            return Ok(None);
        }
        Self::read_registration(&conn, registration_id)?
            .ok_or_else(|| "The renewed registration could not be read back.".to_string())
            .map(Some)
    }

    /// Remove one installation's registration. Only the owning session can
    /// revoke it, and revocation also removes an expired row so cleanup
    /// never strands one. The result says whether a row was removed.
    pub fn revoke_push(&self, session_token: &str, registration_id: &str) -> Result<bool, String> {
        self.revoke_registration(session_token, registration_id, false)
    }

    pub(crate) fn revoke_registration(
        &self,
        session_token: &str,
        registration_id: &str,
        foreground: bool,
    ) -> Result<bool, String> {
        let conn = self.conn();
        require_session(&conn, session_token)?;
        let removed = conn
            .execute(
                "DELETE FROM auth_push_registrations
                 WHERE id = ?1 AND session_token_hash = ?2 AND (endpoint = ?3) = ?4
                 AND controller_id=(SELECT value FROM auth_settings WHERE key='controller_id')",
                params![
                    registration_id,
                    token_hash(session_token).as_slice(),
                    FOREGROUND,
                    foreground
                ],
            )
            .map_err(storage_error)?;
        Ok(removed == 1)
    }

    /// Replace the project ids the named registration mutes, in one atomic
    /// step. The list is deduplicated and sorted, must not exceed
    /// `MAX_MUTED_PROJECTS` entries, and must not contain a blank id. Only
    /// the owning session can set mutes, and only on an unexpired
    /// registration.
    pub fn set_push_mutes(
        &self,
        session_token: &str,
        registration_id: &str,
        muted_projects: &[String],
    ) -> Result<Option<PushRegistration>, String> {
        let mut unique = BTreeSet::new();
        for project in muted_projects {
            if project.trim().is_empty() {
                return Err("A muted project id must not be blank.".into());
            }
            unique.insert(project.clone());
        }
        if unique.len() > MAX_MUTED_PROJECTS {
            return Err(format!(
                "A registration may mute at most {MAX_MUTED_PROJECTS} projects."
            ));
        }
        let mut conn = self.conn();
        require_session(&conn, session_token)?;
        let Some(current) = Self::active_registration(&conn, session_token, registration_id)?
        else {
            return Ok(None);
        };
        if current.muted_projects.iter().eq(unique.iter()) {
            return Ok(Some(current));
        }
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage_error)?;
        tx.execute(
            "DELETE FROM auth_push_mutes WHERE registration_id = ?1",
            [registration_id],
        )
        .map_err(storage_error)?;
        for project in &unique {
            tx.execute(
                "INSERT INTO auth_push_mutes (registration_id, project_id) VALUES (?1, ?2)",
                params![registration_id, project],
            )
            .map_err(storage_error)?;
        }
        // Never replay a muted event when preferences change.
        if current.endpoint == FOREGROUND {
            tx.execute("INSERT OR REPLACE INTO auth_foreground_cutoffs(registration_id,visible_since) VALUES (?1,?2)",
                params![registration_id,Utc::now().to_rfc3339()]).map_err(storage_error)?;
        }
        tx.execute(
            "UPDATE auth_push_bindings SET cursor=?1,visible_since=?1 WHERE registration_id=?2",
            params![Utc::now().to_rfc3339(), registration_id],
        )
        .map_err(storage_error)?;
        tx.commit().map_err(storage_error)?;
        Self::read_registration(&conn, registration_id)?
            .ok_or_else(|| "The registration could not be read back after muting.".to_string())
            .map(Some)
    }

    /// Every registration that can still receive a dispatch, oldest first
    /// and then by id, so the order is deterministic. Expired and revoked
    /// registrations are not listed.
    pub fn active_push_registrations(&self) -> Result<Vec<PushRegistration>, String> {
        let conn = self.conn();
        let mut stmt = conn
            .prepare(
                "SELECT id, controller_id, endpoint, created_at, expires_at
                 FROM auth_push_registrations
                 WHERE expires_at > ?1 AND endpoint != ?2
                 ORDER BY created_at, id",
            )
            .map_err(storage_error)?;
        let rows = stmt
            .query_map(
                params![Utc::now().to_rfc3339(), FOREGROUND],
                read_registration_row,
            )
            .map_err(storage_error)?;
        let mut registrations = Vec::new();
        for row in rows {
            let stored = row.map_err(storage_error)?;
            registrations.push(Self::registration_from(&conn, stored)?);
        }
        Ok(registrations)
    }

    fn active_registration(
        conn: &Connection,
        session_token: &str,
        registration_id: &str,
    ) -> Result<Option<PushRegistration>, String> {
        let stored = conn
            .query_row(
                "SELECT id, controller_id, endpoint, created_at, expires_at
                 FROM auth_push_registrations
                 WHERE id = ?1 AND session_token_hash = ?2 AND expires_at > ?3
                 AND controller_id=(SELECT value FROM auth_settings WHERE key='controller_id')",
                params![
                    registration_id,
                    token_hash(session_token).as_slice(),
                    Utc::now().to_rfc3339(),
                ],
                read_registration_row,
            )
            .optional()
            .map_err(storage_error)?;
        match stored {
            Some(stored) => Ok(Some(Self::registration_from(conn, stored)?)),
            None => Ok(None),
        }
    }

    /// Read a row this connection just wrote or already verified. The
    /// caller has established that the registration is active.
    fn read_registration(
        conn: &Connection,
        registration_id: &str,
    ) -> Result<Option<PushRegistration>, String> {
        let stored = conn
            .query_row(
                "SELECT id, controller_id, endpoint, created_at, expires_at
                 FROM auth_push_registrations
                 WHERE id = ?1",
                [registration_id],
                read_registration_row,
            )
            .optional()
            .map_err(storage_error)?;
        match stored {
            Some(stored) => Ok(Some(Self::registration_from(conn, stored)?)),
            None => Ok(None),
        }
    }

    fn registration_from(
        conn: &Connection,
        stored: (String, String, String, String, String),
    ) -> Result<PushRegistration, String> {
        let (id, controller_id, endpoint, created_at, expires_at) = stored;
        Ok(PushRegistration {
            muted_projects: mutes_for(conn, &id)?,
            id,
            controller_id,
            endpoint,
            created_at: parse_timestamp(&created_at)?,
            expires_at: parse_timestamp(&expires_at)?,
        })
    }
}

fn read_registration_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<(String, String, String, String, String)> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
    ))
}

fn require_session(conn: &Connection, session_token: &str) -> Result<(), String> {
    let exists: bool = conn
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM auth_sessions WHERE token_hash = ?1)",
            [token_hash(session_token).as_slice()],
            |row| row.get(0),
        )
        .map_err(storage_error)?;
    if exists {
        Ok(())
    } else {
        Err("Missing or invalid session.".into())
    }
}

fn clamp_ttl(ttl: Option<Duration>) -> Duration {
    ttl.unwrap_or(MAX_REGISTRATION_TTL)
        .min(MAX_REGISTRATION_TTL)
}

fn mutes_for(conn: &Connection, registration_id: &str) -> Result<Vec<String>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT project_id FROM auth_push_mutes
             WHERE registration_id = ?1 ORDER BY project_id",
        )
        .map_err(storage_error)?;
    let rows = stmt
        .query_map([registration_id], |row| row.get::<_, String>(0))
        .map_err(storage_error)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(storage_error)
}

fn parse_timestamp(text: &str) -> Result<DateTime<Utc>, String> {
    DateTime::parse_from_rfc3339(text)
        .map(|value| value.with_timezone(&Utc))
        .map_err(|_| format!("A stored timestamp is not valid: {text}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{AuthStore, Role, Session};
    use std::{fs, path::PathBuf};

    fn store() -> AuthStore {
        AuthStore::open_in_memory().unwrap()
    }

    fn account(store: &AuthStore, name: &str) {
        store
            .set_password(name, Role::Operator, "example password")
            .unwrap();
    }

    fn sign_in(store: &AuthStore, name: &str) -> Session {
        store
            .authenticate(name, "example password")
            .unwrap()
            .expect("the account was created with its password")
    }

    fn register(store: &AuthStore, session: &Session, endpoint: &str) -> PushRegistration {
        store.register_push(&session.token, endpoint, None).unwrap()
    }

    #[test]
    fn two_sessions_of_one_account_hold_independent_registrations() {
        let store = store();
        account(&store, "alice");
        let first = sign_in(&store, "alice");
        let second = sign_in(&store, "alice");
        assert_ne!(first.token, second.token);

        let a = register(&store, &first, "endpoint-a");
        let b = register(&store, &second, "endpoint-b");
        assert_ne!(a.id, b.id, "the server chooses every registration id");
        assert_eq!(a.controller_id, store.controller_id().unwrap());
        assert_eq!(b.controller_id, a.controller_id);
        assert_eq!(a.endpoint, "endpoint-a");
        assert!(a.created_at <= Utc::now());
        assert!(a.expires_at > a.created_at);
        assert!(a.muted_projects.is_empty());

        // Session ownership: each install sees only its own registration.
        let seen = store
            .push_registration(&first.token, &a.id)
            .unwrap()
            .expect("the owning session reads its own registration");
        assert_eq!(seen.id, a.id);
        assert_eq!(seen.endpoint, "endpoint-a");
        assert!(store
            .push_registration(&second.token, &a.id)
            .unwrap()
            .is_none());
        assert!(store
            .push_registration(&first.token, &b.id)
            .unwrap()
            .is_none());

        // Both installs are dispatchable, in a deterministic order.
        let active = store.active_push_registrations().unwrap();
        assert_eq!(active.len(), 2);
        let order: Vec<_> = active
            .iter()
            .map(|r| (r.created_at, r.id.clone()))
            .collect();
        let mut sorted = order.clone();
        sorted.sort();
        assert_eq!(order, sorted, "the dispatch list is ordered and stable");

        // Revoking just one installation leaves the other untouched.
        assert!(store.revoke_push(&first.token, &a.id).unwrap());
        assert!(!store.revoke_push(&second.token, &a.id).unwrap());
        assert!(store
            .push_registration(&first.token, &a.id)
            .unwrap()
            .is_none());
        let active = store.active_push_registrations().unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].id, b.id);
        let seen = store
            .push_registration(&second.token, &b.id)
            .unwrap()
            .expect("the other install still works");
        assert_eq!(seen.id, b.id);

        // A revoked session token no longer reaches anything.
        store.revoke(&first.token).unwrap();
        let stale = store.push_registration(&first.token, &a.id);
        assert!(stale.is_err(), "a revoked session is not a valid session");
    }

    #[test]
    fn two_accounts_never_reach_each_others_registrations() {
        let store = store();
        account(&store, "alice");
        account(&store, "bob");
        let alice = sign_in(&store, "alice");
        let bob = sign_in(&store, "bob");

        let a = register(&store, &alice, "endpoint-alice");
        let b = register(&store, &bob, "endpoint-bob");

        assert!(store
            .push_registration(&bob.token, &a.id)
            .unwrap()
            .is_none());
        assert!(store
            .push_registration(&alice.token, &b.id)
            .unwrap()
            .is_none());
        assert!(!store.revoke_push(&bob.token, &a.id).unwrap());
        assert!(!store
            .set_push_mutes(&bob.token, &a.id, &["alpha".to_string()])
            .unwrap()
            .is_some());
        let seen = store
            .push_registration(&alice.token, &a.id)
            .unwrap()
            .unwrap();
        assert_eq!(seen.id, a.id);
        assert!(seen.muted_projects.is_empty());
        let active = store.active_push_registrations().unwrap();
        assert_eq!(active.len(), 2);
    }

    #[test]
    fn registration_needs_a_valid_session_and_a_real_endpoint() {
        let store = store();
        account(&store, "alice");
        let alice = sign_in(&store, "alice");

        let stale = store.register_push("stale-token", "endpoint", None);
        assert!(stale.is_err());
        let blank = store.register_push(&alice.token, "   ", None);
        assert!(blank.is_err());
        assert!(store.active_push_registrations().unwrap().is_empty());
    }

    #[test]
    fn expiry_stops_dispatch_lookup_and_renewal() {
        let store = store();
        account(&store, "alice");
        let alice = sign_in(&store, "alice");
        let expired = store
            .register_push(&alice.token, "endpoint", Some(Duration::ZERO))
            .unwrap();

        assert!(store.active_push_registrations().unwrap().is_empty());
        assert!(store
            .push_registration(&alice.token, &expired.id)
            .unwrap()
            .is_none());
        assert!(store
            .renew_push(&alice.token, &expired.id, None)
            .unwrap()
            .is_none());
        // Cleanup still works on an expired row.
        assert!(store.revoke_push(&alice.token, &expired.id).unwrap());
        assert!(!store.revoke_push(&alice.token, &expired.id).unwrap());
    }

    #[test]
    fn renewal_extends_expiry_within_the_bound_and_keeps_the_original_timestamp() {
        let store = store();
        account(&store, "alice");
        account(&store, "bob");
        let alice = sign_in(&store, "alice");
        let bob = sign_in(&store, "bob");
        let registered = store
            .register_push(&alice.token, "endpoint", Some(Duration::from_secs(3600)))
            .unwrap();
        let before = store
            .push_registration(&alice.token, &registered.id)
            .unwrap()
            .unwrap();
        assert!(before.expires_at <= Utc::now() + Duration::from_secs(3600));

        // A normal renewal extends the expiry by the requested lifetime.
        let renewed = store
            .renew_push(
                &alice.token,
                &registered.id,
                Some(Duration::from_secs(7200)),
            )
            .unwrap()
            .expect("the owning session renews its registration");
        assert_eq!(renewed.id, registered.id);
        assert_eq!(
            renewed.created_at, before.created_at,
            "the registration timestamp is kept"
        );
        assert!(renewed.expires_at > before.expires_at);

        // An oversized renewal is clamped to the bound.
        let clamped = store
            .renew_push(
                &alice.token,
                &registered.id,
                Some(Duration::from_secs(86400 * 365 * 100)),
            )
            .unwrap()
            .expect("the clamped renewal still succeeds");
        assert_eq!(clamped.created_at, before.created_at);
        let now = Utc::now();
        assert!(clamped.expires_at <= now + MAX_REGISTRATION_TTL + Duration::from_secs(1));
        assert!(
            clamped.expires_at >= now + MAX_REGISTRATION_TTL - Duration::from_secs(1),
            "the clamped renewal still reaches the bound"
        );

        // None asks for the maximum, still clamped and still bounded.
        let defaulted = store
            .renew_push(&alice.token, &registered.id, None)
            .unwrap()
            .expect("the default renewal succeeds");
        assert!(defaulted.expires_at <= now + MAX_REGISTRATION_TTL + Duration::from_secs(1));

        // Another session cannot renew this registration.
        assert!(store
            .renew_push(&bob.token, &registered.id, None)
            .unwrap()
            .is_none());
    }

    #[test]
    fn mutes_are_per_install_replaced_atomically_and_bounded() {
        let store = store();
        account(&store, "alice");
        let alice = sign_in(&store, "alice");
        let second = sign_in(&store, "alice");
        let a = register(&store, &alice, "endpoint-a");
        let b = register(&store, &second, "endpoint-b");

        let alpha = "alpha".to_string();
        let beta = "beta".to_string();
        let gamma = "gamma".to_string();
        let delta = "delta".to_string();

        // Mutes are isolated per install.
        store
            .set_push_mutes(&alice.token, &a.id, &[alpha.clone()])
            .unwrap()
            .expect("the owner sets its mutes");
        store
            .set_push_mutes(&second.token, &b.id, &[beta.clone()])
            .unwrap()
            .expect("the other install sets its own mutes");
        let seen = store
            .push_registration(&alice.token, &a.id)
            .unwrap()
            .unwrap();
        assert_eq!(seen.muted_projects, vec![alpha.clone()]);
        let seen = store
            .push_registration(&second.token, &b.id)
            .unwrap()
            .unwrap();
        assert_eq!(seen.muted_projects, vec![beta.clone()]);

        // Replacement swaps the whole list and deduplicates and sorts it.
        let replaced = store
            .set_push_mutes(
                &alice.token,
                &a.id,
                &[gamma.clone(), alpha.clone(), gamma.clone()],
            )
            .unwrap()
            .expect("the replacement succeeds");
        assert_eq!(replaced.muted_projects, vec![alpha, gamma]);
        let seen = store
            .push_registration(&second.token, &b.id)
            .unwrap()
            .unwrap();
        assert_eq!(
            seen.muted_projects,
            vec![beta.clone()],
            "the other install is untouched"
        );

        // An empty list clears the mutes.
        let cleared = store
            .set_push_mutes(&alice.token, &a.id, &[])
            .unwrap()
            .expect("clearing succeeds");
        assert!(cleared.muted_projects.is_empty());

        // The list is bounded, and a rejected list changes nothing.
        let many: Vec<String> = (0..=MAX_MUTED_PROJECTS)
            .map(|i| format!("p{i:04}"))
            .collect();
        let overflow = store.set_push_mutes(&alice.token, &a.id, &many);
        assert!(overflow.is_err());
        store
            .set_push_mutes(&alice.token, &a.id, &[delta.clone()])
            .unwrap()
            .expect("setup for the blank check");
        let blank = store.set_push_mutes(&alice.token, &a.id, &[String::from("  ")]);
        assert!(blank.is_err());
        let seen = store
            .push_registration(&alice.token, &a.id)
            .unwrap()
            .unwrap();
        assert_eq!(
            seen.muted_projects,
            vec![delta.clone()],
            "rejected writes change nothing"
        );

        // The mutes show up in the dispatch list of their own registration.
        let active = store.active_push_registrations().unwrap();
        let listed = active.iter().find(|r| r.id == a.id).unwrap();
        assert_eq!(listed.muted_projects, vec![delta]);
        let listed = active.iter().find(|r| r.id == b.id).unwrap();
        assert_eq!(listed.muted_projects, vec![beta]);
    }

    #[test]
    fn logging_out_removes_only_that_install() {
        let store = store();
        account(&store, "alice");
        let alice = sign_in(&store, "alice");
        let second = sign_in(&store, "alice");
        let a = register(&store, &alice, "endpoint-a");
        let b = register(&store, &second, "endpoint-b");

        // Logging the first session out must cascade to its registration.
        store.revoke(&alice.token).unwrap();
        assert!(store.push_registration(&alice.token, &a.id).is_err());
        let active = store.active_push_registrations().unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].id, b.id);
        assert!(store
            .push_registration(&second.token, &b.id)
            .unwrap()
            .is_some());
    }

    #[test]
    fn resetting_a_password_removes_every_session_and_registration_of_the_account() {
        let store = store();
        account(&store, "alice");
        account(&store, "bob");
        let alice = sign_in(&store, "alice");
        let second = sign_in(&store, "alice");
        let bob = sign_in(&store, "bob");
        register(&store, &alice, "endpoint-a1");
        register(&store, &second, "endpoint-a2");
        let b = register(&store, &bob, "endpoint-b");

        // A password reset invalidates all prior sessions of that account.
        store
            .set_password("alice", Role::Operator, "a new password")
            .unwrap();
        let active = store.active_push_registrations().unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].id, b.id);
    }

    #[test]
    fn demoting_a_role_removes_its_sessions_and_registrations() {
        let store = store();
        store
            .set_password("alice", Role::Admin, "example password")
            .unwrap();
        store
            .set_password("bob", Role::Owner, "example password")
            .unwrap();
        let alice: Session = store
            .authenticate("alice", "example password")
            .unwrap()
            .unwrap();
        let bob: Session = store
            .authenticate("bob", "example password")
            .unwrap()
            .unwrap();
        register(&store, &alice, "endpoint-alice");
        let b = register(&store, &bob, "endpoint-bob");

        store.set_role("alice", Role::Operator).unwrap();
        let active = store.active_push_registrations().unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].id, b.id);
    }

    #[test]
    fn registrations_and_the_controller_id_persist_and_stay_bound_to_one_controller() {
        let file = TestDb(PathBuf::from(format!(
            "/arboretum/entropy-push-{}.sqlite3",
            Uuid::new_v4()
        )));
        let token;
        let controller_id;
        let registration_id;
        {
            let store = AuthStore::open(&file.0).unwrap();
            controller_id = store.controller_id().unwrap();
            account(&store, "alice");
            let alice = sign_in(&store, "alice");
            token = alice.token.clone();
            registration_id = register(&store, &alice, "endpoint-a").id;
        }
        // No raw session token is stored in the clear.
        let raw = fs::read(&file.0).unwrap();
        assert!(!raw
            .windows(token.len())
            .any(|bytes| bytes == token.as_bytes()));

        // The same controller keeps its identity and its registrations.
        let reopened = AuthStore::open(&file.0).unwrap();
        assert_eq!(reopened.controller_id().unwrap(), controller_id);
        let active = reopened.active_push_registrations().unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].id, registration_id);
        assert_eq!(active[0].controller_id, controller_id);
        assert_eq!(active[0].endpoint, "endpoint-a");

        // A second controller has its own id and never sees the first's rows.
        let file2 = TestDb(PathBuf::from(format!(
            "/arboretum/entropy-push-{}.sqlite3",
            Uuid::new_v4()
        )));
        let other = AuthStore::open(&file2.0).unwrap();
        let other_id = other.controller_id().unwrap();
        assert_ne!(other_id, controller_id);
        assert!(other.active_push_registrations().unwrap().is_empty());

        // Registration outputs carry no session hashes or provider secrets.
        let json = serde_json::to_value(&active[0]).unwrap();
        let object = json.as_object().unwrap();
        let mut keys: Vec<_> = object.keys().map(String::as_str).collect();
        keys.sort();
        assert_eq!(
            keys,
            vec![
                "controller_id",
                "created_at",
                "endpoint",
                "expires_at",
                "id",
                "muted_projects"
            ]
        );
    }

    struct TestDb(PathBuf);

    impl Drop for TestDb {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }
}
