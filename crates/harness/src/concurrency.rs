//! Per-provider concurrency gates.
//!
//! Operators set a maximum number of concurrent inference requests per
//! provider. The controller hands out permits before any model call and
//! releases them after; callers can wait for a slot (agent loop, scheduler)
//! or fail fast (interactive chat with a clear "busy" answer). Nothing here
//! spawns processes or touches the provider; it is pure coordination.

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConcurrencyLimit {
    pub provider_id: String,
    /// Maximum concurrent in-flight requests. 0 means the provider refuses
    /// everything (a pause switch); absent means unlimited.
    pub max: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConcurrencyStatus {
    pub provider_id: String,
    pub max: Option<u64>,
    pub in_flight: u64,
    pub waiting: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateError {
    UnknownProvider(String),
    Busy {
        provider: String,
        max: u64,
        waited: Duration,
    },
    Persist(String),
}

impl std::fmt::Display for GateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownProvider(id) => write!(f, "no provider {id}"),
            Self::Busy { provider, max, waited } => write!(
                f,
                "provider {provider} is at its concurrency limit ({max}); waited {waited:?} — the request was not started"
            ),
            Self::Persist(msg) => write!(f, "concurrency limit store error: {msg}"),
        }
    }
}
impl std::error::Error for GateError {}

/// Live permit state for one provider.
#[derive(Debug, Default)]
struct Slot {
    max: Option<u64>,
    in_flight: u64,
    waiting: u64,
}

#[derive(Debug, Default)]
struct LiveState {
    slots: HashMap<String, Slot>,
}

impl LiveState {
    fn slot(&mut self, provider_id: &str, max: Option<u64>) -> &mut Slot {
        let entry = self
            .slots
            .entry(provider_id.to_string())
            .or_insert_with(|| Slot {
                max,
                in_flight: 0,
                waiting: 0,
            });
        entry.max = max;
        entry
    }
}

/// Durable limits plus a live permit counter. Limits are operator config in
/// SQLite; permits live in memory only, so a controller restart always starts
/// with a clean slate (no leaked slots from a crashed run).
pub struct ConcurrencyGate {
    db: crate::sqlite::SqliteDb,
    state: Mutex<LiveState>,
    /// Notified whenever a permit is released, so waiters re-check.
    released: Condvar,
}

impl ConcurrencyGate {
    const SCHEMA: &'static str = "CREATE TABLE IF NOT EXISTS provider_concurrency (
                 provider_id TEXT PRIMARY KEY, max INTEGER
             );";

    pub fn open(path: &Path) -> Result<Self, String> {
        let db = crate::sqlite::SqliteDb::open(path, Self::SCHEMA).map_err(|e| e.to_string())?;
        Ok(Self {
            db,
            state: Mutex::new(LiveState::default()),
            released: Condvar::new(),
        })
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, String> {
        // A poisoned SQLite connection stays usable.
        Ok(self.db.lock_recover())
    }

    pub fn open_in_memory() -> Result<Self, String> {
        let db =
            crate::sqlite::SqliteDb::open_in_memory(Self::SCHEMA).map_err(|e| e.to_string())?;
        Ok(Self {
            db,
            state: Mutex::new(LiveState::default()),
            released: Condvar::new(),
        })
    }

    /// Set (or clear with None) the limit for one provider.
    pub fn set_limit(&self, provider_id: &str, max: Option<u64>) -> Result<(), String> {
        self.lock()?
            .execute(
                "INSERT INTO provider_concurrency (provider_id, max) VALUES (?1, ?2)
                 ON CONFLICT(provider_id) DO UPDATE SET max=excluded.max",
                params![provider_id, max.map(|value| value as i64)],
            )
            .map_err(|e| e.to_string())?;
        let mut state = self.state.lock().unwrap();
        if let Some(slot) = state.slots.get_mut(provider_id) {
            slot.max = max;
        }
        self.released.notify_all();
        Ok(())
    }

    pub fn limit_for(&self, provider_id: &str) -> Result<Option<u64>, String> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT max FROM provider_concurrency WHERE provider_id = ?1",
            params![provider_id],
            |row| row.get::<_, Option<i64>>(0),
        )
        .optional()
        .map(|value| value.flatten().map(|value| value as u64))
        .map_err(|e| e.to_string())
    }

    pub fn limits(&self) -> Result<Vec<ConcurrencyLimit>, String> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare("SELECT provider_id, max FROM provider_concurrency ORDER BY provider_id")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                Ok(ConcurrencyLimit {
                    provider_id: row.get(0)?,
                    max: row.get::<_, Option<i64>>(1)?.unwrap_or(0) as u64,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// Acquire a permit, waiting up to `timeout` for one. On success the
    /// caller MUST call `release` when the request finishes (including on
    /// error paths) — normally via the returned `Permit` guard.
    pub fn acquire(&self, provider_id: &str, timeout: Duration) -> Result<Permit<'_>, GateError> {
        self.admit(provider_id, timeout)?;
        Ok(Permit {
            gate: self,
            provider_id: provider_id.to_string(),
        })
    }

    fn admit(&self, provider_id: &str, timeout: Duration) -> Result<(), GateError> {
        let deadline = Instant::now() + timeout;
        let mut state = self
            .state
            .lock()
            .map_err(|_| GateError::Persist("state lock poisoned".into()))?;
        let mut waiting = false;
        loop {
            let limit = self.limit_for(provider_id).map_err(GateError::Persist)?;
            let slot = state.slot(provider_id, limit);
            let admitted = match slot.max {
                None => true,
                Some(max) => slot.in_flight < max,
            };
            if admitted {
                slot.in_flight += 1;
                if waiting {
                    slot.waiting -= 1;
                }
                return Ok(());
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                let max = slot.max.unwrap_or(0);
                let waited = timeout;
                if waiting {
                    slot.waiting -= 1;
                }
                return Err(GateError::Busy {
                    provider: provider_id.to_string(),
                    max,
                    waited,
                });
            }
            if !waiting {
                slot.waiting += 1;
                waiting = true;
            }
            let (guard, timeout_result) = self
                .released
                .wait_timeout(state, remaining.min(Duration::from_millis(250)))
                .map_err(|_| GateError::Persist("state lock poisoned".into()))?;
            state = guard;
            if timeout_result.timed_out() {
                // Loop re-checks the deadline.
            }
        }
    }

    /// Try to acquire without waiting. Useful for interactive paths that
    /// should answer immediately.
    pub fn try_acquire(&self, provider_id: &str) -> Result<Permit<'_>, GateError> {
        self.acquire(provider_id, Duration::ZERO)
    }

    pub(crate) fn try_acquire_owned(
        self: &Arc<Self>,
        provider_id: &str,
    ) -> Result<OwnedPermit, GateError> {
        self.acquire_owned(provider_id, Duration::ZERO)
    }

    pub(crate) fn acquire_owned(
        self: &Arc<Self>,
        provider_id: &str,
        timeout: Duration,
    ) -> Result<OwnedPermit, GateError> {
        self.admit(provider_id, timeout)?;
        Ok(OwnedPermit {
            gate: self.clone(),
            provider_id: provider_id.to_string(),
        })
    }

    fn release(&self, provider_id: &str) {
        if let Ok(mut state) = self.state.lock() {
            if let Some(slot) = state.slots.get_mut(provider_id) {
                slot.in_flight = slot.in_flight.saturating_sub(1);
            }
        }
        self.released.notify_all();
    }

    /// Current counters for the settings UI. `max` reflects the stored limit.
    pub fn status(&self, provider_id: &str) -> Result<ConcurrencyStatus, String> {
        let max = self.limit_for(provider_id)?;
        let state = self.state.lock().unwrap();
        let slot = state.slots.get(provider_id);
        Ok(ConcurrencyStatus {
            provider_id: provider_id.to_string(),
            max,
            in_flight: slot.map(|slot| slot.in_flight).unwrap_or(0),
            waiting: slot.map(|slot| slot.waiting).unwrap_or(0),
        })
    }

    pub fn status_all(&self) -> Result<Vec<ConcurrencyStatus>, String> {
        let ids: Vec<String> = self
            .limits()?
            .into_iter()
            .map(|limit| limit.provider_id)
            .collect();
        Ok(ids
            .into_iter()
            .filter_map(|id| self.status(&id).ok())
            .collect())
    }
}

/// RAII permit: releases the slot on drop, so panics and early returns in the
/// caller cannot leak a slot and wedge the provider.
pub struct Permit<'gate> {
    gate: &'gate ConcurrencyGate,
    provider_id: String,
}

impl Permit<'_> {
    pub fn provider_id(&self) -> &str {
        &self.provider_id
    }
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        self.gate.release(&self.provider_id);
    }
}

/// Permit owned by an adapter that can change providers within a run.
pub(crate) struct OwnedPermit {
    gate: Arc<ConcurrencyGate>,
    provider_id: String,
}

impl Drop for OwnedPermit {
    fn drop(&mut self) {
        self.gate.release(&self.provider_id);
    }
}

/// Helper: run `f` while holding a permit for `provider_id`, waiting up to
/// `timeout`. The permit is held for the duration of `f`.
pub fn with_permit<T>(
    gate: &ConcurrencyGate,
    provider_id: &str,
    timeout: Duration,
    f: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let _permit = gate
        .acquire(provider_id, timeout)
        .map_err(|err| err.to_string())?;
    f()
}

/// JSON view for the settings UI.
pub fn status_view(status: &ConcurrencyStatus) -> Value {
    json!({
        "provider_id": status.provider_id,
        "max": status.max,
        "in_flight": status.in_flight,
        "waiting": status.waiting,
    })
}

pub struct SharedGate(pub Arc<ConcurrencyGate>);

impl SharedGate {
    pub fn new(gate: Arc<ConcurrencyGate>) -> Self {
        Self(gate)
    }
}

impl std::ops::Deref for SharedGate {
    type Target = ConcurrencyGate;
    fn deref(&self) -> &ConcurrencyGate {
        &self.0
    }
}

#[cfg(test)]
mod poison_tests {
    use super::*;

    fn poison(run: impl FnOnce() + Send) {
        std::thread::scope(|scope| assert!(scope.spawn(run).join().is_err()));
    }

    #[test]
    fn a_panic_under_the_store_lock_leaves_the_store_usable() {
        let gate = ConcurrencyGate::open_in_memory().unwrap();

        gate.lock()
            .unwrap()
            .execute_batch("CREATE TABLE poison_probe(x)")
            .unwrap();
        poison(|| {
            let mut conn = gate.lock().unwrap();
            let tx = conn.transaction().unwrap();
            tx.execute("INSERT INTO poison_probe VALUES (1)", [])
                .unwrap();
            panic!("injected panic");
        });
        gate.set_limit("provider", Some(3)).unwrap();
        assert_eq!(gate.limit_for("provider").unwrap(), Some(3));
        let rows: i64 = gate
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM poison_probe", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 0);
    }
}
