//! Two-way Discord bridge with explicit thread binding, stable user
//! authorization, replay deduplication and privacy filtering.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::Mutex;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeError {
    Unbound(String),
    Unauthorized { thread: String, user: String },
    Locked(String),
    ApprovalOffChannel(String),
}

impl fmt::Display for BridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unbound(thread) => write!(f, "thread {thread} is not bound"),
            Self::Unauthorized { thread, user } => {
                write!(f, "user {user} is not authorized on thread {thread}")
            }
            Self::Locked(thread) => write!(f, "thread {thread} is locked"),
            Self::ApprovalOffChannel(id) => write!(f, "approval {id} must stay off the channel"),
        }
    }
}
impl std::error::Error for BridgeError {}

#[derive(Debug, Clone)]
pub struct Binding {
    pub thread_id: String,
    pub session_id: String,
    pub allowed_users: HashSet<String>,
    pub locked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboundEvent {
    pub id: String,
    pub thread_id: String,
    pub user_id: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutboundKind {
    Ack,
    Summary,
    Link,
    Question,
    DeliveryFailure,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outbound {
    pub thread_id: String,
    pub session_id: String,
    pub kind: OutboundKind,
    pub text: String,
}

#[derive(Debug, Default)]
pub struct Bridge {
    bindings: Mutex<HashMap<String, Binding>>,
    processed: Mutex<HashSet<String>>,
    outbox: Mutex<Vec<Outbound>>,
    failures: Mutex<Vec<String>>,
}

impl Bridge {
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn notify_session(&self, session: &str, text: &str) {
        let threads = self
            .bindings
            .lock()
            .expect("bindings lock")
            .values()
            .filter(|binding| binding.session_id == session && !binding.locked)
            .map(|binding| binding.thread_id.clone())
            .collect::<Vec<_>>();
        for thread in threads {
            let _ = self.post(&thread, text, None);
        }
    }

    /// Bind one thread to exactly one orchestrator session.
    pub fn bind(
        &self,
        thread_id: &str,
        session_id: &str,
        users: &[&str],
    ) -> Result<(), BridgeError> {
        let mut bindings = self.bindings.lock().expect("bindings lock");
        if bindings.contains_key(thread_id) {
            return Err(BridgeError::Locked(thread_id.to_string()));
        }
        bindings.insert(
            thread_id.to_string(),
            Binding {
                thread_id: thread_id.to_string(),
                session_id: session_id.to_string(),
                allowed_users: users.iter().map(|u| u.to_string()).collect(),
                locked: false,
            },
        );
        Ok(())
    }

    /// Receive an event. Replays are acknowledged but never delivered twice.
    pub fn receive(&self, event: &InboundEvent) -> Result<Vec<Outbound>, BridgeError> {
        let mut processed = self.processed.lock().expect("processed lock");
        if processed.contains(&event.id) {
            return Ok(Vec::new());
        }
        let bindings = self.bindings.lock().expect("bindings lock");
        let binding = bindings
            .get(&event.thread_id)
            .ok_or_else(|| BridgeError::Unbound(event.thread_id.clone()))?;
        if binding.locked {
            return Err(BridgeError::Locked(event.thread_id.clone()));
        }
        if !binding.allowed_users.contains(&event.user_id) {
            return Err(BridgeError::Unauthorized {
                thread: event.thread_id.clone(),
                user: event.user_id.clone(),
            });
        }
        processed.insert(event.id.clone());
        drop(bindings);

        let ack = Outbound {
            thread_id: event.thread_id.clone(),
            session_id: self.session_of(&event.thread_id).unwrap_or_default(),
            kind: OutboundKind::Ack,
            text: format!("ack {}", event.id),
        };
        let relayed = Outbound {
            thread_id: event.thread_id.clone(),
            session_id: self.session_of(&event.thread_id).unwrap_or_default(),
            kind: OutboundKind::Question,
            text: sanitize(&event.text),
        };
        self.outbox
            .lock()
            .expect("outbox lock")
            .push(relayed.clone());
        Ok(vec![ack, relayed])
    }

    fn session_of(&self, thread: &str) -> Option<String> {
        self.bindings
            .lock()
            .expect("bindings lock")
            .get(thread)
            .map(|b| b.session_id.clone())
    }

    /// Post a summary or link. Private context and approvals never go to a
    /// channel; secrets matching the dummy or real token shapes are redacted.
    pub fn post(
        &self,
        thread: &str,
        text: &str,
        private: Option<&str>,
    ) -> Result<Outbound, BridgeError> {
        let bindings = self.bindings.lock().expect("bindings lock");
        let binding = bindings
            .get(thread)
            .ok_or_else(|| BridgeError::Unbound(thread.to_string()))?;
        if binding.locked {
            return Err(BridgeError::Locked(thread.to_string()));
        }
        if let Some(private) = private {
            if !private.trim().is_empty() {
                return Err(BridgeError::ApprovalOffChannel(format!(
                    "private context withheld from thread {thread}"
                )));
            }
        }
        if is_approval(text) {
            return Err(BridgeError::ApprovalOffChannel(thread.to_string()));
        }
        let outbound = Outbound {
            thread_id: thread.to_string(),
            session_id: binding.session_id.clone(),
            kind: if text.starts_with("http") {
                OutboundKind::Link
            } else {
                OutboundKind::Summary
            },
            text: sanitize(text),
        };
        drop(bindings);
        self.outbox
            .lock()
            .expect("outbox lock")
            .push(outbound.clone());
        Ok(outbound)
    }

    pub fn lock(&self, thread: &str) -> Result<(), BridgeError> {
        let mut bindings = self.bindings.lock().expect("bindings lock");
        let binding = bindings
            .get_mut(thread)
            .ok_or_else(|| BridgeError::Unbound(thread.to_string()))?;
        binding.locked = true;
        Ok(())
    }

    /// Record a failed delivery so the board can show it and retry later.
    pub fn fail_delivery(&self, thread: &str, reason: &str) -> Result<(), BridgeError> {
        let session = self
            .session_of(thread)
            .ok_or_else(|| BridgeError::Unbound(thread.to_string()))?;
        self.failures
            .lock()
            .expect("failures lock")
            .push(thread.to_string());
        self.outbox.lock().expect("outbox lock").push(Outbound {
            thread_id: thread.to_string(),
            session_id: session,
            kind: OutboundKind::DeliveryFailure,
            text: reason.to_string(),
        });
        Ok(())
    }

    /// Restore delivery and report the result back to the originating thread.
    pub fn restore_delivery(&self, thread: &str) -> Result<Outbound, BridgeError> {
        {
            let mut failures = self.failures.lock().expect("failures lock");
            if let Some(index) = failures.iter().position(|t| t == thread) {
                failures.remove(index);
            }
        }
        // Restoration is an operator action and must reach the originating
        // thread even while that thread is locked to further instructions.
        let session = self.session_of(thread).unwrap_or_default();
        let outbound = Outbound {
            thread_id: thread.to_string(),
            session_id: session,
            kind: OutboundKind::Summary,
            text: "delivery restored for this thread".to_string(),
        };
        self.outbox
            .lock()
            .expect("outbox lock")
            .push(outbound.clone());
        Ok(outbound)
    }

    /// Mirror a delivery failure into the board's ordered event history so the
    /// operator can see it in the web board and the CLI.
    pub fn record_failure_in_board(
        &self,
        board: &crate::board::Board,
        card_id: &str,
        reason: &str,
    ) -> Result<(), String> {
        use rusqlite::params;
        let conn = board.conn_for_events().map_err(|e| e.to_string())?;
        conn.execute(
            "INSERT INTO events (at, card_id, kind, detail) VALUES (?1, ?2, ?3, ?4)",
            params![
                chrono::Utc::now().to_rfc3339(),
                card_id,
                "delivery.failed",
                reason
            ],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Record recovery of a delivery in the board.
    pub fn record_restore_in_board(
        &self,
        board: &crate::board::Board,
        card_id: &str,
    ) -> Result<(), String> {
        use rusqlite::params;
        let conn = board.conn_for_events().map_err(|e| e.to_string())?;
        conn.execute(
            "INSERT INTO events (at, card_id, kind, detail) VALUES (?1, ?2, ?3, ?4)",
            params![
                chrono::Utc::now().to_rfc3339(),
                card_id,
                "delivery.restored",
                "ok"
            ],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn failures(&self) -> Vec<String> {
        self.failures.lock().expect("failures lock").clone()
    }

    pub fn outbox(&self) -> Vec<Outbound> {
        self.outbox.lock().expect("outbox lock").clone()
    }
}

fn is_approval(text: &str) -> bool {
    let lower = text.to_lowercase();
    lower.contains("approve merge")
        || lower.contains("authorize merge")
        || lower.contains("approval required")
}

/// Strip dummy and real-looking secrets before anything reaches a channel.
pub fn sanitize(text: &str) -> String {
    let mut out = text.to_string();
    for marker in ["SECRET-", "TOKEN-", "api_key=", "password="] {
        if let Some(start) = out.find(marker) {
            let rest = &out[start..];
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            out.replace_range(start..start + end, "[redacted]");
        }
    }
    out
}
