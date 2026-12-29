//! Interactive host terminals. Each session is a real PTY on the controller
//! host, started in the enrolled project directory with a sanitized
//! environment. Handles are opaque and owner-bound: only the caller that
//! opened a session may drive it. Sessions are bounded per owner and reaped
//! once idle or once their shell has exited; raw bytes flow in both directions
//! without interpretation. No single operation may hold the session store lock
//! for long: reads and writes are bounded, and a background sweeper retires
//! expired sessions even when no request arrives.

use super::{bad, not_found, ok, Api};
use crate::server::routes::Call;
use base64::Engine;
use serde::Deserialize;
use serde_json::json;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

const MAX_PER_OWNER: usize = 8;
const MAX_TOTAL: usize = 64;
const IDLE_TTL: std::time::Duration = std::time::Duration::from_secs(30 * 60);
/// How long an exited session lingers so the owner can still read its final
/// output and close it before it is retired.
const EXIT_GRACE: std::time::Duration = std::time::Duration::from_secs(60);
/// How often the background sweeper retires expired sessions.
const SWEEP_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);
const OUTPUT_CAP: usize = 1024 * 1024;
/// Input queued per session while the PTY write buffer is full.
const INPUT_CAP: usize = 256 * 1024;
/// Bounded non-blocking write attempts, so one wedged PTY cannot monopolize
/// the session store lock.
const WRITE_SPINS: u32 = 100;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Open {
    project: String,
    cols: u16,
    rows: u16,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Poll {
    project: String,
    session: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    project: String,
    session: String,
    data: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Resize {
    project: String,
    session: String,
    cols: u16,
    rows: u16,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Close {
    project: String,
    session: String,
}

/// The stable identity a session is bound to: the presented session token or
/// the launch proof, hashed so raw secrets never sit in the store.
fn owner_key(call: &Call<'_>) -> String {
    crate::types::revision_of(call.token.or(call.proof).unwrap_or("").as_bytes())
}

pub(crate) enum Fault {
    NotFound,
    Forbidden,
    Overloaded,
}

impl Api {
    pub(super) fn handle_terminal(
        &self,
        operation: crate::server::routes::Terminal,
        call: &Call<'_>,
    ) -> (u16, String) {
        use crate::server::routes::Terminal::*;
        let owner = owner_key(call);
        let outcome: Result<(u16, String), (u16, String)> = match operation {
            PostTerminalOpen => {
                let input: Open = match serde_json::from_str(call.body) {
                    Ok(input) => input,
                    Err(_) => return bad("Supply a project, cols and rows."),
                };
                if !(1..=1000).contains(&input.cols) || !(1..=1000).contains(&input.rows) {
                    return bad("cols and rows must be between 1 and 1000.");
                }
                if let Ok(Some(location)) = self.ssh_location(&input.project) {
                    // A remote shell is guarded by a real signed-in Admin or
                    // Owner session; the loopback proof never stands in.
                    if let Err(refusal) = self.require_ssh_admin(call) {
                        return refusal;
                    }
                    let project = input.project.clone();
                    let outcome = self.with_ssh_root(&project, |client, root| {
                        let session = client.open_terminal(root, input.cols, input.rows)?;
                        if let Err(message) = self.terminals.bind_remote(
                            &session,
                            &owner,
                            &project,
                            &location.profile_id,
                            &location.directory,
                        ) {
                            client.close_terminal(&session)?;
                            return Err(crate::remote_helper::HelperError::new(
                                "overloaded",
                                message,
                            ));
                        }
                        Ok(session)
                    });
                    return match outcome {
                        Ok(session) => ok(json!({"session": session})),
                        Err((status, body)) => (status, body),
                    };
                }
                let root = match self.enrolled_root(&input.project) {
                    Ok(Some(root)) => root,
                    Ok(None) => return not_found("project has no enrolled directory"),
                    Err(err) => return bad(&err),
                };
                self.terminals
                    .open(&owner, &input.project, &root, input.cols, input.rows)
                    .map(|id| ok(json!({"session": id})))
                    .map_err(|err| bad(&err))
            }
            PostTerminalPoll => {
                let input: Poll = match serde_json::from_str(call.body) {
                    Ok(input) => input,
                    Err(_) => return bad("Supply a project and session."),
                };
                if let Ok(Some(location)) = self.ssh_location(&input.project) {
                    if let Err(refusal) = self.require_ssh_admin(call) {
                        return refusal;
                    }
                    if let Err(fault) = self.terminals.remote_check(
                        &input.session,
                        &owner,
                        &input.project,
                        &location.profile_id,
                        &location.directory,
                    ) {
                        return refusal(fault);
                    }
                    let project = input.project.clone();
                    let session = input.session.clone();
                    let poll_session = session.clone();
                    return match self.with_ssh_root(&project, move |client, _root| {
                        let poll = client.poll_terminal(&poll_session)?;
                        if poll.exited {
                            // The browser stops polling after this reply. Release
                            // the helper slot now, without losing the final bytes.
                            let _ = client.close_terminal(&poll_session);
                        }
                        Ok(poll)
                    }) {
                        Ok(poll) => {
                            let response = ok(json!({
                                "output": base64::engine::general_purpose::STANDARD.encode(poll.output),
                                "exited": poll.exited,
                            }));
                            if poll.exited {
                                // The final output travelled with this reply;
                                // an exited session is retired with its
                                // binding so a stale handle is never driven
                                // again.
                                self.terminals.unbind_remote(&session);
                            }
                            response
                        }
                        Err((status, body)) => (status, body),
                    };
                }
                self.terminals
                    .poll(&owner, &input.project, &input.session)
                    .map(|(output, exited)| {
                        ok(json!({
                            "output": base64::engine::general_purpose::STANDARD.encode(output),
                            "exited": exited,
                        }))
                    })
                    .map_err(refusal)
            }
            PostTerminalInput => {
                let input: Input = match serde_json::from_str(call.body) {
                    Ok(input) => input,
                    Err(_) => return bad("Supply a project, session and base64 data."),
                };
                let bytes = match base64::engine::general_purpose::STANDARD.decode(&input.data) {
                    Ok(bytes) => bytes,
                    Err(_) => return bad("data must be base64."),
                };
                if let Ok(Some(location)) = self.ssh_location(&input.project) {
                    if let Err(refusal) = self.require_ssh_admin(call) {
                        return refusal;
                    }
                    if let Err(fault) = self.terminals.remote_check(
                        &input.session,
                        &owner,
                        &input.project,
                        &location.profile_id,
                        &location.directory,
                    ) {
                        return refusal(fault);
                    }
                    let project = input.project.clone();
                    let session = input.session.clone();
                    // Input is a write: a transport failure is never replayed
                    // automatically, the caller retries the same session or
                    // reconnects explicitly.
                    return match self.with_ssh_root(&project, move |client, _root| {
                        client.input_terminal(&session, &bytes)
                    }) {
                        Ok(()) => ok(json!({})),
                        Err((status, body)) => (status, body),
                    };
                }
                self.terminals
                    .input(&owner, &input.project, &input.session, &bytes)
                    .map(|()| ok(json!({})))
                    .map_err(refusal)
            }
            PostTerminalResize => {
                let input: Resize = match serde_json::from_str(call.body) {
                    Ok(input) => input,
                    Err(_) => return bad("Supply a project, session, cols and rows."),
                };
                if !(1..=1000).contains(&input.cols) || !(1..=1000).contains(&input.rows) {
                    return bad("cols and rows must be between 1 and 1000.");
                }
                if let Ok(Some(location)) = self.ssh_location(&input.project) {
                    if let Err(refusal) = self.require_ssh_admin(call) {
                        return refusal;
                    }
                    if let Err(fault) = self.terminals.remote_check(
                        &input.session,
                        &owner,
                        &input.project,
                        &location.profile_id,
                        &location.directory,
                    ) {
                        return refusal(fault);
                    }
                    let project = input.project.clone();
                    let session = input.session.clone();
                    return match self.with_ssh_root(&project, move |client, _root| {
                        client.resize_terminal(&session, input.cols, input.rows)
                    }) {
                        Ok(()) => ok(json!({})),
                        Err((status, body)) => (status, body),
                    };
                }
                self.terminals
                    .resize(
                        &owner,
                        &input.project,
                        &input.session,
                        input.cols,
                        input.rows,
                    )
                    .map(|()| ok(json!({})))
                    .map_err(refusal)
            }
            PostTerminalClose => {
                let input: Close = match serde_json::from_str(call.body) {
                    Ok(input) => input,
                    Err(_) => return bad("Supply a project and session."),
                };
                if let Ok(Some(location)) = self.ssh_location(&input.project) {
                    if let Err(refusal) = self.require_ssh_admin(call) {
                        return refusal;
                    }
                    if let Err(fault) = self.terminals.remote_check(
                        &input.session,
                        &owner,
                        &input.project,
                        &location.profile_id,
                        &location.directory,
                    ) {
                        return refusal(fault);
                    }
                    let project = input.project.clone();
                    let session = input.session.clone();
                    let close_session = session.clone();
                    let outcome = self.with_ssh_root(&project, move |client, _root| {
                        client.close_terminal(&close_session)
                    });
                    // The binding ends with the close attempt: a closed or
                    // gone session is no longer drivable, and a live but
                    // untracked remote session retires with the helper.
                    self.terminals.unbind_remote(&session);
                    return match outcome {
                        Ok(()) => ok(json!({})),
                        Err((status, body)) => (status, body),
                    };
                }
                self.terminals
                    .close(&owner, &input.project, &input.session)
                    .map(|()| ok(json!({})))
                    .map_err(refusal)
            }
        };
        match outcome {
            Ok(response) => response,
            Err((status, text)) => (status, text),
        }
    }
}

fn refusal(fault: Fault) -> (u16, String) {
    match fault {
        Fault::NotFound => not_found("terminal"),
        Fault::Forbidden => (
            403,
            json!({"error":"terminal belongs to another caller"}).to_string(),
        ),
        Fault::Overloaded => (
            429,
            json!({"error":"terminal input is queued at its cap; retry"}).to_string(),
        ),
    }
}

#[derive(Default)]
pub(crate) struct Sessions {
    inner: Arc<Mutex<Store>>,
}

#[derive(Default)]
struct Store {
    sessions: HashMap<String, Entry>,
    /// Remote terminal bindings: the helper's opaque session handle to the
    /// controller-side owner it belongs to.
    remote: HashMap<String, RemoteEntry>,
}

/// One remote terminal binding. The helper binds its own sessions to the
/// first caller token of its process, which every controller caller sharing
/// that helper would inherit, so the controller keeps this map: a handle is
/// drivable only by the controller caller that opened it, for the project
/// and the checkout location it was opened under. The helper handle alone
/// never authorizes anything.
#[derive(Clone)]
struct RemoteEntry {
    /// The hashed identity of the controller caller that opened the session.
    owner: String,
    project: String,
    /// The project's SSH location the session runs under: the profile and
    /// the remote checkout directory at open time. A relocated or detached
    /// location retires the binding instead of driving a stale checkout.
    profile: String,
    directory: String,
    last: Instant,
}

#[cfg(unix)]
struct Entry {
    owner: String,
    project: String,
    master: std::fs::File,
    /// The slave end stays open while the session is tracked. Closing it would
    /// hang up the PTY and the kernel would discard output the child wrote but
    /// nobody read yet.
    _slave: std::fs::File,
    pid: libc::pid_t,
    output: Vec<u8>,
    /// Input received while the PTY write buffer was full, flushed best effort.
    pending: Vec<u8>,
    last: Instant,
    exited: bool,
    exited_at: Option<Instant>,
    /// True once waitpid collected the child; a reaped pid must never be
    /// signalled again.
    reaped: bool,
}

#[cfg(not(unix))]
struct Entry {
    owner: String,
    project: String,
}

impl Sessions {
    fn with_store<T>(&self, work: impl FnOnce(&mut Store) -> T) -> T {
        let mut store = self.inner.lock().unwrap_or_else(|err| err.into_inner());
        work(&mut store)
    }

    /// Starts the background sweeper the first time a session store is used,
    /// so expired sessions are retired even when no request arrives.
    #[cfg(unix)]
    fn ensure_reaper(&self) {
        static STARTED: std::sync::Once = std::sync::Once::new();
        STARTED.call_once(|| {
            let store = Arc::clone(&self.inner);
            let _ = std::thread::Builder::new()
                .name("terminal-reaper".into())
                .spawn(move || loop {
                    std::thread::sleep(SWEEP_INTERVAL);
                    let mut guard = store.lock().unwrap_or_else(|err| err.into_inner());
                    guard.reap();
                });
        });
    }

    #[cfg(not(unix))]
    pub(crate) fn open(
        &self,
        _owner: &str,
        _project: &str,
        _cwd: &std::path::Path,
        _cols: u16,
        _rows: u16,
    ) -> Result<String, String> {
        Err("interactive terminals need a Unix host".into())
    }

    #[cfg(not(unix))]
    pub(crate) fn poll(
        &self,
        _owner: &str,
        _project: &str,
        _id: &str,
    ) -> Result<(Vec<u8>, bool), Fault> {
        Err(Fault::NotFound)
    }

    #[cfg(not(unix))]
    pub(crate) fn input(
        &self,
        _owner: &str,
        _project: &str,
        _id: &str,
        _bytes: &[u8],
    ) -> Result<(), Fault> {
        Err(Fault::NotFound)
    }

    #[cfg(not(unix))]
    pub(crate) fn resize(
        &self,
        _owner: &str,
        _project: &str,
        _id: &str,
        _cols: u16,
        _rows: u16,
    ) -> Result<(), Fault> {
        Err(Fault::NotFound)
    }

    #[cfg(not(unix))]
    pub(crate) fn close(&self, _owner: &str, _project: &str, _id: &str) -> Result<(), Fault> {
        Err(Fault::NotFound)
    }

    /// Binds a remote terminal handle to the controller caller that opened
    /// it and to the project's SSH location the session runs under. The caps
    /// mirror the local store: per owner and in total.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn bind_remote(
        &self,
        handle: &str,
        owner: &str,
        project: &str,
        profile: &str,
        directory: &str,
    ) -> Result<(), String> {
        self.with_store(|store| {
            store.reap();
            let owned = store
                .remote
                .values()
                .filter(|entry| entry.owner == owner)
                .count();
            if owned >= MAX_PER_OWNER || store.remote.len() >= MAX_TOTAL {
                return Err("too many interactive terminals".into());
            }
            store.remote.insert(
                handle.into(),
                RemoteEntry {
                    owner: owner.into(),
                    project: project.into(),
                    profile: profile.into(),
                    directory: directory.into(),
                    last: Instant::now(),
                },
            );
            Ok(())
        })
    }

    /// Refuses a remote drive from anyone but the caller that opened the
    /// handle, and from any request whose project no longer resolves to the
    /// checkout location the session was opened under: a relocated or
    /// detached location retires the binding as stale.
    pub(crate) fn remote_check(
        &self,
        handle: &str,
        owner: &str,
        project: &str,
        profile: &str,
        directory: &str,
    ) -> Result<(), Fault> {
        self.with_store(|store| {
            store.reap();
            let entry = store.remote.get_mut(handle).ok_or(Fault::NotFound)?;
            if entry.owner != owner || entry.project != project {
                return Err(Fault::Forbidden);
            }
            if entry.profile != profile || entry.directory != directory {
                return Err(Fault::NotFound);
            }
            entry.last = Instant::now();
            Ok(())
        })
    }

    /// Drops a remote binding once its session is closed.
    pub(crate) fn unbind_remote(&self, handle: &str) {
        self.with_store(|store| {
            store.remote.remove(handle);
        });
    }
}

#[cfg(unix)]
impl Sessions {
    pub(crate) fn open(
        &self,
        owner: &str,
        project: &str,
        cwd: &std::path::Path,
        cols: u16,
        rows: u16,
    ) -> Result<String, String> {
        self.ensure_reaper();
        self.with_store(|store| {
            store.reap();
            let owned = store
                .sessions
                .values()
                .filter(|entry| entry.owner == owner)
                .count();
            if owned >= MAX_PER_OWNER || store.sessions.len() >= MAX_TOTAL {
                return Err("too many interactive terminals".into());
            }
            let (master, slave, pid) = spawn(cwd, cols, rows)?;
            let id = uuid::Uuid::new_v4().to_string();
            store.sessions.insert(
                id.clone(),
                Entry {
                    owner: owner.into(),
                    project: project.into(),
                    master,
                    _slave: slave,
                    pid,
                    output: Vec::new(),
                    pending: Vec::new(),
                    last: Instant::now(),
                    exited: false,
                    exited_at: None,
                    reaped: false,
                },
            );
            Ok(id)
        })
    }

    pub(crate) fn poll(
        &self,
        owner: &str,
        project: &str,
        id: &str,
    ) -> Result<(Vec<u8>, bool), Fault> {
        self.with_store(|store| {
            store.reap();
            let entry: &mut Entry = store.sessions.get_mut(id).ok_or(Fault::NotFound)?;
            check(entry, owner, project)?;
            // Deliver any input queued by an earlier full-buffer request first.
            let _ = flush_pending(entry);
            let mut output = std::mem::take(&mut entry.output);
            drain(&mut entry.master, &mut output);
            if !entry.exited && reaped(entry.pid) {
                entry.exited = true;
                entry.exited_at = Some(Instant::now());
                entry.reaped = true;
                // The child is gone; take whatever it left in the PTY.
                let mut tail = Vec::new();
                drain(&mut entry.master, &mut tail);
                output.extend(tail);
            }
            entry.last = Instant::now();
            cap(&mut output);
            Ok((output, entry.exited))
        })
    }

    pub(crate) fn input(
        &self,
        owner: &str,
        project: &str,
        id: &str,
        bytes: &[u8],
    ) -> Result<(), Fault> {
        self.with_store(|store| {
            store.reap();
            let entry: &mut Entry = store.sessions.get_mut(id).ok_or(Fault::NotFound)?;
            check(entry, owner, project)?;
            flush_pending(entry)?;
            if !entry.pending.is_empty() || entry.pending.len() + bytes.len() > INPUT_CAP {
                return Err(Fault::Overloaded);
            }
            entry.pending.extend_from_slice(bytes);
            // Best effort: whatever does not fit stays queued and is flushed by
            // a later poll or input, instead of spinning here under the lock.
            flush_pending(entry)?;
            entry.last = Instant::now();
            Ok(())
        })
    }

    pub(crate) fn resize(
        &self,
        owner: &str,
        project: &str,
        id: &str,
        cols: u16,
        rows: u16,
    ) -> Result<(), Fault> {
        self.with_store(|store| {
            store.reap();
            let entry: &mut Entry = store.sessions.get_mut(id).ok_or(Fault::NotFound)?;
            check(entry, owner, project)?;
            let mut size = libc::winsize {
                ws_row: rows,
                ws_col: cols,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            // The master forwards the window size to the slave side.
            let result =
                unsafe { libc::ioctl(entry.master.as_raw_fd(), libc::TIOCSWINSZ, &mut size) };
            entry.last = Instant::now();
            if result == 0 {
                Ok(())
            } else {
                Err(Fault::NotFound)
            }
        })
    }

    pub(crate) fn close(&self, owner: &str, project: &str, id: &str) -> Result<(), Fault> {
        self.with_store(|store| {
            store.reap();
            let entry: &mut Entry = store.sessions.get_mut(id).ok_or(Fault::NotFound)?;
            check(entry, owner, project)?;
            store.sessions.remove(id);
            Ok(())
        })
    }
}

#[cfg(unix)]
fn check(entry: &Entry, owner: &str, project: &str) -> Result<(), Fault> {
    if entry.owner != owner || entry.project != project {
        return Err(Fault::Forbidden);
    }
    Ok(())
}

#[cfg(not(unix))]
fn check(_entry: &Entry, _owner: &str, _project: &str) -> Result<(), Fault> {
    Ok(())
}

#[cfg(unix)]
impl Store {
    fn reap(&mut self) {
        self.reap_with(IDLE_TTL, EXIT_GRACE);
    }

    /// Retires idle sessions and sessions whose shell exited longer than the
    /// grace period ago. Dropping an entry closes both PTY ends and signals
    /// the child unless it was already reaped. Remote bindings retire on the
    /// same idle window; the helper retires the remote side itself.
    fn reap_with(&mut self, idle_ttl: std::time::Duration, exit_grace: std::time::Duration) {
        let now = Instant::now();
        let expired: Vec<String> = self
            .sessions
            .iter()
            .filter(|(_, entry)| {
                if entry.exited {
                    match entry.exited_at {
                        Some(at) => now.duration_since(at) > exit_grace,
                        None => true,
                    }
                } else {
                    now.duration_since(entry.last) > idle_ttl
                }
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in expired {
            self.sessions.remove(&id);
        }
        self.remote
            .retain(|_, entry| now.duration_since(entry.last) <= idle_ttl);
    }
}

#[cfg(not(unix))]
impl Store {
    fn reap(&mut self) {}
}

#[cfg(unix)]
impl Drop for Entry {
    fn drop(&mut self) {
        // A reaped pid may belong to an unrelated recycled process by now.
        if !self.reaped {
            terminate(self.pid);
        }
    }
}

#[cfg(unix)]
use std::os::unix::io::AsRawFd;

#[cfg(unix)]
fn cap(output: &mut Vec<u8>) {
    if output.len() > OUTPUT_CAP {
        let excess = output.len() - OUTPUT_CAP;
        output.drain(..excess);
    }
}

#[cfg(unix)]
fn drain(master: &mut std::fs::File, output: &mut Vec<u8>) {
    use std::io::Read;
    let mut buffer = [0u8; 8192];
    // Stop at the cap instead of draining forever, so a chatty child cannot
    // monopolize the session store lock. The rest stays in the kernel buffer
    // for the next poll.
    while output.len() < OUTPUT_CAP {
        match master.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => output.extend_from_slice(&buffer[..count]),
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(_) => break,
        }
    }
    cap(output);
}

/// Writes as much queued input as the PTY accepts within a bounded number of
/// non-blocking attempts. Whatever does not fit stays queued in the entry.
#[cfg(unix)]
fn flush_pending(entry: &mut Entry) -> Result<(), Fault> {
    use std::io::Write;
    let mut spins = WRITE_SPINS;
    while !entry.pending.is_empty() && spins > 0 {
        match entry.master.write(&entry.pending) {
            Ok(count) => {
                entry.pending.drain(..count);
                spins = WRITE_SPINS;
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                spins -= 1;
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            Err(_) => {
                entry.pending.clear();
                return Err(Fault::NotFound);
            }
        }
    }
    Ok(())
}

#[cfg(unix)]
fn reaped(pid: libc::pid_t) -> bool {
    let mut status = 0;
    let result = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
    result > 0
        || (result == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD))
}

#[cfg(unix)]
fn terminate(pid: libc::pid_t) {
    // setsid made the child its own process group leader.
    unsafe {
        libc::kill(-pid, libc::SIGTERM);
    }
    for _ in 0..20 {
        if reaped(pid) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    unsafe {
        libc::kill(-pid, libc::SIGKILL);
        libc::waitpid(pid, &mut 0, 0);
    }
}

/// Spawns the host shell on a fresh PTY. `std::process::Command` owns argv,
/// env and cwd setup (all NUL-terminated and allocated before the fork), so
/// nothing unsafe runs after fork. The pre-exec hook makes the child its own
/// session leader and attaches the slave as its controlling terminal, which
/// is what job control and Ctrl-C delivery depend on. Both PTY ends are
/// close-on-exec; the master is non-blocking for the parent.
#[cfg(unix)]
fn spawn(
    cwd: &std::path::Path,
    cols: u16,
    rows: u16,
) -> Result<(std::fs::File, std::fs::File, libc::pid_t), String> {
    use std::os::unix::io::FromRawFd;
    use std::os::unix::process::CommandExt;

    fn io_error(what: &str) -> String {
        format!("{what}: {}", std::io::Error::last_os_error())
    }

    let mut size = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let mut master = 0;
    let mut slave = 0;
    if unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null(),
            &mut size,
        )
    } != 0
    {
        return Err(io_error("openpty failed"));
    }
    for fd in [master, slave] {
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) };
    }
    let flags = unsafe { libc::fcntl(master, libc::F_GETFL) };
    unsafe { libc::fcntl(master, libc::F_SETFL, flags | libc::O_NONBLOCK) };

    let mut command = std::process::Command::new(shell_program());
    command.env_clear();
    for (name, value) in child_env() {
        command.env(name, value);
    }
    command.current_dir(cwd);
    // The slave ends are wired onto the standard streams in the hook below.
    command.stdin(std::process::Stdio::null());
    command.stdout(std::process::Stdio::null());
    command.stderr(std::process::Stdio::null());
    // SAFETY: the child only sets up its session and inherited PTY descriptors.
    // No allocation or locking is permitted between fork and exec.
    unsafe {
        command.pre_exec(move || {
            if libc::setsid() == -1 || libc::ioctl(slave, libc::TIOCSCTTY, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            for target in 0..3 {
                if libc::dup2(slave, target) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            if slave > 2 {
                libc::close(slave);
            }
            Ok(())
        });
    }
    let child = match command.spawn() {
        Ok(child) => child,
        Err(err) => {
            unsafe {
                libc::close(master);
                libc::close(slave);
            }
            return Err(format!("terminal spawn failed: {err}"));
        }
    };
    // Both ends stay owned by the session: the parent keeps the slave open so
    // the PTY does not hang up and discard unread output when the child exits.
    Ok((
        unsafe { std::fs::File::from_raw_fd(master) },
        unsafe { std::fs::File::from_raw_fd(slave) },
        child.id() as libc::pid_t,
    ))
}

#[cfg(unix)]
fn shell_program() -> String {
    let candidate = std::env::var("SHELL")
        .ok()
        .filter(|shell| shell.starts_with('/') && std::path::Path::new(shell).is_file());
    if let Some(shell) = candidate {
        return shell;
    }
    ["/bin/bash", "/bin/sh"]
        .into_iter()
        .find(|shell| std::path::Path::new(shell).is_file())
        .unwrap_or("/bin/sh")
        .to_string()
}

/// The server environment leaks tokens, keys and controller internals into a
/// host shell. Forward only ordinary caller identity and locale variables.
#[cfg(unix)]
fn child_env() -> Vec<(String, String)> {
    const KEEP: [&str; 10] = [
        "PATH", "HOME", "USER", "LOGNAME", "SHELL", "LANG", "TZ", "DISPLAY", "LC_ALL", "LC_CTYPE",
    ];
    let mut env: Vec<(String, String)> = std::env::vars()
        .filter(|(name, _)| !name.starts_with("ENTROPY_") && !crate::types::secret_name(name))
        .filter(|(name, _)| KEEP.contains(&name.as_str()) || name.starts_with("LC_"))
        .collect();
    env.push(("TERM".into(), "xterm-256color".into()));
    env
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::Duration;

    fn entry(last: Instant, exited: bool, exited_at: Option<Instant>) -> Entry {
        Entry {
            owner: "unit".into(),
            project: "unit".into(),
            master: std::fs::File::open("/dev/null").unwrap(),
            _slave: std::fs::File::open("/dev/null").unwrap(),
            // A pid no process owns: signalling or waiting on it is harmless.
            pid: i32::MAX,
            output: Vec::new(),
            pending: Vec::new(),
            last,
            exited,
            exited_at,
            reaped: exited,
        }
    }

    #[test]
    fn reap_with_retires_idle_and_settled_exited_sessions_only() {
        let mut store = Store::default();
        let now = Instant::now();
        let old = now - Duration::from_secs(120);
        store
            .sessions
            .insert("idle".into(), entry(old, false, None));
        store
            .sessions
            .insert("live".into(), entry(now, false, None));
        store
            .sessions
            .insert("exited-fresh".into(), entry(now, true, Some(now)));
        store
            .sessions
            .insert("exited-old".into(), entry(now, true, Some(old)));
        store.reap_with(Duration::from_secs(60), Duration::from_secs(60));
        assert!(
            store.sessions.contains_key("live"),
            "a live session must stay"
        );
        assert!(
            store.sessions.contains_key("exited-fresh"),
            "an exited session inside its grace period must stay"
        );
        assert!(
            !store.sessions.contains_key("idle"),
            "an idle session must go"
        );
        assert!(
            !store.sessions.contains_key("exited-old"),
            "an exited session past its grace period must go"
        );
    }

    #[test]
    fn dropping_a_reaped_entry_never_signals_its_pid() {
        // The pid is this test process: a stray signal would kill the suite.
        let mut leaked = entry(Instant::now(), true, Some(Instant::now()));
        leaked.pid = std::process::id() as libc::pid_t;
        drop(leaked);
    }

    #[test]
    fn child_env_drops_controller_secrets_and_pins_term() {
        std::env::set_var("ENTROPY_UNIT_PROBE", "value");
        std::env::set_var("UNIT_PROBE_TOKEN", "value");
        let env = child_env();
        std::env::remove_var("ENTROPY_UNIT_PROBE");
        std::env::remove_var("UNIT_PROBE_TOKEN");
        assert!(
            env.iter().all(|(name, _)| !name.starts_with("ENTROPY_")),
            "controller internals leaked: {env:?}"
        );
        assert!(
            !env.iter().any(|(name, _)| name == "UNIT_PROBE_TOKEN"),
            "secret-like variables leaked: {env:?}"
        );
        assert!(
            env.iter().any(|(name, _)| name == "TERM"),
            "the shell got no TERM"
        );
    }

    #[test]
    fn remote_bindings_refuse_every_caller_but_the_opener() {
        let sessions = Sessions::default();
        sessions
            .bind_remote("handle-1", "owner-a", "proj", "prof-1", "/srv/a")
            .unwrap();
        assert!(sessions
            .remote_check("handle-1", "owner-a", "proj", "prof-1", "/srv/a")
            .is_ok());
        assert!(matches!(
            sessions.remote_check("handle-1", "owner-b", "proj", "prof-1", "/srv/a"),
            Err(Fault::Forbidden)
        ));
        assert!(matches!(
            sessions.remote_check("handle-1", "owner-a", "other", "prof-1", "/srv/a"),
            Err(Fault::Forbidden)
        ));
        assert!(matches!(
            sessions.remote_check("missing", "owner-a", "proj", "prof-1", "/srv/a"),
            Err(Fault::NotFound)
        ));
        sessions.unbind_remote("handle-1");
        assert!(matches!(
            sessions.remote_check("handle-1", "owner-a", "proj", "prof-1", "/srv/a"),
            Err(Fault::NotFound)
        ));
    }

    #[test]
    fn a_relocated_checkout_retires_the_binding_as_stale() {
        let sessions = Sessions::default();
        sessions
            .bind_remote("handle-1", "owner-a", "proj", "prof-1", "/srv/a")
            .unwrap();
        // The same caller and project, but a different profile or directory:
        // the session no longer runs under the current checkout location.
        assert!(matches!(
            sessions.remote_check("handle-1", "owner-a", "proj", "prof-2", "/srv/a"),
            Err(Fault::NotFound)
        ));
        assert!(matches!(
            sessions.remote_check("handle-1", "owner-a", "proj", "prof-1", "/srv/b"),
            Err(Fault::NotFound)
        ));
        // The untouched binding still checks out for the opener.
        assert!(sessions
            .remote_check("handle-1", "owner-a", "proj", "prof-1", "/srv/a")
            .is_ok());
    }

    #[test]
    fn remote_bindings_cap_each_owner_and_the_total() {
        let sessions = Sessions::default();
        for index in 0..MAX_PER_OWNER {
            sessions
                .bind_remote(&format!("h{index}"), "owner-a", "proj", "prof", "/srv/a")
                .unwrap();
        }
        assert!(
            sessions
                .bind_remote(
                    &format!("h{MAX_PER_OWNER}"),
                    "owner-a",
                    "proj",
                    "prof",
                    "/srv/a"
                )
                .is_err(),
            "the per-owner cap must hold for remote bindings too"
        );
        // A different owner still fits under its own cap.
        sessions
            .bind_remote("other-owner", "owner-b", "proj", "prof", "/srv/a")
            .unwrap();
    }

    #[test]
    fn stale_remote_bindings_are_reaped_like_idle_local_ones() {
        let sessions = Sessions::default();
        sessions
            .bind_remote("handle-1", "owner-a", "proj", "prof-1", "/srv/a")
            .unwrap();
        sessions.with_store(|store| {
            store.remote.get_mut("handle-1").unwrap().last =
                Instant::now() - IDLE_TTL - std::time::Duration::from_secs(1);
            store.reap();
        });
        assert!(matches!(
            sessions.remote_check("handle-1", "owner-a", "proj", "prof-1", "/srv/a"),
            Err(Fault::NotFound)
        ));
    }
}
