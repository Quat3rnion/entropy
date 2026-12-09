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
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const ALGORITHM: &str = "AES-256-GCM";
const KEY_LEN: usize = 32;
#[cfg(unix)]
const KEY_MODE: u32 = 0o600;
pub(crate) const MAX_NAMED_SECRET_BYTES: usize = 32_768;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EncryptedSecret {
    pub algorithm: String,
    pub nonce: String,
    pub ciphertext: String,
}

pub struct SecretStore {
    cipher: Aes256Gcm,
    named: PathBuf,
}

impl SecretStore {
    pub fn open(dir: &Path) -> Result<Self, String> {
        let key = match std::env::var("ENTROPY_SECRET_KEY") {
            Ok(value) => decode_env_key(&value)?,
            Err(std::env::VarError::NotPresent) => {
                open_key_file(dir).map_err(|err| format!("Cannot load secret.key: {err}"))?
            }
            Err(std::env::VarError::NotUnicode(_)) => {
                return Err("ENTROPY_SECRET_KEY must be hex or Base64".into());
            }
        };
        Ok(Self {
            cipher: Aes256Gcm::new(&key),
            named: dir.join("secrets.db"),
        })
    }

    fn named_connection(&self) -> Result<rusqlite::Connection, String> {
        let conn = rusqlite::Connection::open(&self.named).map_err(|e| e.to_string())?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS secrets (
                project TEXT NOT NULL, name TEXT NOT NULL, encrypted TEXT NOT NULL,
                PRIMARY KEY(project, name)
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
        rows.map(|row| {
            let encrypted = row.map_err(|e| e.to_string())?;
            self.decrypt(&serde_json::from_str(&encrypted).map_err(|e| e.to_string())?)
        })
        .collect()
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
    let key = match read_key_file(&path) {
        Ok(key) => key,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            crate::owner_only::create_dir(dir, true)?;
            create_key_file(dir, &path)?;
            read_key_file(&path)?
        }
        Err(err) => return Err(err),
    };
    // An opener that sees a just-published key must also wait for the directory sync.
    File::open(dir)?.sync_all()?;
    Ok(key)
}

fn read_key_file(path: &Path) -> io::Result<Key<Aes256Gcm>> {
    let metadata = fs::symlink_metadata(path)?;
    #[cfg(unix)]
    let private = metadata.permissions().mode() & 0o777 == KEY_MODE;
    #[cfg(windows)]
    let private = crate::owner_only::is_owner_only(path).unwrap_or(false);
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

fn create_key_file(dir: &Path, path: &Path) -> io::Result<()> {
    let key = Key::<Aes256Gcm>::try_generate()
        .map_err(|_| io::Error::other("Cannot generate a random encryption key"))?;
    let staging = dir.join(format!(".secret.key.{}", Uuid::new_v4()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    let mut file = crate::owner_only::create_private(&staging, &mut options)?;
    let result = (|| {
        #[cfg(unix)]
        file.set_permissions(Permissions::from_mode(KEY_MODE))?;
        file.write_all(&key)?;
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
