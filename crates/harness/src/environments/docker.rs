//! Docker is used only on the controller's local daemon. No ambient Docker
//! configuration, credentials or socket are passed to the worker.

use super::{err, Cache, Definition, Env, Result, Runtime, Store};
use crate::{
    sandbox::{Network, ProjectSettings, WorkerOutput},
    subagents::Cancellation,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::Deserialize;
use std::{
    ffi::{OsStr, OsString},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};

const OWNER: &str = "org.entropy.environment-owner";
const HOME: &str = "/opt/entropy";
const SOCKET: &str = "/var/run/docker.sock";
const OUTPUT_LIMIT: u64 = 1024 * 1024;

fn cli(store: &Store) -> Command {
    let mut cmd = Command::new("/usr/bin/docker");
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .args(["--host", "unix:///var/run/docker.sock", "--config"])
        .arg(&store.dir);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        let parent = std::process::id() as libc::pid_t;
        // Disconnect in-flight Docker requests if the controller dies.
        // A container already created is reaped from its durable intent.
        unsafe {
            cmd.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::getppid() != parent {
                    return Err(std::io::Error::other("controller exited"));
                }
                Ok(())
            });
        }
    }
    cmd
}

fn text(data: &[u8]) -> String {
    String::from_utf8_lossy(data).into_owned()
}

fn diagnostic(out: &Output) -> String {
    let detail = text(&out.stderr);
    if detail.trim().is_empty() {
        return out.status.to_string();
    }
    crate::traces::TraceStore::redact(&detail)
        .trim()
        .chars()
        .take(2000)
        .collect()
}

fn checked(cmd: &mut Command, operation: &str) -> Result<Output> {
    let out = cmd
        .output()
        .map_err(|error| format!("{operation}: {error}"))?;
    if !out.status.success() {
        return Err(format!("{operation}: {}", diagnostic(&out)));
    }
    Ok(out)
}

fn network_allowed(settings: &ProjectSettings) -> bool {
    !settings.network_forbidden() && settings.sandbox.network == Network::Host
}

#[cfg(target_os = "linux")]
fn worker_user() -> String {
    let uid = unsafe { libc::geteuid() };
    let gid = unsafe { libc::getegid() };
    format!(
        "{}:{}",
        if uid == 0 { 65534 } else { uid },
        if gid == 0 { 65534 } else { gid }
    )
}

#[cfg(not(target_os = "linux"))]
fn worker_user() -> String {
    "65534:65534".into()
}

pub(super) fn remove_container(store: &Store, name: &str) -> Result<()> {
    if !name.starts_with(&store.name("")) {
        return Err("Container intent has an invalid name.".into());
    }
    let inspected = cli(store)
        .args([
            "container",
            "inspect",
            "--format",
            "{{.Id}} {{index .Config.Labels \"org.entropy.environment-owner\"}}",
            name,
        ])
        .output()
        .map_err(err)?;
    if !inspected.status.success() {
        if text(&inspected.stderr).contains("No such container") {
            return Ok(());
        }
        return Err(format!(
            "Inspect environment container: {}",
            diagnostic(&inspected)
        ));
    }
    let payload = text(&inspected.stdout);
    let (id, owner) = payload
        .trim()
        .split_once(' ')
        .ok_or("Invalid container identity.")?;
    if owner != store.owner {
        return Err("Refused to remove a container owned by another controller.".into());
    }
    checked(
        cli(store).args(["container", "rm", "--force", id]),
        "Remove environment container",
    )?;
    Ok(())
}

pub(super) fn remove_build_images(store: &Store, key: &str, final_image: bool) {
    for suffix in ["image", "seed", "base"] {
        if suffix == "image" && !final_image {
            continue;
        }
        let tag = store.name(&format!("{key}-{suffix}"));
        // Never remove or prune base images (which can belong to other users).
        let _ = cli(store)
            .args(["image", "rm", "--no-prune", &tag])
            .output();
    }
}

struct Container<'a> {
    store: &'a Store,
    name: String,
}

impl Container<'_> {
    fn remove(&self) -> Result<()> {
        remove_container(self.store, &self.name)?;
        self.store.forget_container(&self.name)
    }
}

impl Drop for Container<'_> {
    fn drop(&mut self) {
        if let Err(error) = self.remove() {
            eprintln!(
                "Could not clean up environment container {}: {error}",
                self.name
            );
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Image {
    id: String,
    size: i64,
    config: ImageConfig,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ImageConfig {
    volumes: Option<std::collections::BTreeMap<String, serde_json::Value>>,
}

fn inspect_image(store: &Store, reference: &str) -> Result<Option<Image>> {
    let out = cli(store)
        .args(["image", "inspect", "--format", "{{json .}}", reference])
        .output()
        .map_err(err)?;
    if !out.status.success() {
        if text(&out.stderr).contains("No such image") {
            return Ok(None);
        }
        return Err(format!("Inspect environment image: {}", diagnostic(&out)));
    }
    let image: Image = serde_json::from_slice(&out.stdout).map_err(err)?;
    if image
        .config
        .volumes
        .as_ref()
        .is_some_and(|volumes| !volumes.is_empty())
    {
        return Err("Environment images must not declare Dockerfile VOLUME mounts.".into());
    }
    Ok(Some(image))
}

fn bind_as(cmd: &mut Command, source: &Path, target: &Path, read_only: bool) -> Result<()> {
    let path = source.to_str().ok_or("Docker mount path is not UTF-8.")?;
    let dest = target.to_str().ok_or("Docker mount path is not UTF-8.")?;
    if !source.is_absolute()
        || !target.is_absolute()
        || path.contains([',', '"', '\n', '\r'])
        || dest.contains([',', '"', '\n', '\r'])
    {
        return Err("Docker mount path contains an unsupported character.".into());
    }
    let flags = if read_only { ",readonly" } else { "" };
    cmd.arg("--mount").arg(format!(
        "type=bind,src={path},dst={dest},bind-recursive=disabled{flags}"
    ));
    Ok(())
}

fn bind(cmd: &mut Command, source: &Path, read_only: bool) -> Result<()> {
    bind_as(cmd, source, source, read_only)
}

fn mounts(
    cmd: &mut Command,
    store: &Store,
    root: &Path,
    writable: Option<&[PathBuf]>,
    target: &str,
    policy: &crate::sandbox::WorkerPolicy,
) -> Result<()> {
    // Do not bind a host system directory containing the Docker or other
    // runtime sockets, even if it was enrolled as a project directory.
    check_host_mount(store, root)?;
    bind(cmd, root, writable.is_some() || policy.narrowing.is_some())?;
    if let Some(plan) = &policy.narrowing {
        // The narrowed root is read-only. Apply the resolved decisions in
        // order: masks hide denied paths, binds re-materialize the allowed
        // ones. This runs before the Git and writable-file binds so those
        // explicit controller decisions still win. The build target
        // directory stays writable, like the bwrap seam.
        for op in &plan.ops {
            match op {
                crate::sandbox::NarrowOp::Mask(path) => {
                    // A fresh tmpfs is writable; the ro option keeps denied
                    // paths from being created inside it.
                    cmd.arg("--tmpfs").arg(format!("{}:ro", path.display()));
                }
                crate::sandbox::NarrowOp::Bind { path, write } => {
                    bind_as(cmd, path, path, !*write)?;
                }
            }
        }
        let build_dir = root.join(target);
        if build_dir.exists() {
            bind(cmd, &build_dir, false)?;
        }
    }
    let git = root.join(".git");
    if git
        .symlink_metadata()
        .is_ok_and(|m| !m.file_type().is_symlink())
    {
        bind(cmd, &git, true)?;
        if let Some((common, _)) = crate::sandbox::linked_git_metadata(root, &git) {
            check_host_mount(store, &common)?;
            bind(cmd, &common, true)?;
        }
    }

    for file in writable.into_iter().flatten() {
        if file == &git
            || file.starts_with(&git)
            || !file.starts_with(root)
            || file.canonicalize().ok().as_ref() != Some(file)
        {
            return Err("Invalid writable environment path.".into());
        }
        bind(cmd, file, false)?;
    }
    for mount in &policy.mounts {
        bind_as(cmd, &mount.source, &mount.target, !mount.write)?;
    }
    cmd.arg("--workdir").arg(root);
    Ok(())
}

fn check_host_mount(store: &Store, root: &Path) -> Result<()> {
    for system in [
        "/run",
        "/var/run",
        "/proc",
        "/sys",
        "/dev",
        "/etc",
        "/var/lib/docker",
        HOME,
    ] {
        let path = Path::new(system);
        if path.starts_with(root) || root.starts_with(path) {
            return Err("Environment checkout overlaps a protected host path.".into());
        }
    }
    for socket in [
        Path::new(SOCKET).canonicalize().ok(),
        Some(store.dir.clone()),
    ]
    .into_iter()
    .flatten()
    {
        if socket.starts_with(root) || root.starts_with(socket) {
            return Err("Environment checkout overlaps a protected host path.".into());
        }
    }
    crate::sandbox::Sandbox {
        state_dir: store.dir.parent().map(Path::to_owned),
        ..Default::default()
    }
    .assert_root(root)?;
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::FileTypeExt;
        // A read-only bind mount does not prevent connection to Unix sockets.
        // Do not expose sockets already in the enrolled checkout.
        let mut directories = vec![root.to_owned()];
        while let Some(dir) = directories.pop() {
            for entry in std::fs::read_dir(dir).map_err(err)? {
                let entry = entry.map_err(err)?;
                let kind = entry.file_type().map_err(err)?;
                if kind.is_socket() {
                    return Err("Environment checkout contains a host Unix socket.".into());
                }
                if kind.is_dir() {
                    directories.push(entry.path());
                }
            }
        }
    }
    Ok(())
}

impl Cache {
    fn config(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Cargo => ("cargo", "CARGO_HOME", "cargo"),
            Self::Npm => ("npm", "NPM_CONFIG_CACHE", "npm"),
            Self::Pip => ("pip", "PIP_CACHE_DIR", "pip"),
        }
    }
}

fn create_command(store: &Store, settings: &ProjectSettings, writable_root: bool) -> Command {
    let mut cmd = cli(store);
    let network = if network_allowed(settings) {
        "bridge"
    } else {
        "none"
    };
    cmd.args([
        "container",
        "create",
        "--pull=never",
        "--interactive",
        "--init",
        "--user",
        &worker_user(),
        "--network",
        network,
        "--cap-drop=ALL",
        "--security-opt=no-new-privileges",
        "--no-healthcheck",
        "--log-driver=none",
        "--ipc=none",
        "--cgroupns=private",
        "--cpus=2",
        "--memory=2g",
        "--memory-swap=2g",
        "--pids-limit=256",
        "--tmpfs",
        "/tmp:rw,nosuid,nodev,size=512m,mode=1777",
        "--entrypoint",
        "/bin/sh",
        "--label",
        &format!("{OWNER}={}", store.owner),
    ]);
    if !writable_root {
        cmd.arg("--read-only");
    }
    cmd
}

fn env_args(
    cmd: &mut Command,
    store: &Store,
    id: &str,
    variables: &Env,
    caches: &std::collections::BTreeSet<Cache>,
    target: &Path,
    setup: bool,
) {
    cmd.args([
        "--env",
        &format!("ENTROPY_ENV_HOME={HOME}"),
        "--env",
        "HOME=/opt/entropy",
        "--env",
        "TMPDIR=/tmp",
        "--env",
        "GIT_OPTIONAL_LOCKS=0",
        "--env",
        "GIT_CONFIG_NOSYSTEM=1",
        "--env",
        "RUSTUP_HOME=/opt/entropy/.rustup",
        "--env",
        if setup {
            "CARGO_HOME=/opt/entropy/cargo"
        } else {
            "CARGO_HOME=/tmp/cargo"
        },
        "--env",
        "ENV=",
        "--env",
        "BASH_ENV=",
    ]);
    cmd.arg("--env")
        .arg(format!("CARGO_TARGET_DIR={}", target.display()));
    for (key, value) in variables {
        cmd.arg("--env").arg(format!("{key}={value}"));
    }
    for cache in caches {
        let (name, var, dir) = cache.config();
        let volume = store.name(&format!("{id}-{name}"));
        let mount = match cache {
            Cache::Cargo if setup => format!("{HOME}/cargo/registry"),
            Cache::Cargo => {
                // Docker creates a nested mount's parent as root. Give Cargo
                // its own writable parent for its cache lock files.
                let user = worker_user();
                let (uid, gid) = user.split_once(':').unwrap();
                cmd.args([
                    "--tmpfs",
                    &format!("/tmp/cargo:rw,nosuid,nodev,size=128m,uid={uid},gid={gid},mode=0700"),
                ]);
                "/tmp/cargo/registry".into()
            }
            _ => format!("{HOME}/{dir}"),
        };
        cmd.args(["--mount", &format!("type=volume,src={volume},dst={mount}")]);
        if !matches!(cache, Cache::Cargo) {
            cmd.args(["--env", &format!("{var}={mount}")]);
        }
    }
}

fn create<'a>(
    store: &'a Store,
    mut cmd: Command,
    scope: &str,
    image: &str,
    args: &[OsString],
) -> Result<Container<'a>> {
    let name = store.container_intent(scope)?;
    let container = Container { store, name };
    let out = checked(
        cmd.args(["--name", &container.name, image]).args(args),
        "Create environment container",
    )?;
    store.container_started(&container.name, text(&out.stdout).trim())?;
    Ok(container)
}

fn limited(mut reader: impl Read) -> std::io::Result<Option<Vec<u8>>> {
    let mut data = Vec::new();
    (&mut reader)
        .take(OUTPUT_LIMIT + 1)
        .read_to_end(&mut data)?;
    let truncated = data.len() as u64 > OUTPUT_LIMIT;
    if truncated {
        std::io::copy(&mut reader, &mut std::io::sink())?;
    }
    Ok((!truncated).then_some(data))
}

fn waiting(
    cmd: &mut Command,
    stdin: Vec<u8>,
    cancel: Option<&Cancellation>,
    timeout: Duration,
    guard: Option<(&crate::resource_guard::Permit, Option<&Container<'_>>)>,
    kill_backend: impl FnOnce() -> Result<()>,
) -> Result<(Output, Option<&'static str>)> {
    use crate::resource_guard::{HOLD_TIMEOUT, STOP_GRACE_SECONDS};
    if let Some((permit, _)) = guard {
        permit.before_spawn()?;
    }
    // A standalone image build runs through the Buildx CLI plugin, which
    // can outlive the `docker` process and keep the output pipes open. Run
    // the whole build in its own process group, so that a stop kills all of it.
    let grouped = guard.is_some_and(|(_, container)| container.is_none());
    #[cfg(unix)]
    if grouped {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(err)?;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let group = if let Some((permit, _)) = guard.filter(|_| grouped) {
        match crate::resource_guard::process::Group::observe(child.id()).and_then(|group| {
            permit.record_group(&group).map_err(std::io::Error::other)?;
            Ok(group)
        }) {
            Ok(group) => Some(group),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(err(error));
            }
        }
    } else {
        None
    };
    let (mut input, stdout, stderr) = (
        child.stdin.take().unwrap(),
        child.stdout.take().unwrap(),
        child.stderr.take().unwrap(),
    );
    let start = Instant::now();
    let mut timed_out = false;
    std::thread::scope(|scope| {
        let sent = scope.spawn(move || input.write_all(&stdin));
        let out = scope.spawn(move || limited(stdout));
        let errors = scope.spawn(move || limited(stderr));
        let (status, interrupted, cleanup) = loop {
            let guarded = guard.and_then(|(permit, _)| permit.stop_reason());
            if let Some(reason) = cancel
                .and_then(Cancellation::reason)
                .or(guarded)
                .or_else(|| (start.elapsed() >= timeout).then_some("Environment command timed out"))
            {
                timed_out = reason == HOLD_TIMEOUT;
                if let Some((_, container)) = guard.filter(|_| guarded == Some(reason)) {
                    // Docker sends TERM to the container and KILL after the
                    // grace interval. Remove it before releasing the ticket.
                    if let Some(container) = container {
                        let _ = cli(container.store)
                            .args([
                                "container",
                                "stop",
                                "--time",
                                &STOP_GRACE_SECONDS.to_string(),
                                &container.name,
                            ])
                            .output();
                    }
                }
                let cleanup = kill_backend();
                #[cfg(any(target_os = "linux", target_os = "android"))]
                if let Some(group) = &group {
                    // Ask Buildx to cancel the daemon build, then kill what
                    // is left. The ticket is released only after the group is gone.
                    unsafe {
                        libc::kill(-(child.id() as libc::pid_t), libc::SIGTERM);
                    }
                    let grace = Duration::from_secs(if guarded == Some(reason) {
                        STOP_GRACE_SECONDS
                    } else {
                        3
                    });
                    let until = Instant::now() + grace;
                    while Instant::now() < until && !group.is_empty().map_err(err)? {
                        std::thread::sleep(Duration::from_millis(25));
                    }
                    group.stop().map_err(err)?;
                }
                let _ = child.kill();
                break (
                    child.wait().map_err(err)?,
                    (!timed_out).then_some(reason),
                    cleanup,
                );
            }
            #[cfg(any(target_os = "linux", target_os = "android"))]
            if let Some(group) = &group {
                if let Some(status) = child.try_wait().map_err(err)? {
                    // Kill a plugin that outlived the CLI before reading
                    // its inherited pipes to the end.
                    group.stop().map_err(err)?;
                    break (status, None, Ok(()));
                }
            }
            if out.is_finished() && errors.is_finished() {
                if let Some(status) = child.try_wait().map_err(err)? {
                    break (status, None, Ok(()));
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        cleanup?;
        let omitted = || b"[output omitted: exceeded 1 MiB]\n".to_vec();
        let output = Output {
            stdout: out.join().unwrap().map_err(err)?.unwrap_or_else(omitted),
            stderr: errors.join().unwrap().map_err(err)?.unwrap_or_else(omitted),
            status: if timed_out {
                crate::sandbox::hold_timeout_status(status)
            } else {
                status
            },
        };
        let written = sent.join().unwrap();
        if interrupted.is_none() && status.success() {
            written.map_err(err)?;
        }
        Ok((output, interrupted))
    })
}

// Use attach stdin rather than Docker config, argv, an env-file or a bind
// mount. The private values never become Docker metadata or filesystem data.
const LAUNCH: &str = r#"
read -r count || exit 125
while [ "$count" -gt 0 ]; do
    IFS=' ' read -r key encoded || exit 125
    val=$(printf '%s' "$encoded" | base64 -d && printf '.') || exit 125
    export "$key=${val%.}" || exit 125
    count=$((count-1))
done
unset count key encoded val
export PATH="$ENTROPY_ENV_HOME/.local/bin:$ENTROPY_ENV_HOME/cargo/bin:$PATH"
exec "$@" </dev/null
"#;

fn launch_args(program: &str, args: impl IntoIterator<Item = OsString>) -> Vec<OsString> {
    ["-c", LAUNCH, "entropy-environment", program]
        .into_iter()
        .map(OsString::from)
        .chain(args)
        .collect()
}

fn attached(
    container: &Container<'_>,
    secrets: &Env,
    cancel: Option<&Cancellation>,
    timeout: Duration,
    permit: Option<&crate::resource_guard::Permit>,
) -> Result<(Output, Option<&'static str>)> {
    if let Some(reason) = cancel.and_then(Cancellation::reason) {
        return Err(reason.into());
    }
    let mut input = format!("{}\n", secrets.len()).into_bytes();
    for (key, value) in secrets {
        writeln!(&mut input, "{key} {}", STANDARD.encode(value)).map_err(err)?;
    }
    waiting(
        cli(container.store).args([
            "container",
            "start",
            "--attach",
            "--interactive",
            &container.name,
        ]),
        input,
        cancel,
        timeout,
        permit.map(|permit| (permit, Some(container))),
        || container.remove(),
    )
}

fn redact(data: &mut Vec<u8>, secrets: &Env) {
    if secrets.is_empty() {
        return;
    }
    let mut values: Vec<_> = secrets.values().collect();
    values.sort_unstable_by_key(|value| std::cmp::Reverse(value.len()));
    let mut safe = text(data);
    for value in values.into_iter().filter(|value| !value.is_empty()) {
        safe = safe.replace(value, "[REDACTED]");
    }
    *data = crate::traces::TraceStore::redact(&safe).into_bytes();
}

#[allow(clippy::too_many_arguments)]
pub(super) fn execute<S: AsRef<OsStr>>(
    runtime: &Runtime,
    root: &Path,
    program: &str,
    args: &[S],
    secrets: &Env,
    writable: Option<&[PathBuf]>,
    target: &str,
    settings: &ProjectSettings,
    cancel: Option<&Cancellation>,
    permit: Option<&crate::resource_guard::Permit>,
    policy: &crate::sandbox::WorkerPolicy,
) -> Result<WorkerOutput> {
    if let Some(reason) = cancel.and_then(Cancellation::reason) {
        return Err(reason.into());
    }
    let store = &runtime.store;
    let snapshot = &runtime.snapshot;
    let mut create_cmd = create_command(store, settings, false);
    mounts(&mut create_cmd, store, root, writable, target, policy)?;
    env_args(
        &mut create_cmd,
        store,
        &snapshot.id,
        &snapshot.variables,
        &snapshot.caches,
        &root.join(target),
        false,
    );
    let arguments = launch_args(program, args.iter().map(|arg| arg.as_ref().to_owned()));
    let container = create(
        store,
        create_cmd,
        &runtime.scope,
        &snapshot.image,
        &arguments,
    )?;
    let (mut output, interrupted) = attached(
        &container,
        secrets,
        cancel,
        Duration::from_secs(900),
        permit,
    )?;
    redact(&mut output.stdout, secrets);
    redact(&mut output.stderr, secrets);
    Ok(WorkerOutput {
        output,
        unconfined: None,
        interrupted,
        network_notice: if network_allowed(settings) {
            "Docker requested network: bridge; loopback belongs to the container"
        } else {
            settings.isolated_network_notice(false)
        },
    })
}

pub(super) fn source_revision(root: &Path) -> Result<String> {
    let cmd = &mut crate::execution::controller_git();
    let out = checked(
        cmd.current_dir(root)
            .args(["rev-parse", "--verify", "HEAD^{tree}"]),
        "Resolve Dockerfile build tree",
    )?;
    Ok(text(&out.stdout).trim().into())
}

fn build_context(root: &Path, tree: &str) -> Result<Vec<u8>> {
    let cmd = &mut crate::execution::controller_git();
    checked(
        cmd.current_dir(root)
            .args(["archive", "--format=tar", tree]),
        "Read tracked Dockerfile build context",
    )
    .map(|out| out.stdout)
}

fn commit(container: &Container<'_>, tag: &str) -> Result<Image> {
    checked(
        cli(container.store).args([
            "container",
            "commit",
            "--change",
            "ENTRYPOINT [\"/bin/sh\"]",
            "--change",
            "CMD []",
            &container.name,
            tag,
        ]),
        "Commit environment image",
    )?;
    inspect_image(container.store, tag)?.ok_or("Committed environment image is missing.".into())
}

fn seed(store: &Store, base: &Image, key: &str) -> Result<Image> {
    struct Stage(PathBuf);
    impl Drop for Stage {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let stage = Stage(store.dir.join(format!("seed-{key}")));
    for path in ["cargo/registry", "npm", "pip", ".local/bin"] {
        std::fs::create_dir_all(stage.0.join("entropy").join(path)).map_err(err)?;
    }
    let user = worker_user();
    let (uid, gid) = user.split_once(':').unwrap();
    let archive = checked(
        Command::new("/usr/bin/tar")
            .env_clear()
            .args(["--owner", uid, "--group", gid, "-C"])
            .arg(&stage.0)
            .args(["-cf", "-", "entropy"]),
        "Prepare environment home",
    )?;
    let cmd = create_command(store, &ProjectSettings::default(), true);
    let container = create(store, cmd, key, &base.id, &["-c".into(), ":".into()])?;
    let (out, _) = waiting(
        cli(store).args([
            "container",
            "cp",
            "--archive",
            "-",
            &format!("{}:/opt", container.name),
        ]),
        archive.stdout,
        None,
        Duration::from_secs(60),
        None,
        || container.remove(),
    )?;
    if !out.status.success() {
        return Err(format!("Prepare environment home: {}", diagnostic(&out)));
    }
    commit(&container, &store.name(&format!("{key}-seed")))
}

fn append_log(log: &mut String, out: &Output) {
    for bytes in [&out.stdout, &out.stderr] {
        let safe = crate::traces::TraceStore::redact(&text(bytes));
        log.extend(safe.chars().take(48 * 1024));
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build(
    store: &Store,
    id: &str,
    key: &str,
    definition: &Definition,
    root: &Path,
    source: Option<&str>,
    settings: &ProjectSettings,
    cancel: Option<&Cancellation>,
    resources: Option<&crate::resource_guard::Scope>,
    log: &mut String,
) -> Result<(String, i64)> {
    let reference = if let Some(reference) = &definition.image {
        if inspect_image(store, reference)?.is_none() {
            if !network_allowed(settings) {
                return Err(format!(
                    "Base image {reference} is not local and this project does not allow pulls."
                ));
            }
            let (out, stopped) = waiting(
                cli(store).args(["image", "pull", reference]),
                Vec::new(),
                cancel,
                Duration::from_secs(900),
                None,
                || Ok(()),
            )?;
            append_log(log, &out);
            if let Some(reason) = stopped {
                return Err(reason.into());
            }
            if !out.status.success() {
                return Err(format!(
                    "Could not pull base image {reference}. See setup log."
                ));
            }
        }
        reference.clone()
    } else {
        // Docker's --network flag only controls RUN, not registry or frontend
        // downloads. Fail closed instead of letting the builder go online.
        if !network_allowed(settings) {
            return Err("Dockerfile builds need network permission. Use an existing local base image for an offline build.".into());
        }
        let tag = store.name(&format!("{key}-base"));
        let context = build_context(root, source.ok_or("No tracked Dockerfile build tree.")?)?;
        let permit = resources
            .map(|scope| scope.command("docker", &["build"]))
            .transpose()?
            .flatten();
        let (out, stopped) = waiting(
            cli(store).env("DOCKER_BUILDKIT", "1").args([
                "build",
                "--builder",
                "default",
                "--progress=plain",
                "--load",
                "--file",
                definition.dockerfile.as_deref().unwrap(),
                "--label",
                &format!("{OWNER}={}", store.owner),
                "--tag",
                &tag,
                "-",
            ]),
            context,
            cancel,
            Duration::from_secs(900),
            permit.as_ref().map(|permit| (permit, None)),
            || Ok(()),
        )?;
        append_log(log, &out);
        if let Some(reason) = stopped {
            return Err(reason.into());
        }
        if !out.status.success() {
            return Err("Dockerfile build failed. See setup log.".into());
        }
        tag
    };
    let image = inspect_image(store, &reference)?
        .ok_or_else(|| format!("Base image {reference} is missing."))?;
    let seeded = seed(store, &image, key)?;
    let mut cmd = create_command(store, settings, true);
    mounts(
        &mut cmd,
        store,
        root,
        Some(&[]),
        "target",
        &Default::default(),
    )?;
    env_args(
        &mut cmd,
        store,
        id,
        &definition.variables,
        &definition.caches,
        &Path::new("/tmp").join("target"),
        true,
    );
    let build_setup = format!("{key}:setup");
    let permit = resources
        .map(|scope| {
            scope
                .clone()
                .call("", Some(&build_setup))
                .command("/bin/sh", &["-ec", &definition.setup])
        })
        .transpose()?
        .flatten();
    let args = launch_args("/bin/sh", ["-ec".into(), definition.setup.clone().into()]);
    let container = create(store, cmd, key, &seeded.id, &args)?;
    let (out, stopped) = attached(
        &container,
        &Env::new(),
        cancel,
        Duration::from_secs(900),
        permit.as_ref(),
    )?;
    append_log(log, &out);
    if let Some(reason) = stopped {
        return Err(reason.into());
    }
    if !out.status.success() {
        return Err(format!(
            "Setup failed ({:?}). See setup log.",
            out.status.code()
        ));
    }
    let tag = store.name(&format!("{key}-image"));
    let image = commit(&container, &tag)?;
    Ok((image.id, image.size))
}

#[cfg(test)]
mod tests {
    use super::mounts;
    use crate::sandbox::{NarrowOp, NarrowedPaths, WorkerPolicy};
    use std::process::Command;

    /// t_e0e61d43: the environment backend renders the resolved policy's
    /// write flag verbatim — a read-only decision mounts `,readonly`, and a
    /// writable one does not. The downgrade itself happens in the shared
    /// policy resolution covered by the sandbox tests.
    #[test]
    fn environment_mounts_render_the_policy_write_flags() {
        let repo = crate::fixture::DisposableRepo::new("docker-mounts");
        let root = repo.root.canonicalize().unwrap();
        let state = repo
            .root
            .with_file_name(format!("docker-store-{}", uuid::Uuid::new_v4()));
        let store = crate::environments::Store::open(&state, true).unwrap();
        let file = root.join("src/kept.rs");
        let spec = format!(
            "src={},dst={},bind-recursive=disabled",
            file.display(),
            file.display()
        );

        let read_only = WorkerPolicy {
            narrowing: Some(NarrowedPaths {
                ops: vec![NarrowOp::Bind {
                    path: file.clone(),
                    write: false,
                }],
            }),
            mounts: Vec::new(),
        };
        let mut cmd = Command::new("/bin/echo");
        mounts(&mut cmd, &store, &root, None, "target", &read_only).unwrap();
        let out = cmd.output().unwrap();
        assert!(out.status.success());
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains(&format!("{spec},readonly")), "{text}");

        let writable = WorkerPolicy {
            narrowing: Some(NarrowedPaths {
                ops: vec![NarrowOp::Bind {
                    path: file.clone(),
                    write: true,
                }],
            }),
            mounts: Vec::new(),
        };
        let mut cmd = Command::new("/bin/echo");
        mounts(&mut cmd, &store, &root, None, "target", &writable).unwrap();
        let out = cmd.output().unwrap();
        assert!(out.status.success());
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(!text.contains(&format!("{spec},readonly")), "{text}");
        assert!(text.contains(&spec), "{text}");
    }

    /// t_614: the enrollment host-mount scan walks the whole checkout once
    /// to refuse Unix sockets and overlapping boundaries. Measure a small
    /// and a large tree, and prove the socket and boundary checks are
    /// never cached away.
    #[test]
    #[cfg(target_os = "linux")]
    fn m614_host_mount_scan_measures_and_keeps_the_socket_and_boundary_checks() {
        let repo = crate::fixture::DisposableRepo::new("docker-host-mount");
        let root = repo.root.canonicalize().unwrap();
        let state = repo
            .root
            .with_file_name(format!("docker-store-{}", uuid::Uuid::new_v4()));
        let store = crate::environments::Store::open(&state, true).unwrap();
        let start = std::time::Instant::now();
        super::check_host_mount(&store, &root).unwrap();
        let small = start.elapsed();
        // Grow a large clean checkout and measure the same single walk.
        let mut dir = root.clone();
        for depth in 0..4u32 {
            for branch in 0..4 {
                let child = dir.join(format!("d{branch}"));
                std::fs::create_dir_all(&child).unwrap();
                for file in 0..6 {
                    std::fs::write(child.join(format!("f{file}.txt")), "x\n").unwrap();
                }
                dir = child;
                if depth == 3 {
                    break;
                }
            }
        }
        let start = std::time::Instant::now();
        super::check_host_mount(&store, &root).unwrap();
        let large = start.elapsed();
        // The socket check still fires: a Unix socket anywhere in the tree
        // is refused, not cached away.
        let sockets = root.join("socks");
        std::fs::create_dir_all(&sockets).unwrap();
        let listener = std::os::unix::net::UnixListener::bind(sockets.join("host.sock")).unwrap();
        let socket_error = super::check_host_mount(&store, &root).unwrap_err();
        assert!(socket_error.contains("Unix socket"), "{socket_error}");
        drop(listener);
        // The boundary check still fires: a checkout overlapping a
        // protected host path is refused.
        let boundary_error =
            super::check_host_mount(&store, std::path::Path::new("/etc")).unwrap_err();
        assert!(
            boundary_error.contains("protected host path"),
            "{boundary_error}"
        );
        println!("m614 host-mount scan medians: small {small:?}, large {large:?}");
    }
}
