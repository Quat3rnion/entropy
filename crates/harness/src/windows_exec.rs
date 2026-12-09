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
        AssignProcessToJobObject, CreateJobObjectW, JobObjectBasicLimitInformation,
        SetInformationJobObject, TerminateJobObject, JOBOBJECT_BASIC_LIMIT_INFORMATION,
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
pub struct Job(HANDLE);

impl Job {
    pub fn create() -> std::io::Result<Self> {
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            let limits = JOBOBJECT_BASIC_LIMIT_INFORMATION {
                PerProcessUserTimeLimit: 0,
                PerJobUserTimeLimit: 0,
                LimitFlags: JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                MinimumWorkingSetSize: 0,
                MaximumWorkingSetSize: 0,
                ActiveProcessLimit: 0,
                Affinity: 0,
                PriorityClass: 0,
                SchedulingClass: 0,
            };
            let set = SetInformationJobObject(
                job,
                JobObjectBasicLimitInformation,
                &limits as *const JOBOBJECT_BASIC_LIMIT_INFORMATION as *const std::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_BASIC_LIMIT_INFORMATION>() as u32,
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

/// The worker environment: cleared, then only the keys the Unix unconfined
/// path forwards, plus the per-run cargo target directory.
pub(crate) fn command(root: &Path, target: &str) -> Command {
    let mut cmd = Command::new(powershell_program());
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", "-"])
        .current_dir(root)
        .env_clear();
    for key in [
        "PATH",
        "HOME",
        "LANG",
        "TERM",
        "CARGO_HOME",
        "RUSTUP_HOME",
        "RUSTUP_TOOLCHAIN",
    ] {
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
