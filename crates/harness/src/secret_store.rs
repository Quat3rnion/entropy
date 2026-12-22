//! Encrypt inline credentials with an environment key or a private state file.
//! Keep the state directory writable only by the controller and trusted operators.
//! Anyone who can read both the key and the records can decrypt the credentials.

#[cfg(unix)]
use std::fs::Permissions;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
#[cfg(target_os = "android")]
use std::os::unix::fs::FileExt;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use aes_gcm::aead::{Aead, Generate, Nonce, Tag};
use aes_gcm::{Aes256Gcm, Key, KeyInit};
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use base64::Engine;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const ALGORITHM: &str = "AES-256-GCM";
const KEY_LEN: usize = 32;
#[cfg(unix)]
const KEY_MODE: u32 = 0o600;
/// Upper bound for a Windows key file: the DPAPI blob of a 32-byte key is a
/// few hundred bytes, so anything larger is not a key file we wrote.
#[cfg(windows)]
const MAX_KEY_FILE_BYTES: u64 = 16 * 1024;
pub(crate) const MAX_NAMED_SECRET_BYTES: usize = 32_768;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EncryptedSecret {
    pub algorithm: String,
    pub nonce: String,
    pub ciphertext: String,
}

/// One stored MCP credential binding row. The secret stays encrypted until
/// the delivery path decrypts it explicitly; status views never read it.
#[derive(Clone, Debug)]
pub struct McpBindingRow {
    pub server_id: String,
    pub scope: String,
    pub endpoint: String,
    pub header: String,
    pub encrypted: EncryptedSecret,
    pub state: String,
    pub created_at: String,
    pub updated_at: String,
}

/// One stored legacy secret binding row. The secret stays encrypted until
/// the exact consumer resolves it; status views never read it.
#[derive(Clone, Debug)]
pub struct LegacyBindingRow {
    pub consumer: String,
    pub identity: String,
    pub encrypted: EncryptedSecret,
    pub state: String,
    pub created_at: String,
    pub updated_at: String,
}

pub struct SecretStore {
    cipher: Aes256Gcm,
    external_key: bool,
    named: PathBuf,
}

impl SecretStore {
    pub fn open(dir: &Path) -> Result<Self, String> {
        let (key, external_key) = match std::env::var("ENTROPY_SECRET_KEY") {
            Ok(value) => (decode_env_key(&value)?, true),
            Err(std::env::VarError::NotPresent) => (
                open_key_file(dir).map_err(|err| format!("Cannot load secret.key: {err}"))?,
                false,
            ),
            Err(std::env::VarError::NotUnicode(_)) => {
                return Err("ENTROPY_SECRET_KEY must be hex or Base64".into());
            }
        };
        Ok(Self {
            cipher: Aes256Gcm::new(&key),
            external_key,
            named: dir.join("secrets.db"),
        })
    }

    pub(crate) fn external_key(&self) -> bool {
        self.external_key
    }

    #[cfg(test)]
    pub(crate) fn fixture_external(dir: &Path) -> Self {
        Self {
            cipher: Aes256Gcm::new_from_slice(&[0x42; KEY_LEN]).unwrap(),
            external_key: true,
            named: dir.join("secrets.db"),
        }
    }

    fn named_connection(&self) -> Result<rusqlite::Connection, String> {
        let conn = rusqlite::Connection::open(&self.named).map_err(|e| e.to_string())?;
        conn.busy_timeout(std::time::Duration::from_secs(5))
            .map_err(|e| e.to_string())?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS secrets (
                project TEXT NOT NULL, name TEXT NOT NULL, encrypted TEXT NOT NULL,
                PRIMARY KEY(project, name)
            );
            CREATE TABLE IF NOT EXISTS mcp_bindings (
                server_id TEXT PRIMARY KEY NOT NULL,
                scope TEXT NOT NULL,
                endpoint TEXT NOT NULL,
                header TEXT NOT NULL,
                encrypted TEXT NOT NULL,
                state TEXT NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS messaging_bindings (
                platform TEXT NOT NULL, field TEXT NOT NULL, destination TEXT NOT NULL,
                PRIMARY KEY(platform, field)
            );
            CREATE TABLE IF NOT EXISTS legacy_bindings (
                consumer TEXT PRIMARY KEY NOT NULL,
                identity TEXT NOT NULL,
                encrypted TEXT NOT NULL,
                state TEXT NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );",
        )
        .map_err(|e| e.to_string())?;
        Ok(conn)
    }

    pub(crate) fn save_named(&self, project: &str, name: &str, value: &str) -> Result<(), String> {
        if value.is_empty() || value.contains('\0') || value.len() > MAX_NAMED_SECRET_BYTES {
            return Err("secret must be nonempty, at most 32768 bytes, and contain no NUL".into());
        }
        let encrypted = serde_json::to_string(&self.encrypt(value)?).map_err(|e| e.to_string())?;
        self.named_connection()?
            .execute(
                "INSERT INTO secrets (project, name, encrypted) VALUES (?1, ?2, ?3)
             ON CONFLICT(project, name) DO UPDATE SET encrypted=excluded.encrypted",
                rusqlite::params![project, name, encrypted],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub(crate) fn remove_named(&self, project: &str, name: &str) -> Result<(), String> {
        self.named_connection()?
            .execute(
                "DELETE FROM secrets WHERE project=?1 AND name=?2",
                rusqlite::params![project, name],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn resolve_named(&self, project: &str, name: &str) -> Result<String, String> {
        let encrypted: String = self
            .named_connection()?
            .query_row(
                "SELECT encrypted FROM secrets WHERE project=?1 AND name=?2",
                rusqlite::params![project, name],
                |row| row.get(0),
            )
            .map_err(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => {
                    format!("no stored secret named {name} in this project")
                }
                _ => e.to_string(),
            })?;
        self.decrypt(&serde_json::from_str(&encrypted).map_err(|e| e.to_string())?)
    }

    /// Return a snapshot of values for server-side redaction only.
    pub(crate) fn redaction_values(&self) -> Result<Vec<String>, String> {
        let db = self.named_connection()?;
        let mut stmt = db
            .prepare("SELECT encrypted FROM secrets")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        let mut values = rows
            .map(|row| {
                let encrypted = row.map_err(|e| e.to_string())?;
                self.decrypt(&serde_json::from_str(&encrypted).map_err(|e| e.to_string())?)
            })
            .collect::<Result<Vec<_>, String>>()?;
        // Active MCP credential bindings redact like named secrets; removed
        // tombstones deliver nothing and stay out of the snapshot.
        let mut stmt = db
            .prepare("SELECT encrypted FROM mcp_bindings WHERE state='active'")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        let bound = rows
            .map(|row| {
                let encrypted = row.map_err(|e| e.to_string())?;
                self.decrypt(&serde_json::from_str(&encrypted).map_err(|e| e.to_string())?)
            })
            .collect::<Result<Vec<_>, String>>()?;
        values.extend(bound);
        // Active legacy secret bindings redact the same way; a tombstone stops
        // delivery and stays out of the snapshot.
        let mut stmt = db
            .prepare("SELECT encrypted FROM legacy_bindings WHERE state='active'")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        let bound = rows
            .map(|row| {
                let encrypted = row.map_err(|e| e.to_string())?;
                self.decrypt(&serde_json::from_str(&encrypted).map_err(|e| e.to_string())?)
            })
            .collect::<Result<Vec<_>, String>>()?;
        values.extend(bound);
        Ok(values)
    }

    /// Inspect known project credentials without exposing them to inference.
    /// Decline instead of checking only a subset when either limit is reached.
    pub(crate) fn review_redaction_values(&self, project: &str) -> Result<Vec<String>, String> {
        const MAX_COUNT: i64 = 64;
        const MAX_TOTAL_BYTES: usize = 256 * 1024;
        // AES-GCM ciphertext and Base64 expansion plus the small JSON header.
        const MAX_ROW_BYTES: usize = (MAX_NAMED_SECRET_BYTES + 16).div_ceil(3) * 4 + 512;
        let db = self.named_connection()?;
        let mut stmt = db
            .prepare(
                "SELECT CASE WHEN length(CAST(encrypted AS BLOB)) <= ?2 THEN encrypted END
                 FROM secrets WHERE project=?1 LIMIT ?3",
            )
            .map_err(|e| e.to_string())?;
        let mut rows = stmt
            .query(rusqlite::params![
                project,
                MAX_ROW_BYTES as i64,
                MAX_COUNT + 1
            ])
            .map_err(|e| e.to_string())?;
        let mut values = Vec::new();
        let mut bytes = 0;
        let limit = || "The project credentials exceed the review inspection limit.".to_string();
        while let Some(row) = rows.next().map_err(|e| e.to_string())? {
            if values.len() >= MAX_COUNT as usize {
                return Err(limit());
            }
            let raw: Option<String> = row.get(0).map_err(|e| e.to_string())?;
            let raw = raw.ok_or_else(limit)?;
            let value = self.decrypt(&serde_json::from_str(&raw).map_err(|e| e.to_string())?)?;
            bytes += value.len();
            if bytes > MAX_TOTAL_BYTES {
                return Err(limit());
            }
            values.push(value);
        }
        Ok(values)
    }

    pub(crate) fn resolve_for_profile(
        &self,
        project: &str,
        name: &str,
        profile: Option<&crate::profiles::Profile>,
    ) -> Result<String, String> {
        if profile.is_some_and(|profile| !profile.allows_secret(project, name)) {
            return Err("This secret reference is not granted to the active profile.".into());
        }
        self.resolve_named(project, name)
    }

    pub(crate) fn named_refs(&self, project: &str) -> Result<Vec<String>, String> {
        let db = self.named_connection()?;
        let mut stmt = db
            .prepare("SELECT name FROM secrets WHERE project=?1 ORDER BY name")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([project], |row| row.get(0))
            .map_err(|e| e.to_string())?;
        rows.collect::<rusqlite::Result<_>>()
            .map_err(|e| e.to_string())
    }

    /// Read one stored MCP binding row without decrypting its secret.
    pub(crate) fn mcp_binding(&self, server_id: &str) -> Result<Option<McpBindingRow>, String> {
        let db = self.named_connection()?;
        let found = db
            .query_row(
                "SELECT server_id, scope, endpoint, header, encrypted, state, created_at, \
                 updated_at
                 FROM mcp_bindings WHERE server_id=?1",
                [server_id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, String>(6)?,
                        row.get::<_, String>(7)?,
                    ))
                },
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let Some((server_id, scope, endpoint, header, encrypted, state, created_at, updated_at)) =
            found
        else {
            return Ok(None);
        };
        let encrypted: EncryptedSecret =
            serde_json::from_str(&encrypted).map_err(|e| e.to_string())?;
        Ok(Some(McpBindingRow {
            server_id,
            scope,
            endpoint,
            header,
            encrypted,
            state,
            created_at,
            updated_at,
        }))
    }

    /// Write the binding row for one MCP server and encrypt the value with
    /// the same rules as named secrets. This is the only write path: set and
    /// rotate share it, so a rotation can never change the trust identity.
    pub(crate) fn mcp_binding_write(
        &self,
        server_id: &str,
        scope: &str,
        endpoint: &str,
        header: &str,
        state: &str,
        value: &str,
        created_at: &str,
        updated_at: &str,
    ) -> Result<(), String> {
        if value.is_empty() || value.contains('\0') || value.len() > MAX_NAMED_SECRET_BYTES {
            return Err("secret must be nonempty, at most 32768 bytes, and contain no NUL".into());
        }
        let encrypted = serde_json::to_string(&self.encrypt(value)?).map_err(|e| e.to_string())?;
        self.named_connection()?
            .execute(
                "INSERT INTO mcp_bindings
                    (server_id, scope, endpoint, header, encrypted, state, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(server_id) DO UPDATE SET scope=excluded.scope,
                    endpoint=excluded.endpoint, header=excluded.header,
                    encrypted=excluded.encrypted, state=excluded.state,
                    created_at=excluded.created_at, updated_at=excluded.updated_at",
                rusqlite::params![
                    server_id, scope, endpoint, header, encrypted, state, created_at, updated_at
                ],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Mark a binding row with a new state (a removal leaves a tombstone).
    pub(crate) fn mcp_binding_set_state(
        &self,
        server_id: &str,
        state: &str,
        updated_at: &str,
    ) -> Result<(), String> {
        self.named_connection()?
            .execute(
                "UPDATE mcp_bindings SET state=?2, updated_at=?3 WHERE server_id=?1",
                rusqlite::params![server_id, state, updated_at],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// The canonical destination a messaging credential was bound to when it
    /// was stored, without decrypting the credential itself. `None` means the
    /// credential carries no binding yet and is only bound when a connection
    /// is approved.
    pub(crate) fn messaging_binding(
        &self,
        platform: &str,
        field: &str,
    ) -> Result<Option<String>, String> {
        self.named_connection()?
            .query_row(
                "SELECT destination FROM messaging_bindings WHERE platform=?1 AND field=?2",
                rusqlite::params![platform, field],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())
    }

    /// Record the approved destination of one messaging credential. The value
    /// itself stays a named secret; this row is binding metadata only.
    pub(crate) fn messaging_binding_write(
        &self,
        platform: &str,
        field: &str,
        destination: &str,
    ) -> Result<(), String> {
        self.named_connection()?
            .execute(
                "INSERT INTO messaging_bindings (platform, field, destination) VALUES (?1, ?2, ?3)
             ON CONFLICT(platform, field) DO UPDATE SET destination=excluded.destination",
                rusqlite::params![platform, field, destination],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Read one stored legacy secret binding row without decrypting it.
    pub(crate) fn legacy_binding(
        &self,
        consumer: &str,
    ) -> Result<Option<LegacyBindingRow>, String> {
        let db = self.named_connection()?;
        let found = db
            .query_row(
                "SELECT consumer, identity, encrypted, state, created_at, updated_at
                 FROM legacy_bindings WHERE consumer=?1",
                [consumer],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                    ))
                },
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let Some((consumer, identity, encrypted, state, created_at, updated_at)) = found else {
            return Ok(None);
        };
        let encrypted: EncryptedSecret =
            serde_json::from_str(&encrypted).map_err(|e| e.to_string())?;
        Ok(Some(LegacyBindingRow {
            consumer,
            identity,
            encrypted,
            state,
            created_at,
            updated_at,
        }))
    }

    /// Write the binding row for one exact consumer and encrypt the value with
    /// the same rules as named secrets. This is the only write path: set and
    /// rotate share it, so a rotation can never change the stored identity.
    pub(crate) fn legacy_binding_write(
        &self,
        consumer: &str,
        identity: &str,
        state: &str,
        value: &str,
        created_at: &str,
        updated_at: &str,
    ) -> Result<(), String> {
        if value.is_empty() || value.contains('\0') || value.len() > MAX_NAMED_SECRET_BYTES {
            return Err("secret must be nonempty, at most 32768 bytes, and contain no NUL".into());
        }
        let encrypted = serde_json::to_string(&self.encrypt(value)?).map_err(|e| e.to_string())?;
        self.named_connection()?
            .execute(
                "INSERT INTO legacy_bindings
                    (consumer, identity, encrypted, state, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(consumer) DO UPDATE SET identity=excluded.identity,
                    encrypted=excluded.encrypted, state=excluded.state,
                    created_at=excluded.created_at, updated_at=excluded.updated_at",
                rusqlite::params![consumer, identity, encrypted, state, created_at, updated_at],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub(crate) fn messaging_binding_remove(
        &self,
        platform: &str,
        field: &str,
    ) -> Result<(), String> {
        self.named_connection()?
            .execute(
                "DELETE FROM messaging_bindings WHERE platform=?1 AND field=?2",
                rusqlite::params![platform, field],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Mark a legacy binding row with a new state (a removal leaves a
    /// tombstone so the consumer stops instead of falling back to the host).
    pub(crate) fn legacy_binding_set_state(
        &self,
        consumer: &str,
        state: &str,
        updated_at: &str,
    ) -> Result<(), String> {
        self.named_connection()?
            .execute(
                "UPDATE legacy_bindings SET state=?2, updated_at=?3 WHERE consumer=?1",
                rusqlite::params![consumer, state, updated_at],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn encrypt(&self, plaintext: &str) -> Result<EncryptedSecret, String> {
        let nonce = Nonce::<Aes256Gcm>::try_generate()
            .map_err(|_| "Cannot generate a random secret nonce")?;
        let ciphertext = self
            .cipher
            .encrypt(&nonce, plaintext.as_bytes())
            .map_err(|_| "Cannot encrypt secret")?;
        Ok(EncryptedSecret {
            algorithm: ALGORITHM.into(),
            nonce: encode_hex(&nonce),
            ciphertext: encode_hex(&ciphertext),
        })
    }

    pub fn decrypt(&self, secret: &EncryptedSecret) -> Result<String, String> {
        if secret.algorithm != ALGORITHM {
            return Err("Unsupported secret encryption algorithm".into());
        }
        let nonce = decode_hex(&secret.nonce).ok_or("Secret nonce is not valid hex")?;
        let nonce = <&Nonce<Aes256Gcm>>::try_from(nonce.as_slice())
            .map_err(|_| "Secret nonce must be 12 bytes")?;
        let ciphertext =
            decode_hex(&secret.ciphertext).ok_or("Secret ciphertext is not valid hex")?;
        if ciphertext.len() < Tag::<Aes256Gcm>::default().len() {
            return Err("Secret ciphertext is too short for an authentication tag".into());
        }
        let plaintext = self
            .cipher
            .decrypt(nonce, ciphertext.as_slice())
            .map_err(|_| "Secret authentication failed")?;
        String::from_utf8(plaintext).map_err(|_| "Decrypted secret is not valid UTF-8".into())
    }

    pub fn redact(value: &str) -> String {
        match value.char_indices().rev().nth(3) {
            Some((index, _)) if index > 0 => format!("****{}", &value[index..]),
            _ => "****".into(),
        }
    }
}

fn decode_env_key(value: &str) -> Result<Key<Aes256Gcm>, String> {
    let bytes = match value.len() {
        64 => decode_hex(value),
        44 => STANDARD.decode(value).ok(),
        43 => STANDARD_NO_PAD.decode(value).ok(),
        _ => None,
    };
    bytes
        .and_then(|bytes| Key::<Aes256Gcm>::try_from(bytes.as_slice()).ok())
        .ok_or_else(|| "ENTROPY_SECRET_KEY must encode exactly 32 bytes as hex or Base64".into())
}

fn open_key_file(dir: &Path) -> io::Result<Key<Aes256Gcm>> {
    #[cfg(target_os = "android")]
    let _lock = {
        // Android SELinux can prohibit hard links, even inside writable
        // storage. Serialize all opens so staging can be published by rename.
        crate::owner_only::create_dir(dir, true)?;
        let lock_path = dir.join("secret.lock");
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(false);
        let lock = crate::owner_only::open_private(&lock_path, &mut options)?;
        lock.lock()?;
        lock
    };
    let path = dir.join("secret.key");
    #[cfg(not(windows))]
    let key = match read_key_file(&path) {
        Ok(key) => key,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            crate::owner_only::create_dir(dir, true)?;
            create_key_file(dir, &path)?;
            read_key_file(&path)?
        }
        Err(err) => return Err(err),
    };
    // On Windows the read also reports whether the key is still a pre-W5
    // plaintext key, so the upgrade needs no second read of the file.
    #[cfg(windows)]
    let (key, plain) = match read_key_file(&path) {
        Ok(found) => found,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            crate::owner_only::create_dir(dir, true)?;
            create_key_file(dir, &path)?;
            read_key_file(&path)?
        }
        Err(err) => return Err(err),
    };
    // A pre-W5 plaintext key is re-wrapped in place; a failed upgrade must
    // not stop the controller, which already holds the key in memory.
    #[cfg(windows)]
    if plain {
        upgrade_plain_key_file(dir, &path, key.as_slice());
    }
    // FlushFileBuffers fails on Windows directory handles, and the file-level
    // syncs in the write path already made the key durable. Elsewhere, an
    // opener that sees a just-published key must also wait for the directory
    // sync.
    #[cfg(not(windows))]
    File::open(dir)?.sync_all()?;
    Ok(key)
}

#[cfg(not(windows))]
fn read_key_file(path: &Path) -> io::Result<Key<Aes256Gcm>> {
    let metadata = fs::symlink_metadata(path)?;
    #[cfg(unix)]
    let private = metadata.permissions().mode() & 0o777 == KEY_MODE;
    if !metadata.is_file() || !private {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "secret.key must be a regular file with mode 0600",
        ));
    }
    let mut bytes = Vec::with_capacity(KEY_LEN + 1);
    File::open(path)?
        .take((KEY_LEN + 1) as u64)
        .read_to_end(&mut bytes)?;
    Key::<Aes256Gcm>::try_from(bytes.as_slice())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "secret.key must be 32 bytes"))
}

/// Read `secret.key`, sealed or plain. The second element says the file is a
/// pre-W5 plaintext key the caller should upgrade; the tag, not the length,
/// decides which form the file holds, and the parse rejects anything that is
/// not an exact 32-byte key.
#[cfg(windows)]
fn read_key_file(path: &Path) -> io::Result<(Key<Aes256Gcm>, bool)> {
    let metadata = fs::symlink_metadata(path)?;
    let private = crate::owner_only::is_owner_only(path).unwrap_or(false);
    if !metadata.is_file() || !private {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "secret.key must be a regular file with mode 0600",
        ));
    }
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_KEY_FILE_BYTES)
        .read_to_end(&mut bytes)?;
    if let Some(body) = bytes.strip_prefix(crate::dpapi::KEY_FILE_TAG) {
        let key = crate::dpapi::unprotect(body).map_err(|err| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("secret.key DPAPI blob cannot be opened: {err}"),
            )
        })?;
        let key = Key::<Aes256Gcm>::try_from(key.as_slice()).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "the secret.key DPAPI blob must hold 32 bytes",
            )
        })?;
        Ok((key, false))
    } else {
        let key = Key::<Aes256Gcm>::try_from(bytes.as_slice()).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidData, "secret.key must be 32 bytes")
        })?;
        Ok((key, true))
    }
}

fn create_key_file(dir: &Path, path: &Path) -> io::Result<()> {
    let key = Key::<Aes256Gcm>::try_generate()
        .map_err(|_| io::Error::other("Cannot generate a random encryption key"))?;
    write_key_file(dir, path, key.as_slice())
}

/// The bytes `secret.key` holds: the raw key on Unix, a tagged DPAPI blob on
/// Windows, sealed for the current user.
#[cfg(not(windows))]
fn key_file_payload(key: &[u8]) -> io::Result<Vec<u8>> {
    Ok(key.to_vec())
}

#[cfg(windows)]
fn key_file_payload(key: &[u8]) -> io::Result<Vec<u8>> {
    crate::dpapi::wrap(key)
}

/// Publish `key` at `path` through a private staging file. A concurrent
/// opener's key wins: the hard link fails with AlreadyExists and the staging
/// file is dropped, so two racing generators cannot split the state.
fn write_key_file(dir: &Path, path: &Path, key: &[u8]) -> io::Result<()> {
    let payload = key_file_payload(key)?;
    let staging = dir.join(format!(".secret.key.{}", Uuid::new_v4()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    let mut file = crate::owner_only::create_private(&staging, &mut options)?;
    let result = (|| {
        #[cfg(unix)]
        file.set_permissions(Permissions::from_mode(KEY_MODE))?;
        file.write_all(&payload)?;
        file.sync_all()?;
        // Publish a complete key without overwriting a concurrent opener's key.
        #[cfg(not(target_os = "android"))]
        let published = match fs::hard_link(&staging, path) {
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            other => other,
        };
        #[cfg(target_os = "android")]
        let published = fs::rename(&staging, path);
        published
    })();
    let cleanup = match fs::remove_file(staging) {
        Err(err) if cfg!(target_os = "android") && err.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    };
    result.and(cleanup)
}

/// Replace a pre-W5 plaintext `secret.key` with the tagged DPAPI blob of the
/// same key. The key bytes are the ones the read already parsed, so there is
/// no second unbounded read of the file. Before renaming, the target is
/// re-checked to still hold exactly those bytes: a key changed under us
/// belongs to whoever changed it and is left alone. A failure is surfaced on
/// stderr and the plaintext key keeps working; the next open retries.
#[cfg(windows)]
fn upgrade_plain_key_file(dir: &Path, path: &Path, key: &[u8]) {
    let payload = match crate::dpapi::wrap(key) {
        Ok(payload) => payload,
        Err(err) => {
            eprintln!("Cannot DPAPI-protect secret.key: {err}");
            return;
        }
    };
    let staging = dir.join(format!(".secret.key.{}", Uuid::new_v4()));
    let outcome = (|| -> io::Result<bool> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        let mut file = crate::owner_only::create_private(&staging, &mut options)?;
        file.write_all(&payload)?;
        file.sync_all()?;
        drop(file);
        let mut current = Vec::new();
        File::open(path)?
            .take((KEY_LEN + 1) as u64)
            .read_to_end(&mut current)?;
        if current != key {
            return Ok(false);
        }
        // Rename replaces the plaintext key atomically; a concurrent opener
        // reads whichever blob is in place.
        fs::rename(&staging, path)?;
        Ok(true)
    })();
    match outcome {
        Ok(true) => {}
        Ok(false) => {
            let _ = fs::remove_file(staging);
        }
        Err(err) => {
            let _ = fs::remove_file(&staging);
            eprintln!("Cannot DPAPI-protect secret.key; keeping the plaintext key: {err}");
        }
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8] = b"0123456789abcdef";
    let mut value = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        value.push(char::from(HEX[usize::from(byte >> 4)]));
        value.push(char::from(HEX[usize::from(byte & 0xf)]));
    }
    value
}

fn decode_hex(value: &str) -> Option<Vec<u8>> {
    let pairs = value.as_bytes().chunks_exact(2);
    if !pairs.remainder().is_empty() {
        return None;
    }
    pairs
        .map(|pair| {
            let hi = char::from(pair[0]).to_digit(16)?;
            let lo = char::from(pair[1]).to_digit(16)?;
            Some(((hi << 4) | lo) as u8)
        })
        .collect()
}
