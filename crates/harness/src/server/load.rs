//! Bounds for the reads that the panel repeats on a timer.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

/// Polled reads that can run at the same time. One panel tab starts about
/// twelve of them together.
pub(super) const POLLED_READS: usize = 32;

/// Whether the panel repeats this read on a timer. Every other request, such
/// as health, sign-in, streams, writes and worker or phone control, is never
/// refused.
pub(super) fn polled(method: &str, parts: &[&str]) -> bool {
    method == "GET"
        && matches!(
            parts,
            [
                "api",
                "agents" | "board" | "interactions" | "readiness" | "runs" | "sessions" | "usage"
            ] | ["api", "projects"]
                | ["api", "board", "meta"]
                | ["api", "projects", "summary"]
                | [
                    "api",
                    "projects",
                    _,
                    "cards" | "context" | "sections" | "settings" | "stalled"
                ]
                | ["api", "projects", _, "forge", "links"]
                | ["api", "projects", _, "spending", "cards"]
                | ["api", "sessions" | "cards", _, "transcript"]
        )
}

pub(super) struct Gate {
    running: AtomicUsize,
    limit: usize,
}

pub(super) struct Permit<'a>(&'a Gate);

impl Gate {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            running: AtomicUsize::new(0),
            limit,
        }
    }

    /// A place, or `None` at once when all are in use.
    pub(super) fn enter(&self) -> Option<Permit<'_>> {
        if self.running.fetch_add(1, Ordering::SeqCst) < self.limit {
            return Some(Permit(self));
        }
        self.running.fetch_sub(1, Ordering::SeqCst);
        None
    }
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        self.0.running.fetch_sub(1, Ordering::SeqCst);
    }
}

type Slot<T> = Arc<Mutex<Option<(Instant, T)>>>;

/// One slow read for each key at a time. A caller takes the result of another
/// caller only if that read started after this caller asked, so an answer is
/// never older than its request.
pub(super) struct SharedReads<T>(Mutex<HashMap<String, Slot<T>>>);

impl<T> Default for SharedReads<T> {
    fn default() -> Self {
        Self(Default::default())
    }
}

impl<T: Clone> SharedReads<T> {
    pub(super) fn read(&self, key: &str, read: impl FnOnce() -> T) -> T {
        let asked = Instant::now();
        let slot = self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(key.to_string())
            .or_default()
            .clone();
        let mut last = slot.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((started, value)) = &*last {
            if *started > asked {
                return value.clone();
            }
        }
        let started = Instant::now();
        let value = read();
        *last = Some((started, value.clone()));
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_gate_refuses_and_a_finished_read_frees_its_place() {
        let gate = Gate::new(2);
        let first = gate.enter().unwrap();
        let _second = gate.enter().unwrap();
        assert!(gate.enter().is_none());
        drop(first);
        assert!(gate.enter().is_some());
    }

    #[test]
    fn only_timer_reads_have_a_limit() {
        for path in [
            "api/usage",
            "api/runs",
            "api/sessions/s/transcript",
            "api/projects/summary",
        ] {
            let parts: Vec<_> = path.split('/').collect();
            assert!(polled("GET", &parts), "{path}");
            assert!(!polled("POST", &parts), "{path}");
        }
        for path in [
            "api/health",
            "api/auth/state",
            "api/auth/session",
            "api/phone/runs",
            "api/cards/c/run/stream",
            "api/terminals",
            "api/attachments/a",
            "api/tick",
        ] {
            let parts: Vec<_> = path.split('/').collect();
            assert!(!polled("GET", &parts), "{path}");
        }
    }

    #[test]
    fn waiting_callers_share_one_later_read() {
        let reads = SharedReads::<usize>::default();
        let count = AtomicUsize::new(0);
        let read = || count.fetch_add(1, Ordering::SeqCst);
        std::thread::scope(|scope| {
            let (started, has_started) = std::sync::mpsc::channel();
            let (release, released) = std::sync::mpsc::channel::<()>();
            let reads = &reads;
            let count = &count;
            scope.spawn(move || {
                reads.read("a", || {
                    started.send(()).unwrap();
                    released.recv().unwrap();
                    count.fetch_add(1, Ordering::SeqCst)
                })
            });
            has_started.recv().unwrap();
            let waiters: Vec<_> = (0..4)
                .map(|_| scope.spawn(move || reads.read("a", read)))
                .collect();
            std::thread::sleep(std::time::Duration::from_millis(200));
            release.send(()).unwrap();
            for waiter in waiters {
                // Never the read that was already running when it asked.
                assert!(waiter.join().unwrap() >= 1);
            }
        });
        assert!(count.load(Ordering::SeqCst) <= 5);
        let before = count.load(Ordering::SeqCst);
        assert_eq!(reads.read("a", read), before, "a later request reads again");
    }
}
