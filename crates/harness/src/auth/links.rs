//! Single-use, expiring invite and recovery links for a local controller.
//!
//! An owner issues a link for exactly one purpose: create a missing user
//! (invite) or replace one existing user's password (reset). The link string
//! carries a high-entropy random secret and its expiry; the store keeps only
//! a SHA-256 hash of the secret, so a stolen database cannot mint or replay a
//! link. Redemption consumes the link atomically inside the same immediate
//! transaction that performs the change: a reset never changes a role and
//! never applies to a user that was deleted, whose password changed, or whose
//! role moved since issuance, and it revokes every session of that account;
//! an invite only creates a user that is still missing. Triggers enforce the
//! two staleness rules wherever accounts are written: creating an account
//! invalidates every invite for that name, and a role change invalidates
//! every reset link for that user, so a pending link can never resurrect a
//! removed account or ride past a privilege change.

use super::{storage_error, token_hash, AuthStore, Role, USER_EXISTS, USER_GONE};
use crate::controller::Controller;
use argon2::{password_hash::PasswordHasher, Argon2};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};
use std::time::Duration;
use uuid::Uuid;

/// How long an issued link stays redeemable.
pub const LINK_TTL: Duration = Duration::from_secs(24 * 60 * 60);

pub(crate) const LINK_NOT_USABLE: &str = "This link is not valid or has already been used.";
pub(crate) const LINK_EXPIRED: &str = "This link has expired.";
pub(crate) const LINK_STALE: &str =
    "This link is no longer valid; the account it targets has changed.";
pub(crate) const BLANK_PASSWORD: &str = "The new password must not be blank.";
pub(crate) const BLANK_NAME: &str = "The user name must not be blank.";

/// Create the link table and the invalidation triggers. The secret is only
/// ever stored hashed. Creating an account invalidates every invite for that
/// name, and a role change invalidates every reset link for that user, so a
/// pending link can never resurrect an account or ride past a privilege
/// change — whatever method performed the write.
pub(crate) fn ensure_schema(db: &Connection) -> Result<(), String> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS auth_links (
             token_hash BLOB PRIMARY KEY NOT NULL,
             kind TEXT NOT NULL CHECK (kind IN ('invite', 'reset')),
             target_name TEXT NOT NULL,
             role TEXT NOT NULL CHECK (role IN ('viewer', 'operator', 'admin', 'owner')),
             expires_at TEXT NOT NULL,
             bound_hash TEXT,
             id TEXT NOT NULL
         );
         CREATE TRIGGER IF NOT EXISTS auth_links_invites_die_on_account_create
         AFTER INSERT ON auth_principals
         BEGIN
             DELETE FROM auth_links
             WHERE kind = 'invite' AND target_name = NEW.name;
         END;
         CREATE TRIGGER IF NOT EXISTS auth_links_resets_die_on_role_change
         AFTER UPDATE OF role ON auth_principals
         WHEN OLD.role != NEW.role
         BEGIN
             DELETE FROM auth_links
             WHERE kind = 'reset' AND target_name = NEW.name;
         END;",
    )
    .map_err(storage_error)?;
    // A table from before links had ids.
    let has_id: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('auth_links') WHERE name='id')",
            [],
            |row| row.get(0),
        )
        .map_err(storage_error)?;
    if !has_id {
        db.execute_batch(
            "BEGIN;
             ALTER TABLE auth_links ADD COLUMN id TEXT NOT NULL DEFAULT '';
             UPDATE auth_links SET id = lower(hex(randomblob(16)));
             COMMIT;",
        )
        .map_err(storage_error)?;
    }
    Ok(())
}

/// What an owner can see of a pending link: never its secret or hash.
#[derive(Debug, Clone, serde::Serialize)]
pub struct PendingLink {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub role: String,
    pub expires_at: String,
}

/// One issued link as stored. `bound_hash` holds the target's password hash at
/// issuance for a reset link, and `role` records the target's role at that
/// same moment; together they make a reset stale after a password change or a
/// role change. Invite links carry the role fixed at issuance instead.
struct LinkRow {
    kind: String,
    target_name: String,
    role: String,
    expires_at: String,
    bound_hash: Option<String>,
}

fn read_link_row(row: &Row<'_>) -> rusqlite::Result<LinkRow> {
    Ok(LinkRow {
        kind: row.get(0)?,
        target_name: row.get(1)?,
        role: row.get(2)?,
        expires_at: row.get(3)?,
        bound_hash: row.get(4)?,
    })
}

fn role_from_stored(key: &str) -> Result<Role, String> {
    match key {
        "viewer" => Ok(Role::Viewer),
        "operator" => Ok(Role::Operator),
        "admin" => Ok(Role::Admin),
        "owner" => Ok(Role::Owner),
        _ => Err("Unknown role in the authentication store.".into()),
    }
}

/// The bearer session must exist and belong to an owner. `issue_link` runs
/// this inside its issuing transaction, so a link is never recorded for a
/// session that was revoked or demoted in the meantime. The messages match
/// `AuthStore::require`, the session check the controller already uses.
fn require_owner_session(conn: &Connection, owner_token: &str) -> Result<(), String> {
    let exists: bool = conn
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM auth_sessions WHERE token_hash = ?1)",
            [token_hash(owner_token).as_slice()],
            |row| row.get(0),
        )
        .map_err(storage_error)?;
    if !exists {
        return Err("Missing or invalid session.".into());
    }
    let is_owner: bool = conn
        .query_row(
            "SELECT EXISTS (
                 SELECT 1 FROM auth_sessions AS s
                 JOIN auth_principals AS p ON p.id = s.principal_id
                 WHERE s.token_hash = ?1 AND p.role = 'owner'
             )",
            [token_hash(owner_token).as_slice()],
            |row| row.get(0),
        )
        .map_err(storage_error)?;
    if !is_owner {
        return Err(format!(
            "Insufficient role: {} required.",
            Role::Owner.key()
        ));
    }
    Ok(())
}

impl AuthStore {
    /// Issue a single-use link for `name`. `reset: false` invites a missing
    /// user to set a password under `role`; `reset: true` replaces the
    /// password of an existing user and keeps that user's role, so the `role`
    /// argument is ignored. Only an owner session can issue; the session is
    /// checked again inside the issuing transaction, and the target state is
    /// read under the same lock that records the link: an invite can never
    /// target a user that already exists and a reset can never target a user
    /// that is gone. A pending invite dies with the creation of an account
    /// for its name, and a pending reset dies with any role change of its
    /// target; see `ensure_schema`.
    pub fn issue_link(
        &self,
        owner_token: &str,
        name: &str,
        role: Role,
        reset: bool,
    ) -> Result<String, String> {
        self.require(owner_token, Role::Owner)?;
        if name.trim().is_empty() {
            return Err(BLANK_NAME.into());
        }
        // Two independent UUIDv4 values give the secret 244 random bits, the
        // same construction a bearer session token uses.
        let secret = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let expires_at = Utc::now() + LINK_TTL;
        let mut conn = self.conn();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage_error)?;
        // Re-verify the owner session inside the transaction, so the link is
        // never recorded for a session revoked or demoted in the meantime.
        require_owner_session(&tx, owner_token)?;
        let (kind, stored_role, bound_hash) = if reset {
            let Some((current_role, hash)) = tx
                .query_row(
                    "SELECT role, password_hash FROM auth_principals WHERE name = ?1",
                    [name],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
                .optional()
                .map_err(storage_error)?
            else {
                return Err(USER_GONE.into());
            };
            ("reset", current_role, Some(hash))
        } else {
            let exists: bool = tx
                .query_row(
                    "SELECT EXISTS (SELECT 1 FROM auth_principals WHERE name = ?1)",
                    [name],
                    |row| row.get(0),
                )
                .map_err(storage_error)?;
            if exists {
                return Err(USER_EXISTS.into());
            }
            ("invite", role.key().to_string(), None)
        };
        tx.execute(
            "DELETE FROM auth_links WHERE expires_at <= ?1",
            [Utc::now().to_rfc3339()],
        )
        .map_err(storage_error)?;
        tx.execute(
            "INSERT INTO auth_links
                 (token_hash, kind, target_name, role, expires_at, bound_hash, id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                token_hash(&secret).as_slice(),
                kind,
                name,
                stored_role,
                expires_at.to_rfc3339(),
                bound_hash,
                Uuid::new_v4().to_string(),
            ],
        )
        .map_err(storage_error)?;
        tx.commit().map_err(storage_error)?;
        // The link string carries the same expiry the row records; only the
        // row is authoritative when the link is redeemed.
        Ok(format!("{}.{}", expires_at.timestamp(), secret))
    }

    /// The links that can still be redeemed. Owner only.
    pub fn pending_links(&self, owner_token: &str) -> Result<Vec<PendingLink>, String> {
        let conn = self.conn();
        require_owner_session(&conn, owner_token)?;
        let mut stmt = conn
            .prepare(
                "SELECT id, kind, target_name, role, expires_at FROM auth_links
                 WHERE expires_at > ?1 ORDER BY expires_at, id",
            )
            .map_err(storage_error)?;
        let rows = stmt
            .query_map([Utc::now().to_rfc3339()], |row| {
                Ok(PendingLink {
                    id: row.get(0)?,
                    kind: row.get(1)?,
                    name: row.get(2)?,
                    role: row.get(3)?,
                    expires_at: row.get(4)?,
                })
            })
            .map_err(storage_error)?;
        rows.collect::<Result<_, _>>().map_err(storage_error)
    }

    /// Delete one pending link. Owner only. Returns its kind and target name.
    pub fn revoke_link(
        &self,
        owner_token: &str,
        id: &str,
    ) -> Result<Option<(String, String)>, String> {
        let conn = self.conn();
        require_owner_session(&conn, owner_token)?;
        conn.query_row(
            "DELETE FROM auth_links WHERE id = ?1 RETURNING kind, target_name",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(storage_error)
    }

    /// Redeem a link with the password the invitee or recovering user chose.
    /// An invalid or expired link is refused by a cheap lookup before the
    /// expensive Argon2 hashing; the transaction then rechecks the link,
    /// because it can be consumed or expire between the two steps. The link
    /// is consumed before the change, and both commit together or not at all,
    /// so a link can never take effect twice and a refused redemption leaves
    /// the link intact. An invite creates the missing user under the role
    /// fixed at issuance and fails when that name is no longer free. A reset
    /// replaces the password only while the account still carries the
    /// password hash and the role bound at issuance, never changes its role,
    /// and revokes every session of that account.
    /// Returns the kind of the link and the name of the account.
    pub fn redeem_link(&self, link: &str, password: &str) -> Result<(String, String), String> {
        if password.trim().is_empty() {
            return Err(BLANK_PASSWORD.into());
        }
        super::check_new_password(password)?;
        let (expiry_text, secret) = link
            .split_once('.')
            .ok_or_else(|| LINK_NOT_USABLE.to_string())?;
        if expiry_text.parse::<i64>().is_err() {
            return Err(LINK_NOT_USABLE.to_string());
        }
        // A cheap lookup first: an invalid or expired link must not reach the
        // expensive Argon2 hashing. The transaction still rechecks the link.
        let known = self
            .conn()
            .query_row(
                "SELECT expires_at FROM auth_links WHERE token_hash = ?1",
                [token_hash(secret).as_slice()],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(storage_error)?;
        match known {
            None => return Err(LINK_NOT_USABLE.into()),
            Some(expires_at) if expires_at <= Utc::now().to_rfc3339() => {
                return Err(LINK_EXPIRED.into());
            }
            Some(_) => {}
        }
        // Argon2 runs before the write lock, like every other password write.
        let hash = Argon2::default()
            .hash_password(password.as_bytes())
            .map_err(|_| "Could not hash the password.".to_string())?
            .to_string();
        let mut conn = self.conn();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage_error)?;
        let Some(row) = tx
            .query_row(
                "SELECT kind, target_name, role, expires_at, bound_hash
                 FROM auth_links WHERE token_hash = ?1",
                [token_hash(secret).as_slice()],
                read_link_row,
            )
            .optional()
            .map_err(storage_error)?
        else {
            return Err(LINK_NOT_USABLE.to_string());
        };
        // The stored expiry is the one that counts; the link string only
        // carries the same value for the caller.
        if row.expires_at <= Utc::now().to_rfc3339() {
            return Err(LINK_EXPIRED.to_string());
        }
        // Consume first, in the same transaction as the change: one link, one
        // effect. A refused change rolls the consumption back, and the create
        // trigger deletes the other invites for the name in the same step.
        if tx
            .execute(
                "DELETE FROM auth_links WHERE token_hash = ?1",
                [token_hash(secret).as_slice()],
            )
            .map_err(storage_error)?
            != 1
        {
            return Err(LINK_NOT_USABLE.into());
        }
        match row.kind.as_str() {
            "invite" => {
                let role = role_from_stored(&row.role)?;
                let inserted = tx
                    .query_row(
                        "INSERT INTO auth_principals (id, name, role, password_hash)
                         VALUES (?1, ?2, ?3, ?4)
                         ON CONFLICT (name) DO NOTHING
                         RETURNING id",
                        params![
                            Uuid::new_v4().to_string(),
                            &row.target_name,
                            role.key(),
                            hash
                        ],
                        |row| row.get::<_, String>(0),
                    )
                    .optional()
                    .map_err(storage_error)?;
                if inserted.is_none() {
                    return Err(USER_EXISTS.into());
                }
            }
            "reset" => {
                let bound = row.bound_hash.as_deref().ok_or(LINK_STALE)?;
                // The role recorded at issuance is a staleness guard: a role
                // change invalidates the link instead of letting a
                // pre-issued link ride past a privilege change.
                let Some(id) = tx
                    .query_row(
                        "UPDATE auth_principals SET password_hash = ?1
                         WHERE name = ?2 AND password_hash = ?3 AND role = ?4
                         RETURNING id",
                        params![hash, row.target_name, bound, row.role],
                        |row| row.get::<_, String>(0),
                    )
                    .optional()
                    .map_err(storage_error)?
                else {
                    return Err(LINK_STALE.into());
                };
                // A recovered account signs in again from the start.
                tx.execute("DELETE FROM auth_sessions WHERE principal_id = ?1", [&id])
                    .map_err(storage_error)?;
            }
            _ => return Err("The stored link has an unknown kind.".into()),
        }
        tx.commit().map_err(storage_error)?;
        Ok((row.kind, row.target_name))
    }
}

/// Account links change who can sign in, so each change goes into the
/// controller's journal. The auth store has no audit of its own. The entry
/// holds no secret.
impl Controller {
    fn journal_link(&self, action: &str, detail: serde_json::Value) {
        let written = self
            .journal
            .begin_intent(
                "account-links",
                "account-links",
                action,
                &detail.to_string(),
                "",
            )
            .and_then(|intent| self.journal.finish_intent(&intent.id, 0, "", ""));
        if let Err(error) = written {
            eprintln!("Could not record an account link change: {error}");
        }
    }

    fn link_actor(&self, token: &str) -> String {
        self.auth
            .session(token)
            .ok()
            .flatten()
            .map(|principal| principal.name)
            .unwrap_or_default()
    }

    pub fn issue_account_link(
        &self,
        owner_token: &str,
        name: &str,
        role: Role,
        reset: bool,
    ) -> Result<String, String> {
        let link = self.auth.issue_link(owner_token, name, role, reset)?;
        self.journal_link(
            "auth.link.issue",
            serde_json::json!({"actor":self.link_actor(owner_token),"name":name,
                "role":role.key(),"reset":reset}),
        );
        Ok(link)
    }

    pub fn redeem_account_link(&self, link: &str, password: &str) -> Result<(), String> {
        let (kind, name) = self.auth.redeem_link(link, password)?;
        self.journal_link(
            "auth.link.redeem",
            serde_json::json!({"name":name,"kind":kind}),
        );
        Ok(())
    }

    /// False when no pending link has this id.
    pub fn revoke_account_link(&self, owner_token: &str, id: &str) -> Result<bool, String> {
        let Some((kind, name)) = self.auth.revoke_link(owner_token, id)? else {
            return Ok(false);
        };
        self.journal_link(
            "auth.link.revoke",
            serde_json::json!({"actor":self.link_actor(owner_token),"name":name,"kind":kind}),
        );
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_table_without_ids_is_upgraded() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE auth_principals(name TEXT PRIMARY KEY, role TEXT);
             CREATE TABLE auth_links (token_hash BLOB PRIMARY KEY NOT NULL, kind TEXT NOT NULL,
                 target_name TEXT NOT NULL, role TEXT NOT NULL, expires_at TEXT NOT NULL,
                 bound_hash TEXT);
             INSERT INTO auth_links VALUES (x'01','invite','a','viewer','2999-01-01T00:00:00Z',NULL);
             INSERT INTO auth_links VALUES (x'02','invite','b','viewer','2999-01-01T00:00:00Z',NULL);",
        )
        .unwrap();
        ensure_schema(&db).unwrap();
        ensure_schema(&db).unwrap();
        let ids: i64 = db
            .query_row(
                "SELECT count(DISTINCT id) FROM auth_links WHERE id <> ''",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(ids, 2);
    }
    use crate::auth::Session;
    use sha2::{Digest, Sha256};
    use std::{fs, path::PathBuf};

    fn store() -> AuthStore {
        AuthStore::open_in_memory().unwrap()
    }

    fn owner_session(store: &AuthStore) -> Session {
        store
            .setup_owner("root", "owner password")
            .unwrap()
            .expect("a fresh store has no users and creates its first owner")
    }

    fn account(store: &AuthStore, name: &str, role: Role) -> Session {
        store.set_password(name, role, "example password").unwrap();
        store
            .authenticate(name, "example password")
            .unwrap()
            .expect("the account was created with its password")
    }

    #[test]
    fn an_owner_invite_creates_the_invited_user_when_redeemed() {
        let store = store();
        let root = owner_session(&store);

        let link = store
            .issue_link(&root.token, "alice", Role::Operator, false)
            .expect("an owner issues an invite");
        assert!(!link.is_empty());
        // The invited user does not exist before redemption.
        assert!(store
            .authenticate("alice", "the new password")
            .unwrap()
            .is_none());

        store
            .redeem_link(&link, "the new password")
            .expect("the invitee redeems with the password they chose");

        let session = store
            .authenticate("alice", "the new password")
            .unwrap()
            .expect("the invited user signs in with the new password");
        assert_eq!(session.principal.name, "alice");
        assert_eq!(session.principal.role, Role::Operator);
        assert!(store.authenticate("alice", "wrong").unwrap().is_none());
    }

    #[test]
    fn issuing_a_link_deletes_the_expired_ones() {
        let store = store();
        let root = owner_session(&store);
        store
            .issue_link(&root.token, "old", Role::Viewer, false)
            .unwrap();
        store
            .conn()
            .execute(
                "UPDATE auth_links SET expires_at='2000-01-01T00:00:00+00:00'",
                [],
            )
            .unwrap();
        store
            .issue_link(&root.token, "new", Role::Viewer, false)
            .unwrap();
        let rows: i64 = store
            .conn()
            .query_row("SELECT count(*) FROM auth_links", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 1);
    }

    #[test]
    fn only_an_owner_can_issue_links() {
        let store = store();
        let root = owner_session(&store);
        store
            .set_password("admin", Role::Admin, "example password")
            .unwrap();
        let admin = store
            .authenticate("admin", "example password")
            .unwrap()
            .unwrap();

        let insufficient = store
            .issue_link(&admin.token, "alice", Role::Viewer, false)
            .unwrap_err();
        assert!(insufficient.contains("Insufficient"));
        let missing = store
            .issue_link("not-a-session", "alice", Role::Viewer, false)
            .unwrap_err();
        assert!(missing.contains("session"));
        // A blank name is refused even for the owner, but the owner can issue.
        assert!(store
            .issue_link(&root.token, "  ", Role::Viewer, false)
            .is_err());
        store
            .issue_link(&root.token, "alice", Role::Viewer, false)
            .unwrap();
    }

    #[test]
    fn a_link_takes_effect_once_and_a_broken_link_never_does() {
        let store = store();
        let root = owner_session(&store);
        let link = store
            .issue_link(&root.token, "alice", Role::Operator, false)
            .unwrap();

        store.redeem_link(&link, "the new password").unwrap();
        assert!(store.redeem_link(&link, "another password").is_err());
        // The replay cannot change the password again.
        assert!(store
            .authenticate("alice", "the new password")
            .unwrap()
            .is_some());
        assert!(store
            .authenticate("alice", "another password")
            .unwrap()
            .is_none());

        // Broken link strings never take effect.
        for broken in ["", "no-dot", "1234567890", "9999999999.zzz"] {
            assert!(store.redeem_link(broken, "a long password").is_err());
        }

        // A rejected blank password leaves the link redeemable.
        let second = store
            .issue_link(&root.token, "bob", Role::Viewer, false)
            .unwrap();
        assert!(store.redeem_link(&second, "   ").is_err());
        store.redeem_link(&second, "bob password").unwrap();
    }

    #[test]
    fn the_link_secret_is_stored_hashed_and_redeems_after_a_reopen() {
        let file = TestDb(PathBuf::from(format!(
            "/arboretum/entropy-auth-links-{}.sqlite3",
            Uuid::new_v4()
        )));
        let link;
        {
            let store = AuthStore::open(&file.0).unwrap();
            let root = owner_session(&store);
            link = store
                .issue_link(&root.token, "alice", Role::Operator, false)
                .unwrap();
        }
        // The secret never reaches the file in the clear.
        let secret = link.split_once('.').unwrap().1;
        let raw = fs::read(&file.0).unwrap();
        assert!(!raw
            .windows(secret.len())
            .any(|bytes| bytes == secret.as_bytes()));
        // The stored value is the SHA-256 of the secret.
        {
            let db = Connection::open(&file.0).unwrap();
            let stored: Vec<u8> = db
                .query_row("SELECT token_hash FROM auth_links", [], |row| row.get(0))
                .unwrap();
            assert_eq!(stored, Sha256::digest(secret.as_bytes()).as_slice());
        }
        // A reopened store still redeems the link it issued.
        let reopened = AuthStore::open(&file.0).unwrap();
        reopened.redeem_link(&link, "the new password").unwrap();
        assert!(reopened
            .authenticate("alice", "the new password")
            .unwrap()
            .is_some());
    }

    #[test]
    fn a_reset_link_replaces_the_password_keeps_the_role_and_revokes_sessions() {
        let store = store();
        let root = owner_session(&store);
        let bob = account(&store, "bob", Role::Operator);
        let second = store
            .authenticate("bob", "example password")
            .unwrap()
            .unwrap();
        assert_ne!(bob.token, second.token);

        // The role argument is ignored for a reset: the role cannot change.
        let link = store
            .issue_link(&root.token, "bob", Role::Owner, true)
            .unwrap();
        store.redeem_link(&link, "bob new password").unwrap();

        // The role is untouched and only the new password works.
        let session = store
            .authenticate("bob", "bob new password")
            .unwrap()
            .unwrap();
        assert_eq!(session.principal.role, Role::Operator);
        assert!(store
            .authenticate("bob", "example password")
            .unwrap()
            .is_none());
        // Every session of the account is revoked.
        assert!(store.session(&bob.token).unwrap().is_none());
        assert!(store.session(&second.token).unwrap().is_none());
    }

    #[test]
    fn a_reset_link_cannot_target_a_stale_account() {
        let store = store();
        let root = owner_session(&store);

        // A password changed after issuance makes the link stale.
        store
            .set_password("carol", Role::Viewer, "first password")
            .unwrap();
        let link = store
            .issue_link(&root.token, "carol", Role::Viewer, true)
            .unwrap();
        store
            .set_password("carol", Role::Viewer, "second password")
            .unwrap();
        let stale = store.redeem_link(&link, "takeover password").unwrap_err();
        assert!(stale.contains("no longer valid"));
        // The changed password still works; the stale attempt changed nothing.
        assert!(store
            .authenticate("carol", "second password")
            .unwrap()
            .is_some());
        assert!(store
            .authenticate("carol", "takeover password")
            .unwrap()
            .is_none());

        // A removed user makes the link stale too.
        store
            .set_password("dave", Role::Viewer, "dave password")
            .unwrap();
        let link = store
            .issue_link(&root.token, "dave", Role::Viewer, true)
            .unwrap();
        store.remove_principal("dave").unwrap();
        assert!(store.redeem_link(&link, "takeover password").is_err());

        // Issuing a reset for a missing user is refused.
        let refused = store
            .issue_link(&root.token, "nobody", Role::Viewer, true)
            .unwrap_err();
        assert!(refused.contains("no longer exists"));
    }

    #[test]
    fn a_reset_link_is_stale_after_the_targets_role_changes() {
        let store = store();
        let root = owner_session(&store);
        store
            .set_password("bob", Role::Admin, "example password")
            .unwrap();
        let link = store
            .issue_link(&root.token, "bob", Role::Admin, true)
            .unwrap();

        // The owner demotes bob after issuing the link.
        store.set_role("bob", Role::Operator).unwrap();

        // The role change invalidated the link outright: it must not hand
        // bob a new password, and it must not touch his role. An
        // invalidated link reads as not valid, because its row is gone.
        let stale = store.redeem_link(&link, "takeover password").unwrap_err();
        assert!(stale.contains("not valid"));
        let session = store
            .authenticate("bob", "example password")
            .unwrap()
            .unwrap();
        assert_eq!(session.principal.role, Role::Operator);
        assert!(store
            .authenticate("bob", "takeover password")
            .unwrap()
            .is_none());
    }

    #[test]
    fn a_role_change_invalidates_reset_links_through_every_method() {
        let store = store();
        let root = owner_session(&store);

        // A demotion followed by a restore must not resurrect the link, even
        // though the role and password match its binding again.
        store
            .set_password("bob", Role::Admin, "example password")
            .unwrap();
        let link = store
            .issue_link(&root.token, "bob", Role::Admin, true)
            .unwrap();
        store.set_role("bob", Role::Operator).unwrap();
        store.set_role("bob", Role::Admin).unwrap();
        let refused = store.redeem_link(&link, "takeover password").unwrap_err();
        assert!(refused.contains("not valid"));
        let session = store
            .authenticate("bob", "example password")
            .unwrap()
            .unwrap();
        assert_eq!(session.principal.role, Role::Admin);
        assert!(store
            .authenticate("bob", "takeover password")
            .unwrap()
            .is_none());

        // The legacy upsert changes the role too: it invalidates as well.
        store
            .set_password("carol", Role::Viewer, "first password")
            .unwrap();
        let link = store
            .issue_link(&root.token, "carol", Role::Viewer, true)
            .unwrap();
        store
            .set_password("carol", Role::Admin, "second password")
            .unwrap();
        assert!(store.redeem_link(&link, "takeover password").is_err());
        let session = store
            .authenticate("carol", "second password")
            .unwrap()
            .unwrap();
        assert_eq!(session.principal.role, Role::Admin);
    }

    #[test]
    fn an_invite_cannot_recreate_a_removed_account() {
        let store = store();
        let root = owner_session(&store);

        // Two invites for the same missing name coexist until one is redeemed.
        let first = store
            .issue_link(&root.token, "alice", Role::Operator, false)
            .unwrap();
        let second = store
            .issue_link(&root.token, "alice", Role::Owner, false)
            .unwrap();

        // Redeeming one invite creates the account and must invalidate every
        // other invite for that name.
        store.redeem_link(&first, "alice password").unwrap();
        store.remove_principal("alice").unwrap();
        let refused = store.redeem_link(&second, "takeover password").unwrap_err();
        assert!(refused.contains("not valid"));
        assert!(store
            .authenticate("alice", "takeover password")
            .unwrap()
            .is_none());
        assert!(!store
            .principals()
            .unwrap()
            .iter()
            .any(|p| p.name == "alice"));

        // Ordinary password provisioning of a missing name invalidates its
        // live invites too.
        let direct = store
            .issue_link(&root.token, "bob", Role::Viewer, false)
            .unwrap();
        store
            .set_password("bob", Role::Viewer, "provisioned password")
            .unwrap();
        assert!(store.redeem_link(&direct, "bob password").is_err());
        assert!(store
            .authenticate("bob", "provisioned password")
            .unwrap()
            .is_some());
    }

    #[test]
    fn an_expired_link_cannot_be_redeemed() {
        let file = TestDb(PathBuf::from(format!(
            "/arboretum/entropy-auth-links-{}.sqlite3",
            Uuid::new_v4()
        )));
        let invite;
        let reset;
        {
            let store = AuthStore::open(&file.0).unwrap();
            let root = owner_session(&store);
            invite = store
                .issue_link(&root.token, "alice", Role::Operator, false)
                .unwrap();
            store
                .set_password("bob", Role::Operator, "example password")
                .unwrap();
            reset = store
                .issue_link(&root.token, "bob", Role::Operator, true)
                .unwrap();
        }
        // Push every link past its expiry behind the store's back.
        {
            let db = Connection::open(&file.0).unwrap();
            db.execute(
                "UPDATE auth_links SET expires_at = '2000-01-01T00:00:00+00:00'",
                [],
            )
            .unwrap();
        }
        let reopened = AuthStore::open(&file.0).unwrap();
        let expired = reopened
            .redeem_link(&invite, "the new password")
            .unwrap_err();
        assert!(expired.contains("expired"));
        assert!(reopened
            .authenticate("alice", "the new password")
            .unwrap()
            .is_none());
        let expired = reopened.redeem_link(&reset, "a long password").unwrap_err();
        assert!(expired.contains("expired"));
        // Bob still signs in with the original password.
        assert!(reopened
            .authenticate("bob", "example password")
            .unwrap()
            .is_some());
    }

    #[test]
    fn an_invite_is_only_for_a_missing_user() {
        let store = store();
        let root = owner_session(&store);

        // An existing user cannot be invited.
        store
            .set_password("alice", Role::Viewer, "example password")
            .unwrap();
        let refused = store
            .issue_link(&root.token, "alice", Role::Viewer, false)
            .unwrap_err();
        assert!(refused.contains("already exists"));

        // A user that appears between issuance and redemption blocks the invite.
        let link = store
            .issue_link(&root.token, "eve", Role::Operator, false)
            .unwrap();
        store
            .set_password("eve", Role::Admin, "eve password")
            .unwrap();
        assert!(store.redeem_link(&link, "eve new password").is_err());
        // Eve keeps the password and role given directly.
        let session = store.authenticate("eve", "eve password").unwrap().unwrap();
        assert_eq!(session.principal.role, Role::Admin);
        assert!(store
            .authenticate("eve", "eve new password")
            .unwrap()
            .is_none());
    }

    struct TestDb(PathBuf);

    impl Drop for TestDb {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }
}
