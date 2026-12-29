//! Repository-scoped Git credential grants for remote operations.
//!
//! One grant binds one validated repository URL inside one project to
//! exactly one controller-managed mechanism:
//!
//! - **HTTPS token:** the operator's token is sealed with the encrypted
//!   [`SecretStore`](crate::secret_store::SecretStore) under a reserved
//!   scope and only ever decrypted at resolve time for the controller's
//!   own Git subprocess. No plaintext token is persisted here, never
//!   placed in arguments or URLs, and never forwarded to a remote host.
//! - **Deploy key:** a dedicated controller-installed Ed25519 key pair
//!   (same policy as `ProfileStore::generate_key`); the grant pins the
//!   public key and its `SHA256:` fingerprint for the operator to install
//!   on the Git host. Resolution returns the installed private key path
//!   only after re-verifying it is still a private, single-link,
//!   controller-owned file. No private key is copied anywhere.
//!
//! Push policy: every grant starts read-only. A push resolves only after
//! an explicit `approve_push` on that exact grant; without it the store
//! fails closed. There is no general agent forwarding and no fallback to
//! an unsafe default: a missing grant, a broken key file or a revoked
//! secret is an error, never a silent downgrade.
//!
//! Routes and server dispatch live elsewhere; they must gate every call
//! here to a signed-in Admin or Owner.

use base64::{engine::general_purpose::STANDARD, Engine};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

use crate::secret_store::SecretStore;

/// Largest plaintext key the controller accepts, same limit as the SSH
/// key store and the named secret cap.
const MAX_KEY_BYTES: u64 = 64 * 1024;
/// Largest token accepted for one grant.
const MAX_TOKEN_BYTES: usize = 32_768;
/// The reserved named-secret scope names live under.
const SECRET_PROJECT_PREFIX: &str = "ssh-git-cred";
/// Default HTTPS token username, same convention as the phone Git path.
const DEFAULT_HTTPS_USERNAME: &str = "x-access-token";

fn error(err: impl std::fmt::Display) -> String {
    err.to_string()
}

fn now_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_secs())
        .unwrap_or(0)
}

/// A label for listings: non-empty, at most 64 characters, no leading
/// dash, letters/digits/`-`/`_` only. Same policy as profile names.
fn name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// A project identifier binding: non-empty, bounded, no whitespace or
/// control characters.
fn project_ok(project_id: &str) -> bool {
    !project_id.is_empty()
        && project_id.len() <= 128
        && !project_id
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
}

/// One repository URL, validated by the same conventions the helper and
/// the phone Git path use: HTTPS without credentials, query or fragment,
/// or scp-style `git@host:path` / `ssh://host/path` without embedded
/// credentials and without shell metacharacters.
fn repo_url_ok(repo_url: &str) -> bool {
    if repo_url.starts_with("https://") {
        crate::git_projects::phone_endpoint(repo_url).is_ok()
    } else {
        crate::git_projects::validate_ssh_url(repo_url).is_ok()
    }
}

/// The `SHA256:` fingerprint of an Ed25519 public-key blob in SSH wire
/// form, or `None` when the blob is not one. Same layout as the host pin
/// fingerprint in the parent module.
fn ed25519_fingerprint(raw: &[u8]) -> Option<String> {
    const HEADER: &[u8] = b"\0\0\0\x0bssh-ed25519\0\0\0\x20";
    if raw.len() != HEADER.len() + 32 || !raw.starts_with(HEADER) {
        return None;
    }
    Some(format!(
        "SHA256:{}",
        base64::engine::general_purpose::STANDARD_NO_PAD.encode(Sha256::digest(raw))
    ))
}

/// Parse one OpenSSH Ed25519 public-key line (`ssh-ed25519 <base64>
/// [comment]`) into the public line and its `SHA256:` fingerprint. The
/// comment is ignored; a foreign key type is rejected.
fn parse_public_key(line: &str) -> Result<(String, String), String> {
    let mut parts = line.split_ascii_whitespace();
    let kind = parts.next().ok_or("Invalid SSH public key.")?;
    let key = parts.next().ok_or("Invalid SSH public key.")?;
    if kind != "ssh-ed25519" || parts.next().is_some() {
        return Err("Invalid SSH public key.".into());
    }
    let raw = STANDARD
        .decode(key)
        .map_err(|_| "Invalid SSH public key.")?;
    let fingerprint = ed25519_fingerprint(&raw).ok_or("Invalid SSH public key.")?;
    Ok((format!("ssh-ed25519 {key}"), fingerprint))
}

/// Validate one installed controller key file with the same policy as the
/// runbook and profile key stores: a private, single-link, controller-owned,
/// non-empty file.
fn key_file(dir: &Path, reference: &str) -> Result<PathBuf, String> {
    if !name_ok(reference) {
        return Err("Select a registered SSH key file name.".into());
    }
    let path = dir.join(reference);
    let meta = path
        .symlink_metadata()
        .map_err(|_| "The deploy key is not installed on the controller.")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let private = meta.is_file()
            && meta.mode() & 0o077 == 0
            && meta.uid() == uid()
            && meta.nlink() == 1
            && meta.len() != 0
            && meta.len() <= MAX_KEY_BYTES;
        if !private {
            return Err(
                "The deploy key must be a private controller-owned file, not a link.".into(),
            );
        }
    }
    #[cfg(not(unix))]
    {
        let private = meta.is_file()
            && !meta.file_type().is_symlink()
            && crate::owner_only::is_owner_only(&path).map_err(error)?
            && meta.len() != 0
            && meta.len() <= MAX_KEY_BYTES;
        if !private {
            return Err(
                "The deploy key must be a private controller-owned file, not a link.".into(),
            );
        }
    }
    Ok(path)
}

#[cfg(unix)]
fn uid() -> u32 {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata("/proc/self")
        .map(|meta| meta.uid())
        .unwrap_or(u32::MAX)
}

/// The credential mechanism one grant binds a repository to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mechanism {
    /// A controller-managed HTTPS token sealed in the encrypted secret
    /// store. `username` is the fixed token username; the token itself is
    /// never stored in the grant record.
    HttpsToken {
        username: String,
        secret_scope: String,
    },
    /// A dedicated controller-installed Ed25519 deploy key. `public_key`
    /// and `fingerprint` are pinned for the operator to install on the Git
    /// host; the private key stays on the controller.
    DeployKey {
        key_ref: String,
        public_key: String,
        fingerprint: String,
    },
}

/// One stored credential grant: which project and repository URL it
/// serves, which mechanism it uses, and whether an explicit push approval
/// exists. Serialize-safe metadata only; no secret material.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialGrant {
    pub id: String,
    pub project_id: String,
    pub repo_url: String,
    pub mechanism: Mechanism,
    /// True only after an explicit `approve_push` on this exact grant.
    pub push_approved: bool,
    pub created_at: u64,
}

/// The resolved credential for one Git subprocess, in memory only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolvedCredential {
    /// Decrypt on demand: the token exists only inside this value and the
    /// caller's subprocess environment.
    HttpsToken { username: String, token: String },
    /// The installed private key path, re-verified at resolve time. The
    /// key material is never copied.
    DeployKey { key_ref: String, key_path: String },
}

/// What the caller intends to do with the credential. `Push` fails closed
/// without an explicit push approval on the grant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GitPurpose {
    Fetch,
    Push,
}

/// The repository-scoped Git credential grant store. Grants persist in
/// their own table inside the SSH projects database; tokens persist only
/// as encrypted named secrets. Open it once per controller state folder
/// with the same secret store the controller already holds.
pub struct GitCredentialStore {
    db: Mutex<Connection>,
    keys: PathBuf,
    secrets: Arc<SecretStore>,
}

impl GitCredentialStore {
    /// Open (or create) the grant store under `state`, sharing the
    /// controller's encrypted secret store. Creates the `git_credential_grants`
    /// table if it does not exist.
    pub fn open(state: &Path, secrets: Arc<SecretStore>) -> Result<Self, String> {
        let state = state.canonicalize().map_err(error)?;
        let keys = state.join("ssh-keys");
        if !keys.is_dir() {
            return Err("The controller SSH key folder is missing.".into());
        }
        let db = Connection::open(state.join("ssh-projects.db")).map_err(error)?;
        db.execute_batch(
            "PRAGMA busy_timeout=5000; PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS git_credential_grants (
                 id TEXT PRIMARY KEY, project_id TEXT NOT NULL,
                 repo_url TEXT NOT NULL, data TEXT NOT NULL);",
        )
        .map_err(error)?;
        Ok(Self {
            db: Mutex::new(db),
            keys,
            secrets,
        })
    }

    fn db(&self) -> Result<MutexGuard<'_, Connection>, String> {
        self.db.lock().map_err(error)
    }

    fn row(&self, project_id: &str, id: &str) -> Result<CredentialGrant, String> {
        let data: String = self
            .db()?
            .query_row(
                "SELECT data FROM git_credential_grants WHERE id=?1",
                [id],
                |row| row.get(0),
            )
            .optional()
            .map_err(error)?
            .ok_or("No stored Git credential for this grant.")?;
        let grant: CredentialGrant = serde_json::from_str(&data).map_err(error)?;
        if grant.project_id != project_id {
            return Err("No stored Git credential in this project.".into());
        }
        Ok(grant)
    }

    fn save(&self, grant: &CredentialGrant) -> Result<(), String> {
        let data = serde_json::to_string(grant).map_err(error)?;
        self.db()?
            .execute(
                "INSERT INTO git_credential_grants(id,project_id,repo_url,data)
                 VALUES (?1,?2,?3,?4)
                 ON CONFLICT(id) DO UPDATE SET data=excluded.data",
                params![grant.id, grant.project_id, grant.repo_url, data],
            )
            .map_err(error)?;
        Ok(())
    }

    fn existing(
        &self,
        project_id: &str,
        repo_url: &str,
    ) -> Result<Option<CredentialGrant>, String> {
        let found: Option<String> = self
            .db()?
            .query_row(
                "SELECT data FROM git_credential_grants WHERE project_id=?1 AND repo_url=?2",
                params![project_id, repo_url],
                |row| row.get(0),
            )
            .optional()
            .map_err(error)?;
        found
            .map(|data| serde_json::from_str(&data).map_err(error))
            .transpose()
    }

    fn new_id() -> String {
        format!("gitcred-{}", Uuid::new_v4())
    }

    /// Store one HTTPS token grant for a validated HTTPS repository URL.
    /// The token is sealed with the encrypted secret store and never
    /// written in plaintext; `username` defaults to the fixed token
    /// username convention. One grant per project and repository URL.
    pub fn grant_https_token(
        &self,
        project_id: &str,
        repo_url: &str,
        username: Option<&str>,
        token: &str,
    ) -> Result<CredentialGrant, String> {
        if !project_ok(project_id) {
            return Err("Invalid project identifier.".into());
        }
        if !repo_url.starts_with("https://") || !repo_url_ok(repo_url) {
            return Err("An HTTPS token grant needs a validated HTTPS repository URL.".into());
        }
        let username = match username.map(str::trim).filter(|u| !u.is_empty()) {
            Some(username) if name_ok(username) => username.to_string(),
            Some(_) => return Err("Invalid Git credential username.".into()),
            None => DEFAULT_HTTPS_USERNAME.to_string(),
        };
        if token.is_empty()
            || token.len() > MAX_TOKEN_BYTES
            || token.chars().any(|c| c.is_control())
        {
            return Err("Enter a Git access token without line breaks.".into());
        }
        if self.existing(project_id, repo_url)?.is_some() {
            return Err("This repository already has a stored Git credential.".into());
        }
        let id = Self::new_id();
        let scope = format!("{SECRET_PROJECT_PREFIX}-{id}");
        self.secrets.save_named(&scope, "token", token)?;
        let grant = CredentialGrant {
            id,
            project_id: project_id.to_string(),
            repo_url: repo_url.to_string(),
            mechanism: Mechanism::HttpsToken {
                username,
                secret_scope: scope,
            },
            push_approved: false,
            created_at: now_seconds(),
        };
        self.save(&grant)?;
        Ok(grant)
    }

    /// Store one deploy-key grant for a validated SSH repository URL. The
    /// key must already be installed under the controller `ssh-keys`
    /// folder as a private, single-link file with a matching Ed25519
    /// public half; the public key and its fingerprint are pinned in the
    /// grant for the operator to install on the Git host. The grant is
    /// read-only until an explicit push approval.
    pub fn grant_deploy_key(
        &self,
        project_id: &str,
        repo_url: &str,
        key_ref: &str,
    ) -> Result<CredentialGrant, String> {
        if !project_ok(project_id) {
            return Err("Invalid project identifier.".into());
        }
        if repo_url.starts_with("https://") || !repo_url_ok(repo_url) {
            return Err("A deploy-key grant needs a validated SSH repository URL.".into());
        }
        let path = key_file(&self.keys, key_ref)?;
        let public = std::fs::read_to_string(path.with_extension("pub"))
            .map_err(|_| "The deploy key public half is missing on the controller.")?;
        let (public_key, fingerprint) = parse_public_key(public.trim())
            .map_err(|_| "The deploy key public half is not one Ed25519 key.")?;
        if self.existing(project_id, repo_url)?.is_some() {
            return Err("This repository already has a stored Git credential.".into());
        }
        let grant = CredentialGrant {
            id: Self::new_id(),
            project_id: project_id.to_string(),
            repo_url: repo_url.to_string(),
            mechanism: Mechanism::DeployKey {
                key_ref: key_ref.to_string(),
                public_key,
                fingerprint,
            },
            push_approved: false,
            created_at: now_seconds(),
        };
        self.save(&grant)?;
        Ok(grant)
    }

    /// Grant the explicit, separate push approval on one exact grant.
    /// Approvals never carry over: a new grant starts read-only again.
    pub fn approve_push(
        &self,
        project_id: &str,
        grant_id: &str,
    ) -> Result<CredentialGrant, String> {
        let mut grant = self.row(project_id, grant_id)?;
        if grant.push_approved {
            return Err("This grant already has a push approval.".into());
        }
        grant.push_approved = true;
        self.save(&grant)?;
        Ok(grant)
    }

    /// Revoke one grant and remove its sealed token, if any.
    pub fn revoke(&self, project_id: &str, grant_id: &str) -> Result<(), String> {
        let grant = self.row(project_id, grant_id)?;
        if let Mechanism::HttpsToken { secret_scope, .. } = &grant.mechanism {
            self.secrets.remove_named(secret_scope, "token")?;
        }
        self.db()?
            .execute("DELETE FROM git_credential_grants WHERE id=?1", [grant_id])
            .map_err(error)?;
        Ok(())
    }

    /// Load one grant, bound to the project it belongs to. Never exposes
    /// secret material.
    pub fn get(&self, project_id: &str, grant_id: &str) -> Result<CredentialGrant, String> {
        self.row(project_id, grant_id)
    }

    /// List grants, optionally scoped to one project. Records carry the
    /// mechanism metadata and the pinned fingerprint only; a token never
    /// appears in a listing.
    pub fn list(&self, project_id: Option<&str>) -> Result<Vec<CredentialGrant>, String> {
        self.db()?
            .prepare(
                "SELECT data FROM git_credential_grants
                 WHERE (?1 IS NULL OR project_id=?1) ORDER BY id",
            )
            .map_err(error)?
            .query_map([project_id], |row| row.get::<_, String>(0))
            .map_err(error)?
            .map(|row| serde_json::from_str(&row.map_err(error)?).map_err(error))
            .collect()
    }

    /// Resolve the credential for one project and repository URL. Fails
    /// closed: no grant, a revoked secret, a broken key file or a push
    /// without explicit approval is an error, never an unsafe fallback.
    pub fn resolve(
        &self,
        project_id: &str,
        repo_url: &str,
        purpose: GitPurpose,
    ) -> Result<ResolvedCredential, String> {
        let grant = self
            .existing(project_id, repo_url)?
            .ok_or("No stored Git credential for this repository.")?;
        if purpose == GitPurpose::Push && !grant.push_approved {
            return Err("Approve the push for this repository before pushing.".into());
        }
        match &grant.mechanism {
            Mechanism::HttpsToken {
                username,
                secret_scope,
            } => {
                let token = self.secrets.resolve_named(secret_scope, "token")?;
                Ok(ResolvedCredential::HttpsToken {
                    username: username.clone(),
                    token,
                })
            }
            Mechanism::DeployKey { key_ref, .. } => {
                let path = key_file(&self.keys, key_ref)?;
                Ok(ResolvedCredential::DeployKey {
                    key_ref: key_ref.clone(),
                    key_path: path.to_string_lossy().into_owned(),
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_state() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("entropy-git-credentials-{}", Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("ssh-keys")).unwrap();
        dir
    }

    fn open_store(dir: &Path) -> GitCredentialStore {
        let secrets = Arc::new(SecretStore::open(dir).unwrap());
        GitCredentialStore::open(dir, secrets).unwrap()
    }

    /// Install a dummy Ed25519 deploy key pair with the fixture public
    /// half under the state folder's `ssh-keys`.
    fn install_key(dir: &Path, reference: &str) {
        let raw: Vec<u8> = [
            vec![0, 0, 0, 0x0b],
            b"ssh-ed25519".to_vec(),
            vec![0, 0, 0, 0x20],
            vec![7u8; 32],
        ]
        .concat();
        let public = format!(
            "ssh-ed25519 {}",
            base64::engine::general_purpose::STANDARD.encode(raw)
        );
        let path = dir.join("ssh-keys").join(reference);
        std::fs::write(&path, b"dummy private key material\n").unwrap();
        std::fs::write(
            dir.join("ssh-keys").join(format!("{reference}.pub")),
            format!("{public}\n"),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
    }

    #[test]
    fn https_token_is_sealed_and_never_stored_in_plaintext() {
        let dir = temp_state();
        let store = open_store(&dir);
        let grant = store
            .grant_https_token(
                "proj-1",
                "https://git.example.com/g/r.git",
                None,
                "glpat-secret",
            )
            .unwrap();
        assert!(!grant.push_approved);
        // The grant record and the database row hold no plaintext token.
        let serialized = serde_json::to_string(&grant).unwrap();
        assert!(!serialized.contains("glpat-secret"));
        let data: String = store
            .db()
            .unwrap()
            .query_row(
                "SELECT data FROM git_credential_grants WHERE id=?1",
                [&grant.id],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!data.contains("glpat-secret"));
        // The secret store decrypts it, and the default username applies.
        let resolved = store
            .resolve(
                "proj-1",
                "https://git.example.com/g/r.git",
                GitPurpose::Fetch,
            )
            .unwrap();
        match resolved {
            ResolvedCredential::HttpsToken { username, token } => {
                assert_eq!(username, DEFAULT_HTTPS_USERNAME);
                assert_eq!(token, "glpat-secret");
            }
            other => panic!("unexpected mechanism: {other:?}"),
        }
        // The listing exposes metadata only.
        let listed = store.list(Some("proj-1")).unwrap();
        assert_eq!(listed.len(), 1);
        assert!(!serde_json::to_string(&listed)
            .unwrap()
            .contains("glpat-secret"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn deploy_keys_need_an_installed_private_key_and_a_valid_public_half() {
        let dir = temp_state();
        let store = open_store(&dir);
        // Missing key file: rejected.
        assert!(store
            .grant_deploy_key("proj-1", "git@git.example.com:g/r.git", "key-missing")
            .is_err());
        // Grouped (world- or group-readable) key file: rejected.
        install_key(&dir, "key-loose");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                dir.join("ssh-keys").join("key-loose"),
                std::fs::Permissions::from_mode(0o640),
            )
            .unwrap();
        }
        assert!(store
            .grant_deploy_key("proj-1", "git@git.example.com:g/r.git", "key-loose")
            .is_err());
        // Private single-link key with a matching public half: accepted.
        install_key(&dir, "key-1");
        let grant = store
            .grant_deploy_key("proj-1", "git@git.example.com:g/r.git", "key-1")
            .unwrap();
        match &grant.mechanism {
            Mechanism::DeployKey {
                key_ref,
                public_key,
                fingerprint,
            } => {
                assert_eq!(key_ref, "key-1");
                assert!(public_key.starts_with("ssh-ed25519 "));
                assert!(fingerprint.starts_with("SHA256:"));
            }
            other => panic!("unexpected mechanism: {other:?}"),
        }
        // No private key is copied: resolution returns the installed path.
        let resolved = store
            .resolve("proj-1", "git@git.example.com:g/r.git", GitPurpose::Fetch)
            .unwrap();
        match resolved {
            ResolvedCredential::DeployKey { key_ref, key_path } => {
                assert_eq!(key_ref, "key-1");
                assert_eq!(
                    Path::new(&key_path),
                    dir.canonicalize().unwrap().join("ssh-keys").join("key-1")
                );
            }
            other => panic!("unexpected mechanism: {other:?}"),
        }
        // A broken key file fails closed at resolve time too.
        std::fs::remove_file(dir.join("ssh-keys").join("key-1")).unwrap();
        assert!(store
            .resolve("proj-1", "git@git.example.com:g/r.git", GitPurpose::Fetch)
            .is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn push_fails_closed_without_an_explicit_approval() {
        let dir = temp_state();
        let store = open_store(&dir);
        store
            .grant_https_token("proj-1", "https://git.example.com/g/r.git", None, "tok")
            .unwrap();
        // Push before approval: refused.
        assert!(store
            .resolve(
                "proj-1",
                "https://git.example.com/g/r.git",
                GitPurpose::Push
            )
            .is_err());
        let grant = store.list(Some("proj-1")).unwrap()[0].clone();
        store.approve_push("proj-1", &grant.id).unwrap();
        // A second approval is refused; the resolved push works now.
        assert!(store.approve_push("proj-1", &grant.id).is_err());
        assert!(store
            .resolve(
                "proj-1",
                "https://git.example.com/g/r.git",
                GitPurpose::Push
            )
            .is_ok());
        // Fetch still works after approval.
        assert!(store
            .resolve(
                "proj-1",
                "https://git.example.com/g/r.git",
                GitPurpose::Fetch
            )
            .is_ok());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn mechanisms_are_bound_to_their_url_scheme_and_one_grant_per_repository() {
        let dir = temp_state();
        let store = open_store(&dir);
        // HTTPS URL with a deploy key and SSH URL with a token: refused.
        assert!(store
            .grant_deploy_key("proj-1", "https://git.example.com/g/r.git", "key-1")
            .is_err());
        install_key(&dir, "key-1");
        assert!(store
            .grant_https_token("proj-1", "git@git.example.com:g/r.git", None, "tok")
            .is_err());
        // Credential-bearing and malformed URLs are refused.
        assert!(store
            .grant_https_token("proj-1", "https://u:p@git.example.com/g/r.git", None, "tok")
            .is_err());
        assert!(store
            .grant_https_token("proj-1", "https://git.example.com/", None, "tok")
            .is_err());
        // One grant per project and repository URL.
        store
            .grant_https_token("proj-1", "https://git.example.com/g/r.git", None, "tok-1")
            .unwrap();
        assert!(store
            .grant_https_token("proj-1", "https://git.example.com/g/r.git", None, "tok-2")
            .is_err());
        // The same URL in another project is a distinct grant.
        assert!(store
            .grant_https_token("proj-2", "https://git.example.com/g/r.git", None, "tok")
            .is_ok());
        // Unknown repository and project bindings fail closed.
        assert!(store
            .resolve(
                "proj-1",
                "https://git.example.com/g/other.git",
                GitPurpose::Fetch
            )
            .is_err());
        assert!(store
            .resolve(
                "proj-3",
                "https://git.example.com/g/r.git",
                GitPurpose::Fetch
            )
            .is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn revoke_removes_the_grant_and_its_sealed_token() {
        let dir = temp_state();
        let store = open_store(&dir);
        let grant = store
            .grant_https_token("proj-1", "https://git.example.com/g/r.git", None, "tok")
            .unwrap();
        store.revoke("proj-1", &grant.id).unwrap();
        assert!(store.list(Some("proj-1")).unwrap().is_empty());
        assert!(store
            .resolve(
                "proj-1",
                "https://git.example.com/g/r.git",
                GitPurpose::Fetch
            )
            .is_err());
        assert!(store.revoke("proj-1", &grant.id).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn tokens_and_usernames_are_validated_before_storage() {
        let dir = temp_state();
        let store = open_store(&dir);
        // Line breaks and empty tokens are refused.
        assert!(store
            .grant_https_token("proj-1", "https://git.example.com/g/r.git", None, "a\nb")
            .is_err());
        assert!(store
            .grant_https_token("proj-1", "https://git.example.com/g/r.git", None, "")
            .is_err());
        // A username must be a plain label.
        assert!(store
            .grant_https_token(
                "proj-1",
                "https://git.example.com/g/r.git",
                Some("bad name"),
                "tok"
            )
            .is_err());
        let grant = store
            .grant_https_token(
                "proj-1",
                "https://git.example.com/g/r.git",
                Some("oauth2"),
                "tok",
            )
            .unwrap();
        assert!(matches!(
            grant.mechanism,
            Mechanism::HttpsToken { ref username, .. } if username == "oauth2"
        ));
        std::fs::remove_dir_all(&dir).ok();
    }
}
