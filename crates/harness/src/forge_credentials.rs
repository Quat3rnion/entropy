//! Controller-only credentials for configured forge instances.
//!
//! The database belongs in the trusted controller state directory. It stores
//! only keys and authenticated ciphertext, never named secrets or token values.
//!
//! On Windows the database file carries an owner-only DACL and every token is
//! AES-256-GCM ciphertext under the DPAPI-protected data key (W5), so the
//! rows need no further wrap: a reader of the file sees ciphertext only.

use crate::forge::gitea_api::Instance;
use crate::forge_instances::InstanceKind;
use crate::secret_store::{EncryptedSecret, SecretStore};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

const FILE: &str = "forge-credentials.db";
#[cfg(unix)]
const FILE_MODE: u32 = 0o600;
const MAX_TOKEN_BYTES: usize = 4096;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CredentialError {
    InvalidToken,
    Storage,
    Encryption,
    Decryption,
}

impl fmt::Display for CredentialError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidToken => "Invalid forge API token.",
            Self::Storage => "Cannot access the forge credential store.",
            Self::Encryption => "Cannot encrypt the forge credential.",
            Self::Decryption => "Cannot decrypt the stored forge credential.",
        })
    }
}

impl std::error::Error for CredentialError {}

pub(crate) struct ForgeCredentials {
    db: Mutex<Connection>,
    secrets: Arc<SecretStore>,
}

impl ForgeCredentials {
    pub(crate) fn open(dir: &Path, secrets: Arc<SecretStore>) -> Result<Self, CredentialError> {
        let path = dir
            .canonicalize()
            .map_err(|_| CredentialError::Storage)?
            .join(FILE);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        match crate::owner_only::create_private(&path, &mut options) {
            Ok(_file) => {
                #[cfg(unix)]
                {
                    // Apply the private mode even if the process umask is stricter.
                    use std::os::unix::fs::PermissionsExt;
                    _file
                        .set_permissions(fs::Permissions::from_mode(FILE_MODE))
                        .map_err(|_| CredentialError::Storage)?;
                }
            }
            Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
            Err(_) => return Err(CredentialError::Storage),
        }
        let metadata = fs::symlink_metadata(&path).map_err(|_| CredentialError::Storage)?;
        #[cfg(unix)]
        let private = {
            use std::os::unix::fs::PermissionsExt;
            metadata.permissions().mode() & 0o777 == FILE_MODE
        };
        #[cfg(windows)]
        let private = crate::owner_only::is_owner_only(&path).unwrap_or(false);
        if !metadata.is_file() || !private {
            return Err(CredentialError::Storage);
        }
        let db = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(|_| CredentialError::Storage)?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS credentials (
                provider TEXT NOT NULL, instance TEXT NOT NULL, encrypted TEXT NOT NULL,
                PRIMARY KEY(provider, instance)
            );",
        )
        .map_err(|_| CredentialError::Storage)?;
        Ok(Self {
            db: Mutex::new(db),
            secrets,
        })
    }

    pub(crate) fn put(
        &self,
        kind: InstanceKind,
        instance: &Instance,
        token: &str,
    ) -> Result<(), CredentialError> {
        let (provider, instance) = credential_key(kind, instance);
        self.put_bound(provider, instance, token)
    }

    pub(crate) fn put_bound(
        &self,
        provider: &str,
        binding: &str,
        token: &str,
    ) -> Result<(), CredentialError> {
        if !valid_token(token) {
            return Err(CredentialError::InvalidToken);
        }
        // Protect the key along with the token. A copied ciphertext must not
        // resolve for a different provider or base, even with the same state key.
        let payload = serde_json::to_string(&(provider, binding, token))
            .map_err(|_| CredentialError::Encryption)?;
        let encrypted = self
            .secrets
            .encrypt(&payload)
            .map_err(|_| CredentialError::Encryption)?;
        let encrypted =
            serde_json::to_string(&encrypted).map_err(|_| CredentialError::Encryption)?;
        self.lock()?
            .execute(
                "INSERT INTO credentials (provider, instance, encrypted) VALUES (?1, ?2, ?3)
                 ON CONFLICT(provider, instance) DO UPDATE SET encrypted = excluded.encrypted",
                params![provider, binding, encrypted],
            )
            .map_err(|_| CredentialError::Storage)?;
        Ok(())
    }

    pub(crate) fn clear(
        &self,
        kind: InstanceKind,
        instance: &Instance,
    ) -> Result<(), CredentialError> {
        let (provider, instance) = credential_key(kind, instance);
        self.clear_bound(provider, instance)
    }

    pub(crate) fn clear_bound(&self, provider: &str, binding: &str) -> Result<(), CredentialError> {
        self.lock()?
            .execute(
                "DELETE FROM credentials WHERE provider = ?1 AND instance = ?2",
                params![provider, binding],
            )
            .map_err(|_| CredentialError::Storage)?;
        Ok(())
    }

    /// Test row presence without decrypting or returning credential data.
    pub(crate) fn present(
        &self,
        kind: InstanceKind,
        instance: &Instance,
    ) -> Result<bool, CredentialError> {
        let (provider, instance) = credential_key(kind, instance);
        self.present_bound(provider, instance)
    }

    pub(crate) fn present_bound(
        &self,
        provider: &str,
        binding: &str,
    ) -> Result<bool, CredentialError> {
        self.lock()?
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM credentials WHERE provider = ?1 AND instance = ?2)",
                params![provider, binding],
                |row| row.get(0),
            )
            .map_err(|_| CredentialError::Storage)
    }

    /// Resolve only for an already selected instance, for server-side use.
    pub(crate) fn resolve(
        &self,
        kind: InstanceKind,
        instance: &Instance,
    ) -> Result<Option<String>, CredentialError> {
        let (provider, instance) = credential_key(kind, instance);
        self.resolve_bound(provider, instance)
    }

    pub(crate) fn resolve_bound(
        &self,
        provider: &str,
        binding: &str,
    ) -> Result<Option<String>, CredentialError> {
        let encrypted: Option<String> = self
            .lock()?
            .query_row(
                "SELECT encrypted FROM credentials WHERE provider = ?1 AND instance = ?2",
                params![provider, binding],
                |row| row.get(0),
            )
            .optional()
            .map_err(|_| CredentialError::Storage)?;
        let Some(encrypted) = encrypted else {
            return Ok(None);
        };
        let encrypted: EncryptedSecret =
            serde_json::from_str(&encrypted).map_err(|_| CredentialError::Decryption)?;
        let payload = self
            .secrets
            .decrypt(&encrypted)
            .map_err(|_| CredentialError::Decryption)?;
        let (saved_provider, saved_instance, token): (String, String, String) =
            serde_json::from_str(&payload).map_err(|_| CredentialError::Decryption)?;
        if saved_provider != provider || saved_instance != binding || !valid_token(&token) {
            return Err(CredentialError::Decryption);
        }
        Ok(Some(token))
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>, CredentialError> {
        self.db.lock().map_err(|_| CredentialError::Storage)
    }
}

fn valid_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= MAX_TOKEN_BYTES
        && token.bytes().all(|byte| byte.is_ascii_graphic())
}

fn credential_key(kind: InstanceKind, instance: &Instance) -> (&'static str, &str) {
    let provider = match kind {
        InstanceKind::Forgejo => "forgejo",
        InstanceKind::Gitea => "gitea",
        InstanceKind::Codeberg => "codeberg",
    };
    // Instance accepts only HTTPS outside unit tests, and canonicalizes the
    // host, default port, and trailing slash.
    (provider, instance.as_url().as_str())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    const KIND: InstanceKind = InstanceKind::Forgejo;
    const BASE: &str = "https://forge.example/teams";
    const OLD: &str = "fixture-original-credential";
    const NEW: &str = "fixture-rotated-credential";

    struct StateDir(PathBuf);

    impl StateDir {
        fn new() -> Self {
            let root = crate::types::scratch_root();
            fs::create_dir_all(&root).unwrap();
            let dir = root.join(format!("forge-credentials-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }

        fn open(&self) -> Result<ForgeCredentials, CredentialError> {
            ForgeCredentials::open(&self.0, Arc::new(SecretStore::open(&self.0).unwrap()))
        }
    }

    impl Drop for StateDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn lifecycle_persists_only_encrypted_credentials_for_the_exact_instance() {
        let dir = StateDir::new();
        let store = dir.open().unwrap();
        let instance = Instance::parse(BASE).unwrap();
        assert!(!store.present(KIND, &instance).unwrap());
        assert_eq!(store.resolve(KIND, &instance).unwrap(), None);
        store.put(KIND, &instance, OLD).unwrap();
        assert!(store.present(KIND, &instance).unwrap());
        drop(store);

        let store = dir.open().unwrap();
        let equivalent = Instance::parse("https://FORGE.example:443/teams/").unwrap();
        assert_eq!(
            store.resolve(KIND, &equivalent).unwrap().as_deref(),
            Some(OLD)
        );
        for (kind, url) in [
            (KIND, "https://other.example/teams"),
            (KIND, "https://forge.example:8443/teams"),
            (KIND, "https://forge.example/teams/other"),
            (KIND, "https://forge.example/Teams"),
            (InstanceKind::Gitea, BASE),
            (InstanceKind::Codeberg, "https://codeberg.org/"),
        ] {
            let other = Instance::parse(url).unwrap();
            assert!(!store.present(kind, &other).unwrap());
            assert_eq!(store.resolve(kind, &other).unwrap(), None);
            store.clear(kind, &other).unwrap();
        }

        store.put(KIND, &equivalent, NEW).unwrap();
        drop(store);
        let store = dir.open().unwrap();
        assert_eq!(
            store.resolve(KIND, &instance).unwrap().as_deref(),
            Some(NEW)
        );
        let db = dir.0.join(FILE);
        #[cfg(unix)]
        assert_eq!(
            fs::metadata(&db).unwrap().permissions().mode() & 0o777,
            0o600
        );
        #[cfg(windows)]
        assert!(crate::owner_only::is_owner_only(&db).expect("the ACL check must run"));
        for entry in fs::read_dir(&dir.0).unwrap() {
            let bytes = fs::read(entry.unwrap().path()).unwrap();
            for token in [OLD, NEW] {
                assert!(!bytes
                    .windows(token.len())
                    .any(|window| window == token.as_bytes()));
            }
        }
        assert!(!dir.0.join("secrets.db").exists());

        store.clear(KIND, &equivalent).unwrap();
        store.clear(KIND, &equivalent).unwrap();
        drop(store);
        let store = dir.open().unwrap();
        assert!(!store.present(KIND, &instance).unwrap());
        assert_eq!(store.resolve(KIND, &instance).unwrap(), None);
    }

    #[test]
    fn rejects_invalid_tokens_without_overwriting_or_exposing_the_value() {
        let dir = StateDir::new();
        let store = dir.open().unwrap();
        let instance = Instance::parse(BASE).unwrap();
        store.put(KIND, &instance, OLD).unwrap();
        for token in [
            "",
            "fixture bad",
            "fixture\nbad",
            "fixture\0bad",
            "fïxture",
            &"x".repeat(4097),
        ] {
            let error = store.put(KIND, &instance, token).unwrap_err();
            assert_eq!(error, CredentialError::InvalidToken);
            assert!(!format!("{error:?} {error}").contains("fixture"));
        }
        assert_eq!(
            store.resolve(KIND, &instance).unwrap().as_deref(),
            Some(OLD)
        );
    }

    #[test]
    fn distinguishes_absence_from_a_corrupt_record_or_unavailable_store() {
        let dir = StateDir::new();
        let store = dir.open().unwrap();
        let instance = Instance::parse(BASE).unwrap();
        let other = Instance::parse("https://other.example/").unwrap();
        store.put(KIND, &instance, OLD).unwrap();
        // Simulate moving an intact encrypted record to another instance.
        let db = rusqlite::Connection::open(dir.0.join(FILE)).unwrap();
        db.execute(
            "UPDATE credentials SET instance = ?1",
            [other.as_url().as_str()],
        )
        .unwrap();
        assert_eq!(store.resolve(KIND, &instance).unwrap(), None);
        assert!(store.present(KIND, &other).unwrap());
        assert_eq!(
            store.resolve(KIND, &other),
            Err(CredentialError::Decryption)
        );
        db.execute("DROP TABLE credentials", []).unwrap();
        assert_eq!(
            store.present(KIND, &instance),
            Err(CredentialError::Storage)
        );
        assert_eq!(
            store.resolve(KIND, &instance),
            Err(CredentialError::Storage)
        );
    }
}
