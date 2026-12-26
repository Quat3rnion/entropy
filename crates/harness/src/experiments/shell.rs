//! M6.3: the Linux shell primitive for experiments. One arbitrary command,
//! one isolated single-task private scratch directory, bounded output and a
//! hard deadline. Isolation is required, never optional: a host that cannot
//! enforce it refuses the run instead of leaking it (fail closed).
//!
//! The command runs in the task workspace itself: a controller-created scratch
//! directory holding the approved source text files and nothing else. Only
//! that directory is mounted into the sandbox, read-write, as the working
//! directory, so a build or a test really sees its files. The workspace's
//! parent is never mounted: there is no checkout, no `.git`, no host `/home`,
//! no devices, no other workspaces and no credential files to find. A
//! workspace that carries a `.git` is refused instead of exposed.
//!
//! The environment is cleared before the sandbox starts, so no host
//! credential, proxy or controller variable reaches the command, and the
//! command runs behind a `no-new-privs` launcher with no further user
//! namespaces available inside.
//!
//! Internet is an explicit grant, and it never means "the host network". The
//! guest runs in its own network namespace with user-mode outbound
//! connectivity (pasta, IPv4 only) on a private guest subnet. The grant means
//! outbound internet and nothing else: every private range (10/8, 172.16/12,
//! 192.168/16) carries a kernel `prohibit` route the command cannot remove,
//! so no host or LAN service is reachable - not the controller's loopback
//! listener, not the host's routable address, not a Docker bridge - and the
//! guest has no IPv6 address to bypass them with. A host that cannot enforce
//! all of this refuses the grant instead of widening it.
//!
//! The run is bounded twice over. Captured output (stdout and stderr merged)
//! is capped; past the cap it is drained and discarded and the run reports
//! `truncated`. A deadline and the cancellation callback stop the whole
//! process tree, including descendants that escaped with `setsid`: they are
//! found by their parent chain, not by their process group.
use serde_json::{json, Value};
use std::io::Read;
use std::os::fd::FromRawFd as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// The bytes of merged output this primitive keeps. Output past the cap is
/// drained and discarded so the command never blocks on a full pipe; the run
/// reports `truncated: true`.
const OUTPUT_CAP: usize = 1024 * 1024;

/// Grace between SIGTERM and SIGKILL when stopping a run.
const KILL_GRACE: Duration = Duration::from_secs(2);

/// How often the deadline and the cancellation callback are polled.
const POLL: Duration = Duration::from_millis(200);

/// The guest subnet of the internet path. It is private to the sandbox: the
/// host never sees it, and nothing on the host answers it except pasta.
const GUEST_ADDRESS: &str = "192.0.2.2";
/// Older pasta versions do not read a prefix in the address.
const GUEST_PREFIX: &str = "30";
const GUEST_GATEWAY: &str = "192.0.2.1";

/// The private ranges that stand for everything the host keeps to itself: the
/// internet grant must never expose a host or LAN service, so each range
/// carries a kernel `prohibit` route in the guest namespace before the
/// sandbox starts. The guest subnet itself stays reachable through its
/// connected route, which is more specific. The sandboxed command has no
/// network admin rights and no user namespace to gain any in, so it cannot
/// lift them.
const HOST_PROHIBITS: [&str; 8] = [
    "192.168.0.0/16",
    "172.16.0.0/12",
    "10.0.0.0/8",
    "169.254.0.0/16",
    "100.64.0.0/10",
    "0.0.0.0/8",
    "224.0.0.0/4",
    "240.0.0.0/4",
];

/// The exit code the wrapper uses when a prohibition cannot be installed.
/// Together with the marker it prints, `execute` turns that into a refusal:
/// the command never started, so there is no run to report.
const PROHIBIT_EXIT: i32 = 97;
const PROHIBIT_FAILED: &str = "entropy-shell-prohibit-failed";

/// The resolved bwrap path. This mirrors the sandbox module's own resolution
/// (the `ENTROPY_BWRAP` override); the module keeps the resolver private, so
/// the two must stay in step.
fn bwrap_program() -> PathBuf {
    std::env::var_os("ENTROPY_BWRAP")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/usr/bin/bwrap"))
}

/// The user-mode network helper for the internet grant. It is the only
/// mechanism that gives a sandbox outbound connectivity without handing it the
/// host network: no slirp4netns on this host, and pasta needs no root and no
/// host change.
fn pasta_program() -> PathBuf {
    std::env::var_os("ENTROPY_PASTA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/usr/bin/pasta"))
}

/// The routing tool the wrapper uses to install the prohibitions. Like the
/// bwrap and pasta resolvers it honours an override, so a host without the
/// tool can be simulated; the default is the usrmerge location.
fn route_tool() -> PathBuf {
    std::env::var_os("ENTROPY_IP_TOOL")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/usr/sbin/ip"))
}

fn setpriv_program() -> PathBuf {
    PathBuf::from("/usr/bin/setpriv")
}

/// The validated run settings.
struct Request {
    command: String,
    seconds: u32,
    internet: bool,
}

fn validate(command: &str, seconds: u32, internet: bool) -> Result<Request, String> {
    if command.trim().is_empty() || command.contains('\0') {
        return Err("Command must be non-empty text without NUL.".into());
    }
    if seconds == 0 {
        return Err("Seconds must be positive.".into());
    }
    Ok(Request {
        command: command.into(),
        seconds,
        internet,
    })
}

/// Fail closed before anything starts: the run proceeds only on a host that
/// can enforce the isolation, the internet grant only where pasta exists and
/// starts, and the launcher only where it exists.
fn admission(internet: bool) -> Result<(), String> {
    let runtime = crate::sandbox::runtime();
    if !runtime.available {
        return Err(format!(
            "worker isolation is required: {}",
            runtime
                .reason
                .unwrap_or_else(|| "bwrap is unavailable".into())
        ));
    }
    if !setpriv_program().is_file() {
        return Err(format!(
            "no-new-privs enforcement needs {:?}",
            setpriv_program()
        ));
    }
    if internet {
        // The prohibitions are part of the grant: a host without the routing
        // tool cannot enforce them, so the grant is refused instead of
        // widened.
        let tool = route_tool();
        if !tool.is_file() {
            return Err(format!(
                "the internet grant cannot enforce the guest restrictions: no routing tool at {tool:?}"
            ));
        }
        pasta_probe()?;
    }
    Ok(())
}

/// One cached probe of the internet mechanism: it must exist and start a
/// confined, connected command. The probe never needs the real internet. The
/// cache is keyed by the resolved tools, so a probe for one tool never answers
/// for another (the denial tests inject their own).
fn pasta_probe() -> Result<(), String> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<HashMap<(PathBuf, PathBuf), Result<(), String>>>> =
        OnceLock::new();
    let pasta = pasta_program();
    let tool = route_tool();
    let key = (pasta.clone(), tool.clone());
    let mut cache = CACHE
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|err| err.into_inner());
    if let Some(result) = cache.get(&key) {
        return result.clone();
    }
    let result = if !pasta.is_file() {
        Err(format!(
            "the internet grant needs {pasta:?} for user-mode networking"
        ))
    } else {
        // The probe runs the real wrapper chain - pasta, the fixed
        // prohibitions, then a harmless command - so a host that cannot
        // install the restrictions fails the grant before any run starts.
        // Host discovery is not part of the probe: it must reflect the host
        // as it is at run time, and `execute` performs it per run.
        let output = Command::new(&pasta)
            .env_clear()
            .args(pasta_flags())
            .arg("--")
            .arg("/bin/sh")
            .arg("-c")
            .arg(prohibit_script(&tool, &[]))
            .arg("entropy-shell-probe")
            .arg("/usr/bin/true")
            .output();
        match output {
            Ok(output) if output.status.success() => Ok(()),
            Ok(output) => {
                let detail = String::from_utf8_lossy(&output.stderr);
                Err(format!(
                    "the internet grant is refused by pasta: {}",
                    detail.trim().chars().take(300).collect::<String>()
                ))
            }
            Err(err) => Err(format!("the internet grant needs {pasta:?}: {err}")),
        }
    };
    cache.insert(key, result.clone());
    result
}

/// The pasta invocation of the internet path. `none` forwarding is the first
/// half of the point: host-to-guest port forwarding stays off, so the guest's
/// loopback and nothing bound to it is exposed. `-4` is the second half: the
/// guest runs IPv4 only, so there is no IPv6 path around the restrictions.
/// What the guest may still reach on the host's own addresses is closed by the
/// wrapper's prohibit routes, not by pasta.
fn pasta_flags() -> [&'static str; 21] {
    [
        "-q",
        "-f",
        "--config-net",
        "--no-map-gw",
        "--dns-forward",
        GUEST_GATEWAY,
        "-4",
        "-t",
        "none",
        "-u",
        "none",
        "-T",
        "none",
        "-U",
        "none",
        "-a",
        GUEST_ADDRESS,
        "-n",
        GUEST_PREFIX,
        "-g",
        GUEST_GATEWAY,
    ]
}

/// The wrapper pasta runs before the sandbox: it installs a kernel `prohibit`
/// route for every private range and every host subnet discovered on the host,
/// then execs the sandbox. The wrapper runs as pasta's child, which holds
/// network admin rights over the fresh guest namespace; the sandboxed command
/// holds none and cannot create a user namespace to gain any, so the
/// restrictions cannot be lifted from inside. A range that cannot be installed
/// fails the whole run closed: the marker on stderr is what `execute`
/// recognises.
fn prohibit_script(tool: &Path, discovered: &[String]) -> String {
    let mut script = String::new();
    let mut add = |route: &str, script: &mut String| {
        script.push_str(&format!(
            "{} route add prohibit {} || {{ echo \"{}: {}\"; exit {}; }}; ",
            super::fleet::transport::shquote(&tool.to_string_lossy()),
            route,
            PROHIBIT_FAILED,
            route,
            PROHIBIT_EXIT
        ));
    };
    for route in HOST_PROHIBITS {
        add(route, &mut script);
    }
    for route in discovered {
        if HOST_PROHIBITS.contains(&route.as_str()) {
            continue;
        }
        add(route, &mut script);
    }
    script.push_str("exec \"$@\"");
    script
}

/// Block every host IPv4 address and its interface prefix, including
/// secondary addresses and interfaces without a default route. A
/// host whose discovery fails cannot be guaranteed, so the grant is refused.
/// This runs in the controller's process, on the host: the wrapper runs inside
/// the guest namespace, where the host's table is not visible.
fn discover_host_routes(tool: &Path) -> Result<Vec<String>, String> {
    let output = Command::new(tool)
        .args(["-4", "-j", "address", "show"])
        .env_clear()
        .output()
        .map_err(|err| format!("host route discovery needs {tool:?}: {err}"))?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "host route discovery failed: {}",
            detail.trim().chars().take(300).collect::<String>()
        ));
    }
    let mut routes: Vec<String> = Vec::new();
    use std::net::Ipv4Addr;
    let hosts: Vec<Value> =
        serde_json::from_slice(&output.stdout).map_err(|_| "Invalid interface list.")?;
    for host in hosts {
        for entry in host["addr_info"]
            .as_array()
            .ok_or("Missing interface data.")?
        {
            let ip: Ipv4Addr = entry["local"]
                .as_str()
                .ok_or("Missing address.")?
                .parse()
                .map_err(|_| "Invalid address.")?;
            if ip.is_loopback() {
                continue;
            }
            let len = entry["prefixlen"]
                .as_u64()
                .filter(|n| (1..=32).contains(n))
                .ok_or("Invalid host prefix.")?;
            let mask = u32::MAX << (32 - len);
            let net = u32::from(ip) & mask;
            if net & 0xffff_fffc == (u32::from(Ipv4Addr::new(192, 0, 2, 0)) & mask) {
                return Err("The host network overlaps the isolated guest subnet.".into());
            }
            routes.push(format!("{}/{len}", Ipv4Addr::from(net)));
            routes.push(format!("{ip}/32"));
        }
    }
    if routes.is_empty() {
        return Err("No usable host address data.".into());
    }
    routes.sort();
    routes.dedup();
    Ok(routes)
}

/// The sandboxed argv: the command behind a no-new-privs launcher, in a fresh
/// mount namespace whose only writable mounts are the task workspace and a
/// private `/tmp` and `/home`. System mounts are the sandbox module's
/// read-only list; the workspace's parent is never mounted.
fn bwrap_argv(workspace: &Path, request: &Request, resolv_conf: Option<&Path>) -> Vec<String> {
    let mut argv: Vec<String> = vec![
        "--unshare-user".into(),
        "--unshare-pid".into(),
        "--unshare-ipc".into(),
        "--unshare-uts".into(),
        "--unshare-cgroup".into(),
        // No further user namespaces inside the sandbox: nothing can gain
        // privileges after the sandbox started.
        "--disable-userns".into(),
        "--die-with-parent".into(),
        "--new-session".into(),
    ];
    if !request.internet {
        // A fresh network namespace with no route anywhere: no internet and
        // no host service is reachable.
        argv.push("--unshare-net".into());
    }
    for mount in crate::sandbox::SYSTEM_MOUNTS {
        argv.push("--ro-bind-try".into());
        argv.push((*mount).into());
        argv.push((*mount).into());
    }
    if let Some(resolv_conf) = resolv_conf {
        // The guest resolver is pasta's own gateway address, which pasta
        // answers by forwarding to the host's configured resolver.
        argv.push("--ro-bind".into());
        argv.push(resolv_conf.display().to_string());
        argv.push("/etc/resolv.conf".into());
    }
    argv.extend(
        [
            "--dev",
            "/dev",
            "--proc",
            "/proc",
            "--remount-ro",
            "/proc",
            "--tmpfs",
            "/tmp",
            // A private, empty HOME: no host home and no host credential.
            "--tmpfs",
            "/home",
            // The task's private scratch is the only content mount, it is
            // read-write, and it is the command's working directory.
            "--bind",
        ]
        .into_iter()
        .map(str::to_string),
    );
    argv.push(workspace.display().to_string());
    argv.extend(
        [
            "/work",
            "--chdir",
            "/work",
            "--clearenv",
            "--setenv",
            "PATH",
            "/usr/bin:/bin",
            "--setenv",
            "HOME",
            "/home",
            "--setenv",
            "TMPDIR",
            "/tmp",
            "--",
        ]
        .into_iter()
        .map(str::to_string),
    );
    argv.extend(
        [
            setpriv_program().display().to_string(),
            "--no-new-privs".into(),
            "--".into(),
            "/bin/sh".into(),
            "-c".into(),
            request.command.clone(),
        ]
        .into_iter(),
    );
    argv
}

/// One merged output pipe for stdout and stderr, read by a dedicated thread
/// with a hard cap. The parent closes its own write copies before the child
/// can outlive them, so the reader sees EOF exactly when the last sandbox
/// process let go of the pipe.
fn spawn_with_output(
    mut command: Command,
) -> Result<(Child, std::thread::JoinHandle<(Vec<u8>, bool)>), String> {
    let mut fds = [0 as libc::c_int; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(format!(
            "cannot create the output pipe: {}",
            std::io::Error::last_os_error()
        ));
    }
    let read_end = unsafe { std::fs::File::from_raw_fd(fds[0]) };
    let write_end = unsafe { std::fs::File::from_raw_fd(fds[1]) };
    let stdout_write = write_end
        .try_clone()
        .map_err(|err| format!("the output pipe: {err}"))?;
    let stderr_write = write_end
        .try_clone()
        .map_err(|err| format!("the output pipe: {err}"))?;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout_write))
        .stderr(Stdio::from(stderr_write));
    let child = command
        .spawn()
        .map_err(|err| format!("cannot start the sandbox: {err}"))?;
    // The parent keeps no write end: only the sandbox holds the pipe open.
    drop(write_end);
    let reader = std::thread::spawn(move || {
        let mut reader = read_end;
        let mut buf = [0u8; 8192];
        let mut captured: Vec<u8> = Vec::new();
        let mut truncated = false;
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let space = OUTPUT_CAP.saturating_sub(captured.len());
                    let take = n.min(space);
                    captured.extend_from_slice(&buf[..take]);
                    if take < n {
                        truncated = true;
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        (captured, truncated)
    });
    Ok((child, reader))
}

/// Signal one process and every descendant of it, found through `/proc`
/// parent chains. `setsid` changes a process group, never a parent, and an
/// orphan inside the sandbox's PID namespace lands on its reaper - still a
/// descendant of the process we spawned. This is why the kill reaches
/// descendants that escaped a process-group kill.
fn signal_tree(root: libc::pid_t, signal: libc::c_int) {
    let mut pairs: Vec<(libc::pid_t, libc::pid_t)> = Vec::new();
    if let Ok(entries) = std::fs::read_dir("/proc") {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Ok(pid) = name.to_string_lossy().parse::<libc::pid_t>() else {
                continue;
            };
            let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
                continue;
            };
            let Some((_, tail)) = stat.rsplit_once(')') else {
                continue;
            };
            let mut fields = tail.split_whitespace();
            let _state = fields.next();
            let Some(ppid) = fields
                .next()
                .and_then(|value| value.parse::<libc::pid_t>().ok())
            else {
                continue;
            };
            pairs.push((pid, ppid));
        }
    }
    let mut queue = vec![root];
    let mut seen = std::collections::HashSet::new();
    seen.insert(root);
    while let Some(pid) = queue.pop() {
        for &(child, parent) in &pairs {
            if parent == pid && seen.insert(child) {
                queue.push(child);
            }
        }
    }
    for pid in seen {
        unsafe { libc::kill(pid, signal) };
    }
}

/// Stop a run: SIGTERM the whole tree, a short grace with re-sweeps for
/// stragglers, then SIGKILL, then reap. Returns the exit status when the
/// child was reaped.
fn stop_tree(child: &mut Child) -> Option<ExitStatus> {
    let pid = child.id() as libc::pid_t;
    signal_tree(pid, libc::SIGTERM);
    let grace_end = Instant::now() + KILL_GRACE;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) => {}
            Err(_) => return None,
        }
        if Instant::now() >= grace_end {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
        signal_tree(pid, libc::SIGTERM);
    }
    signal_tree(pid, libc::SIGKILL);
    // One more sweep in case something was mid-fork when the first arrived.
    signal_tree(pid, libc::SIGKILL);
    match child.wait() {
        Ok(status) => Some(status),
        Err(_) => None,
    }
}

/// The exit code convention of the fleet worker: the process's own code, or
/// 128 plus the fatal signal, or 1 when neither is known.
fn exit_code(status: &ExitStatus) -> i32 {
    status.code().unwrap_or_else(|| {
        use std::os::unix::process::ExitStatusExt as _;
        status.signal().map(|signal| 128 + signal).unwrap_or(1)
    })
}

/// How one run ended.
enum Outcome {
    Exited(ExitStatus),
    TimedOut,
    Cancelled,
}

/// The scratch file carrying the guest resolver. It lives outside the
/// workspace so the approved file set stays exactly the approved file set, and
/// it is removed once the run is over.
fn write_resolv_conf(internet: bool, dir: Option<&Path>) -> Result<Option<PathBuf>, String> {
    if !internet {
        return Ok(None);
    }
    let dir = dir.ok_or("The workspace has no parent directory.")?;
    let path = dir.join(format!(
        "entropy-shell-resolv-{}.conf",
        uuid::Uuid::new_v4()
    ));
    crate::experiments::private::create(&path)
        .and_then(|mut file| {
            use std::io::Write;
            file.write_all(format!("nameserver {GUEST_GATEWAY}\n").as_bytes())
        })
        .map_err(|err| format!("cannot write {:?}: {err}", path))?;
    Ok(Some(path))
}

pub(super) fn execute(
    workspace: &Path,
    command: &str,
    seconds: u32,
    internet: bool,
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<Value, String> {
    let request = validate(command, seconds, internet)?;
    // The workspace is the task's private scratch: it must exist, and it must
    // not carry a checkout. Fail closed instead of exposing one.
    let workspace = workspace
        .canonicalize()
        .map_err(|err| format!("workspace {:?}: {err}", workspace))?;
    if !workspace.is_dir() {
        return Err("The workspace is not a directory.".into());
    }
    if workspace.join(".git").exists() {
        return Err("The workspace must not carry a checkout (.git).".into());
    }
    admission(internet)?;
    // The host's own address space is discovered read-only, per run: the
    // grant may not widen silently when the host's subnets change or the
    // discovery cannot be performed.
    let discovered = if internet {
        discover_host_routes(&route_tool())?
    } else {
        Vec::new()
    };
    let resolv_conf = write_resolv_conf(internet, workspace.parent())?;
    let mut command = if internet {
        let mut launcher = Command::new(pasta_program());
        // pasta execs the wrapper, the wrapper installs the host and LAN
        // prohibitions in the guest namespace and then execs the sandbox:
        // the bwrap program first, then the sandbox argv.
        launcher
            .args(pasta_flags())
            .arg("--")
            .arg("/bin/sh")
            .arg("-c")
            .arg(prohibit_script(&route_tool(), &discovered))
            .arg("entropy-shell")
            .arg(bwrap_program());
        launcher
    } else {
        Command::new(bwrap_program())
    };
    command.env_clear();
    command.args(bwrap_argv(&workspace, &request, resolv_conf.as_deref()));
    let start = Instant::now();
    let (mut child, reader) = spawn_with_output(command)?;
    let deadline = start + Duration::from_secs(u64::from(request.seconds));
    let outcome = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Outcome::Exited(status),
            Ok(None) => {}
            Err(err) => {
                let _ = stop_tree(&mut child);
                let _ = resolv_conf.map(|path| {
                    let _ = std::fs::remove_file(path);
                });
                return Err(format!("cannot wait for the sandbox: {err}"));
            }
        }
        let now = Instant::now();
        if now >= deadline {
            break Outcome::TimedOut;
        }
        if cancelled() {
            break Outcome::Cancelled;
        }
        let nap = POLL.min(deadline.saturating_duration_since(now));
        std::thread::sleep(nap.max(Duration::from_millis(10)));
    };
    let (status, timed_out, was_cancelled) = match outcome {
        Outcome::Exited(status) => (Some(status), false, false),
        Outcome::TimedOut => (stop_tree(&mut child), true, false),
        Outcome::Cancelled => (stop_tree(&mut child), false, true),
    };
    let pid = child.id() as libc::pid_t;
    let duration_ms = start.elapsed().as_millis();
    // Belt and braces: when the PID namespace init is gone the kernel has
    // already killed the rest, but a straggler holding the output pipe would
    // otherwise keep the reader waiting.
    signal_tree(pid, libc::SIGKILL);
    let (captured, truncated) = reader
        .join()
        .map_err(|_| "the output reader thread failed".to_string())?;
    let _ = resolv_conf.map(|path| {
        let _ = std::fs::remove_file(path);
    });
    let status = status.ok_or("cannot reap the sandbox")?;
    let code = exit_code(&status);
    // The wrapper marks its own failures: a run that died while installing
    // the prohibitions never started the command, so the grant is refused
    // instead of reported as a result.
    if request.internet
        && code == PROHIBIT_EXIT
        && String::from_utf8_lossy(&captured).contains(PROHIBIT_FAILED)
    {
        return Err(
            "the guest restrictions cannot be enforced: the host and LAN prohibitions were refused"
                .into(),
        );
    }
    Ok(json!({
        "exit": code,
        "output": String::from_utf8_lossy(&captured),
        "truncated": truncated,
        "timed_out": timed_out,
        "cancelled": was_cancelled,
        "duration_ms": duration_ms,
        "internet": request.internet,
    }))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn the_resolver_file_is_private_and_beside_the_workspace() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::types::scratch_root().join(format!("resolv-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = write_resolv_conf(true, Some(&dir)).unwrap().unwrap();
        assert_eq!(path.parent(), Some(dir.as_path()));
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        std::fs::remove_file(path).unwrap();
    }
    use std::sync::Mutex;

    // Run environment overrides in a disposable process. Other harness tests
    // must not inherit the fake proxy or the missing sandbox executable.
    fn isolated(name: &str) -> bool {
        if std::env::var("ENTROPY_SHELL_FIXTURE").as_deref() == Ok(name) {
            return false;
        }
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("experiments::shell::tests::{name}")])
            .env("ENTROPY_SHELL_FIXTURE", name)
            .status()
            .unwrap();
        assert!(status.success());
        true
    }

    static SERIAL: Mutex<()> = Mutex::new(());

    struct Workspace(PathBuf);
    impl Workspace {
        fn new(name: &str) -> Workspace {
            let dir = crate::controller::Controller::scratch(name);
            std::fs::create_dir_all(dir.join("ws")).unwrap();
            Workspace(dir)
        }
        fn path(&self) -> PathBuf {
            self.0.join("ws")
        }
    }
    impl Drop for Workspace {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Run one command in a fresh workspace and require success of the call
    /// (not of the command).
    fn run(
        ws: &Workspace,
        command: &str,
        seconds: u32,
        internet: bool,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> Result<Value, String> {
        execute(&ws.path(), command, seconds, internet, cancelled)
    }

    #[test]
    fn rejects_invalid_requests_before_any_isolation_work() {
        let ws = Workspace::new("shell-validate");
        assert!(run(&ws, "", 30, false, &mut || false).is_err());
        assert!(run(&ws, "   ", 30, false, &mut || false).is_err());
        assert!(run(&ws, "echo\0hi", 30, false, &mut || false).is_err());
        assert!(run(&ws, "echo hi", 0, false, &mut || false).is_err());
        // A workspace that is not a directory is refused...
        let not_a_dir = ws.0.join("not-a-dir.txt");
        std::fs::write(&not_a_dir, "x").unwrap();
        assert!(execute(&not_a_dir, "echo hi", 30, false, &mut || false).is_err());
        // ...and so is one carrying a checkout.
        std::fs::create_dir(ws.path().join(".git")).unwrap();
        assert!(run(&ws, "echo hi", 30, false, &mut || false).is_err());
    }

    #[test]
    fn runs_the_task_files_and_reports_exit_and_output() {
        let _serial = SERIAL.lock().unwrap_or_else(|err| err.into_inner());
        let ws = Workspace::new("shell-basic");
        std::fs::write(ws.path().join("source.txt"), "task source\n").unwrap();
        let result = run(
            &ws,
            "cat source.txt; echo built > result.txt; exit 3",
            30,
            false,
            &mut || false,
        )
        .expect("the primitive must run the task command");
        assert_eq!(
            result["exit"], 3,
            "the command's exit code must be reported"
        );
        assert_eq!(result["output"], "task source\n");
        assert_eq!(result["truncated"], false);
        assert_eq!(result["timed_out"], false);
        assert_eq!(result["cancelled"], false);
        assert_eq!(result["internet"], false);
        // Writes land in the task workspace: a build really can work there.
        assert_eq!(
            std::fs::read_to_string(ws.path().join("result.txt")).unwrap(),
            "built\n"
        );
    }

    #[test]
    fn isolates_the_sandbox_from_the_host() {
        let _serial = SERIAL.lock().unwrap_or_else(|err| err.into_inner());
        let ws = Workspace::new("shell-isolation");
        std::fs::write(ws.0.join("parent-sentinel.txt"), "host parent\n").unwrap();
        let result = run(
            &ws,
            "ls -A / | tr '\\n' ' '; echo; test -z \"$(ls -A /home)\" && echo HOME-CLEAN; \
             test ! -e /parent-sentinel.txt && echo PARENT-NOT-MOUNTED",
            30,
            false,
            &mut || false,
        )
        .expect("the isolation probe must run");
        assert_eq!(result["exit"], 0);
        let output = result["output"].as_str().unwrap();
        // The sandbox root holds exactly the declared mounts: system mounts,
        // private /tmp and /home, and the task workspace at /work. The
        // workspace's parent and everything beside it is absent.
        let listing = output.lines().next().unwrap_or_default();
        let mut roots: Vec<&str> = listing.split_whitespace().collect();
        roots.sort();
        assert_eq!(
            roots,
            vec!["bin", "dev", "etc", "home", "lib", "lib64", "proc", "tmp", "usr", "work"],
            "the sandbox root must hold only the declared mounts: {output}"
        );
        assert!(
            output.contains("HOME-CLEAN"),
            "HOME must be a private empty tmpfs"
        );
        assert!(
            output.contains("PARENT-NOT-MOUNTED"),
            "the workspace parent must never be mounted"
        );
    }

    #[test]
    fn passes_no_host_environment_into_the_command() {
        if isolated("passes_no_host_environment_into_the_command") {
            return;
        }
        let _serial = SERIAL.lock().unwrap_or_else(|err| err.into_inner());
        std::env::set_var("ENTROPY_SHELL_TEST_LEAK", "leaked-value");
        std::env::set_var("SSH_AUTH_SOCK", "/tmp/ssh-agent.sock");
        std::env::set_var("HTTPS_PROXY", "http://proxy:3128");
        let ws = Workspace::new("shell-env");
        let result = run(
            &ws,
            "env | grep -q 'ENTROPY_SHELL_TEST_LEAK\\|SSH_AUTH_SOCK\\|HTTPS_PROXY' \
             && echo LEAKED || echo CLEAN; \
             env | grep -qE '^(ENTROPY_|.*_PROXY=|.*_TOKEN=|.*_SECRET=|.*_KEY=)' \
             && echo SERVICE-LEAKED || echo NO-SERVICES",
            30,
            false,
            &mut || false,
        )
        .expect("the environment probe must run");
        std::env::remove_var("ENTROPY_SHELL_TEST_LEAK");
        std::env::remove_var("SSH_AUTH_SOCK");
        std::env::remove_var("HTTPS_PROXY");
        assert_eq!(result["exit"], 0);
        let output = result["output"].as_str().unwrap();
        assert!(
            output.contains("CLEAN"),
            "host credentials must not leak: {output}"
        );
        assert!(
            output.contains("NO-SERVICES"),
            "no controller or service variable may reach the command: {output}"
        );
    }

    #[test]
    fn stops_at_the_deadline() {
        let _serial = SERIAL.lock().unwrap_or_else(|err| err.into_inner());
        let ws = Workspace::new("shell-deadline");
        let start = Instant::now();
        let result =
            run(&ws, "sleep 600", 1, false, &mut || false).expect("a timed-out run still reports");
        assert_eq!(result["timed_out"], true);
        assert_eq!(result["cancelled"], false);
        assert_ne!(result["exit"], 0, "a killed run must not report success");
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "the deadline must stop the run promptly"
        );
    }

    #[test]
    fn cancellation_kills_descendants_that_escaped_with_setsid() {
        let _serial = SERIAL.lock().unwrap_or_else(|err| err.into_inner());
        let ws = Workspace::new("shell-cancel");
        // Its own duration: another program can run `sleep 45`.
        let mark = format!("45.{:010}", std::process::id());
        let start = Instant::now();
        let cancel_after = Instant::now() + Duration::from_millis(500);
        let mut cancelled = || Instant::now() >= cancel_after;
        // The command starts a setsid'd descendant and then waits. The
        // descendant is in no process group we could signal; only the parent
        // chain finds it.
        let result = run(
            &ws,
            &format!("setsid sleep {mark} & sleep 600"),
            60,
            false,
            &mut cancelled,
        )
        .expect("a cancelled run still reports");
        assert_eq!(result["cancelled"], true);
        assert_eq!(result["timed_out"], false);
        assert_ne!(result["exit"], 0);
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "cancellation must stop the run promptly"
        );
        // The setsid'd descendant must be gone, retries allowed for the kill
        // to land.
        let mut alive = true;
        for _ in 0..30 {
            alive = false;
            if let Ok(entries) = std::fs::read_dir("/proc") {
                for entry in entries.flatten() {
                    let Ok(name) = entry.file_name().into_string() else {
                        continue;
                    };
                    let Ok(pid) = name.parse::<libc::pid_t>() else {
                        continue;
                    };
                    if pid == std::process::id() as libc::pid_t {
                        continue;
                    }
                    if let Ok(cmdline) = std::fs::read(format!("/proc/{pid}/cmdline")) {
                        let parts: Vec<&[u8]> = cmdline.split(|b| *b == 0).collect();
                        if parts.first().map(|p| *p == b"sleep") == Some(true)
                            && parts.get(1).map(|p| *p == mark.as_bytes()) == Some(true)
                        {
                            alive = true;
                            break;
                        }
                    }
                }
            }
            if !alive {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(!alive, "the setsid'd descendant must be killed");
    }

    #[test]
    fn caps_output_and_reports_truncation() {
        let _serial = SERIAL.lock().unwrap_or_else(|err| err.into_inner());
        let ws = Workspace::new("shell-cap");
        let result = run(&ws, "yes | head -c 2000000", 30, false, &mut || false)
            .expect("a chatty run still reports");
        assert_eq!(result["truncated"], true);
        let output = result["output"].as_str().unwrap();
        assert_eq!(output.len(), OUTPUT_CAP, "output must stop at the cap");
    }

    #[test]
    fn has_no_network_without_the_grant() {
        let _serial = SERIAL.lock().unwrap_or_else(|err| err.into_inner());
        let ws = Workspace::new("shell-offline");
        let result = run(
            &ws,
            "python3 -c 'import socket, sys\n\
             try:\n\
             \x20   socket.create_connection((\"9.9.9.9\", 53), timeout=2)\n\
             \x20   sys.exit(\"NETWORK-LEAKED\")\n\
             except OSError:\n\
             \x20   print(\"NO-NETWORK\")'",
            30,
            false,
            &mut || false,
        )
        .expect("the offline probe must run");
        assert_eq!(result["exit"], 0);
        assert_eq!(result["output"], "NO-NETWORK\n");
    }

    /// The internet grant must reach outbound connectivity and nothing else:
    /// the host's loopback and the host's routable address both stay refused
    /// (the routable-address case is the regression - user-mode NAT used to
    /// forward it), the guest is IPv4 only, and the prohibitions cannot be
    /// lifted from inside. Everything here is a local fixture: no public
    /// site, no external DNS dependency, no real LAN service, no host change.
    #[test]
    fn internet_reaches_out_but_not_host_services() {
        let _serial = SERIAL.lock().unwrap_or_else(|err| err.into_inner());
        let ws = Workspace::new("shell-internet");
        // The host address the guest would use to reach pasta's gateway,
        // learned without sending a single packet.
        let probe = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
        probe.connect((GUEST_GATEWAY, 9)).unwrap();
        let host_address = probe.local_addr().unwrap().ip();
        let lan = std::net::TcpListener::bind((host_address, 0)).unwrap();
        let lan_port = lan.local_addr().unwrap().port();
        let loopback = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let loopback_port = loopback.local_addr().unwrap().port();
        drop(probe);
        let script = format!(
            "python3 -c 'import socket, struct, subprocess
IP = \"/usr/sbin/ip\"
results = []
def reach(host, port):
    try:
        socket.create_connection((host, port), timeout=3).close()
        return True
    except OSError:
        return False
results.append(\"LOOPBACK-EXPOSED\" if reach(\"127.0.0.1\", {lo}) else \"LOOPBACK-BLOCKED\")
results.append(\"LAN-EXPOSED\" if reach(\"{host}\", {lan}) else \"LAN-BLOCKED\")
results.append(\"GATEWAY-EXPOSED\" if reach(\"{gw}\", {lo}) else \"GATEWAY-BLOCKED\")
v6 = subprocess.run([IP, \"-6\", \"addr\", \"show\", \"scope\", \"global\"], capture_output=True, text=True).stdout.strip()
results.append(\"V6-ABSENT\" if not v6 else \"V6-PRESENT\")
show = subprocess.run([IP, \"route\", \"show\"], capture_output=True, text=True).stdout
needed = [\"default via {gw}\", \"prohibit 192.168.0.0/16\", \"prohibit 172.16.0.0/12\", \"prohibit 10.0.0.0/8\"]
results.append(\"ROUTES-OK\" if all(n in show for n in needed) else \"ROUTES-BAD\")
dele = subprocess.run([IP, \"route\", \"del\", \"prohibit\", \"192.168.0.0/16\"], capture_output=True, text=True)
after = subprocess.run([IP, \"route\", \"show\"], capture_output=True, text=True).stdout
results.append(\"UNDO-REFUSED\" if dele.returncode != 0 and \"prohibit 192.168.0.0/16\" in after else \"UNDO-ACCEPTED\")
try:
    conf = open(\"/etc/resolv.conf\").read()
    results.append(\"RESOLV-OK\" if \"{gw}\" in conf else \"RESOLV-BAD\")
except OSError:
    results.append(\"RESOLV-BAD\")
print(\" \".join(results))'",
            host = host_address,
            lo = loopback_port,
            lan = lan_port,
            gw = GUEST_GATEWAY,
        );
        let result =
            run(&ws, &script, 60, true, &mut || false).expect("the internet probe must run");
        assert_eq!(
            result["exit"], 0,
            "the internet probe output: {}",
            result["output"]
        );
        assert_eq!(result["internet"], true);
        let output = result["output"].as_str().unwrap();
        let tokens: Vec<&str> = output.split_whitespace().collect();
        for expected in [
            "LOOPBACK-BLOCKED",
            "LAN-BLOCKED",
            "V6-ABSENT",
            "ROUTES-OK",
            "UNDO-REFUSED",
            "GATEWAY-BLOCKED",
            "RESOLV-OK",
        ] {
            assert!(
                tokens.contains(&expected),
                "the grant must hold {expected}: {output}"
            );
        }
        for leaked in [
            "LOOPBACK-EXPOSED",
            "LAN-EXPOSED",
            "V6-PRESENT",
            "ROUTES-BAD",
            "UNDO-ACCEPTED",
            "GATEWAY-EXPOSED",
            "RESOLV-BAD",
        ] {
            assert!(
                !tokens.contains(&leaked),
                "the grant leaked {leaked}: {output}"
            );
        }
    }

    #[test]
    fn denies_when_the_internet_enforcement_is_unavailable() {
        if isolated("denies_when_the_internet_enforcement_is_unavailable") {
            return;
        }
        let _serial = SERIAL.lock().unwrap_or_else(|err| err.into_inner());
        let ws = Workspace::new("shell-internet-denial");
        // No pasta: the grant has no mechanism at all.
        std::env::set_var("ENTROPY_PASTA", "/nonexistent/entropy-pasta-denial");
        let missing_pasta = run(&ws, "echo hi", 30, true, &mut || false);
        std::env::remove_var("ENTROPY_PASTA");
        assert!(
            missing_pasta.is_err(),
            "a missing mechanism must refuse the grant"
        );
        assert!(missing_pasta.unwrap_err().contains("internet"));
        // No routing tool: the prohibitions cannot be installed, so the grant
        // cannot be honoured and must refuse rather than run unconstrained.
        std::env::set_var("ENTROPY_IP_TOOL", "/nonexistent/entropy-ip-denial");
        let missing_tool = run(&ws, "echo hi", 30, true, &mut || false);
        std::env::remove_var("ENTROPY_IP_TOOL");
        assert!(
            missing_tool.is_err(),
            "unenforceable restrictions must refuse the grant"
        );
        assert!(missing_tool.unwrap_err().contains("internet"));
    }

    #[test]
    fn denies_when_isolation_is_unavailable() {
        if isolated("denies_when_isolation_is_unavailable") {
            return;
        }
        let _serial = SERIAL.lock().unwrap_or_else(|err| err.into_inner());
        std::env::set_var("ENTROPY_BWRAP", "/nonexistent/entropy-bwrap-denial");
        let ws = Workspace::new("shell-denial");
        let result = run(&ws, "echo hi", 30, false, &mut || false);
        std::env::remove_var("ENTROPY_BWRAP");
        assert!(result.is_err(), "a missing mechanism must refuse the run");
        let error = result.unwrap_err();
        assert!(
            error.contains("isolation"),
            "the refusal must name the missing isolation: {error}"
        );
    }
}
