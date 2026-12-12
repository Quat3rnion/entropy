//! Run leases: a durable handoff requires a dead writer and a recorded fence
//! for its token. The in-memory registry retains the legacy death-only guard.

use crate::types::ClaimError;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use std::fmt;
use std::path::Path;
use std::sync::Mutex;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeaseError {
    OwnerAlive { path: String, pid: u32 },
    NoLease(String),
    WrongToken { path: String },
    Unfenced { path: String },
    Claim(ClaimError),
}

impl fmt::Display for LeaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OwnerAlive { path, pid } => {
                write!(f, "owner of {path} is still alive (pid {pid})")
            }
            Self::NoLease(path) => write!(f, "no lease for {path}"),
            Self::WrongToken { path } => write!(f, "wrong lease token for {path}"),
            Self::Unfenced { path } => write!(f, "previous lease for {path} is not fenced"),
            Self::Claim(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for LeaseError {}

impl From<ClaimError> for LeaseError {
    fn from(err: ClaimError) -> Self {
        Self::Claim(err)
    }
}

/// A live run bound to a claimed path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lease {
    pub path: String,
    pub owner: String,
    pub pid: u32,
    pub token: Uuid,
}

#[derive(Debug)]
pub struct LeaseRegistry {
    db: Mutex<Connection>,
    durable: bool,
}

#[derive(Debug)]
struct LeaseState {
    pid: u32,
    token: String,
    generation: i64,
    fenced: bool,
}

impl Default for LeaseRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl LeaseRegistry {
    /// In-memory compatibility mode. Handoff requires death but not a fence.
    pub fn new() -> Self {
        let db = Connection::open_in_memory().expect("open in-memory lease registry");
        Self::init(db, false).expect("initialize in-memory lease registry")
    }

    /// Open a durable registry. Handoff and replacement require death and a fence.
    pub fn open(path: &Path) -> Result<Self, String> {
        let db = Connection::open(path).map_err(|err| format!("open lease registry: {err}"))?;
        Self::init(db, true).map_err(|err| format!("initialize lease registry: {err}"))
    }

    fn init(db: Connection, durable: bool) -> rusqlite::Result<Self> {
        db.execute_batch(
            "PRAGMA synchronous = FULL;
             CREATE TABLE IF NOT EXISTS run_leases (
                 path TEXT NOT NULL,
                 generation INTEGER NOT NULL,
                 owner TEXT NOT NULL,
                 pid INTEGER NOT NULL,
                 token TEXT NOT NULL UNIQUE,
                 fenced INTEGER NOT NULL DEFAULT 0,
                 PRIMARY KEY (path, generation)
             );",
        )?;
        Ok(Self {
            db: Mutex::new(db),
            durable,
        })
    }

    /// Register a writer. In a durable registry, check `guard_handoff` before
    /// replacing an existing lease. This infallible API panics if registration
    /// is refused or cannot be persisted.
    pub fn register(&self, path: &str, owner: &str, pid: u32) -> Lease {
        self.register_inner(path, owner, pid)
            .unwrap_or_else(|err| panic!("register lease: {err}"))
    }

    fn register_inner(&self, path: &str, owner: &str, pid: u32) -> Result<Lease, LeaseError> {
        let mut db = self.db.lock().expect("lease lock");
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(Self::db_error)?;
        let generation = match Self::current(&tx, path)? {
            Some(previous) => {
                if self.durable {
                    Self::check_handoff(path, &previous, true)?;
                }
                previous.generation.checked_add(1).ok_or_else(|| {
                    ClaimError::Io(format!("lease generation exhausted for {path}"))
                })?
            }
            None => 0,
        };
        let lease = Lease {
            path: path.to_string(),
            owner: owner.to_string(),
            pid,
            token: Uuid::new_v4(),
        };
        tx.execute(
            "INSERT INTO run_leases (path, generation, owner, pid, token) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![path, generation, owner, pid, lease.token.to_string()],
        )
        .map_err(Self::db_error)?;
        tx.commit().map_err(Self::db_error)?;
        Ok(lease)
    }

    fn db_error(err: rusqlite::Error) -> LeaseError {
        ClaimError::Io(format!("lease registry: {err}")).into()
    }

    fn current(db: &Connection, path: &str) -> Result<Option<LeaseState>, LeaseError> {
        db.query_row(
            "SELECT pid, token, generation, fenced FROM run_leases
             WHERE path = ?1 ORDER BY generation DESC LIMIT 1",
            [path],
            |row| {
                Ok(LeaseState {
                    pid: row.get(0)?,
                    token: row.get(1)?,
                    generation: row.get(2)?,
                    fenced: row.get(3)?,
                })
            },
        )
        .optional()
        .map_err(Self::db_error)
    }

    /// True while the process that owned the claim can still write.
    pub fn alive(&self, path: &str) -> bool {
        let db = self.db.lock().expect("lease lock");
        match Self::current(&db, path) {
            Ok(None) => false,
            Ok(Some(lease)) => Self::process_alive(lease.pid),
            Err(_) => true,
        }
    }

    /// Refuse handoff while the previous writer lives, or until its durable
    /// lease is fenced.
    pub fn guard_handoff(&self, path: &str) -> Result<(), LeaseError> {
        let db = self.db.lock().expect("lease lock");
        let lease =
            Self::current(&db, path)?.ok_or_else(|| LeaseError::NoLease(path.to_string()))?;
        Self::check_handoff(path, &lease, self.durable)
    }

    fn check_handoff(
        path: &str,
        lease: &LeaseState,
        require_fence: bool,
    ) -> Result<(), LeaseError> {
        if Self::process_alive(lease.pid) {
            Err(LeaseError::OwnerAlive {
                path: path.to_string(),
                pid: lease.pid,
            })
        } else if require_fence && !lease.fenced {
            Err(LeaseError::Unfenced {
                path: path.to_string(),
            })
        } else {
            Ok(())
        }
    }

    fn process_alive(pid: u32) -> bool {
        #[cfg(windows)]
        {
            use windows_sys::Win32::{
                Foundation::{CloseHandle, GetLastError, ERROR_INVALID_PARAMETER, STILL_ACTIVE},
                System::Threading::{
                    GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
                },
            };
            // PID 0 is never a process here; treat it as alive, as the Unix
            // probe does for the same conservative handoff rule.
            if pid == 0 {
                return true;
            }
            // Only a missing PID or confirmed exit permits handoff. A
            // reused PID or insufficient access must retain the lease.
            let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
            if handle.is_null() {
                return unsafe { GetLastError() } != ERROR_INVALID_PARAMETER;
            }
            let mut code = 0u32;
            let ok = unsafe { GetExitCodeProcess(handle, &mut code) };
            unsafe { CloseHandle(handle) };
            ok == 0 || code == STILL_ACTIVE as u32
        }
        #[cfg(not(windows))]
        {
            unsafe extern "C" {
                fn kill(pid: i32, sig: i32) -> i32;
            }
            const ESRCH: i32 = 3; // Linux: no such process.
            let Ok(pid @ 1..) = i32::try_from(pid) else {
                return true;
            };
            // SAFETY: A positive PID selects one process, and signal zero only
            // probes it. A permission error or reused PID must block handoff.
            (unsafe { kill(pid, 0) }) == 0
                || std::io::Error::last_os_error().raw_os_error() != Some(ESRCH)
        }
    }

    /// Revoke the current token and retain its fence, including across reopen
    /// when the registry was opened on disk. A fence alone does not prove death.
    pub fn fence(&self, path: &str, token: Uuid) -> Result<(), String> {
        self.revoke_inner(path, token, true)
            .map_err(|err| err.to_string())
    }

    /// True when the current generation has a recorded fence.
    pub fn is_fenced(&self, path: &str) -> bool {
        let db = self.db.lock().expect("lease lock");
        Self::current(&db, path)
            .ok()
            .flatten()
            .is_some_and(|lease| lease.fenced)
    }

    /// Revoke a specific lease. A durable registry retains the fence; the
    /// in-memory compatibility registry removes the lease.
    pub fn revoke(&self, path: &str, token: Uuid) -> Result<(), LeaseError> {
        self.revoke_inner(path, token, self.durable)
    }

    fn revoke_inner(&self, path: &str, token: Uuid, retain_fence: bool) -> Result<(), LeaseError> {
        let mut db = self.db.lock().expect("lease lock");
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(Self::db_error)?;
        let lease =
            Self::current(&tx, path)?.ok_or_else(|| LeaseError::NoLease(path.to_string()))?;
        if lease.token != token.to_string() {
            return Err(LeaseError::WrongToken {
                path: path.to_string(),
            });
        }
        if retain_fence {
            tx.execute(
                "UPDATE run_leases SET fenced = 1 WHERE path = ?1 AND generation = ?2",
                params![path, lease.generation],
            )
            .map_err(Self::db_error)?;
        } else {
            tx.execute("DELETE FROM run_leases WHERE path = ?1", [path])
                .map_err(Self::db_error)?;
        }
        tx.commit().map_err(Self::db_error)?;
        Ok(())
    }
}
