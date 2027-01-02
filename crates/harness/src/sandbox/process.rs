use super::*;

pub(crate) struct WorkerOutput {
    pub output: Output,
    pub unconfined: Option<String>,
    pub interrupted: Option<&'static str>,
    pub network_notice: &'static str,
}

/// The child type `Sandbox::spawn` returns. On Unix it is the std process;
/// on Windows the confined launch needs raw CreateProcessW, and std offers
/// no way to build a Child from raw handles, so a shim covers the surface
/// the ACP, language-server and MCP callers use.
#[cfg(not(windows))]
pub(super) type SpawnedChild = Child;
#[cfg(windows)]
pub(super) type SpawnedChild = crate::windows_isolation::ConfinedChild;

impl WorkerOutput {
    pub fn notice(&self) -> String {
        self.unconfined
            .as_ref()
            .map(|reason| format!("unconfined: {reason}\n"))
            .unwrap_or_default()
    }
}

#[cfg(target_os = "linux")]
pub(super) struct Invocation {
    pub(super) command: Command,
    pub(super) status_read: std::os::unix::net::UnixStream,
    pub(super) status_write: std::os::unix::net::UnixStream,
    pub(super) secret_fd: Option<std::fs::File>,
    pub(super) inherited_fds: Vec<std::os::fd::RawFd>,
    pub(super) network_notice: &'static str,
}

#[cfg(target_os = "linux")]
pub(super) fn inherit_fds(fds: &[std::os::fd::RawFd]) -> std::io::Result<()> {
    for &fd in fds {
        if unsafe { libc::fcntl(fd, libc::F_SETFD, 0) } == -1 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
const STARTUP_STDERR_LIMIT: usize = 4 * 1024;

#[cfg(target_os = "linux")]
fn read_startup_stderr(stderr: Option<std::process::ChildStderr>) -> String {
    let Some(mut stderr) = stderr else {
        return String::new();
    };
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        use std::io::Read;
        let mut buf = Vec::new();
        let _ = stderr
            .by_ref()
            .take(STARTUP_STDERR_LIMIT as u64)
            .read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    let raw = rx
        .recv_timeout(std::time::Duration::from_millis(100))
        .unwrap_or_default();
    let text = String::from_utf8_lossy(&raw).trim().to_string();
    if text.is_empty() {
        String::new()
    } else {
        format!("; stderr: {}", crate::traces::TraceStore::redact(&text))
    }
}

#[cfg(target_os = "linux")]
impl Invocation {
    fn prepare(&mut self) {
        use std::os::fd::AsRawFd;
        use std::os::unix::process::CommandExt;
        let mut fds = std::mem::take(&mut self.inherited_fds);
        fds.push(self.status_write.as_raw_fd());
        fds.extend(self.secret_fd.as_ref().map(AsRawFd::as_raw_fd));
        // Only bwrap inherits these process setup descriptors. It consumes
        // --args and closes its status descriptor before the command exec.
        unsafe {
            self.command.pre_exec(move || inherit_fds(&fds));
        }
    }

    pub(super) fn spawn_with_stderr(mut self, capture_stderr: bool) -> Result<Child, String> {
        use std::io::{BufRead, BufReader};
        self.prepare();
        let mut child = self
            .command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(if capture_stderr {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .spawn()
            .map_err(|err| format!("cannot start bwrap: {err}"))?;
        drop(self.status_write);
        let mut status = String::new();
        let _ = self
            .status_read
            .set_read_timeout(Some(std::time::Duration::from_secs(5)));
        if BufReader::new(self.status_read)
            .read_line(&mut status)
            .is_ok()
            && status.contains("\"child-pid\"")
        {
            return Ok(child);
        }
        let _ = child.kill();
        let _ = child.wait();
        let stderr = capture_stderr
            .then(|| read_startup_stderr(child.stderr.take()))
            .unwrap_or_default();
        Err(format!("bwrap could not start the process{stderr}"))
    }

    pub(super) fn output(
        mut self,
        cancellation: Option<&crate::subagents::Cancellation>,
        permit: Option<&crate::resource_guard::Permit>,
    ) -> Result<WorkerOutput, String> {
        use std::io::Read;
        self.prepare();
        let (output, interrupted) = command_output(&mut self.command, cancellation, permit, false)
            .map_err(|err| format!("cannot start bwrap: {err}"))?;
        let out = WorkerOutput {
            output,
            unconfined: None,
            interrupted,
            network_notice: self.network_notice,
        };
        if interrupted.is_some() || (permit.is_some() && out.output.status.code() == Some(124)) {
            return Ok(out);
        }
        let _ = self.status_write.shutdown(std::net::Shutdown::Write);
        let mut data = String::new();
        // Never retry user code based on its exit code or stderr. bwrap
        // reports a child PID on the private channel once setup succeeds.
        if self.status_read.read_to_string(&mut data).is_err()
            || data.lines().any(|line| line.contains("\"exit-code\""))
            || out.output.status.success()
        {
            return Ok(out);
        }
        Err(format!("bwrap cannot start: {}", diagnostic(&out.output)))
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
pub(super) fn supervise_group(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    let parent = std::process::id() as libc::pid_t;
    // Stop the group leader if the controller dies before group registration.
    unsafe {
        command.pre_exec(move || {
            if libc::setsid() < 0 || libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::getppid() != parent {
                return Err(std::io::Error::other("controller exited"));
            }
            Ok(())
        });
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn install_output(
    command: &mut Command,
    cancellation: Option<&crate::subagents::Cancellation>,
    permit: &crate::resource_guard::Permit,
) -> Result<Output, String> {
    supervise_group(command);
    let (output, interrupted) = command_output(command, cancellation, Some(permit), true)
        .map_err(|e| format!("Installer failed: {e}"))?;
    if let Some(reason) = interrupted.or_else(|| permit.stop_reason()) {
        return Err(reason.to_owned());
    }
    Ok(output)
}

/// Test seam: end the collection of the next command on this thread, once its
/// output pipes are closed, with a panic (true) or an error (false).
#[cfg(all(test, any(target_os = "linux", target_os = "android")))]
thread_local! {
    pub(super) static COLLECT_FAULT: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Process groups that did not empty when they were stopped. Settlement must
/// not close an attempt while one of them has a member.
#[cfg(any(target_os = "linux", target_os = "android"))]
static STRAGGLERS: std::sync::Mutex<Vec<crate::resource_guard::process::Group>> =
    std::sync::Mutex::new(Vec::new());

/// Stop a group within `limit`; remember it when it does not empty.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) fn stop_group(
    group: crate::resource_guard::process::Group,
    limit: std::time::Duration,
) -> bool {
    if group.stop_within(limit).is_ok() {
        return true;
    }
    STRAGGLERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .push(group);
    false
}

/// True while a process that could not be stopped is still alive.
pub(crate) fn stragglers_alive() -> bool {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let mut groups = STRAGGLERS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        groups.retain(|group| !group.is_empty().unwrap_or(false));
        !groups.is_empty()
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    false
}

/// A spawned command. Every way out of its collection that did not reap it,
/// an error or a panic, ends its process group and reaps it. A confined
/// command's launcher runs with `--die-with-parent`, so its death ends the
/// processes inside. Windows uses its Job object instead.
#[cfg(not(windows))]
pub(super) struct Spawned {
    child: Child,
    collected: bool,
}

#[cfg(not(windows))]
impl std::ops::Deref for Spawned {
    type Target = Child;
    fn deref(&self) -> &Child {
        &self.child
    }
}

#[cfg(not(windows))]
impl std::ops::DerefMut for Spawned {
    fn deref_mut(&mut self) -> &mut Child {
        &mut self.child
    }
}

#[cfg(not(windows))]
impl Drop for Spawned {
    fn drop(&mut self) {
        if self.collected {
            return;
        }
        // The unreaped leader still owns the group ID. Wait for the members
        // to end; failures are ignored because a drop must not panic.
        #[cfg(any(target_os = "linux", target_os = "android"))]
        if let Ok(group) = crate::resource_guard::process::Group::observe(self.child.id()) {
            stop_group(group, std::time::Duration::from_secs(30));
        }
        signal_command(&self.child, true);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub(super) fn command_output(
    cmd: &mut Command,
    cancellation: Option<&crate::subagents::Cancellation>,
    permit: Option<&crate::resource_guard::Permit>,
    unconfined: bool,
    #[cfg(windows)] script: Option<crate::windows_exec::Script>,
    #[cfg(windows)] job_tree: bool,
) -> std::io::Result<(Output, Option<&'static str>)> {
    #[cfg(not(windows))]
    use crate::resource_guard::{HOLD_TIMEOUT, STOP_GRACE_SECONDS};
    // The PowerShell script path needs the full spawn-and-poll machinery:
    // the script is fed on stdin and the tree is confined to a Job object.
    // `job_tree` marks the other tree-kill surface (WSL launcher runs): the
    // Job makes stop, timeout and cancel end the launcher deterministically,
    // and WSL then tears the distro-side session tree down with it.
    let idle = cancellation.is_none() && permit.is_none();
    #[cfg(windows)]
    let idle = idle && script.is_none();
    // Even without a permit or cancellation token, inherited pipes can
    // outlive the command. Use the group-aware collector where available.
    if idle && cfg!(windows) {
        return cmd.output().map(|output| (output, None));
    }
    #[cfg(unix)]
    if let Some(reason) = cancellation
        .and_then(crate::subagents::Cancellation::reason)
        .or_else(|| permit.and_then(|permit| permit.before_spawn().err()))
    {
        use std::os::unix::process::ExitStatusExt;
        return Ok((
            Output {
                status: std::process::ExitStatus::from_raw(
                    (if reason == HOLD_TIMEOUT { 124 } else { 125 }) << 8,
                ),
                stdout: Vec::new(),
                stderr: Vec::new(),
            },
            (reason != HOLD_TIMEOUT).then_some(reason),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        if permit.is_none() || !unconfined || !cfg!(any(target_os = "linux", target_os = "android"))
        {
            cmd.process_group(0);
        }
    }
    #[cfg(windows)]
    let deadline = script.as_ref().and_then(|script| script.deadline);
    #[cfg(windows)]
    let job = match (script.is_some(), job_tree) {
        (true, _) | (false, true) => Some(crate::windows_exec::Job::create()?),
        (false, false) => None,
    };
    #[cfg(windows)]
    let stdin = if script.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    };
    #[cfg(not(windows))]
    let stdin = Stdio::null();
    let mut child = cmd
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    #[cfg(windows)]
    if let Some(job) = &job {
        use std::os::windows::io::AsRawHandle;
        if let Err(err) = job.assign(AsRawHandle::as_raw_handle(&child)) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(err);
        }
        if let Some(script) = &script {
            // The script only runs once PowerShell reads it, so the Job already
            // owns the whole tree before any command can start.
            crate::windows_exec::write_script(&mut child, &script.text);
        }
    }
    #[cfg(not(windows))]
    let mut child = Spawned {
        child,
        collected: false,
    };
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let group = if let Some(permit) = permit {
        let prepare = || {
            let group = crate::resource_guard::process::Group::observe(child.id())?;
            if unconfined {
                wait_stopped(&child)?;
                permit.record_group(&group).map_err(std::io::Error::other)?;
                if unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGCONT) } < 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok::<_, std::io::Error>(group)
        };
        match prepare() {
            Ok(group) => Some(group),
            Err(err) => {
                signal_command(&child, true);
                let _ = child.wait();
                // `wait_stopped` can have reaped the child: do not signal again.
                #[cfg(not(windows))]
                {
                    child.collected = true;
                }
                return Err(err);
            }
        }
    } else {
        None
    };
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let _ = unconfined;
    // The Windows poll machinery lives in windows_exec::collect so the
    // confined worker path and the unconfined script path share one
    // implementation; the Unix loop below stays as it was.
    #[cfg(windows)]
    return crate::windows_exec::collect(&mut child, cancellation, permit, deadline, job);
    #[cfg(not(windows))]
    {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            mpsc, Arc,
        };

        struct StopOnDrop(Option<Arc<AtomicBool>>);
        impl Drop for StopOnDrop {
            fn drop(&mut self) {
                if let Some(stop) = &self.0 {
                    stop.store(true, Ordering::Relaxed);
                }
            }
        }

        let mut reason = None;
        let mut timed_out = false;
        let (stdout, stderr) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
        let drain_stop = (unconfined && permit.is_none()).then(|| Arc::new(AtomicBool::new(false)));
        let _stop_guard = StopOnDrop(drain_stop.clone());
        fn spawn_reader<R: std::io::Read + std::os::fd::AsRawFd + Send + 'static>(
            mut stream: R,
            stop: Option<Arc<AtomicBool>>,
        ) -> (
            std::thread::JoinHandle<()>,
            mpsc::Receiver<std::io::Result<Vec<u8>>>,
        ) {
            let (tx, rx) = mpsc::sync_channel(1);
            let handle = std::thread::spawn(move || {
                let result = match stop {
                    Some(stop) => bounded_with_stop(&mut stream, &stop),
                    None => bounded(&mut stream),
                };
                let _ = tx.send(result);
            });
            (handle, rx)
        }
        let (output, output_rx) = spawn_reader(stdout, drain_stop.clone());
        let (errors, errors_rx) = spawn_reader(stderr, drain_stop.clone());
        let mut terminating = None;
        let mut resource_checked = std::time::Instant::now();
        let status = loop {
            #[cfg(all(test, any(target_os = "linux", target_os = "android")))]
            if output.is_finished() && errors.is_finished() {
                if let Some(panic) = COLLECT_FAULT.take() {
                    assert!(!panic, "injected collection panic");
                    return Err(std::io::Error::other("injected collection error"));
                }
            }
            #[cfg(any(target_os = "linux", target_os = "android"))]
            if terminating.is_none() && exited_unreaped(&child)? {
                // Kill background descendants in this group before releasing
                // the slot, even if they closed their inherited output pipes.
                // The unreaped leader still owns the group ID.
                if let Some(group) = &group {
                    group.stop()?;
                } else {
                    signal_command(&child, true);
                }
                break child.wait()?;
            }
            #[cfg(any(target_os = "linux", target_os = "android"))]
            if let (Some(group), Some(_)) = (&group, terminating) {
                if group.is_empty()? {
                    break child.wait()?;
                }
            }
            #[cfg(not(any(target_os = "linux", target_os = "android")))]
            if output.is_finished() && errors.is_finished() {
                if let Some(status) = child.try_wait()? {
                    break status;
                }
            }
            let now = std::time::Instant::now();
            #[cfg(windows)]
            if let Some(deadline) = deadline {
                if terminating.is_none() && now >= deadline {
                    // The `timeout` wrapper's wall-clock limit. Ending the job
                    // kills the whole tree with this exit code, matching the
                    // coreutils convention the Unix wrapper already produces.
                    if let Some(job) = &job {
                        job.terminate(crate::windows_exec::TIMEOUT_EXIT_CODE);
                    }
                    let _ = child.kill();
                    break child.wait()?;
                }
            }
            let canceled = cancellation.and_then(crate::subagents::Cancellation::reason);
            if terminating.is_none() {
                let resource_stop = if permit.is_some() && now >= resource_checked {
                    resource_checked = now + std::time::Duration::from_millis(100);
                    permit.and_then(|permit| permit.stop_reason())
                } else {
                    None
                };
                if let Some(message) = canceled.or(resource_stop) {
                    timed_out = message == HOLD_TIMEOUT;
                    reason = (!timed_out).then_some(message);
                    if permit.is_some() && canceled.is_none() {
                        signal_command(&child, false);
                        terminating =
                            Some(now + std::time::Duration::from_secs(STOP_GRACE_SECONDS));
                    } else {
                        terminating = Some(now);
                    }
                }
            }
            if terminating.is_some_and(|until| now >= until) {
                #[cfg(any(target_os = "linux", target_os = "android"))]
                if let Some(group) = &group {
                    group.stop()?;
                } else {
                    signal_command(&child, true);
                }
                #[cfg(windows)]
                if let Some(job) = &job {
                    // Stop and cancel end the whole tree here, not just the
                    // shell process. The exit code is irrelevant; the caller
                    // reports the cancellation reason.
                    job.terminate(1);
                }
                let _ = child.kill();
                break child.wait()?;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        };
        child.collected = true;
        #[cfg(windows)]
        if let Some(job) = &mut job {
            // Closing the last job handle ends any descendant still alive, so
            // the reader threads below see their pipes close.
            job.close();
        }
        let drain_deadline = drain_stop
            .as_ref()
            .map(|_| std::time::Instant::now() + POST_REAP_DRAIN_TIMEOUT);
        let collect = |handle: std::thread::JoinHandle<()>,
                       rx: mpsc::Receiver<std::io::Result<Vec<u8>>>| {
            let result = match (&drain_stop, drain_deadline) {
                (Some(stop), Some(deadline)) => {
                    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                    match rx.recv_timeout(remaining) {
                        Ok(result) => result,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            stop.store(true, Ordering::Relaxed);
                            rx.recv().unwrap_or_else(|_| {
                                Err(std::io::Error::other("output reader exited unexpectedly"))
                            })
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => {
                            Err(std::io::Error::other("output reader exited unexpectedly"))
                        }
                    }
                }
                _ => rx.recv().unwrap_or_else(|_| {
                    Err(std::io::Error::other("output reader exited unexpectedly"))
                }),
            };
            let _ = handle.join();
            result
        };
        Ok((
            Output {
                status: if timed_out {
                    hold_timeout_status(status)
                } else {
                    status
                },
                stdout: collect(output, output_rx)?,
                stderr: collect(errors, errors_rx)?,
            },
            reason,
        ))
    }
}

/// How long an unconfined command without a cgroup/permit waits for inherited
/// pipes to close after its leader has been reaped.
#[cfg(not(windows))]
const POST_REAP_DRAIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// What one output stream keeps from its start and from its end.
#[cfg(not(windows))]
pub(super) const STREAM_HALF: usize = 4 * 1024 * 1024;

/// The start of the marker of a cut stream. The first byte after the newline
/// is not valid UTF-8, so a strict parser cannot accept a cut stream.
pub(super) const TRUNCATED: &[u8] = b"\n\xff[output truncated: ";

pub(super) fn truncated(stream: &[u8]) -> bool {
    stream
        .windows(TRUNCATED.len())
        .any(|window| window == TRUNCATED)
}

#[cfg(not(windows))]
fn wait_readable(
    fd: std::os::fd::RawFd,
    stop: &std::sync::atomic::AtomicBool,
) -> std::io::Result<bool> {
    loop {
        if stop.load(std::sync::atomic::Ordering::Relaxed) {
            return Ok(false);
        }
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN | libc::POLLHUP | libc::POLLERR,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&mut pfd, 1, 50) };
        if ready > 0 {
            return Ok(true);
        }
        if ready == 0 {
            continue;
        }
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        return Err(err);
    }
}

#[cfg(not(windows))]
fn bounded_with_stop<R: std::io::Read + std::os::fd::AsRawFd>(
    reader: &mut R,
    stop: &std::sync::atomic::AtomicBool,
) -> std::io::Result<Vec<u8>> {
    let mut head = Vec::new();
    let mut tail = std::collections::VecDeque::new();
    let mut omitted = 0;
    let mut chunk = vec![0; 64 * 1024];
    let fd = reader.as_raw_fd();
    while wait_readable(fd, stop)? {
        let limit = if head.len() < STREAM_HALF {
            (STREAM_HALF - head.len()).min(chunk.len())
        } else {
            chunk.len()
        };
        let read = match reader.read(&mut chunk[..limit]) {
            Ok(0) => break,
            Ok(read) => read,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        if head.len() < STREAM_HALF {
            head.extend_from_slice(&chunk[..read]);
        } else {
            tail.extend(&chunk[..read]);
            if tail.len() > STREAM_HALF {
                let excess = tail.len() - STREAM_HALF;
                tail.drain(..excess);
                omitted += excess;
            }
        }
    }
    Ok(finish_bounded(head, tail, omitted, chunk.len()))
}

/// Read a stream to its end, keeping a bounded head and tail. The rest is
/// drained, so the writer does not block.
#[cfg(not(windows))]
pub(super) fn bounded(reader: &mut impl std::io::Read) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut head = Vec::new();
    Read::take(&mut *reader, STREAM_HALF as u64).read_to_end(&mut head)?;
    let mut tail = std::collections::VecDeque::new();
    let mut omitted = 0;
    let mut chunk = vec![0; 64 * 1024];
    loop {
        let read = match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => read,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        tail.extend(&chunk[..read]);
        if tail.len() > STREAM_HALF {
            let excess = tail.len() - STREAM_HALF;
            tail.drain(..excess);
            omitted += excess;
        }
    }
    Ok(finish_bounded(head, tail, omitted, chunk.len()))
}

#[cfg(not(windows))]
fn finish_bounded(
    mut head: Vec<u8>,
    tail: std::collections::VecDeque<u8>,
    mut omitted: usize,
    chunk_len: usize,
) -> Vec<u8> {
    let mut tail = Vec::from(tail);
    if omitted == 0 {
        head.append(&mut tail);
        return head;
    }
    // Cut at line ends where possible, so that no line appears in part and
    // the redaction of a secret sees the whole value.
    if let Some(end) = head.iter().rposition(|byte| *byte == b'\n') {
        if head.len() - end <= chunk_len {
            omitted += head.len() - end - 1;
            head.truncate(end + 1);
        }
    }
    if let Some(start) = tail.iter().take(chunk_len).position(|byte| *byte == b'\n') {
        omitted += start + 1;
        tail.drain(..=start);
    }
    head.extend_from_slice(TRUNCATED);
    head.extend_from_slice(format!("{omitted} bytes omitted]\n").as_bytes());
    head.append(&mut tail);
    head
}

#[cfg(any(target_os = "linux", target_os = "android"))]
pub(super) fn wait_stopped(child: &Child) -> std::io::Result<()> {
    let mut status = 0;
    loop {
        let result =
            unsafe { libc::waitpid(child.id() as libc::pid_t, &mut status, libc::WUNTRACED) };
        if result >= 0 && libc::WIFSTOPPED(status) {
            return Ok(());
        }
        if result < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        return Err(std::io::Error::other(
            "guarded command did not stop before launch",
        ));
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
pub(super) fn exited_unreaped(child: &Child) -> std::io::Result<bool> {
    // waitid(WNOWAIT) observes exit without reaping or recycling the PID.
    let mut info = unsafe { std::mem::zeroed::<libc::siginfo_t>() };
    let result = unsafe {
        libc::waitid(
            libc::P_PID,
            child.id(),
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    };
    if result == 0 {
        Ok(unsafe { info.si_pid() } != 0)
    } else {
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::Interrupted {
            Ok(false)
        } else {
            Err(err)
        }
    }
}

pub(crate) fn hold_timeout_status(status: std::process::ExitStatus) -> std::process::ExitStatus {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        let _ = status;
        std::process::ExitStatus::from_raw(124 << 8)
    }
    #[cfg(not(unix))]
    {
        status
    }
}

pub(crate) fn signal_command(child: &Child, force: bool) {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let signal = if force { libc::SIGKILL } else { libc::SIGTERM };
        // The unreaped child still owns this process-group ID.
        unsafe {
            libc::kill(-(child.id() as libc::pid_t), signal);
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let _ = (child, force);
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    fn failing_invocation(script: &str) -> Invocation {
        let (status_read, status_write) = std::os::unix::net::UnixStream::pair().unwrap();
        let mut command = Command::new("python3");
        command.args(["-c", script]);
        Invocation {
            command,
            status_read,
            status_write,
            secret_fd: None,
            inherited_fds: Vec::new(),
            network_notice: "",
        }
    }

    #[test]
    fn spawn_with_stderr_appends_bounded_redacted_stderr_on_startup_failure() {
        let script = "import sys\nsys.stderr.write('bwrap fail: token sk-1234567890abcdef\\n' + ('E' * 6000))\nsys.stderr.flush()\nsys.exit(1)\n";
        let err = failing_invocation(script)
            .spawn_with_stderr(true)
            .unwrap_err();
        assert!(
            err.contains("bwrap could not start the process"),
            "unexpected error prefix: {err}"
        );
        assert!(err.contains("stderr:"), "missing stderr detail: {err}");
        assert!(err.contains("bwrap fail:"), "missing stderr body: {err}");
        assert!(
            !err.contains("sk-1234567890abcdef"),
            "secret leaked in startup stderr: {err}"
        );
        assert!(
            err.len() < 4_600,
            "startup stderr was not bounded: {} bytes",
            err.len()
        );

        let err_no_stderr = failing_invocation(script)
            .spawn_with_stderr(false)
            .unwrap_err();
        assert_eq!(err_no_stderr, "bwrap could not start the process");
    }
}
