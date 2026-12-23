//! HTTP boundary and binding store for the standalone push relay.
//!
//! The relay speaks a small JSON protocol over HTTP:
//!
//! * `POST /v1/enroll` — a client enrolls its own push destination for one
//!   `(controller_id, registration_id)` pair. The relay creates a random
//!   pending id, stores the token encrypted with the external relay key and
//!   sends a challenge ONLY through [`Delivery`] to that token.
//! * `POST /v1/enroll/complete` — the client presents the pending id, the
//!   challenge it received over the push channel and its separate initiation
//!   secret. The challenge is single use. Only a match activates the binding
//!   and issues the unique scoped send and revoke capabilities.
//! * `POST /v1/wake` — a controller requests an opaque wake for its exact
//!   binding, proved by the scoped send capability. The relay builds the
//!   payload; a controller cannot add content, choose a target or set topics.
//! * `POST /v1/revoke` — only the client, holding the revoke capability, can
//!   revoke a binding. Revoking frees the registration for a fresh install.
//!
//! State lives in one SQLite file kept separate from the harness database.
//! Bindings expire, request bodies and fields are bounded, per-source request
//! rates are capped, challenges are single use, tokens the transport
//! reports as unregistered are pruned, and concurrent wake sends are capped
//! so a slow transport sheds overflow instead of queueing it.

use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aes_gcm::aead::{Aead, Generate, Nonce};
use aes_gcm::{Aes256Gcm, KeyInit};
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{Delivery, DeliveryError};

const MAX_ID_LEN: usize = 128;
const MAX_TOKEN_LEN: usize = 512;
const MIN_SECRET_BYTES: usize = 16;
const MAX_SECRET_BYTES: usize = 64;
const MAX_CAPABILITY_BYTES: usize = 64;
const CHALLENGE_BYTES: usize = 32;
const NONCE_BYTES: usize = 12;
const TAG_BYTES: usize = 16;
const SEND_SCOPE: &[u8] = b"entropy-relay/send/v1";
const REVOKE_SCOPE: &[u8] = b"entropy-relay/revoke/v1";
const RATE_STATE_CAP: usize = 4096;

/// Tunable relay limits. Defaults suit a self-hosted single host; the binary
/// that owns `main` chooses the real values.
#[derive(Clone, Debug)]
pub struct RelayConfig {
    /// How long an enrollment stays open for challenge completion.
    pub pending_ttl_secs: u64,
    /// How long an activated binding and its capabilities stay valid.
    pub binding_ttl_secs: u64,
    /// Maximum requests per source within the window.
    pub rate_limit_max: u32,
    /// Length of the fixed rate-limit window, in seconds.
    pub rate_limit_window_secs: u64,
    /// Maximum request body size, in bytes.
    pub max_body_bytes: usize,
    /// Maximum number of distinct rate-limit source keys kept in memory. Once
    /// the cap is full of live windows, a new source key is refused until an
    /// old window expires.
    pub rate_limit_state_cap: usize,
    /// Maximum number of wake deliveries in flight. Keep this below the
    /// number of request worker threads: the reserved worker keeps install
    /// endpoints (enroll, complete, revoke) servable during a wake flood.
    /// Overflowing wakes are shed as retryable, never queued or replayed.
    pub max_concurrent_wake_sends: usize,
    /// Reverse proxies whose `X-Forwarded-For` header names the client. For
    /// every other peer, the source is the peer address.
    pub trusted_proxies: Vec<std::net::IpAddr>,
}

impl Default for RelayConfig {
    fn default() -> Self {
        Self {
            pending_ttl_secs: 300,
            binding_ttl_secs: 86_400,
            rate_limit_max: 60,
            rate_limit_window_secs: 10,
            max_body_bytes: 8_192,
            rate_limit_state_cap: RATE_STATE_CAP,
            max_concurrent_wake_sends: 3,
            trusted_proxies: Vec::new(),
        }
    }
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn sha256(bytes: &[u8]) -> Vec<u8> {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher.finalize().to_vec()
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

/// 32 random bytes from two UUID v4 values; the relay has no other RNG need.
fn random_bytes() -> Vec<u8> {
    let mut out = Uuid::new_v4().as_bytes().to_vec();
    out.extend_from_slice(Uuid::new_v4().as_bytes());
    debug_assert_eq!(out.len(), CHALLENGE_BYTES);
    out
}

/// Derive one scoped capability: SHA-256 over the binding's initiation hash,
/// the binding id and a scope label. Only the relay holds the initiation
/// hash, so a capability cannot be forged without the client's secret.
fn derive_capability(initiation_hash: &[u8], binding_id: &str, scope: &[u8]) -> Vec<u8> {
    let mut hasher = Sha256::new();
    hasher.update(initiation_hash);
    hasher.update(binding_id.as_bytes());
    hasher.update(scope);
    hasher.finalize().to_vec()
}

fn valid_identifier(value: &str, max_len: usize) -> bool {
    !value.is_empty()
        && value.len() <= max_len
        && value.bytes().all(|byte| (0x20..0x7f).contains(&byte))
}

fn decode_bounded(value: &str, min: usize, max: usize) -> Option<Vec<u8>> {
    let decoded = STANDARD.decode(value).ok()?;
    (min..=max).contains(&decoded.len()).then_some(decoded)
}

// ---------------------------------------------------------------------------
// Store
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub enum StoreError {
    /// A domain conflict, for example a registration that is already bound.
    Conflict,
    /// Token encryption or decryption failed.
    Crypto,
    Sql(rusqlite::Error),
}

impl From<rusqlite::Error> for StoreError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sql(error)
    }
}

/// State of one `(controller_id, registration_id)` pair found during enroll.
pub enum PairLookup {
    /// No live row; a new enrollment may be created.
    Absent,
    /// An unexpired pending enrollment held by this exact client material.
    /// A retry must prove the token, the client nonce and the initiation
    /// secret hash before its challenge may be reset.
    Pending {
        binding_id: String,
        client_nonce: Vec<u8>,
        target: Target,
        initiation_hash: Vec<u8>,
    },
    /// An activated binding; a new install cannot replace it with a token.
    Active { binding_id: String },
}

pub struct NewBinding {
    pub binding_id: String,
    pub controller_id: String,
    pub registration_id: String,
    pub target: Target,
    pub client_nonce: Vec<u8>,
    pub initiation_secret: Vec<u8>,
    pub challenge: Vec<u8>,
    pub now: i64,
    pub pending_ttl_secs: i64,
}

#[derive(Debug)]
pub enum CompleteOutcome {
    Issued {
        send_capability: String,
        revoke_capability: String,
        expires_at: i64,
    },
    Unknown,
    AlreadyCompleted,
    Revoked,
    Expired,
    BadChallenge,
    BadSecret,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Transport {
    #[default]
    Fcm,
    UnifiedPush,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Target {
    transport: Transport,
    token: String,
}

impl std::fmt::Debug for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Target([redacted])")
    }
}

#[derive(Debug)]
pub enum WakeOutcome {
    Wakeable { binding_id: String, target: Target },
    Unknown,
    Revoked,
    Expired,
    BadCapability,
}

#[derive(Debug)]
pub enum RevokeOutcome {
    Done,
    Unknown,
    AlreadyRevoked,
    Expired,
    BadCapability,
}

struct BindingRecord {
    binding_id: String,
    token_enc: Vec<u8>,
    client_nonce: Vec<u8>,
    initiation_hash: Vec<u8>,
    challenge_hash: Option<Vec<u8>>,
    status: String,
    expires_at: i64,
}

fn map_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<BindingRecord> {
    Ok(BindingRecord {
        binding_id: row.get(0)?,
        token_enc: row.get(1)?,
        client_nonce: row.get(2)?,
        initiation_hash: row.get(3)?,
        challenge_hash: row.get(4)?,
        status: row.get(5)?,
        expires_at: row.get(6)?,
    })
}

fn fetch_by_id(
    conn: &rusqlite::Connection,
    binding_id: &str,
) -> rusqlite::Result<Option<BindingRecord>> {
    conn.query_row(
        "SELECT binding_id, token_enc, client_nonce, \
         initiation_hash, challenge_hash, status, expires_at \
         FROM bindings WHERE binding_id = ?1",
        rusqlite::params![binding_id],
        map_record,
    )
    .optional()
}

fn is_constraint_violation(error: &rusqlite::Error) -> bool {
    match error {
        rusqlite::Error::SqliteFailure(ffi_error, _) => {
            matches!(
                ffi_error.code,
                rusqlite::ffi::ErrorCode::ConstraintViolation
            )
        }
        _ => false,
    }
}

/// The relay's own SQLite state, separate from every harness database.
/// Push destinations are encrypted at rest with the external relay key (AES-256-GCM,
/// random 12-byte nonce per write); hashes and capabilities are one-way.
pub struct Store {
    conn: Mutex<rusqlite::Connection>,
    cipher: Aes256Gcm,
}

impl Store {
    fn new(conn: rusqlite::Connection, key: &[u8; 32]) -> Result<Self, StoreError> {
        conn.busy_timeout(Duration::from_secs(5))?;
        let key =
            aes_gcm::Key::<Aes256Gcm>::try_from(key.as_slice()).map_err(|_| StoreError::Crypto)?;
        let cipher = Aes256Gcm::new(&key);
        let store = Self {
            conn: Mutex::new(conn),
            cipher,
        };
        store.init_schema()?;
        Ok(store)
    }

    /// Open (creating if needed) the relay database file.
    pub fn open(path: &Path, key: &[u8; 32]) -> Result<Self, StoreError> {
        Ok(Self::new(rusqlite::Connection::open(path)?, key)?)
    }

    pub fn open_in_memory(key: &[u8; 32]) -> Result<Self, StoreError> {
        Ok(Self::new(rusqlite::Connection::open_in_memory()?, key)?)
    }

    fn init_schema(&self) -> Result<(), StoreError> {
        let conn = self.lock();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS bindings (
                binding_id      TEXT PRIMARY KEY,
                controller_id   TEXT NOT NULL,
                registration_id TEXT NOT NULL,
                token_enc       BLOB NOT NULL,
                client_nonce    BLOB NOT NULL,
                initiation_hash BLOB NOT NULL,
                challenge_hash  BLOB,
                status          TEXT NOT NULL
                                CHECK (status IN ('pending','active','revoked')),
                created_at      INTEGER NOT NULL,
                expires_at      INTEGER NOT NULL
            );
            CREATE UNIQUE INDEX IF NOT EXISTS bindings_pair_live
                ON bindings (controller_id, registration_id)
                WHERE status <> 'revoked';",
        )?;
        Ok(())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, rusqlite::Connection> {
        self.conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn encrypt_token(&self, target: &Target) -> Result<Vec<u8>, StoreError> {
        // Existing FCM rows are UTF-8. An invalid UTF-8 tag binds the new
        // transport inside the ciphertext and makes old binaries fail closed.
        let mut plaintext = Vec::new();
        if target.transport == Transport::UnifiedPush {
            plaintext.push(0xff);
        }
        plaintext.extend_from_slice(target.token.as_bytes());
        let nonce = Nonce::<Aes256Gcm>::try_generate().map_err(|_| StoreError::Crypto)?;
        let ciphertext = self
            .cipher
            .encrypt(&nonce, plaintext.as_slice())
            .map_err(|_| StoreError::Crypto)?;
        let mut blob = Vec::with_capacity(NONCE_BYTES + ciphertext.len());
        blob.extend_from_slice(nonce.as_slice());
        blob.extend_from_slice(&ciphertext);
        Ok(blob)
    }

    fn decrypt_token(&self, blob: &[u8]) -> Result<Target, StoreError> {
        if blob.len() < NONCE_BYTES + TAG_BYTES {
            return Err(StoreError::Crypto);
        }
        let (nonce_bytes, ciphertext) = blob.split_at(NONCE_BYTES);
        let nonce = <&Nonce<Aes256Gcm>>::try_from(nonce_bytes).map_err(|_| StoreError::Crypto)?;
        let plaintext = self
            .cipher
            .decrypt(nonce, ciphertext)
            .map_err(|_| StoreError::Crypto)?;
        let (transport, bytes) = match plaintext.strip_prefix(&[0xff]) {
            Some(bytes) => (Transport::UnifiedPush, bytes),
            None => (Transport::Fcm, plaintext.as_slice()),
        };
        Ok(Target {
            transport,
            token: std::str::from_utf8(bytes)
                .map_err(|_| StoreError::Crypto)?
                .into(),
        })
    }

    /// Look up one registration pair. Expired pending rows and revoked rows
    /// are cleaned here so they never block a fresh enrollment.
    pub fn lookup_pair(
        &self,
        controller_id: &str,
        registration_id: &str,
        now: i64,
    ) -> Result<PairLookup, StoreError> {
        let conn = self.lock();
        conn.execute(
            "DELETE FROM bindings
             WHERE controller_id = ?1 AND registration_id = ?2
               AND ((status = 'pending' AND expires_at <= ?3) OR status = 'revoked')",
            rusqlite::params![controller_id, registration_id, now],
        )?;
        let row: Option<BindingRecord> = conn
            .query_row(
                "SELECT binding_id, token_enc, client_nonce, \
                 initiation_hash, challenge_hash, status, expires_at \
                 FROM bindings
                 WHERE controller_id = ?1 AND registration_id = ?2 AND status <> 'revoked'",
                rusqlite::params![controller_id, registration_id],
                map_record,
            )
            .optional()?;
        match row {
            None => Ok(PairLookup::Absent),
            Some(record) if record.status == "active" => Ok(PairLookup::Active {
                binding_id: record.binding_id,
            }),
            Some(record) => Ok(PairLookup::Pending {
                binding_id: record.binding_id,
                client_nonce: record.client_nonce,
                target: self.decrypt_token(&record.token_enc)?,
                initiation_hash: record.initiation_hash,
            }),
        }
    }

    pub fn insert_pending(&self, binding: NewBinding) -> Result<(), StoreError> {
        let conn = self.lock();
        let token_enc = self.encrypt_token(&binding.target)?;
        let initiation_hash = sha256(&binding.initiation_secret);
        let challenge_hash = sha256(&binding.challenge);
        let expires_at = binding.now.saturating_add(binding.pending_ttl_secs);
        let result = conn.execute(
            "INSERT INTO bindings
                (binding_id, controller_id, registration_id, token_enc, client_nonce,
                 initiation_hash, challenge_hash, status, created_at, expires_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', ?8, ?9)",
            rusqlite::params![
                binding.binding_id,
                binding.controller_id,
                binding.registration_id,
                token_enc,
                binding.client_nonce,
                initiation_hash,
                challenge_hash,
                binding.now,
                expires_at,
            ],
        );
        match result {
            Ok(_) => Ok(()),
            Err(error) if is_constraint_violation(&error) => Err(StoreError::Conflict),
            Err(error) => Err(error.into()),
        }
    }

    /// Replace the challenge of a pending enrollment (client retry after a
    /// transient delivery failure). Returns false if the row is gone or no
    /// longer pending.
    pub fn reset_challenge(&self, binding_id: &str, challenge: &[u8]) -> Result<bool, StoreError> {
        let conn = self.lock();
        let updated = conn.execute(
            "UPDATE bindings SET challenge_hash = ?1
             WHERE binding_id = ?2 AND status = 'pending'",
            rusqlite::params![sha256(challenge), binding_id],
        )?;
        Ok(updated == 1)
    }

    /// Consume the challenge and activate the binding, issuing the two scoped
    /// capabilities. Everything happens under one lock hold.
    pub fn complete(
        &self,
        pending_id: &str,
        challenge: &[u8],
        initiation_secret: &[u8],
        now: i64,
        binding_ttl_secs: i64,
    ) -> Result<CompleteOutcome, StoreError> {
        let conn = self.lock();
        let Some(record) = fetch_by_id(&conn, pending_id)? else {
            return Ok(CompleteOutcome::Unknown);
        };
        match record.status.as_str() {
            "revoked" => return Ok(CompleteOutcome::Revoked),
            "active" => return Ok(CompleteOutcome::AlreadyCompleted),
            _ => {}
        }
        if record.expires_at <= now {
            conn.execute(
                "DELETE FROM bindings WHERE binding_id = ?1",
                rusqlite::params![pending_id],
            )?;
            return Ok(CompleteOutcome::Expired);
        }
        let stored_challenge = record.challenge_hash.as_deref().unwrap_or(&[]);
        if !ct_eq(&sha256(challenge), stored_challenge) {
            return Ok(CompleteOutcome::BadChallenge);
        }
        if !ct_eq(&sha256(initiation_secret), &record.initiation_hash) {
            return Ok(CompleteOutcome::BadSecret);
        }
        let expires_at = now.saturating_add(binding_ttl_secs);
        conn.execute(
            "UPDATE bindings SET status = 'active', expires_at = ?1, challenge_hash = NULL
             WHERE binding_id = ?2 AND status = 'pending'",
            rusqlite::params![expires_at, pending_id],
        )?;
        let send_capability =
            derive_capability(&record.initiation_hash, &record.binding_id, SEND_SCOPE);
        let revoke_capability =
            derive_capability(&record.initiation_hash, &record.binding_id, REVOKE_SCOPE);
        Ok(CompleteOutcome::Issued {
            send_capability: STANDARD.encode(send_capability),
            revoke_capability: STANDARD.encode(revoke_capability),
            expires_at,
        })
    }

    /// Verify a controller's send capability for one exact binding and
    /// return the decrypted token for the wake delivery.
    pub fn wake(
        &self,
        controller_id: &str,
        registration_id: &str,
        capability: &[u8],
        now: i64,
    ) -> Result<WakeOutcome, StoreError> {
        let conn = self.lock();
        let live: Option<BindingRecord> = conn
            .query_row(
                "SELECT binding_id, token_enc, client_nonce, \
                 initiation_hash, challenge_hash, status, expires_at \
                 FROM bindings
                 WHERE controller_id = ?1 AND registration_id = ?2 AND status <> 'revoked'",
                rusqlite::params![controller_id, registration_id],
                map_record,
            )
            .optional()?;
        let Some(record) = live else {
            let revoked: Option<BindingRecord> = conn
                .query_row(
                    "SELECT binding_id, token_enc, client_nonce, \
                     initiation_hash, challenge_hash, status, expires_at \
                     FROM bindings
                     WHERE controller_id = ?1 AND registration_id = ?2 AND status = 'revoked'
                     ORDER BY created_at DESC LIMIT 1",
                    rusqlite::params![controller_id, registration_id],
                    map_record,
                )
                .optional()?;
            return Ok(if revoked.is_some() {
                WakeOutcome::Revoked
            } else {
                WakeOutcome::Unknown
            });
        };
        if record.status == "pending" {
            // Capabilities are issued only at completion; do not leak state.
            return Ok(WakeOutcome::BadCapability);
        }
        if record.expires_at <= now {
            conn.execute(
                "DELETE FROM bindings WHERE binding_id = ?1",
                rusqlite::params![record.binding_id],
            )?;
            return Ok(WakeOutcome::Expired);
        }
        let expected = derive_capability(&record.initiation_hash, &record.binding_id, SEND_SCOPE);
        if !ct_eq(&expected, capability) {
            return Ok(WakeOutcome::BadCapability);
        }
        let target = self.decrypt_token(&record.token_enc)?;
        Ok(WakeOutcome::Wakeable {
            binding_id: record.binding_id,
            target,
        })
    }

    /// Verify a client's revoke capability and mark the binding revoked.
    pub fn revoke(
        &self,
        binding_id: &str,
        capability: &[u8],
        now: i64,
    ) -> Result<RevokeOutcome, StoreError> {
        let conn = self.lock();
        let Some(record) = fetch_by_id(&conn, binding_id)? else {
            return Ok(RevokeOutcome::Unknown);
        };
        if record.status == "revoked" {
            return Ok(RevokeOutcome::AlreadyRevoked);
        }
        if record.status == "pending" {
            return Ok(RevokeOutcome::BadCapability);
        }
        if record.expires_at <= now {
            conn.execute(
                "DELETE FROM bindings WHERE binding_id = ?1",
                rusqlite::params![binding_id],
            )?;
            return Ok(RevokeOutcome::Expired);
        }
        let expected = derive_capability(&record.initiation_hash, &record.binding_id, REVOKE_SCOPE);
        if !ct_eq(&expected, capability) {
            return Ok(RevokeOutcome::BadCapability);
        }
        conn.execute(
            "UPDATE bindings SET status = 'revoked'
             WHERE binding_id = ?1 AND status = 'active'",
            rusqlite::params![binding_id],
        )?;
        Ok(RevokeOutcome::Done)
    }

    /// Remove one binding (pruning unregistered tokens).
    pub fn delete(&self, binding_id: &str) -> Result<(), StoreError> {
        let conn = self.lock();
        conn.execute(
            "DELETE FROM bindings WHERE binding_id = ?1",
            rusqlite::params![binding_id],
        )?;
        Ok(())
    }

    /// Remove a pending binding only if it is still pending and still carries
    /// the challenge this delivery attempt sent. A challenge superseded by a
    /// retry, or a binding already activated by a completion, survives a late
    /// rejection. Returns whether the row was removed.
    pub fn delete_pending_challenge(
        &self,
        binding_id: &str,
        challenge: &[u8],
    ) -> Result<bool, StoreError> {
        let conn = self.lock();
        let deleted = conn.execute(
            "DELETE FROM bindings
             WHERE binding_id = ?1 AND status = 'pending' AND challenge_hash = ?2",
            rusqlite::params![binding_id, sha256(challenge)],
        )?;
        Ok(deleted == 1)
    }

    /// Opportunistic sweep of every expired row.
    pub fn purge_expired(&self, now: i64) -> Result<(), StoreError> {
        let conn = self.lock();
        conn.execute(
            "DELETE FROM bindings WHERE expires_at <= ?1",
            rusqlite::params![now],
        )?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Rate limiting
// ---------------------------------------------------------------------------

/// Fixed-window request cap per source address. In-memory only: the relay is
/// a single process, and a restart simply opens a fresh window.
struct RateLimiter {
    max: u32,
    window_secs: u64,
    state_cap: usize,
    state: Mutex<HashMap<String, (u64, u32)>>,
}

impl RateLimiter {
    fn new(max: u32, window_secs: u64, state_cap: usize) -> Self {
        Self {
            max,
            window_secs,
            state_cap,
            state: Mutex::new(HashMap::new()),
        }
    }

    /// `Ok(())` when the request may proceed; `Err(retry_after_secs)` when the
    /// source has spent its window budget, or when the state cap is full of
    /// live windows and the source key is new.
    fn allow(&self, source: &str, now: u64) -> Result<(), u64> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.len() >= self.state_cap && !state.contains_key(source) {
            state.retain(|_, (start, _)| start.saturating_add(self.window_secs) > now);
            if state.len() >= self.state_cap {
                // Retry when the oldest live window releases its slot.
                let oldest = state
                    .values()
                    .map(|(start, _)| start.saturating_add(self.window_secs))
                    .min()
                    .unwrap_or(now.saturating_add(self.window_secs));
                return Err(oldest.saturating_sub(now).max(1));
            }
        }
        let entry = state.entry(source.to_string()).or_insert((now, 0));
        if entry.0.saturating_add(self.window_secs) <= now {
            *entry = (now, 0);
        }
        if entry.1 >= self.max {
            Err(entry
                .0
                .saturating_add(self.window_secs)
                .saturating_sub(now)
                .max(1))
        } else {
            entry.1 += 1;
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------
// Wake send gate
// ---------------------------------------------------------------------------

/// Caps concurrent wake deliveries so a slow transport cannot turn a wake
/// burst into an unbounded worker queue. The cap stays below the worker
/// count, which reserves a worker for install endpoints; enrollment sends
/// are not gated at all. Overflowing wakes are shed immediately as retryable:
/// never queued, never replayed by the relay.
struct SendGate {
    limit: usize,
    inflight: AtomicUsize,
}

impl SendGate {
    fn new(limit: usize) -> Self {
        Self {
            limit: limit.max(1),
            inflight: AtomicUsize::new(0),
        }
    }

    /// Reserves a send slot when one is free. `None` sheds the caller.
    fn try_acquire(&self) -> Option<SendSlot<'_>> {
        let mut observed = self.inflight.load(Ordering::Acquire);
        loop {
            if observed >= self.limit {
                return None;
            }
            match self.inflight.compare_exchange_weak(
                observed,
                observed + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Some(SendSlot { gate: self }),
                Err(current) => observed = current,
            }
        }
    }
}

/// A reserved wake send slot. Releases the slot on drop.
struct SendSlot<'a> {
    gate: &'a SendGate,
}

impl Drop for SendSlot<'_> {
    fn drop(&mut self) {
        self.gate.inflight.fetch_sub(1, Ordering::AcqRel);
    }
}

// ---------------------------------------------------------------------------
// HTTP boundary
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EnrollRequest {
    controller_id: String,
    registration_id: String,
    token: String,
    #[serde(default)]
    transport: Transport,
    /// Base64 of at least 16 random bytes; echoed in the challenge.
    client_nonce: String,
    /// Base64 of at least 16 random bytes; presented again at completion.
    initiation_secret: String,
}

#[derive(Serialize)]
struct PendingIdResponse {
    pending_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CompleteRequest {
    pending_id: String,
    challenge: String,
    initiation_secret: String,
}

#[derive(Serialize)]
struct CompleteResponse {
    binding_id: String,
    send_capability: String,
    revoke_capability: String,
    expires_at: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WakeRequest {
    controller_id: String,
    registration_id: String,
    capability: String,
}

#[derive(Serialize)]
struct DeliveredResponse {
    delivered: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RevokeRequest {
    binding_id: String,
    capability: String,
}

#[derive(Serialize)]
struct RevokedResponse {
    revoked: bool,
}

// Install endpoints use explicit one-time proofs or capabilities, never
// ambient browser credentials. Controller-only wake requests do not use CORS.
fn install_endpoint(request: &tiny_http::Request) -> bool {
    RelayHttp::is_install_path(request.url())
}

fn respond_json(
    request: tiny_http::Request,
    status: u16,
    body: &str,
    retry_after_secs: Option<u64>,
) -> std::io::Result<()> {
    let mut response = tiny_http::Response::from_string(body.to_string())
        .with_header(
            tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..])
                .expect("static header"),
        )
        .with_status_code(status);
    if install_endpoint(&request) {
        response = response
            .with_header(
                "Access-Control-Allow-Origin: *"
                    .parse::<tiny_http::Header>()
                    .unwrap(),
            )
            .with_header(
                "Cache-Control: no-store"
                    .parse::<tiny_http::Header>()
                    .unwrap(),
            );
    }
    if let Some(secs) = retry_after_secs {
        response = response.with_header(
            tiny_http::Header::from_bytes(&b"Retry-After"[..], secs.to_string().as_bytes())
                .expect("ascii header"),
        );
    }
    request.respond(response)
}

fn respond_error(request: tiny_http::Request, status: u16, code: &str) -> std::io::Result<()> {
    respond_json(request, status, &format!(r#"{{"error":"{code}"}}"#), None)
}

/// The wake gate is full: shed the request as retryable with a retry hint.
/// Nothing was delivered, the binding stays active and the relay will not
/// replay the wake; the controller decides when to retry.
fn respond_overload(request: tiny_http::Request) -> std::io::Result<()> {
    respond_json(request, 503, r#"{"error":"delivery_retryable"}"#, Some(1))
}

fn respond_store_error(request: tiny_http::Request, error: StoreError) -> std::io::Result<()> {
    match error {
        StoreError::Conflict => respond_error(request, 409, "registration_conflict"),
        _ => respond_error(request, 500, "internal_error"),
    }
}

fn read_body(request: &mut tiny_http::Request, max_bytes: usize) -> std::io::Result<Vec<u8>> {
    let mut body = Vec::new();
    request
        .as_reader()
        .take(max_bytes as u64 + 1)
        .read_to_end(&mut body)?;
    Ok(body)
}

/// The callable HTTP handler. One instance owns the store, the delivery
/// transport and the limits; `handle` serves one request and responds.
pub struct RelayHttp {
    store: Store,
    fcm: Option<Arc<dyn Delivery>>,
    unifiedpush: Option<Arc<dyn Delivery>>,
    config: RelayConfig,
    rate: RateLimiter,
    wake_gate: SendGate,
}

impl RelayHttp {
    pub fn new(store: Store, delivery: Arc<dyn Delivery>, config: RelayConfig) -> Self {
        Self::with_transports(store, Some(delivery), None, config)
    }

    pub fn with_transports(
        store: Store,
        fcm: Option<Arc<dyn Delivery>>,
        unifiedpush: Option<Arc<dyn Delivery>>,
        config: RelayConfig,
    ) -> Self {
        let rate = RateLimiter::new(
            config.rate_limit_max,
            config.rate_limit_window_secs,
            config.rate_limit_state_cap,
        );
        let wake_gate = SendGate::new(config.max_concurrent_wake_sends);
        Self {
            store,
            fcm,
            unifiedpush,
            config,
            rate,
            wake_gate,
        }
    }

    fn delivery(&self, target: &Target) -> Option<&dyn Delivery> {
        match target.transport {
            Transport::Fcm if crate::fcm::valid_token(&target.token) => self.fcm.as_deref(),
            Transport::Fcm => None,
            Transport::UnifiedPush => self.unifiedpush.as_deref(),
        }
        .filter(|adapter| adapter.accepts(&target.token))
    }

    fn send(&self, target: &Target, data: &BTreeMap<String, String>) -> Result<(), DeliveryError> {
        self.delivery(target)
            .ok_or(DeliveryError::Rejected)?
            .send(&target.token, data)
    }

    pub(crate) fn is_install_path(url: &str) -> bool {
        matches!(
            url.split('?').next(),
            Some("/v1/enroll" | "/v1/enroll/complete" | "/v1/revoke")
        )
    }

    pub(crate) fn trusted_proxies(&self) -> &[std::net::IpAddr] {
        &self.config.trusted_proxies
    }

    pub(crate) fn max_body_bytes(&self) -> usize {
        self.config.max_body_bytes
    }

    /// Serve one request. An unread body is not bounded here: a network
    /// listener must go through the guard.
    pub fn handle(&self, request: tiny_http::Request) -> std::io::Result<()> {
        let source = request
            .remote_addr()
            .map(|addr| addr.ip().to_string())
            .unwrap_or_else(|| "unknown".to_string());
        self.handle_from(request, &source)
    }

    /// Serve one request and count it against `source`.
    pub(crate) fn handle_from(
        &self,
        request: tiny_http::Request,
        source: &str,
    ) -> std::io::Result<()> {
        let now = now_secs();
        // Wakes have their own budget: other traffic cannot use it up.
        let key = match request.url().split('?').next() {
            Some("/v1/wake") => format!("wake {source}"),
            _ => source.to_string(),
        };
        if let Err(retry_after) = self.rate.allow(&key, now.max(0) as u64) {
            return respond_json(
                request,
                429,
                r#"{"error":"rate_limited"}"#,
                Some(retry_after),
            );
        }
        if request.method() == &tiny_http::Method::Options && install_endpoint(&request) {
            let mut response = tiny_http::Response::empty(204);
            for field in [
                "Access-Control-Allow-Origin: *",
                "Access-Control-Allow-Methods: POST",
                "Access-Control-Allow-Headers: Content-Type",
                "Access-Control-Max-Age: 600",
            ] {
                response = response.with_header(field.parse::<tiny_http::Header>().unwrap());
            }
            return request.respond(response);
        }
        if request.method() != &tiny_http::Method::Post {
            return respond_error(request, 405, "method_not_allowed");
        }
        match request.url().split('?').next().unwrap_or("/") {
            "/v1/enroll" => self.handle_enroll(request, now),
            "/v1/enroll/complete" => self.handle_complete(request, now),
            "/v1/wake" => self.handle_wake(request),
            "/v1/revoke" => self.handle_revoke(request),
            _ => respond_error(request, 404, "unknown_endpoint"),
        }
    }

    fn handle_enroll(&self, mut request: tiny_http::Request, now: i64) -> std::io::Result<()> {
        let body = read_body(&mut request, self.config.max_body_bytes)?;
        if body.len() > self.config.max_body_bytes {
            return respond_error(request, 413, "payload_too_large");
        }
        let enroll: EnrollRequest = match serde_json::from_slice(&body) {
            Ok(value) => value,
            Err(_) => return respond_error(request, 400, "bad_request"),
        };
        if !valid_identifier(&enroll.controller_id, MAX_ID_LEN)
            || !valid_identifier(&enroll.registration_id, MAX_ID_LEN)
            || !valid_identifier(
                &enroll.token,
                if enroll.transport == Transport::Fcm {
                    MAX_TOKEN_LEN
                } else {
                    4096
                },
            )
        {
            return respond_error(request, 400, "bad_request");
        }
        let Some(client_nonce) =
            decode_bounded(&enroll.client_nonce, MIN_SECRET_BYTES, MAX_SECRET_BYTES)
        else {
            return respond_error(request, 400, "bad_request");
        };
        let Some(initiation_secret) = decode_bounded(
            &enroll.initiation_secret,
            MIN_SECRET_BYTES,
            MAX_SECRET_BYTES,
        ) else {
            return respond_error(request, 400, "bad_request");
        };

        let target = Target {
            transport: enroll.transport,
            token: enroll.token.clone(),
        };
        if self.delivery(&target).is_none() {
            return respond_error(request, 400, "bad_request");
        }
        if let Err(error) = self.store.purge_expired(now) {
            return respond_store_error(request, error);
        }
        match self
            .store
            .lookup_pair(&enroll.controller_id, &enroll.registration_id, now)
        {
            Ok(PairLookup::Absent) => self.create_pending(
                request,
                &enroll,
                target,
                client_nonce,
                initiation_secret,
                now,
            ),
            Ok(PairLookup::Active { .. }) => {
                // Another install may never replace a live binding with a token.
                respond_error(request, 409, "registration_conflict")
            }
            Ok(PairLookup::Pending {
                binding_id,
                client_nonce: stored_nonce,
                target: stored_target,
                initiation_hash,
            }) => {
                // A retry must prove the full original initiation material:
                // token, client nonce and initiation secret. The secret never
                // travels on the push channel, so its proof is what stops an
                // observer from resetting the pending.
                if stored_nonce != client_nonce
                    || stored_target != target
                    || !ct_eq(&sha256(&initiation_secret), &initiation_hash)
                {
                    return respond_error(request, 409, "registration_conflict");
                }
                // Same client material: retry the delivery of this pending.
                let challenge = random_bytes();
                match self.store.reset_challenge(&binding_id, &challenge) {
                    Ok(true) => self.deliver_challenge(
                        request,
                        &stored_target,
                        &binding_id,
                        &client_nonce,
                        &challenge,
                    ),
                    Ok(false) => respond_error(request, 409, "registration_conflict"),
                    Err(error) => respond_store_error(request, error),
                }
            }
            Err(error) => respond_store_error(request, error),
        }
    }

    fn create_pending(
        &self,
        request: tiny_http::Request,
        enroll: &EnrollRequest,
        target: Target,
        client_nonce: Vec<u8>,
        initiation_secret: Vec<u8>,
        now: i64,
    ) -> std::io::Result<()> {
        let binding_id = Uuid::new_v4().to_string();
        let challenge = random_bytes();
        let binding = NewBinding {
            binding_id: binding_id.clone(),
            controller_id: enroll.controller_id.clone(),
            registration_id: enroll.registration_id.clone(),
            target: target.clone(),
            client_nonce: client_nonce.clone(),
            initiation_secret,
            challenge: challenge.clone(),
            now,
            pending_ttl_secs: i64::try_from(self.config.pending_ttl_secs).unwrap_or(i64::MAX),
        };
        match self.store.insert_pending(binding) {
            Ok(()) => {
                self.deliver_challenge(request, &target, &binding_id, &client_nonce, &challenge)
            }
            Err(StoreError::Conflict) => respond_error(request, 409, "registration_conflict"),
            Err(error) => respond_store_error(request, error),
        }
    }

    fn deliver_challenge(
        &self,
        request: tiny_http::Request,
        target: &Target,
        pending_id: &str,
        client_nonce: &[u8],
        challenge: &[u8],
    ) -> std::io::Result<()> {
        let mut data = BTreeMap::new();
        data.insert("kind".to_string(), "challenge".to_string());
        data.insert("pending_id".to_string(), pending_id.to_string());
        data.insert("nonce".to_string(), STANDARD.encode(client_nonce));
        data.insert("challenge".to_string(), STANDARD.encode(challenge));
        match self.send(target, &data) {
            Ok(()) => {
                let response = PendingIdResponse {
                    pending_id: pending_id.to_string(),
                };
                respond_json(
                    request,
                    200,
                    &serde_json::to_string(&response).expect("serialize"),
                    None,
                )
            }
            Err(DeliveryError::Retryable) => respond_error(request, 503, "delivery_retryable"),
            Err(DeliveryError::Unregistered) => {
                self.reject_challenge(request, pending_id, challenge, 410, "unregistered")
            }
            Err(DeliveryError::Rejected) => {
                self.reject_challenge(request, pending_id, challenge, 422, "delivery_rejected")
            }
        }
    }

    /// Prune a pending binding after a rejected challenge delivery. The row
    /// is removed only while it is still pending and still carries the
    /// challenge that was delivered; a superseding retry or an activated
    /// binding survives the late rejection.
    fn reject_challenge(
        &self,
        request: tiny_http::Request,
        pending_id: &str,
        challenge: &[u8],
        status: u16,
        code: &str,
    ) -> std::io::Result<()> {
        if let Err(error) = self.store.delete_pending_challenge(pending_id, challenge) {
            return respond_store_error(request, error);
        }
        respond_error(request, status, code)
    }

    fn handle_complete(&self, mut request: tiny_http::Request, now: i64) -> std::io::Result<()> {
        let body = read_body(&mut request, self.config.max_body_bytes)?;
        if body.len() > self.config.max_body_bytes {
            return respond_error(request, 413, "payload_too_large");
        }
        let complete: CompleteRequest = match serde_json::from_slice(&body) {
            Ok(value) => value,
            Err(_) => return respond_error(request, 400, "bad_request"),
        };
        if !valid_identifier(&complete.pending_id, MAX_ID_LEN) {
            return respond_error(request, 400, "bad_request");
        }
        let Some(challenge) =
            decode_bounded(&complete.challenge, MIN_SECRET_BYTES, MAX_SECRET_BYTES)
        else {
            return respond_error(request, 400, "bad_request");
        };
        let Some(initiation_secret) = decode_bounded(
            &complete.initiation_secret,
            MIN_SECRET_BYTES,
            MAX_SECRET_BYTES,
        ) else {
            return respond_error(request, 400, "bad_request");
        };
        let ttl = i64::try_from(self.config.binding_ttl_secs).unwrap_or(i64::MAX);
        match self.store.complete(
            &complete.pending_id,
            &challenge,
            &initiation_secret,
            now,
            ttl,
        ) {
            Ok(CompleteOutcome::Issued {
                send_capability,
                revoke_capability,
                expires_at,
            }) => {
                let response = CompleteResponse {
                    binding_id: complete.pending_id.clone(),
                    send_capability,
                    revoke_capability,
                    expires_at,
                };
                respond_json(
                    request,
                    200,
                    &serde_json::to_string(&response).expect("serialize"),
                    None,
                )
            }
            Ok(CompleteOutcome::Unknown) => respond_error(request, 404, "unknown_pending"),
            Ok(CompleteOutcome::AlreadyCompleted) => {
                respond_error(request, 409, "already_completed")
            }
            Ok(CompleteOutcome::Revoked) => respond_error(request, 410, "binding_revoked"),
            Ok(CompleteOutcome::Expired) => respond_error(request, 410, "pending_expired"),
            Ok(CompleteOutcome::BadChallenge) => respond_error(request, 400, "invalid_challenge"),
            Ok(CompleteOutcome::BadSecret) => {
                respond_error(request, 400, "invalid_initiation_secret")
            }
            Err(error) => respond_store_error(request, error),
        }
    }

    fn handle_wake(&self, mut request: tiny_http::Request) -> std::io::Result<()> {
        let body = read_body(&mut request, self.config.max_body_bytes)?;
        if body.len() > self.config.max_body_bytes {
            return respond_error(request, 413, "payload_too_large");
        }
        let wake: WakeRequest = match serde_json::from_slice(&body) {
            Ok(value) => value,
            Err(_) => return respond_error(request, 400, "bad_request"),
        };
        if !valid_identifier(&wake.controller_id, MAX_ID_LEN)
            || !valid_identifier(&wake.registration_id, MAX_ID_LEN)
        {
            return respond_error(request, 400, "bad_request");
        }
        let Some(capability) = decode_bounded(&wake.capability, 1, MAX_CAPABILITY_BYTES) else {
            return respond_error(request, 400, "bad_request");
        };
        let now = now_secs();
        match self
            .store
            .wake(&wake.controller_id, &wake.registration_id, &capability, now)
        {
            Ok(WakeOutcome::Wakeable { binding_id, target }) => {
                // Bound the queue: when every wake send slot is busy, shed as
                // retryable instead of blocking a worker on a slow transport.
                // The binding stays active and nothing is delivered or replayed.
                let Some(_slot) = self.wake_gate.try_acquire() else {
                    return respond_overload(request);
                };
                let mut data = BTreeMap::new();
                data.insert("kind".to_string(), "wake".to_string());
                data.insert("binding_id".to_string(), binding_id.clone());
                match self.send(&target, &data) {
                    Ok(()) => {
                        let response = DeliveredResponse { delivered: true };
                        respond_json(
                            request,
                            200,
                            &serde_json::to_string(&response).expect("serialize"),
                            None,
                        )
                    }
                    Err(DeliveryError::Retryable) => {
                        respond_error(request, 503, "delivery_retryable")
                    }
                    Err(DeliveryError::Unregistered) => {
                        self.prune_and_error(request, &binding_id, 410, "unregistered")
                    }
                    Err(DeliveryError::Rejected) => {
                        respond_error(request, 422, "delivery_rejected")
                    }
                }
            }
            Ok(WakeOutcome::Unknown) => respond_error(request, 404, "unknown_binding"),
            Ok(WakeOutcome::Revoked) => respond_error(request, 410, "binding_revoked"),
            Ok(WakeOutcome::Expired) => respond_error(request, 410, "binding_expired"),
            Ok(WakeOutcome::BadCapability) => respond_error(request, 403, "invalid_capability"),
            Err(error) => respond_store_error(request, error),
        }
    }

    fn handle_revoke(&self, mut request: tiny_http::Request) -> std::io::Result<()> {
        let body = read_body(&mut request, self.config.max_body_bytes)?;
        if body.len() > self.config.max_body_bytes {
            return respond_error(request, 413, "payload_too_large");
        }
        let revoke: RevokeRequest = match serde_json::from_slice(&body) {
            Ok(value) => value,
            Err(_) => return respond_error(request, 400, "bad_request"),
        };
        if !valid_identifier(&revoke.binding_id, MAX_ID_LEN) {
            return respond_error(request, 400, "bad_request");
        }
        let Some(capability) = decode_bounded(&revoke.capability, 1, MAX_CAPABILITY_BYTES) else {
            return respond_error(request, 400, "bad_request");
        };
        let now = now_secs();
        match self.store.revoke(&revoke.binding_id, &capability, now) {
            Ok(RevokeOutcome::Done) => {
                let response = RevokedResponse { revoked: true };
                respond_json(
                    request,
                    200,
                    &serde_json::to_string(&response).expect("serialize"),
                    None,
                )
            }
            Ok(RevokeOutcome::Unknown) => respond_error(request, 404, "unknown_binding"),
            Ok(RevokeOutcome::AlreadyRevoked) => respond_error(request, 409, "already_revoked"),
            Ok(RevokeOutcome::Expired) => respond_error(request, 410, "binding_expired"),
            Ok(RevokeOutcome::BadCapability) => respond_error(request, 403, "invalid_capability"),
            Err(error) => respond_store_error(request, error),
        }
    }

    fn prune_and_error(
        &self,
        request: tiny_http::Request,
        binding_id: &str,
        status: u16,
        code: &str,
    ) -> std::io::Result<()> {
        if let Err(error) = self.store.delete(binding_id) {
            return respond_store_error(request, error);
        }
        respond_error(request, status, code)
    }
}
