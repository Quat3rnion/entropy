//! Run leases: a claim is not reassigned while its owning child can still
//! write. Liveness is checked with `kill -0`; a dead child is reaped before a
//! successor is allowed to take the file.

use crate::types::ClaimError;
use std::collections::HashMap;
use std::fmt;
use std::process::Command;
use std::sync::Mutex;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeaseError {
    OwnerAlive { path: String, pid: u32 },
    NoLease(String),
    WrongToken { path: String },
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

#[derive(Debug, Default)]
pub struct LeaseRegistry {
    leases: Mutex<HashMap<String, Lease>>,
}

impl LeaseRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, path: &str, owner: &str, pid: u32) -> Lease {
        let lease = Lease {
            path: path.to_string(),
            owner: owner.to_string(),
            pid,
            token: Uuid::new_v4(),
        };
        self.leases
            .lock()
            .expect("lease lock")
            .insert(lease.path.clone(), lease.clone());
        lease
    }

    /// True while the process that owned the claim can still write.
    pub fn alive(&self, path: &str) -> bool {
        let lease = self.leases.lock().expect("lease lock").get(path).cloned();
        match lease {
            None => false,
            Some(lease) => Command::new("kill")
                .args(["-0", &lease.pid.to_string()])
                .output()
                .map(|out| out.status.success())
                .unwrap_or(false),
        }
    }

    /// Refuse handoff until the previous writer cannot write.
    pub fn guard_handoff(&self, path: &str) -> Result<(), LeaseError> {
        let lease = self
            .leases
            .lock()
            .expect("lease lock")
            .get(path)
            .cloned()
            .ok_or_else(|| LeaseError::NoLease(path.to_string()))?;
        if Self::process_alive(lease.pid) {
            Err(LeaseError::OwnerAlive {
                path: path.to_string(),
                pid: lease.pid,
            })
        } else {
            Ok(())
        }
    }

    fn process_alive(pid: u32) -> bool {
        Command::new("kill")
            .args(["-0", &pid.to_string()])
            .output()
            .map(|out| out.status.success())
            .unwrap_or(false)
    }

    /// Revoke a specific lease after a crash or handoff.
    pub fn revoke(&self, path: &str, token: Uuid) -> Result<(), LeaseError> {
        let mut leases = self.leases.lock().expect("lease lock");
        match leases.get(path) {
            None => Err(LeaseError::NoLease(path.to_string())),
            Some(lease) if lease.token != token => Err(LeaseError::WrongToken {
                path: path.to_string(),
            }),
            Some(_) => {
                leases.remove(path);
                Ok(())
            }
        }
    }
}
