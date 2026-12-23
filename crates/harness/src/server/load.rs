//! Bounds for the reads that the panel repeats on a timer.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Polled reads that can run at the same time. One panel tab starts about
/// twelve of them together.
pub(super) const POLLED_READS: usize = 32;

/// Password hashes that can run at the same time.
pub(super) const PASSWORD_CHECKS: usize = 4;

/// Wrong passwords from one address count for this long.
const FAILURE_WINDOW: Duration = Duration::from_secs(10 * 60);
/// Failures before a try from that address waits.
const FREE_FAILURES: usize = 5;
/// Tries from one address that can wait at the same time.
const WAITING_TRIES: usize = 4;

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

#[derive(Default)]
struct Peer {
    /// The newest failures, oldest first. No more are needed for the delay.
    failures: VecDeque<Instant>,
    waiting: usize,
}

impl Peer {
    fn expire(&mut self, now: Instant) {
        self.failures
            .retain(|at| now.saturating_duration_since(*at) < FAILURE_WINDOW);
    }

    /// The delay of the next try, in units: 0, then 1, 2 and 4.
    fn delay(&self) -> u32 {
        match self.failures.len().checked_sub(FREE_FAILURES) {
            None => 0,
            Some(over) => 1 << over.min(2),
        }
    }
}

/// A delay for an address after wrong passwords. It never locks a name or an
/// address.
#[derive(Default)]
pub(super) struct Throttle(Mutex<HashMap<IpAddr, Peer>>);

impl Throttle {
    fn peers(&self) -> std::sync::MutexGuard<'_, HashMap<IpAddr, Peer>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// One IPv6 client can use each address of its /64 network.
    fn key(address: IpAddr) -> IpAddr {
        match address {
            IpAddr::V6(ip) => {
                let network = u128::from(ip) & !u128::from(u64::MAX);
                std::net::Ipv6Addr::from(network).into()
            }
            v4 => v4,
        }
    }

    /// Wait for the delay of this address. False at once when too many tries
    /// from it wait already.
    pub(super) fn wait(&self, address: IpAddr, unit: Duration) -> bool {
        let address = Self::key(address);
        let delay = {
            let mut peers = self.peers();
            let Some(peer) = peers.get_mut(&address) else {
                return true;
            };
            peer.expire(Instant::now());
            let delay = peer.delay();
            if delay == 0 {
                return true;
            }
            if peer.waiting >= WAITING_TRIES {
                return false;
            }
            peer.waiting += 1;
            delay
        };
        std::thread::sleep(unit * delay);
        if let Some(peer) = self.peers().get_mut(&address) {
            peer.waiting -= 1;
        }
        true
    }

    pub(super) fn failed(&self, address: IpAddr) {
        self.failed_at(address, Instant::now());
    }

    fn failed_at(&self, address: IpAddr, now: Instant) {
        let address = Self::key(address);
        let mut peers = self.peers();
        peers.retain(|_, peer| {
            peer.expire(now);
            peer.waiting > 0 || !peer.failures.is_empty()
        });
        let failures = &mut peers.entry(address).or_default().failures;
        failures.push_back(now);
        if failures.len() > FREE_FAILURES + 2 {
            failures.pop_front();
        }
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
    fn the_delay_grows_after_five_failures_and_ends_with_the_window() {
        let throttle = Throttle::default();
        let address = IpAddr::from([192, 0, 2, 1]);
        let start = Instant::now();
        let mut delays = Vec::new();
        for _ in 0..10 {
            delays.push(throttle.peers().get(&address).map_or(0, Peer::delay));
            throttle.failed_at(address, start);
        }
        assert_eq!(delays, [0, 0, 0, 0, 0, 1, 2, 4, 4, 4]);
        let other = IpAddr::from([192, 0, 2, 2]);
        throttle.failed_at(other, start + FAILURE_WINDOW);
        assert!(!throttle.peers().contains_key(&address));
    }

    #[test]
    fn one_ipv6_network_counts_as_one_address() {
        let throttle = Throttle::default();
        for host in 0..6u16 {
            throttle.failed(IpAddr::from([0x2001, 0xdb8, 0, 1, 0, 0, 0, host]));
        }
        throttle.failed(IpAddr::from([0x2001, 0xdb8, 0, 2, 0, 0, 0, 1]));
        let mut counts: Vec<_> = throttle
            .peers()
            .values()
            .map(|p| p.failures.len())
            .collect();
        counts.sort_unstable();
        assert_eq!(counts, [1, 6]);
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
