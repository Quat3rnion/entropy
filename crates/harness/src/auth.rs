//! Operator credentials and opaque sessions for a local controller.

pub mod links;
pub mod push;

use argon2::{
    password_hash::{Error as PasswordError, PasswordHasher, PasswordVerifier},
    Argon2,
};
use chrono::{DateTime, Utc};
use rusqlite::{params, types::Type, Connection, OptionalExtension, Row, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{path::Path, sync::OnceLock, time::Duration};
use uuid::Uuid;

pub(crate) const LAST_OWNER_DEMOTION: &str = "The last Owner cannot change to a lower role.";
/// The write needs an owner session because an owner exists.
pub(crate) const OWNER_EXISTS: &str = "An owner exists.";
pub(crate) const USER_EXISTS: &str = "A user with this name already exists.";
pub(crate) const USER_GONE: &str = "That user no longer exists; reload the user list.";
pub(crate) const ROLE_CHANGED: &str =
    "The role changed after this form loaded; reload the user list.";

/// A sign-in ends after this time without use.
const IDLE_SECONDS: i64 = 30 * 24 * 60 * 60;
/// A use is recorded at most this often.
const TOUCH_SECONDS: i64 = 10 * 60;
/// Applies to new passwords only. Stored passwords keep working.
const MIN_PASSWORD_CHARS: usize = 12;
pub(crate) const SHORT_PASSWORD: &str = "A new password must have at least 12 characters.";

pub(crate) fn check_new_password(password: &str) -> Result<(), String> {
    if password.chars().count() < MIN_PASSWORD_CHARS {
        return Err(SHORT_PASSWORD.into());
    }
    Ok(())
}

/// The hash that an unknown name is checked against, so that it costs the
/// same work as a known name.
fn unknown_name_hash() -> Result<&'static str, String> {
    static HASH: OnceLock<String> = OnceLock::new();
    if let Some(hash) = HASH.get() {
        return Ok(hash);
    }
    let hash = Argon2::default()
        .hash_password(b"no such user")
        .map_err(|_| "Could not hash the password.".to_string())?
        .to_string();
    Ok(HASH.get_or_init(|| hash))
}

/// Add the time of the last use. A session without one, such as from an
/// earlier release, starts its idle time now.
fn ensure_session_use(db: &Connection) -> Result<(), String> {
    let tx = rusqlite::Transaction::new_unchecked(db, TransactionBehavior::Immediate)
        .map_err(storage_error)?;
    let present = any(
        &tx,
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('auth_sessions')
                       WHERE name = 'last_used_at')",
    )?;
    if !present {
        tx.execute(
            "ALTER TABLE auth_sessions ADD COLUMN last_used_at INTEGER",
            [],
        )
        .map_err(storage_error)?;
    }
    tx.execute(
        "UPDATE auth_sessions SET last_used_at = ?1 WHERE last_used_at IS NULL",
        [Utc::now().timestamp()],
    )
    .map_err(storage_error)?;
    tx.commit().map_err(storage_error)
}

/// Optional precondition of a guarded password change. A stale form must not
/// overwrite a concurrent change: `Absent` refuses to overwrite an existing
/// user, `RoleUnchanged` refuses to touch a user that was deleted or whose
/// role moved away from the role it carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasswordPrecondition {
    /// Create only: the name must be free.
    Absent,
    /// Update only: the user must exist and its role must still equal the role sent.
    RoleUnchanged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Viewer,
    Operator,
    Admin,
    Owner,
}

impl Role {
    pub fn key(self) -> &'static str {
        match self {
            Self::Viewer => "viewer",
            Self::Operator => "operator",
            Self::Admin => "admin",
            Self::Owner => "owner",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Principal {
    pub id: String,
    pub name: String,
    pub role: Role,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub token: String,
    pub principal: Principal,
    pub created_at: DateTime<Utc>,
}

pub struct AuthStore {
    db: std::sync::Mutex<Connection>,
    /// The sessions of the start of this process and of its sign-ins since. A
    /// row that something else writes later is not one of them.
    known: std::sync::Mutex<std::collections::HashSet<[u8; 32]>>,
}

impl AuthStore {
    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.db
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn open(path: &Path) -> Result<Self, String> {
        Self::init(Connection::open(path).map_err(storage_error)?)
    }

    pub fn open_in_memory() -> Result<Self, String> {
        Self::init(Connection::open_in_memory().map_err(storage_error)?)
    }

    fn init(db: Connection) -> Result<Self, String> {
        db.busy_timeout(Duration::from_secs(5))
            .map_err(storage_error)?;
        db.execute_batch(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE IF NOT EXISTS auth_principals (
                 id TEXT PRIMARY KEY NOT NULL,
                 name TEXT UNIQUE NOT NULL,
                 role TEXT NOT NULL CHECK (role IN ('viewer', 'operator', 'admin', 'owner')),
                 password_hash TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS auth_sessions (
                 token_hash BLOB PRIMARY KEY NOT NULL,
                 principal_id TEXT NOT NULL REFERENCES auth_principals (id),
                 created_at TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS auth_settings (
                 key TEXT PRIMARY KEY NOT NULL,
                 value TEXT NOT NULL
             );",
        )
        .map_err(storage_error)?;
        ensure_session_use(&db)?;
        push::ensure_schema(&db)?;
        links::ensure_schema(&db)?;
        let known = db
            .prepare("SELECT token_hash FROM auth_sessions")
            .and_then(|mut rows| {
                rows.query_map([], |row| row.get::<_, [u8; 32]>(0))?
                    .collect::<Result<_, _>>()
            })
            .map_err(storage_error)?;
        Ok(Self {
            db: std::sync::Mutex::new(db),
            known: std::sync::Mutex::new(known),
        })
    }

    /// Create a principal or update the exact name, invalidating all prior sessions.
    /// Legacy unconditional upsert: it also writes the role.
    pub fn set_password(
        &self,
        name: &str,
        role: Role,
        password: &str,
    ) -> Result<Principal, String> {
        self.set_password_guarded(name, role, password, None)
    }

    /// Set a password under an optional precondition, in the same immediate
    /// transaction that enforces the owner policy. `None` keeps the legacy
    /// upsert; a precondition refuses a write the current state would revert.
    pub fn set_password_guarded(
        &self,
        name: &str,
        role: Role,
        password: &str,
        precondition: Option<PasswordPrecondition>,
    ) -> Result<Principal, String> {
        self.set_password_as(true, name, role, password, precondition)
    }

    /// As `set_password_guarded`. When `owner` is false the caller has no owner
    /// session, and the write is refused if an owner exists.
    pub(crate) fn set_password_as(
        &self,
        owner: bool,
        name: &str,
        role: Role,
        password: &str,
        precondition: Option<PasswordPrecondition>,
    ) -> Result<Principal, String> {
        self.write_password(name, role, password, precondition, |tx| {
            let exists = "SELECT EXISTS(SELECT 1 FROM auth_principals WHERE role = 'owner')";
            if !owner && any(tx, exists)? {
                return Err(OWNER_EXISTS.into());
            }
            Ok(())
        })
    }

    fn write_password(
        &self,
        name: &str,
        role: Role,
        password: &str,
        precondition: Option<PasswordPrecondition>,
        allowed: impl FnOnce(&Connection) -> Result<(), String>,
    ) -> Result<Principal, String> {
        if name.trim().is_empty() || password.trim().is_empty() {
            return Err("Name and password must not be blank.".into());
        }
        check_new_password(password)?;
        // Argon2 generates a random salt and includes it in the PHC string.
        let hash = Argon2::default()
            .hash_password(password.as_bytes())
            .map_err(|_| "Could not hash the password.".to_string())?
            .to_string();
        let mut conn = self.conn();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage_error)?;
        allowed(&tx)?;
        let principal = match precondition {
            Some(PasswordPrecondition::Absent) => tx
                .query_row(
                    "INSERT INTO auth_principals (id, name, role, password_hash)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT (name) DO NOTHING
                     RETURNING id, name, role",
                    params![Uuid::new_v4().to_string(), name, role.key(), hash],
                    read_principal,
                )
                .optional()
                .map_err(storage_error)?
                .ok_or_else(|| USER_EXISTS.to_string())?,
            Some(PasswordPrecondition::RoleUnchanged) => {
                let Some(current) = principal_by_name(&tx, name)? else {
                    return Err(USER_GONE.to_string());
                };
                if current.role != role {
                    return Err(ROLE_CHANGED.to_string());
                }
                tx.query_row(
                    "UPDATE auth_principals SET password_hash = ?1
                     WHERE id = ?2 AND role = ?3
                     RETURNING id, name, role",
                    params![hash, current.id, role.key()],
                    read_principal,
                )
                .optional()
                .map_err(storage_error)?
                .ok_or_else(|| ROLE_CHANGED.to_string())?
            }
            None => {
                if role != Role::Owner {
                    if let Some(principal) = principal_by_name(&tx, name)? {
                        check_demotion(&tx, principal.role, role)?;
                    }
                }
                tx.query_row(
                    "INSERT INTO auth_principals (id, name, role, password_hash)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT (name) DO UPDATE SET
                         role = excluded.role, password_hash = excluded.password_hash
                     RETURNING id, name, role",
                    params![Uuid::new_v4().to_string(), name, role.key(), hash],
                    read_principal,
                )
                .map_err(storage_error)?
            }
        };
        tx.execute(
            "DELETE FROM auth_sessions WHERE principal_id = ?1",
            [&principal.id],
        )
        .map_err(storage_error)?;
        tx.commit().map_err(storage_error)?;
        Ok(principal)
    }

    /// Change a role without replacing its password. Revoke sessions for a demotion.
    pub fn set_role(&self, name: &str, role: Role) -> Result<Option<Principal>, String> {
        let mut conn = self.conn();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage_error)?;
        let Some(mut principal) = principal_by_name(&tx, name)? else {
            return Ok(None);
        };
        check_demotion(&tx, principal.role, role)?;
        if role != principal.role {
            tx.execute(
                "UPDATE auth_principals SET role = ?1 WHERE id = ?2",
                params![role.key(), principal.id],
            )
            .map_err(storage_error)?;
            if role < principal.role {
                tx.execute(
                    "DELETE FROM auth_sessions WHERE principal_id = ?1",
                    [&principal.id],
                )
                .map_err(storage_error)?;
            }
            principal.role = role;
        }
        tx.commit().map_err(storage_error)?;
        Ok(Some(principal))
    }

    pub fn authenticate(&self, name: &str, password: &str) -> Result<Option<Session>, String> {
        let unknown = unknown_name_hash()?;
        let found = self
            .conn()
            .query_row(
                "SELECT id, name, role, password_hash FROM auth_principals WHERE name = ?1",
                [name],
                |row| Ok((read_principal(row)?, row.get::<_, String>(3)?)),
            )
            .optional()
            .map_err(storage_error)?;
        let stored = found.as_ref().map_or(unknown, |(_, hash)| hash.as_str());
        let verified = Argon2::default().verify_password(password.as_bytes(), stored);
        let Some((principal, hash)) = found else {
            return Ok(None);
        };
        match verified {
            Ok(()) => {}
            Err(PasswordError::PasswordInvalid) => return Ok(None),
            Err(_) => return Err("Could not verify the password hash.".into()),
        }
        let _ = self.prune_sessions();

        // Two independent UUIDv4 values give the bearer token 244 random bits.
        let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let created_at = Utc::now();
        // Do not issue a session if the credentials or role changed during verification.
        let inserted = self
            .conn()
            .execute(
                "INSERT INTO auth_sessions (token_hash, principal_id, created_at, last_used_at)
                 SELECT ?1, id, ?2, ?6 FROM auth_principals
                 WHERE id = ?3 AND password_hash = ?4 AND role = ?5",
                params![
                    token_hash(&token).as_slice(),
                    created_at.to_rfc3339(),
                    principal.id,
                    hash,
                    principal.role.key(),
                    created_at.timestamp()
                ],
            )
            .map_err(storage_error)?;
        if inserted == 1 {
            self.known
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(token_hash(&token));
        }
        Ok((inserted == 1).then_some(Session {
            token,
            principal,
            created_at,
        }))
    }

    /// The principal of a live session. The call counts as a use.
    pub fn session(&self, token: &str) -> Result<Option<Principal>, String> {
        let hash = token_hash(token);
        let conn = self.conn();
        let Some((principal, last_used)) = conn
            .query_row(
                "SELECT p.id, p.name, p.role, s.last_used_at
                 FROM auth_sessions AS s JOIN auth_principals AS p ON p.id = s.principal_id
                 WHERE s.token_hash = ?1",
                [hash.as_slice()],
                |row| Ok((read_principal(row)?, row.get::<_, Option<i64>>(3)?)),
            )
            .optional()
            .map_err(storage_error)?
        else {
            return Ok(None);
        };
        let now = Utc::now().timestamp();
        // These writes can fail, for example on a full disk. The operator then
        // needs the panel, so they do not decide the answer.
        if last_used.is_some_and(|used| used <= now - IDLE_SECONDS) {
            let _ = conn.execute(
                "DELETE FROM auth_sessions WHERE token_hash = ?1",
                [hash.as_slice()],
            );
            return Ok(None);
        }
        // Never record an earlier time: the clock can be wrong for a while.
        if last_used.is_none_or(|used| used < now - TOUCH_SECONDS) {
            let _ = conn.execute(
                "UPDATE auth_sessions SET last_used_at = ?2 WHERE token_hash = ?1",
                params![hash.as_slice(), now],
            );
        }
        Ok(Some(principal))
    }

    /// False for a session that no sign-in of this process made and that was
    /// not there when it started.
    pub(crate) fn known_session(&self, token: &str) -> bool {
        self.known
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains(&token_hash(token))
    }

    pub(crate) fn session_key(token: &str) -> [u8; 32] {
        token_hash(token)
    }

    /// The principal of a session that did not end. It does not count as a use.
    pub(crate) fn live_principal(&self, key: &[u8; 32]) -> Option<Principal> {
        self.conn()
            .query_row(
                "SELECT p.id, p.name, p.role FROM auth_sessions AS s
                 JOIN auth_principals AS p ON p.id = s.principal_id
                 WHERE s.token_hash = ?1
                   AND (s.last_used_at IS NULL OR s.last_used_at > ?2)",
                params![key.as_slice(), Utc::now().timestamp() - IDLE_SECONDS],
                read_principal,
            )
            .optional()
            .ok()
            .flatten()
    }

    /// Remove the sessions that ended without use, with their push
    /// registrations.
    pub(crate) fn prune_sessions(&self) -> Result<(), String> {
        self.conn()
            .execute(
                "DELETE FROM auth_sessions WHERE last_used_at <= ?1",
                [Utc::now().timestamp() - IDLE_SECONDS],
            )
            .map_err(storage_error)?;
        Ok(())
    }

    pub fn revoke(&self, token: &str) -> Result<(), String> {
        self.conn()
            .execute(
                "DELETE FROM auth_sessions WHERE token_hash = ?1",
                [token_hash(token).as_slice()],
            )
            .map_err(storage_error)?;
        Ok(())
    }

    /// Whether the operator switched sign-in on from the panel.
    pub fn required(&self) -> Result<bool, String> {
        Ok(self
            .conn()
            .query_row(
                "SELECT value FROM auth_settings WHERE key = 'required'",
                [],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(storage_error)?
            .as_deref()
            == Some("1"))
    }

    /// Switch sign-in on or off. Turning it on needs at least one owner, so
    /// the switch can never lock everyone out.
    pub fn set_required(&self, required: bool) -> Result<(), String> {
        if required && !self.has_owner()? {
            return Err("Create an owner before turning sign-in on.".into());
        }
        self.conn()
            .execute(
                "INSERT INTO auth_settings (key, value) VALUES ('required', ?1)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                [if required { "1" } else { "0" }],
            )
            .map_err(storage_error)?;
        Ok(())
    }

    pub fn has_users(&self) -> Result<bool, String> {
        self.conn()
            .query_row("SELECT COUNT(*) FROM auth_principals", [], |row| {
                row.get::<_, i64>(0)
            })
            .map(|count| count > 0)
            .map_err(storage_error)
    }

    pub fn has_owner(&self) -> Result<bool, String> {
        self.conn()
            .query_row(
                "SELECT COUNT(*) FROM auth_principals WHERE role = 'owner'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .map(|count| count > 0)
            .map_err(storage_error)
    }

    /// Every principal (id, name, role), by name. Never password data.
    pub fn principals(&self) -> Result<Vec<Principal>, String> {
        let conn = self.conn();
        let mut stmt = conn
            .prepare("SELECT id, name, role FROM auth_principals ORDER BY name")
            .map_err(storage_error)?;
        let rows = stmt.query_map([], read_principal).map_err(storage_error)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(storage_error)
    }

    /// Remove a principal and its sessions. The last owner cannot be removed.
    pub fn remove_principal(&self, name: &str) -> Result<bool, String> {
        let conn = self.conn();
        let tx = conn.unchecked_transaction().map_err(storage_error)?;
        let target: Option<(String, String)> = tx
            .query_row(
                "SELECT id, role FROM auth_principals WHERE name = ?1",
                [name],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(storage_error)?;
        let Some((id, role)) = target else {
            return Ok(false);
        };
        if role == "owner" {
            let owners: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM auth_principals WHERE role = 'owner'",
                    [],
                    |row| row.get(0),
                )
                .map_err(storage_error)?;
            if owners <= 1 {
                return Err("The last owner cannot be removed.".into());
            }
        }
        tx.execute("DELETE FROM auth_sessions WHERE principal_id = ?1", [&id])
            .map_err(storage_error)?;
        tx.execute("DELETE FROM auth_principals WHERE id = ?1", [&id])
            .map_err(storage_error)?;
        tx.commit().map_err(storage_error)?;
        Ok(true)
    }

    /// Create the first owner and sign it in. Refused once any user exists.
    pub fn setup_owner(&self, name: &str, password: &str) -> Result<Option<Session>, String> {
        // Refuse before the password costs any work.
        if self.has_users()? {
            return Ok(None);
        }
        let first = |tx: &Connection| {
            if any(tx, "SELECT EXISTS(SELECT 1 FROM auth_principals)")? {
                return Err(USER_EXISTS.to_string());
            }
            Ok(())
        };
        match self.write_password(name, Role::Owner, password, None, first) {
            Err(error) if error == USER_EXISTS => Ok(None),
            Err(error) => Err(error),
            Ok(_) => self.authenticate(name, password),
        }
    }

    pub fn require(&self, token: &str, minimum: Role) -> Result<Principal, String> {
        let principal = self
            .session(token)?
            .ok_or_else(|| "Missing or invalid session.".to_string())?;
        if principal.role < minimum {
            return Err(format!("Insufficient role: {} required.", minimum.key()));
        }
        Ok(principal)
    }
}

fn any(conn: &Connection, exists: &str) -> Result<bool, String> {
    conn.query_row(exists, [], |row| row.get(0))
        .map_err(storage_error)
}

fn principal_by_name(conn: &Connection, name: &str) -> Result<Option<Principal>, String> {
    conn.query_row(
        "SELECT id, name, role FROM auth_principals WHERE name = ?1",
        [name],
        read_principal,
    )
    .optional()
    .map_err(storage_error)
}

fn check_demotion(conn: &Connection, before: Role, after: Role) -> Result<(), String> {
    if before == Role::Owner && after < Role::Owner {
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM auth_principals WHERE role = 'owner'",
                [],
                |row| row.get(0),
            )
            .map_err(storage_error)?;
        if count <= 1 {
            return Err(LAST_OWNER_DEMOTION.into());
        }
    }
    Ok(())
}

fn read_principal(row: &Row<'_>) -> rusqlite::Result<Principal> {
    let role = match row.get_ref(2)?.as_str()? {
        "viewer" => Role::Viewer,
        "operator" => Role::Operator,
        "admin" => Role::Admin,
        "owner" => Role::Owner,
        _ => {
            return Err(rusqlite::Error::FromSqlConversionFailure(
                2,
                Type::Text,
                "Unknown role in the authentication store.".into(),
            ));
        }
    };
    Ok(Principal {
        id: row.get(0)?,
        name: row.get(1)?,
        role,
    })
}

fn token_hash(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

fn storage_error(error: rusqlite::Error) -> String {
    format!("Authentication storage error: {error}")
}
