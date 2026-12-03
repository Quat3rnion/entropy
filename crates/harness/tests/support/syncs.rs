//! SQLite storage barriers for one fixture, isolated from parallel tests.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::OnceLock;

static STATE: OnceLock<PathBuf> = OnceLock::new();
static TERMINALS: AtomicUsize = AtomicUsize::new(0);
static TRACES: AtomicUsize = AtomicUsize::new(0);
static SESSIONS: AtomicUsize = AtomicUsize::new(0);
static USAGE: AtomicUsize = AtomicUsize::new(0);

pub fn watch(state: &Path) {
    assert!(Path::new("/proc/self/fd").is_dir(), "requires Linux procfs");
    STATE.set(state.canonicalize().unwrap()).unwrap();
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Counts {
    pub terminals: usize,
    pub traces: usize,
    pub sessions: usize,
    pub usage: usize,
}

pub fn counts() -> Counts {
    Counts {
        terminals: TERMINALS.load(Relaxed),
        traces: TRACES.load(Relaxed),
        sessions: SESSIONS.load(Relaxed),
        usage: USAGE.load(Relaxed),
    }
}

fn sync(fd: libc::c_int, syscall: libc::c_long) -> libc::c_int {
    let result = unsafe { libc::syscall(syscall, fd) as libc::c_int };
    let errno = unsafe { *libc::__errno_location() };
    if let Some(state) = STATE.get() {
        let path = std::fs::read_link(format!("/proc/self/fd/{fd}"));
        let file = path
            .as_ref()
            .ok()
            .and_then(|path| path.strip_prefix(state).ok());
        let counter = match file.and_then(Path::to_str) {
            Some("terminals.db" | "terminals.db-journal" | "terminals.db-wal") => Some(&TERMINALS),
            Some("traces.db" | "traces.db-journal" | "traces.db-wal") => Some(&TRACES),
            Some("sessions.db" | "sessions.db-journal" | "sessions.db-wal") => Some(&SESSIONS),
            Some("usage.db" | "usage.db-journal" | "usage.db-wal") => Some(&USAGE),
            _ => None,
        };
        if let Some(counter) = counter {
            counter.fetch_add(1, Relaxed);
        }
    }
    unsafe { *libc::__errno_location() = errno };
    result
}

#[unsafe(no_mangle)]
extern "C" fn fsync(fd: libc::c_int) -> libc::c_int {
    sync(fd, libc::SYS_fsync)
}

#[unsafe(no_mangle)]
extern "C" fn fdatasync(fd: libc::c_int) -> libc::c_int {
    sync(fd, libc::SYS_fdatasync)
}
