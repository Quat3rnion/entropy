//! Windows worker execution (milestone W2 of the port).
//!
//! An unconfined (`Mode::Off`) worker command runs through PowerShell with
//! the script on standard input, inside a Job object. Closing the Job ends
//! the whole process tree, the Windows equivalent of the Unix process-group
//! kill used on stop, timeout or cancel. The native sandbox lands in W3;
//! this module only makes unconfined commands run on Windows.

use std::ffi::OsStr;
use std::io::Write;
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE},
    System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    },
};

/// Exit code the wall-clock limit reports. It matches the coreutils `timeout`
/// convention the Unix wrapper already produces.
pub(crate) const TIMEOUT_EXIT_CODE: u32 = 124;

/// A worker command translated for PowerShell.
pub(crate) struct Script {
    /// The script fed to `powershell -NoProfile -NonInteractive -Command -`
    /// on standard input, never on a command line (quoting hazards).
    pub text: String,
    /// Wall-clock limit the `timeout` wrapper imposed, if any.
    pub deadline: Option<Instant>,
}

/// A Job object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`: closing the last
/// handle terminates every process still associated with the job, so a
/// worker command and all of its descendants die together.
pub struct Job(pub(crate) HANDLE);

impl Job {
    pub fn create() -> std::io::Result<Self> {
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let set = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                std::ptr::from_ref(&limits).cast(),
                std::mem::size_of_val(&limits) as u32,
            );
            if set == 0 {
                let err = std::io::Error::last_os_error();
                CloseHandle(job);
                return Err(err);
            }
            Ok(Self(job))
        }
    }

    /// Associate a process with the job. Every process the job member
    /// creates from now on joins the job as well.
    pub fn assign(&self, process: HANDLE) -> std::io::Result<()> {
        if unsafe { AssignProcessToJobObject(self.0, process) } == 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    /// Terminate every process in the job with `code` as its exit code.
    pub fn terminate(&self, code: u32) {
        unsafe {
            TerminateJobObject(self.0, code);
        }
    }

    /// Close the job handle now. With `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`
    /// this ends every process still in the job. Idempotent.
    pub fn close(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CloseHandle(self.0);
            }
            self.0 = std::ptr::null_mut();
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        // Closing the last handle kills whatever is still in the job.
        self.close();
    }
}

static POWERSHELL: OnceLock<&'static str> = OnceLock::new();

/// PowerShell 7 (`pwsh`) when it is on PATH, otherwise Windows PowerShell
/// (`powershell.exe`, present on every supported Windows). Resolved once
/// per process; the full path is leaked so the result stays `'static`.
pub fn powershell_program() -> &'static str {
    *POWERSHELL.get_or_init(|| {
        let path = std::env::var_os("PATH").unwrap_or_default();
        for dir in std::env::split_paths(&path) {
            let candidate = dir.join("pwsh.exe");
            if candidate.is_file() {
                if let Ok(full) = candidate.into_os_string().into_string() {
                    return Box::leak(full.into_boxed_str());
                }
            }
        }
        "powershell.exe"
    })
}

// PowerShell needs the profile and temp paths to load its built-in modules.
pub(crate) const RUNTIME_KEYS: &[&str] = &[
    "SystemRoot",
    "WINDIR",
    "ComSpec",
    "PATH",
    "TEMP",
    "TMP",
    "USERPROFILE",
    "LOCALAPPDATA",
    "APPDATA",
    "ProgramFiles",
    "ProgramData",
];

/// The worker environment: cleared, then only the keys the Unix unconfined
/// path forwards, plus the per-run cargo target directory.
pub(crate) fn command(root: &Path, target: &str) -> Command {
    let mut cmd = Command::new(powershell_program());
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", "-"])
        .current_dir(root)
        .env_clear();
    for key in RUNTIME_KEYS.iter().copied().chain([
        "HOME",
        "LANG",
        "TERM",
        "CARGO_HOME",
        "RUSTUP_HOME",
        "RUSTUP_TOOLCHAIN",
    ]) {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    cmd.env("CARGO_TARGET_DIR", root.join(target));
    cmd
}

/// Translate the POSIX shell invocation the tool loop builds into a
/// PowerShell script. `None` means the program is not a shell or a `timeout`
/// wrapper around one, and the caller runs it directly, as before.
pub(crate) fn shell_invocation<S: AsRef<OsStr>>(program: &str, args: &[S]) -> Option<Script> {
    let args: Vec<&str> = args
        .iter()
        .map(|arg| arg.as_ref().to_str())
        .collect::<Option<_>>()?;
    let name = Path::new(program).file_name()?.to_str()?;
    match name {
        // `sh -c <script>` from the tests tool, the verifier and the
        // checkpoint preparation. Extra positional arguments have no
        // PowerShell equivalent here, so they are not accepted.
        "sh" | "bash" if args.len() == 2 && args[0] == "-c" => Some(Script {
            text: drop_sh_redirection(args[1]),
            deadline: None,
        }),
        "timeout" => {
            // The tool loop builds `timeout --kill-after=1s <dur>s sh -c
            // <script>` (the Docker form exits earlier and never reaches
            // this branch). The wall-clock limit is part of the contract:
            // parse it or decline the translation, never drop it silently.
            let mut rest: &[&str] = &args;
            if rest.first().is_some_and(|flag| *flag == "--kill-after=1s") {
                rest = &rest[1..];
            }
            if rest.len() != 4 {
                return None;
            }
            let seconds = rest[0].strip_suffix('s')?.parse::<u64>().ok()?;
            if seconds == 0 || !matches!(rest[1], "sh" | "bash") || rest[2] != "-c" {
                return None;
            }
            Some(Script {
                text: drop_sh_redirection(rest[3]),
                deadline: Some(Instant::now() + Duration::from_secs(seconds)),
            })
        }
        _ => None,
    }
}

/// Drop the verifier's leading `exec 2>&1` line: `exec` is not a PowerShell
/// command, and the Windows path already reports stderr separately.
fn drop_sh_redirection(script: &str) -> String {
    script
        .strip_prefix("exec 2>&1\n")
        .map(str::to_string)
        .unwrap_or_else(|| script.to_string())
}

/// Feed the script to the child's standard input from its own thread; the
/// child sees EOF when the writer drops the pipe. A failed write only means
/// the child died first: its exit status and stderr carry the real error.
pub(crate) fn write_script(child: &mut Child, script: &str) {
    let Some(mut stdin) = child.stdin.take() else {
        return;
    };
    let script = script.to_string();
    std::thread::spawn(move || {
        let _ = stdin.write_all(script.as_bytes());
    });
}

/// Run a worker command the way an unconfined (`Mode::Off`) tool call does,
/// for the Windows-only integration test. Returns the process output, the
/// unconfined reason and the interruption reason.
pub fn run_unconfined(
    root: &Path,
    program: &str,
    args: &[&str],
) -> Result<(Output, Option<String>, Option<&'static str>), String> {
    let settings = crate::sandbox::ProjectSettings {
        sandbox: crate::sandbox::Policy {
            mode: crate::sandbox::Mode::Off,
            ..Default::default()
        },
        ..Default::default()
    };
    let sandbox = crate::sandbox::Sandbox {
        settings,
        ..Default::default()
    };
    let out = sandbox.run(root, program, args, &[], None, "target")?;
    Ok((out.output, out.unconfined, out.interrupted))
}

/// What one output stream keeps from its start and from its end.
const STREAM_HALF: usize = 4 * 1024 * 1024;

/// The start of the marker of a cut stream. The first byte after the newline
/// is not valid UTF-8, so a strict parser cannot accept a cut stream.
const TRUNCATED: &[u8] = b"\n\xff[output truncated: ";

/// Read a stream to its end, keeping a bounded head and tail. The rest is
/// drained, so the writer does not block.
pub(crate) fn bounded(reader: &mut impl std::io::Read) -> std::io::Result<Vec<u8>> {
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
    let mut tail = Vec::from(tail);
    if omitted == 0 {
        head.append(&mut tail);
        return Ok(head);
    }
    // Cut at line ends where possible, so that no line appears in part and
    // the redaction of a secret sees the whole value.
    if let Some(end) = head.iter().rposition(|byte| *byte == b'\n') {
        if head.len() - end <= chunk.len() {
            omitted += head.len() - end - 1;
            head.truncate(end + 1);
        }
    }
    if let Some(start) = tail
        .iter()
        .take(chunk.len())
        .position(|byte| *byte == b'\n')
    {
        omitted += start + 1;
        tail.drain(..=start);
    }
    head.extend_from_slice(TRUNCATED);
    head.extend_from_slice(format!("{omitted} bytes omitted]\n").as_bytes());
    head.append(&mut tail);
    Ok(head)
}

/// Run an already-spawned worker to completion while watching for stop,
/// cancel, timeout and the resource guard. Closing the job ends the whole
/// tree, so the reader threads see their pipes close. `deadline` is the
/// wall-clock limit the `timeout` wrapper imposed, if any.
pub(crate) fn collect(
    child: &mut Child,
    cancellation: Option<&crate::subagents::Cancellation>,
    permit: Option<&crate::resource_guard::Permit>,
    deadline: Option<Instant>,
    mut job: Option<Job>,
) -> std::io::Result<(Output, Option<&'static str>)> {
    use crate::resource_guard::{HOLD_TIMEOUT, STOP_GRACE_SECONDS};
    let mut reason = None;
    let mut timed_out = false;
    let (mut stdout, mut stderr) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
    std::thread::scope(|scope| {
        let output = scope.spawn(move || bounded(&mut stdout));
        let errors = scope.spawn(move || bounded(&mut stderr));
        let mut terminating = None;
        let mut resource_checked = Instant::now();
        let status = loop {
            // A descendant can still hold the pipes after the shell exits.
            // Keep the child unreaped until both pipes close, so a steer can
            // still kill its process group while there is work left.
            if output.is_finished() && errors.is_finished() {
                if let Some(status) = child.try_wait()? {
                    break status;
                }
            }
            let now = Instant::now();
            if let Some(deadline) = deadline {
                if terminating.is_none() && now >= deadline {
                    // The `timeout` wrapper's wall-clock limit. Ending the job
                    // kills the whole tree with this exit code, matching the
                    // coreutils convention the Unix wrapper already produces.
                    if let Some(job) = &job {
                        job.terminate(TIMEOUT_EXIT_CODE);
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
                        crate::sandbox::signal_command(child, false);
                        terminating =
                            Some(now + std::time::Duration::from_secs(STOP_GRACE_SECONDS));
                    } else {
                        terminating = Some(now);
                    }
                }
            }
            if terminating.is_some_and(|until| now >= until) {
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
        if let Some(job) = &mut job {
            // Closing the last job handle ends any descendant still alive, so
            // the reader threads below see their pipes close.
            job.close();
        }
        std::io::Result::Ok((
            Output {
                status: if timed_out {
                    crate::sandbox::hold_timeout_status(status)
                } else {
                    status
                },
                stdout: output.join().unwrap()?,
                stderr: errors.join().unwrap()?,
            },
            reason,
        ))
    })
}

/// Run a worker command through the confined Windows path (milestone W3),
/// for the Windows-only integration test. Returns the process output and the
/// unconfined reason; a confined run never reports one, and `Mode::Required`
/// refuses instead of falling back.
pub fn run_confined(
    root: &Path,
    program: &str,
    args: &[&str],
    network: crate::sandbox::Network,
    read_only: bool,
    state_dir: Option<&Path>,
) -> Result<(Output, Option<String>), String> {
    let settings = crate::sandbox::ProjectSettings {
        sandbox: crate::sandbox::Policy {
            mode: crate::sandbox::Mode::Required,
            network,
            ..Default::default()
        },
        ..Default::default()
    };
    let sandbox = crate::sandbox::Sandbox {
        settings,
        read_only,
        state_dir: state_dir.map(Path::to_path_buf),
        ..Default::default()
    };
    let out = sandbox.run(root, program, args, &[], None, "target")?;
    Ok((out.output, out.unconfined))
}

/// Spawn a script through PowerShell inside a fresh Job object and return the
/// child and the job, for a test that closes the job itself and observes the
/// whole tree die. The script runs on stdin, as the worker path does.
pub fn spawn_script(root: &Path, script: &str) -> std::io::Result<(Child, Job)> {
    let job = Job::create()?;
    let mut child = command(root, "target")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Err(err) = job.assign(std::os::windows::io::AsRawHandle::as_raw_handle(&child)) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(err);
    }
    write_script(&mut child, script);
    Ok((child, job))
}

#[cfg(test)]
mod tests {
    use super::{bounded, STREAM_HALF, TRUNCATED};
    use std::io::Read;

    #[test]
    fn a_flood_keeps_only_the_head_and_the_tail() {
        let mut flood = (&b"first\n"[..])
            .chain(std::io::repeat(b'x').take(3 * STREAM_HALF as u64))
            .chain(&b"\nlast"[..]);
        let kept = bounded(&mut flood).unwrap();
        assert!(kept.len() < 2 * STREAM_HALF + 100);
        assert!(kept.starts_with(b"first\n") && kept.ends_with(b"\nlast"));
        assert!(kept.windows(TRUNCATED.len()).any(|part| part == TRUNCATED));
        assert_eq!(bounded(&mut &b"short"[..]).unwrap(), b"short");
    }
}
