//! Per-project WSL2 worker execution (Windows port milestone W4).
//!
//! When a project opts in through `sandbox.wsl`, worker commands run inside
//! the selected WSL distro under bubblewrap instead of the native
//! PowerShell surface. The argv builders here are pure: the same inputs
//! always produce the same `wsl.exe` command line, which the admission plan
//! can fingerprint and the tests can assert. Probing and spawning are
//! Windows-only.

// The builders are exercised by the unit tests on every host; only the
// probe and the launch are Windows-only, so a non-Windows lib build sees
// them as unused.
#![cfg_attr(not(windows), allow(dead_code))]

use std::path::{Path, PathBuf};

use crate::sandbox::{ConfinedPlan, NarrowOp, WorkspaceMount};

/// The sandbox-side cargo home, matching the Linux confined layout.
const CARGO_HOME: &str = "/tmp/cargo";
/// The sandbox-side rustup home, matching the Linux confined layout.
const RUSTUP_HOME: &str = "/tmp/rustup";
/// The worker PATH inside the WSL sandbox: the distro's own toolchain
/// directories only. Windows PATH entries never join it, so a worker cannot
/// reach a Windows binary through PATH.
const SANDBOX_PATH: &str = "/tmp/cargo/bin:/usr/bin:/bin";
/// The worker PATH for an unconfined WSL run: the distro defaults only.
const UNCONFINED_PATH: &str = "/usr/bin:/bin";

/// Translate one Windows path into its WSL mount path: `C:\dir\file`
/// becomes `/mnt/c/dir/file`. WSL mounts every fixed drive under
/// `/mnt/<drive>`. UNC paths, device paths, drive-relative paths and
/// paths without a drive letter have no translation and are refused.
/// The verbatim form `\\?\C:\dir` names a local drive root and is
/// accepted; the prefix is stripped before translation.
pub fn to_wsl_path(path: &Path) -> Result<String, String> {
    let text = path
        .to_str()
        .ok_or_else(|| format!("path {} is not valid Unicode", path.display()))?;
    wsl_path(text)
}

/// The pure string form of `to_wsl_path`: the translation, with the
/// duplicate separators Windows tolerates in a path collapsed and any
/// trailing separator removed, so the translated form stays canonical.
pub(crate) fn wsl_path(text: &str) -> Result<String, String> {
    // The verbatim prefix `\\?\` only ever introduces a local drive root
    // here: UNC (`\\server\share`, `\\?\UNC\...`) and device (`\\.\C:`)
    // paths keep their own shape and are refused below.
    let text = text.strip_prefix(r"\\?\").unwrap_or(text);
    let bytes = text.as_bytes();
    if bytes.len() < 2 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' {
        return Err(format!(
            "cannot translate {text:?} into a WSL path: it is not a drive path"
        ));
    }
    let drive = (bytes[0] as char).to_ascii_lowercase();
    let rest = &text[2..];
    if !rest.is_empty() && !rest.starts_with(['/', '\\']) {
        return Err(format!(
            "cannot translate {text:?} into a WSL path: drive-relative path"
        ));
    }
    let mut raw = String::from("/mnt/");
    raw.push(drive);
    for c in rest.chars() {
        match c {
            '/' | '\\' => raw.push('/'),
            c if c.is_control() => {
                return Err(format!(
                    "cannot translate {text:?} into a WSL path: control character"
                ))
            }
            c => raw.push(c),
        }
    }
    // Collapse the duplicate separators Windows tolerates and drop any
    // trailing separator, so the translated form stays canonical.
    let mut out = String::with_capacity(raw.len());
    for part in raw.split('/') {
        if !part.is_empty() {
            out.push('/');
            out.push_str(part);
        }
    }
    Ok(out)
}

/// A sandbox-side mount target. An absolute POSIX target is used as given;
/// a Windows target is translated like any other host path.
pub(crate) fn mount_target(target: &str) -> Result<String, String> {
    if target.starts_with('/') {
        Ok(target.to_string())
    } else {
        wsl_path(target)
    }
}

/// The program of a worker invocation inside the distro. A drive path is
/// translated; a POSIX path or a bare name is kept, resolved through the
/// sandbox PATH the invocation sets.
fn program_path(program: &str) -> Result<String, String> {
    let bytes = program.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        wsl_path(program)
    } else {
        Ok(program.to_string())
    }
}

/// Why the WSL surface cannot serve one worker command. `Surface` means
/// `wsl.exe` or the distro itself cannot start, so no WSL run is possible at
/// all; `Confinement` means the distro starts but bubblewrap cannot
/// confine, so an unconfined WSL run may still be admissible.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unavailable {
    Surface(String),
    Confinement(String),
}

/// The resolved inputs of one confined WSL worker invocation. Paths are
/// host (Windows) paths; the builder translates them.
pub(crate) struct ConfinedInput<'a> {
    /// The distro for `wsl.exe -d`; None runs the default distro.
    pub distro: Option<&'a str>,
    /// The canonical workspace root on the host.
    pub root: &'a Path,
    pub program: &'a str,
    pub args: &'a [String],
    /// The run keeps the host network.
    pub network: bool,
    /// Resolved Managed workspace enforcement, when narrowing applies.
    pub narrowing: Option<&'a crate::sandbox::NarrowedPaths>,
    /// Bubblewrap carve-out files, when the isolation is file-level.
    pub writable_files: Option<&'a [PathBuf]>,
    /// Resolved host grants for the run.
    pub mounts: &'a [WorkspaceMount],
    /// Named secrets exported into the sandbox. Values never ride in the
    /// argv and never touch a file: the launcher carries each value in its
    /// own process environment under `ENTROPY_WSL_SECRET_<i>`, and the
    /// distro-side wrapper exports it under the real name before any
    /// effect, refusing with exit 91 when a reference is missing.
    pub secrets: &'a [(&'a str, &'a str)],
    /// Build target directory name under the root.
    pub target: &'a str,
    /// Host environment values forwarded when set: LANG, TERM and
    /// RUSTUP_TOOLCHAIN only. The launcher carries their values the same
    /// in-memory way; the builder keeps their names in the wrapper's keep
    /// list.
    pub forwarded: &'a [(&'a str, &'a str)],
}

/// The resolved inputs of one unconfined WSL worker invocation.
pub(crate) struct UnconfinedInput<'a> {
    pub distro: Option<&'a str>,
    pub root: &'a Path,
    pub program: &'a str,
    pub args: &'a [String],
    /// Named secrets exported into the run; same in-memory transport as the
    /// confined builder.
    pub secrets: &'a [(&'a str, &'a str)],
    /// The host HOME when the caller knows it; None falls back to /tmp.
    pub home: Option<&'a Path>,
    /// Host environment values forwarded when set.
    pub forwarded: &'a [(&'a str, &'a str)],
    /// Build target directory name under the root.
    pub target: &'a str,
}

/// The `wsl.exe` base of one invocation: the launcher program, the optional
/// distro selection, and the exec of the distro-side wrapper script. The
/// wrapper rebuilds the environment and execs the target; fd 0 stays
/// untouched so a streaming run keeps its stdin.
fn wsl_wrapper_base(argv: &mut Vec<String>, distro: Option<&str>, script: &str) {
    argv.push("wsl.exe".to_string());
    if let Some(distro) = distro {
        argv.push("-d".to_string());
        argv.push(distro.to_string());
    }
    argv.extend([
        "--exec".to_string(),
        "/bin/bash".to_string(),
        "-c".to_string(),
        script.to_string(),
        "entropy-worker-env".to_string(),
    ]);
}

/// The wrapper's environment filter: everything the session inherited is
/// unset except the keep list (forwarded names and secret real names), then
/// the allowlist is exported literally. Values flow only through the process
/// environment, never through an argv or a file.
fn wrapper_env_script(keep: &str, exports: &str) -> String {
    format!(
        "for n in $(compgen -e); do case \" {keep} \" in *\" $n \"*) ;; *) unset \"$n\";; esac; done; export {exports}"
    )
}

fn check_secret(name: &str, value: &str) -> Result<(), String> {
    let lower = name.to_ascii_lowercase();
    if crate::sandbox::reserved_env(name)
        || lower.starts_with("entropy_wsl_secret_")
        || matches!(
            lower.as_str(),
            "wslenv"
                | "wsl_interop"
                | "wsl_distro_name"
                | "git_optional_locks"
                | "git_config_nosystem"
        )
        || name.contains('\0')
        || value.contains('\0')
    {
        return Err(format!(
            "invalid or reserved WSL environment variable: {name}"
        ));
    }
    Ok(())
}

/// A secret never collides with the transport. The Win32 environment is
/// case-insensitive, so a name that matches a forwarded (WSLENV-listed)
/// name or another secret's name in any casing could make one value
/// overwrite the other or the reference resolve to the wrong secret: the
/// transport refuses instead of guessing.
fn check_secret_collisions(
    secrets: &[(&str, &str)],
    forwarded: &[(&str, &str)],
) -> Result<(), String> {
    for (index, (name, value)) in secrets.iter().enumerate() {
        check_secret(name, value)?;
        if forwarded
            .iter()
            .any(|(fwd, _)| fwd.eq_ignore_ascii_case(name))
        {
            return Err(format!(
                "WSL secret {name} collides with a forwarded variable"
            ));
        }
        if secrets
            .iter()
            .enumerate()
            .any(|(other, (other_name, _))| other != index && other_name.eq_ignore_ascii_case(name))
        {
            return Err(format!(
                "WSL secret {name} collides with another secret name"
            ));
        }
    }
    Ok(())
}

/// The environment variable name that carries secret `index` across the
/// wsl.exe boundary. The name rides in the launcher's process environment —
/// in memory, private to the process tree — never in an argv and never in a
/// file; the value travels the same way.
pub(crate) fn secret_ref_name(index: usize) -> String {
    format!("ENTROPY_WSL_SECRET_{index}")
}

/// The environment pairs the launcher attaches to the `wsl.exe` process:
/// one reference variable per secret, positional with the wrapper script's
/// `export REAL="$REF"` lines.
pub(crate) fn secret_env(secrets: &[(&str, &str)]) -> Vec<(String, String)> {
    secrets
        .iter()
        .enumerate()
        .map(|(index, (_, value))| (secret_ref_name(index), value.to_string()))
        .collect()
}

/// The full transport environment the launcher attaches to the `wsl.exe`
/// process: the WSLENV gate plus every variable that rides it.
///
/// WSL imports Win32 environment variables into the distro session only
/// through WSLENV, so a launcher that clears its environment and never sets
/// WSLENV delivers nothing: the wrapper's fail-closed preamble exits 91.
/// Every reference (positional, in transport order) and every forwarded
/// name is therefore listed with the one-way `/u` flag — included only when
/// running WSL from Win32 — colon-joined. No `/p`: path translation would
/// mangle secret values. No `/w`: nothing propagates back up. A run with
/// nothing to transport sets no WSLENV at all.
pub(crate) fn launcher_env(
    secrets: &[(&str, &str)],
    forwarded: &[(&str, &str)],
) -> Vec<(String, String)> {
    let mut entries: Vec<String> = secrets
        .iter()
        .enumerate()
        .map(|(index, _)| format!("{}/u", secret_ref_name(index)))
        .collect();
    entries.extend(forwarded.iter().map(|(name, _)| format!("{name}/u")));
    let mut env: Vec<(String, String)> = Vec::new();
    if !entries.is_empty() {
        env.push(("WSLENV".to_string(), entries.join(":")));
    }
    env.extend(
        forwarded
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string())),
    );
    env.extend(secret_env(secrets));
    env
}

/// The wrapper's fail-closed secret preamble: every reference must exist in
/// the inherited environment, or the run exits 91 before any effect. Each
/// reference is exported under its real name; the keep filter then drops the
/// reference, so the worker sees the real name and nothing about the
/// transport.
fn secret_export_lines(secrets: &[(&str, &str)]) -> String {
    let mut lines = String::new();
    for (index, (name, _)) in secrets.iter().enumerate() {
        let reference = secret_ref_name(index);
        lines.push_str(&format!(
            "test \"${{{reference}+x}}\" || {{ echo 'entropy: WSL secret transport missing' >&2; exit 91; }}; export {name}=\"${reference}\"; "
        ));
    }
    lines
}

/// Single-quote `text` for embedding in a distro-side script: the shell
/// metacharacters inside stay literal, and an embedded quote closes, escapes
/// and reopens the quoted section.
fn quote_sgl(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('\'');
    for c in text.chars() {
        if c == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(c);
        }
    }
    out.push('\'');
    out
}

/// Build the `wsl.exe` argv for one confined worker invocation and record
/// the effective confinement it applies. The layout mirrors the Linux
/// bubblewrap invocation: namespace unsharing, read-only system mounts, the
/// workspace bound per the write policy, the environment allowlist and a
/// chdir into the workspace. Landlock, the workstation overlay and the ACP
/// home are Linux-surface features and stay out; the mount layout is what
/// enforces the boundary.
pub(crate) fn confined_argv(input: &ConfinedInput) -> Result<(Vec<String>, ConfinedPlan), String> {
    let root = to_wsl_path(input.root)?;
    let mut plan = ConfinedPlan {
        network: input.network,
        ..Default::default()
    };
    check_secret_collisions(input.secrets, input.forwarded)?;
    // The confinement arguments: the same bubblewrap layout the Linux path
    // applies, minus the environment (the wrapper rebuilds it) and the
    // secrets (the launcher carries them in its process environment).
    let mut bwrap: Vec<String> = vec!["bwrap".to_string()];
    bwrap.extend([
        "--unshare-all".to_string(),
        "--unshare-user".to_string(),
        "--disable-userns".to_string(),
        "--die-with-parent".to_string(),
        "--new-session".to_string(),
    ]);
    if input.network {
        bwrap.push("--share-net".to_string());
    }
    bwrap.extend([
        "--dev".to_string(),
        "/dev".to_string(),
        "--proc".to_string(),
        "/proc".to_string(),
        "--remount-ro".to_string(),
        "/proc".to_string(),
        "--tmpfs".to_string(),
        "/tmp".to_string(),
        "--dir".to_string(),
        "/tmp/home".to_string(),
        "--dir".to_string(),
        CARGO_HOME.to_string(),
        "--dir".to_string(),
        RUSTUP_HOME.to_string(),
    ]);
    // The distro's own system tree, read-only. A ro-bind-try tolerates a
    // distro without one of the optional entries, exactly as the Linux
    // builder tolerates a host without it.
    for mount in crate::sandbox::SYSTEM_MOUNTS {
        bwrap.extend([
            "--ro-bind-try".to_string(),
            mount.to_string(),
            mount.to_string(),
        ]);
        plan.readable
            .insert((PathBuf::from(*mount), PathBuf::from(*mount)));
    }
    if input.network {
        bwrap.extend([
            "--ro-bind-try".to_string(),
            "/etc/resolv.conf".to_string(),
            "/etc/resolv.conf".to_string(),
        ]);
        plan.readable.insert((
            PathBuf::from("/etc/resolv.conf"),
            PathBuf::from("/etc/resolv.conf"),
        ));
    }
    // The workspace: writable only when no carve-out and no narrowing applies.
    let root_writable = input.writable_files.is_none() && input.narrowing.is_none();
    bwrap.extend([
        if root_writable { "--bind" } else { "--ro-bind" }.to_string(),
        root.clone(),
        root.clone(),
    ]);
    let root_mount = (PathBuf::from(&root), PathBuf::from(&root));
    if root_writable {
        plan.writable.insert(root_mount);
    } else {
        plan.readable.insert(root_mount);
    }
    let mut sealed_masks: Vec<String> = Vec::new();
    if let Some(narrowing) = input.narrowing {
        for op in &narrowing.ops {
            match op {
                NarrowOp::Mask(path) => {
                    let path = to_wsl_path(path)?;
                    bwrap.extend(["--tmpfs".to_string(), path.clone()]);
                    sealed_masks.push(path.clone());
                    plan.readable
                        .insert((PathBuf::from(&path), PathBuf::from(&path)));
                }
                NarrowOp::Bind { path, write } => {
                    let path = to_wsl_path(path)?;
                    bwrap.extend([
                        if *write { "--bind" } else { "--ro-bind" }.to_string(),
                        path.clone(),
                        path.clone(),
                    ]);
                    let bind = (PathBuf::from(&path), PathBuf::from(&path));
                    if *write {
                        plan.writable.insert(bind);
                    } else {
                        plan.readable.insert(bind);
                    }
                }
            }
        }
        // The build target directory is a worker artifact area; it stays
        // writable under any narrowing, as on Linux.
        let target_dir = to_wsl_path(&input.root.join(input.target))?;
        if input.root.join(input.target).exists() {
            bwrap.extend(["--bind".to_string(), target_dir.clone(), target_dir.clone()]);
            plan.writable
                .insert((PathBuf::from(&target_dir), PathBuf::from(&target_dir)));
        }
    }
    // Git metadata is controller-owned; the worker may not plant a hook.
    let git = input.root.join(".git");
    if git
        .symlink_metadata()
        .is_ok_and(|meta| !meta.file_type().is_symlink())
    {
        let git = to_wsl_path(&git)?;
        bwrap.extend(["--ro-bind".to_string(), git.clone(), git.clone()]);
        plan.readable
            .insert((PathBuf::from(&git), PathBuf::from(&git)));
        if let Some((common, _)) = crate::sandbox::linked_git_metadata(input.root, &git_path(input))
        {
            let common = to_wsl_path(&common)?;
            bwrap.extend(["--ro-bind".to_string(), common.clone(), common.clone()]);
            plan.readable
                .insert((PathBuf::from(&common), PathBuf::from(&common)));
        }
    }
    for file in input.writable_files.into_iter().flatten() {
        let file = to_wsl_path(file)?;
        bwrap.extend(["--bind".to_string(), file.clone(), file.clone()]);
        plan.writable
            .insert((PathBuf::from(&file), PathBuf::from(&file)));
    }
    for mount in input.mounts {
        let source = to_wsl_path(&mount.source)?;
        let target = mount_target(&mount.target.to_string_lossy())?;
        bwrap.extend([
            if mount.write { "--bind" } else { "--ro-bind" }.to_string(),
            source,
            target,
        ]);
    }
    // Seal the masking tmpfs read-only so denied paths can be neither read
    // nor created inside them.
    for path in sealed_masks.iter().rev() {
        bwrap.extend(["--remount-ro".to_string(), path.clone()]);
    }
    bwrap.extend(["--remount-ro".to_string(), "/".to_string()]);
    bwrap.extend(["--chdir".to_string(), root.clone()]);
    bwrap.push("--".to_string());
    // The wrapper script: the secret preamble first (fail closed), then the
    // environment filter and the allowlist, then the confinement exec. The
    // worker's own program and arguments arrive as the wrapper's positional
    // parameters, and stdin is never touched, so a streaming run keeps it.
    let keep: Vec<&str> = input
        .forwarded
        .iter()
        .map(|(name, _)| *name)
        .chain(input.secrets.iter().map(|(name, _)| *name))
        .collect();
    let exports = format!(
        "HOME=/tmp/home TMPDIR=/tmp CARGO_HOME={CARGO_HOME} RUSTUP_HOME={RUSTUP_HOME} GIT_OPTIONAL_LOCKS=0 GIT_CONFIG_NOSYSTEM=1 PATH={SANDBOX_PATH} CARGO_TARGET_DIR={} WSL_INTEROP=",
        quote_sgl(&format!("{root}/{}", input.target))
    );
    let script = format!(
        "{}{}; exec {} \"$@\"",
        secret_export_lines(input.secrets),
        wrapper_env_script(&keep.join(" "), &exports),
        bwrap
            .iter()
            .map(|arg| quote_sgl(arg))
            .collect::<Vec<_>>()
            .join(" ")
    );
    let mut argv: Vec<String> = Vec::new();
    wsl_wrapper_base(&mut argv, input.distro, &script);
    argv.push(program_path(input.program)?);
    for arg in input.args {
        argv.push(arg.clone());
    }
    // The plan records the same allowlist the wrapper exports.
    plan.env.insert("HOME".to_string(), "/tmp/home".to_string());
    plan.env.insert("TMPDIR".to_string(), "/tmp".to_string());
    plan.env
        .insert("CARGO_HOME".to_string(), CARGO_HOME.to_string());
    plan.env
        .insert("RUSTUP_HOME".to_string(), RUSTUP_HOME.to_string());
    plan.env
        .insert("GIT_OPTIONAL_LOCKS".to_string(), "0".to_string());
    plan.env
        .insert("GIT_CONFIG_NOSYSTEM".to_string(), "1".to_string());
    plan.env
        .insert("PATH".to_string(), SANDBOX_PATH.to_string());
    plan.env.insert(
        "CARGO_TARGET_DIR".to_string(),
        format!("{root}/{}", input.target),
    );
    plan.env.insert("WSL_INTEROP".to_string(), String::new());
    for (name, value) in input.forwarded.iter().chain(input.secrets.iter()) {
        plan.env.insert(name.to_string(), value.to_string());
    }
    Ok((argv, plan))
}

fn git_path(input: &ConfinedInput) -> PathBuf {
    input.root.join(".git")
}

/// Build the `wsl.exe` argv for one unconfined worker invocation: the
/// command runs directly in the distro with a cleared environment. Windows
/// PATH entries and the interop client stay out, so the run cannot escape
/// into Windows even without confinement.
pub(crate) fn unconfined_argv(input: &UnconfinedInput) -> Result<Vec<String>, String> {
    let root = to_wsl_path(input.root)?;
    check_secret_collisions(input.secrets, input.forwarded)?;
    let home = match input.home {
        Some(home) => match to_wsl_path(home) {
            Ok(translated) => translated,
            // A home outside any fixed drive has no WSL form; the run
            // gets the scratch home instead of a bogus Windows path.
            Err(_) => "/tmp".to_string(),
        },
        None => "/tmp".to_string(),
    };
    // The wrapper script: the secret preamble first (fail closed), then the
    // environment filter and the allowlist, then the exec. Forwarded values
    // and secret references ride the launcher's process environment; stdin is
    // never touched, so a streaming run keeps it.
    let keep: Vec<&str> = input
        .forwarded
        .iter()
        .map(|(name, _)| *name)
        .chain(input.secrets.iter().map(|(name, _)| *name))
        .collect();
    let exports = format!(
        "PATH={UNCONFINED_PATH} TMPDIR=/tmp HOME={} CARGO_TARGET_DIR={} WSL_INTEROP=",
        quote_sgl(&home),
        quote_sgl(&format!("{root}/{}", input.target))
    );
    let script = format!(
        "{}{}; exec \"$@\"",
        secret_export_lines(input.secrets),
        wrapper_env_script(&keep.join(" "), &exports)
    );
    let mut argv: Vec<String> = Vec::new();
    wsl_wrapper_base(&mut argv, input.distro, &script);
    argv.push(program_path(input.program)?);
    for arg in input.args {
        argv.push(arg.clone());
    }
    Ok(argv)
}

/// Exit codes of the distro-side probe script: 91 marks a kernel that is
/// not WSL2 (WSL1 lacks the namespace substrate), 92 marks a distro without
/// bash (the worker wrapper needs it), 90 marks a missing or broken
/// bubblewrap.
pub(crate) const PROBE_EXIT_NOT_WSL2: i32 = 91;
pub(crate) const PROBE_EXIT_NO_BASH: i32 = 92;
pub(crate) const PROBE_EXIT_NO_BWRAP: i32 = 90;

/// The distro-side probe script: the kernel must be genuinely WSL2 — a
/// registered distro on WSL1 does not count — bash and bubblewrap must
/// exist, and bubblewrap must start a confined `/usr/bin/true`. The probe
/// mounts mirror the worker layout: the read-only system mounts carry the
/// merged-usr loader chain (`/bin`, `/lib`, `/lib64`) and the loader cache,
/// so a distro whose `/usr/bin/*` binaries resolve their ELF interpreter
/// through `/lib64` still execs; a bubblewrap that cannot start a confined
/// run exits 90, reported as a confinement refusal instead of a surface
/// failure.
pub(crate) const PROBE_SCRIPT: &str = "grep -qiE 'wsl2|microsoft-standard' /proc/version || { echo 'this distro runs on WSL1, not WSL2' >&2; exit 91; }; command -v bash >/dev/null 2>&1 || { echo 'bash is not installed in this distro' >&2; exit 92; }; command -v bwrap >/dev/null 2>&1 || { echo 'bubblewrap is not installed in this distro' >&2; exit 90; }; bwrap --ro-bind-try /usr /usr --ro-bind-try /bin /bin --ro-bind-try /lib /lib --ro-bind-try /lib64 /lib64 --ro-bind-try /etc/ld.so.cache /etc/ld.so.cache --dev /dev --proc /proc --tmpfs /tmp -- /usr/bin/true || { echo 'bubblewrap could not start a confined run' >&2; exit 90; }";

#[cfg(windows)]
mod probe {
    use super::{
        Unavailable, PROBE_EXIT_NOT_WSL2, PROBE_EXIT_NO_BASH, PROBE_EXIT_NO_BWRAP, PROBE_SCRIPT,
    };
    use std::sync::{Mutex, OnceLock};

    static CACHE: OnceLock<Mutex<Vec<(Option<String>, Result<(), Unavailable>)>>> = OnceLock::new();

    /// Probe the selected distro once per process: it must start, and
    /// bubblewrap inside it must be able to confine a run.
    pub fn probe(distro: Option<&str>) -> Result<(), Unavailable> {
        let key = distro.map(str::to_string);
        let mut cache = CACHE
            .get_or_init(|| Mutex::new(Vec::new()))
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(cached) = cache.iter().find(|(name, _)| *name == key) {
            return cached.1.clone();
        }
        let result = run_probe(distro);
        cache.push((key, result.clone()));
        result
    }

    fn run_probe(distro: Option<&str>) -> Result<(), Unavailable> {
        let mut command = std::process::Command::new(wsl_program());
        if let Some(distro) = distro {
            command.arg("-d").arg(distro);
        }
        command
            .arg("--exec")
            .arg("/bin/sh")
            .arg("-c")
            .arg(PROBE_SCRIPT)
            .env_clear()
            .env("PATH", r"C:\Windows\System32;C:\Windows")
            .env("SystemRoot", r"C:\Windows");
        let output = match command.output() {
            Ok(output) => output,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(Unavailable::Surface(
                    "wsl.exe was not found: WSL2 is not installed".to_string(),
                ))
            }
            Err(err) => return Err(Unavailable::Surface(format!("wsl.exe failed: {err}"))),
        };
        // wsl.exe may emit UTF-16; drop the NUL bytes before decoding.
        let stderr: Vec<u8> = output
            .stderr
            .iter()
            .copied()
            .filter(|byte| *byte != 0)
            .collect();
        let stderr = String::from_utf8_lossy(&stderr).trim().to_string();
        match output.status.code() {
            Some(PROBE_EXIT_NO_BWRAP) => Err(Unavailable::Confinement(strip(&stderr))),
            Some(PROBE_EXIT_NO_BASH) => Err(Unavailable::Surface(if stderr.is_empty() {
                "the distro has no bash for the worker wrapper".to_string()
            } else {
                strip(&stderr)
            })),
            Some(PROBE_EXIT_NOT_WSL2) => Err(Unavailable::Surface(if stderr.is_empty() {
                "this distro does not run on WSL2".to_string()
            } else {
                strip(&stderr)
            })),
            Some(0) if output.status.success() => Ok(()),
            _ => Err(Unavailable::Surface(if stderr.is_empty() {
                "the distro could not start the probe".to_string()
            } else {
                format!("the distro could not run the probe: {stderr}")
            })),
        }
    }

    fn strip(text: &str) -> String {
        text.chars().take(500).collect()
    }

    static WSL: OnceLock<&'static str> = OnceLock::new();

    /// `wsl.exe` when it is on PATH, otherwise the bare name for CreateProcess
    /// to resolve. Resolved once per process; the full path is leaked so the
    /// result stays `'static`, mirroring the PowerShell resolver.
    fn wsl_program() -> &'static str {
        *WSL.get_or_init(|| {
            let path = std::env::var_os("PATH").unwrap_or_default();
            for dir in std::env::split_paths(&path) {
                let candidate = dir.join("wsl.exe");
                if candidate.is_file() {
                    if let Ok(full) = candidate.into_os_string().into_string() {
                        return Box::leak(full.into_boxed_str());
                    }
                }
            }
            "wsl.exe"
        })
    }

    /// Build the launcher process for one worker invocation: the resolved
    /// `wsl.exe` with a cleared environment carrying only the Windows
    /// bootstrap variables and the secret/forwarded pairs the caller
    /// supplies. The values ride the process environment — in memory,
    /// private to the tree — never an argv and never a file. Stdio matches
    /// the Linux confined spawn: stdin and stdout piped, stderr dropped so a
    /// failed confinement cannot deadlock a caller that never reads it; the
    /// wrapper never touches stdin, so a streaming run keeps it.
    pub fn command(argv: &[String], env: &[(String, String)]) -> std::process::Command {
        let mut command = std::process::Command::new(wsl_program());
        command.args(&argv[1..]);
        command.env_clear();
        let system_root = std::env::var_os("SystemRoot")
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| std::ffi::OsString::from(r"C:\Windows"));
        command.env("SystemRoot", &system_root);
        command.env(
            "PATH",
            format!(
                r"{}\System32;{}",
                system_root.to_string_lossy(),
                system_root.to_string_lossy()
            ),
        );
        command.envs(
            env.iter()
                .map(|(name, value)| (name.as_str(), value.as_str())),
        );
        command
    }
}

#[cfg(windows)]
pub use probe::{command, probe};

/// Explicitly disabling confinement does not make a missing distro usable.
#[cfg(windows)]
pub(crate) fn require_surface(distro: Option<&str>) -> Result<(), String> {
    match probe(distro) {
        Err(Unavailable::Surface(reason)) => Err(format!("WSL2 {reason}")),
        Ok(()) | Err(Unavailable::Confinement(_)) => Ok(()),
    }
}

/// Run one worker command through the project's WSL2 surface, for the
/// Windows-only integration test `tests/windows_wsl.rs`. Returns the
/// process output, the unconfined reason and the interruption reason.
#[cfg(windows)]
pub fn run_test_command(
    root: &Path,
    program: &str,
    args: &[&str],
    distro: Option<&str>,
    mode: crate::sandbox::Mode,
) -> Result<(std::process::Output, Option<String>, Option<&'static str>), String> {
    run_test_command_with(root, program, args, distro, mode, &[], None)
}

/// The general seam behind `run_test_command`: named secrets and an
/// optional cancellation token, so the native tests can exercise the
/// launcher-environment secret path and the stop path end to end.
#[cfg(windows)]
pub fn run_test_command_with(
    root: &Path,
    program: &str,
    args: &[&str],
    distro: Option<&str>,
    mode: crate::sandbox::Mode,
    secrets: &[(&str, &str)],
    cancellation: Option<&crate::subagents::Cancellation>,
) -> Result<(std::process::Output, Option<String>, Option<&'static str>), String> {
    let settings = crate::sandbox::ProjectSettings {
        sandbox: crate::sandbox::Policy {
            mode,
            wsl: Some(crate::sandbox::WslOptions {
                distro: distro.map(str::to_string),
            }),
            ..Default::default()
        },
        ..Default::default()
    };
    let sandbox = crate::sandbox::Sandbox {
        settings,
        ..Default::default()
    };
    let out =
        sandbox.run_interruptible(root, program, args, secrets, None, "target", cancellation)?;
    Ok((out.output, out.unconfined, out.interrupted))
}

/// A cancellation token for a test that must stop a run, plus the handle
/// that flips the stop flag. The signals type stays crate-private; the test
/// only needs `token()` and `stop()`.
#[cfg(windows)]
pub struct TestCancellation {
    token: crate::subagents::Cancellation,
    signals: std::sync::Arc<crate::sessions::SessionSignals>,
}

#[cfg(windows)]
impl TestCancellation {
    /// A fresh detached token that starts not stopped.
    pub fn new() -> Self {
        let signals = std::sync::Arc::new(crate::sessions::SessionSignals::default());
        Self {
            token: crate::subagents::Cancellation::detached_with(signals.clone()),
            signals,
        }
    }

    /// The token to hand to the run under test. Cloned tokens share the
    /// same stop flag.
    pub fn token(&self) -> crate::subagents::Cancellation {
        self.token.clone()
    }

    /// Flip the stop flag: the run's cancellation check observes it.
    pub fn stop(&self) {
        self.signals
            .stopped
            .store(true, std::sync::atomic::Ordering::Release);
    }
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;

    #[test]
    fn drive_paths_translate_to_mnt_mounts() {
        assert_eq!(
            wsl_path(r"C:\Users\dev\project").unwrap(),
            "/mnt/c/Users/dev/project"
        );
        assert_eq!(wsl_path(r"D:\a\b").unwrap(), "/mnt/d/a/b");
        // Forward slashes and the bare drive root translate too.
        assert_eq!(wsl_path("C:/").unwrap(), "/mnt/c");
        assert_eq!(
            wsl_path(r"C:\Program Files\x").unwrap(),
            "/mnt/c/Program Files/x"
        );
    }

    #[test]
    fn untranslatable_paths_are_refused() {
        assert!(wsl_path(r"\\server\share\dir").is_err());
        assert!(wsl_path("relative/dir").is_err());
        assert!(
            wsl_path(r"C:foo").is_err(),
            "drive-relative must be refused"
        );
        assert!(wsl_path("").is_err());
        assert!(wsl_path(r"1:\x").is_err(), "a digit is not a drive letter");
    }

    /// The verbatim local drive root the temp API hands out on Windows,
    /// `\\?\C:\Users\EntropyTest\AppData\Local\Temp\...`: the prefix is
    /// stripped and the drive root translates. UNC and device forms keep
    /// their own shape and are refused, and a verbatim drive-relative path
    /// stays refused.
    #[test]
    fn verbatim_local_drive_roots_translate_and_other_forms_refuse() {
        assert_eq!(
            wsl_path(r"\\?\C:\Users\EntropyTest\AppData\Local\Temp\scratch").unwrap(),
            "/mnt/c/Users/EntropyTest/AppData/Local/Temp/scratch"
        );
        assert_eq!(wsl_path(r"\\?\C:\").unwrap(), "/mnt/c");
        assert_eq!(wsl_path(r"\\?\d:\a\b").unwrap(), "/mnt/d/a/b");
        assert!(
            wsl_path(r"\\?\UNC\server\share\dir").is_err(),
            "a verbatim UNC path must be refused"
        );
        assert!(
            wsl_path(r"\\?\C:foo").is_err(),
            "a verbatim drive-relative path must be refused"
        );
        assert!(
            wsl_path(r"\\.\C:\x").is_err(),
            "a device path must be refused"
        );
        assert!(
            wsl_path(r"\\?\relative").is_err(),
            "a path without a drive must be refused"
        );
    }

    #[test]
    fn to_wsl_path_collapses_duplicate_separators() {
        assert_eq!(
            to_wsl_path(std::path::Path::new(r"C:\a\\b")).unwrap(),
            "/mnt/c/a/b"
        );
    }

    #[test]
    fn posix_mount_targets_pass_through_and_windows_targets_translate() {
        assert_eq!(mount_target("/mnt/data").unwrap(), "/mnt/data");
        assert_eq!(mount_target(r"D:\data").unwrap(), "/mnt/d/data");
        assert!(mount_target("relative").is_err());
    }

    /// A fixture that owns every borrowed slice a `ConfinedInput` needs, so
    /// tests can build inputs without dangling references to temporaries.
    /// Secret names and values are `'static` literals so `input()` can hand
    /// out a borrowed slice without a projection temporary.
    struct Fixture {
        distro: Option<String>,
        args: Vec<String>,
        writable: Vec<PathBuf>,
        secrets: Vec<(&'static str, &'static str)>,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                distro: None,
                args: vec!["-c".to_string(), "true".to_string()],
                writable: Vec::new(),
                secrets: Vec::new(),
            }
        }

        fn input<'a>(&'a self, root: &'a Path) -> ConfinedInput<'a> {
            ConfinedInput {
                distro: self.distro.as_deref(),
                root,
                program: "sh",
                args: &self.args,
                network: false,
                narrowing: None,
                writable_files: (!self.writable.is_empty()).then_some(self.writable.as_slice()),
                mounts: &[],
                secrets: &self.secrets,
                target: "target",
                forwarded: &[],
            }
        }
    }

    #[test]
    fn confined_argv_is_a_confined_bubblewrap_run_in_the_distro() {
        let root = Path::new(r"C:\ws\proj");
        let fixture = Fixture::new();
        let (argv, plan) = crate::wsl::confined_argv(&fixture.input(root)).unwrap();
        assert_eq!(argv[0], "wsl.exe");
        assert!(!argv.contains(&"-d".to_string()));
        // The launcher execs the bash wrapper; the confinement lives in the
        // script, every element single-quoted so no path can split it.
        assert_eq!(argv[1], "--exec");
        assert_eq!(argv[2], "/bin/bash");
        assert_eq!(argv[3], "-c");
        let script = &argv[4];
        for flag in [
            "'--unshare-all'",
            "'--unshare-user'",
            "'--disable-userns'",
            "'--die-with-parent'",
            "'--new-session'",
            "'--ro-bind-try' '/usr' '/usr'",
            // The merged-usr loader chain rides every confined run, so a
            // distro binary's ELF interpreter resolves inside the sandbox.
            "'--ro-bind-try' '/bin' '/bin'",
            "'--ro-bind-try' '/lib' '/lib'",
            "'--ro-bind-try' '/lib64' '/lib64'",
            "'--ro-bind-try' '/etc/ld.so.cache' '/etc/ld.so.cache'",
            "'--bind' '/mnt/c/ws/proj' '/mnt/c/ws/proj'",
            "'--chdir' '/mnt/c/ws/proj'",
            "export HOME=/tmp/home",
            "WSL_INTEROP=",
        ] {
            assert!(script.contains(flag), "script lacks {flag}: {script}");
        }
        assert!(script.contains("exec 'bwrap'"), "no confinement exec");
        assert!(
            script.contains("\"$@\""),
            "worker args pass-through missing"
        );
        // The writable root is the workspace, and the environment allowlist
        // carries no Windows PATH entry and an empty WSL_INTEROP.
        assert!(plan.writable.contains(&(
            PathBuf::from("/mnt/c/ws/proj"),
            PathBuf::from("/mnt/c/ws/proj")
        )));
        assert_eq!(
            plan.env.get("PATH").unwrap(),
            "/tmp/cargo/bin:/usr/bin:/bin"
        );
        assert_eq!(plan.env.get("WSL_INTEROP").unwrap(), "");
        assert!(!plan.env.get("PATH").unwrap().contains("Windows"));
    }

    #[test]
    fn a_selected_distro_is_passed_to_wsl() {
        let mut fixture = Fixture::new();
        fixture.distro = Some("Ubuntu-24.04".to_string());
        let (argv, _) =
            crate::wsl::confined_argv(&fixture.input(Path::new(r"C:\ws\proj"))).unwrap();
        let position = argv
            .iter()
            .position(|arg| arg == "-d")
            .expect("the distro flag is present");
        assert_eq!(argv[position + 1], "Ubuntu-24.04");
    }

    #[test]
    fn the_workspace_is_read_only_when_carve_outs_apply() {
        let root = Path::new(r"C:\ws\proj");
        let mut fixture = Fixture::new();
        fixture.writable.push(root.join("src/main.rs"));
        let (argv, plan) = crate::wsl::confined_argv(&fixture.input(root)).unwrap();
        let script = &argv[4];
        assert!(script.contains("'--ro-bind' '/mnt/c/ws/proj' '/mnt/c/ws/proj'"));
        assert!(
            script.contains("'--bind' '/mnt/c/ws/proj/src/main.rs' '/mnt/c/ws/proj/src/main.rs'")
        );
        assert!(!plan.writable.contains(&(
            PathBuf::from("/mnt/c/ws/proj"),
            PathBuf::from("/mnt/c/ws/proj")
        )));
    }

    #[test]
    fn reserved_and_interop_secret_names_are_refused() {
        let root = Path::new(r"C:\ws\proj");
        let mut fixture = Fixture::new();
        fixture.secrets.push(("PATH", "x"));
        assert!(crate::wsl::confined_argv(&fixture.input(root)).is_err());
        let mut fixture = Fixture::new();
        fixture.secrets.push(("WSL_INTEROP", "/run/WSL/1/interop"));
        assert!(crate::wsl::confined_argv(&fixture.input(root)).is_err());
    }

    #[test]
    fn unconfined_argv_clears_the_environment_and_blocks_interop() {
        let root = Path::new(r"C:\ws\proj");
        let args = vec!["-c".to_string(), "true".to_string()];
        let input = UnconfinedInput {
            distro: Some("Ubuntu-24.04"),
            root,
            program: "sh",
            args: &args,
            secrets: &[],
            home: Some(Path::new(r"C:\Users\dev")),
            forwarded: &[],
            target: "target",
        };
        let argv = crate::wsl::unconfined_argv(&input).unwrap();
        assert_eq!(argv[0], "wsl.exe");
        assert_eq!(argv[1], "-d");
        assert_eq!(argv[2], "Ubuntu-24.04");
        assert_eq!(argv[3], "--exec");
        assert_eq!(argv[4], "/bin/bash");
        assert_eq!(argv[5], "-c");
        let script = &argv[6];
        assert!(script.contains("PATH=/usr/bin:/bin"));
        assert!(script.contains("HOME='/mnt/c/Users/dev'"));
        assert!(script.contains("CARGO_TARGET_DIR='/mnt/c/ws/proj/target'"));
        assert!(script.contains("WSL_INTEROP="));
        assert!(script.contains("exec \"$@\""));
        let joined = argv.join(" ");
        assert!(joined.contains("sh -c true"));
        assert!(
            !joined.contains("Windows"),
            "no Windows PATH leak: {argv:?}"
        );
    }

    /// The sentinel: no secret value may appear in any argv element of
    /// either WSL path. Values travel only in the launcher's process
    /// environment; the wrapper script carries reference names, never
    /// values.
    #[test]
    fn secret_values_never_appear_in_wsl_argv() {
        let root = Path::new(r"C:\ws\proj");
        let mut fixture = Fixture::new();
        fixture.secrets.push(("TOKEN", "s3cret-value"));
        let (argv, plan) = crate::wsl::confined_argv(&fixture.input(root)).unwrap();
        for element in &argv {
            assert!(
                !element.contains("s3cret-value"),
                "secret value leaked into argv: {element:?}"
            );
        }
        let script = &argv[4];
        // The fail-closed preamble and the reference export are present;
        // the reference is dropped by the keep filter.
        assert!(script.contains("test \"${ENTROPY_WSL_SECRET_0+x}\""));
        assert!(script.contains("export TOKEN=\"$ENTROPY_WSL_SECRET_0\""));
        assert!(script.contains("case \" TOKEN \" in"));
        // The plan still records the effective confinement, secrets included.
        assert_eq!(plan.env.get("TOKEN").unwrap(), "s3cret-value");
        // A secret colliding with a forwarded variable refuses.
        let mut collide = Fixture::new();
        collide.secrets.push(("LANG", "v"));
        let input = ConfinedInput {
            forwarded: &[("LANG", "C")],
            ..collide.input(root)
        };
        assert!(crate::wsl::confined_argv(&input).is_err());
    }

    #[test]
    fn unconfined_secrets_travel_in_the_launcher_environment() {
        let root = Path::new(r"C:\ws\proj");
        let args = vec!["-c".to_string(), "true".to_string()];
        let secrets = [("TOKEN", "s3cret-value")];
        let input = UnconfinedInput {
            distro: None,
            root,
            program: "sh",
            args: &args,
            secrets: &secrets,
            home: None,
            forwarded: &[],
            target: "target",
        };
        let argv = crate::wsl::unconfined_argv(&input).unwrap();
        for element in &argv {
            assert!(
                !element.contains("s3cret-value"),
                "secret value leaked into argv: {element:?}"
            );
        }
        let script = &argv[4];
        assert!(script.contains("test \"${ENTROPY_WSL_SECRET_0+x}\""));
        assert!(script.contains("export TOKEN=\"$ENTROPY_WSL_SECRET_0\""));
        // No staging file of any kind: no temp path, no mktemp, no fd handoff.
        assert!(!script.contains("mktemp"));
        assert!(!script.contains("entropy-wsl-env-"));
        assert!(!script.contains("exec 9<"));
    }

    #[test]
    fn launcher_env_lists_transport_refs_and_forwarded_one_way() {
        let secrets = [("TOKEN", "v1"), ("OTHER", "v2")];
        let forwarded = [("LANG", "C.UTF-8")];
        let env = crate::wsl::launcher_env(&secrets, &forwarded);
        // WSLENV gates the Win32 → WSL import: it must list every positional
        // reference in transport order plus every forwarded name, each with
        // the one-way /u flag (included only when running WSL from Win32),
        // colon-joined, and no /p (path translation would mangle values)
        // and no /w (upward propagation).
        let wslenv = env
            .iter()
            .find(|(name, _)| name == "WSLENV")
            .map(|(_, value)| value.clone())
            .expect("WSLENV must be set whenever a variable rides");
        assert_eq!(
            wslenv,
            "ENTROPY_WSL_SECRET_0/u:ENTROPY_WSL_SECRET_1/u:LANG/u"
        );
        assert!(!wslenv.contains("/p"), "no path translation");
        assert!(!wslenv.contains("/w"), "no upward propagation");
        // The values ride too, and only the transport names: no secret real
        // name may appear in the launcher environment.
        assert!(env.contains(&(crate::wsl::secret_ref_name(0), "v1".to_string())));
        assert!(env.contains(&(crate::wsl::secret_ref_name(1), "v2".to_string())));
        assert!(env.contains(&("LANG".to_string(), "C.UTF-8".to_string())));
        assert!(!env
            .iter()
            .any(|(name, _)| name == "TOKEN" || name == "OTHER"));
        // A run with nothing to transport sets no WSLENV at all.
        assert!(crate::wsl::launcher_env(&[], &[]).is_empty());
        // Forwarded-only and secrets-only transports still get a WSLENV.
        let forwarded_only = crate::wsl::launcher_env(&[], &[("TERM", "xterm")]);
        assert!(forwarded_only
            .iter()
            .any(|(name, value)| name == "WSLENV" && value == "TERM/u"));
        let secrets_only = crate::wsl::launcher_env(&[("TOKEN", "v1")], &[]);
        assert!(secrets_only
            .iter()
            .any(|(name, value)| name == "WSLENV" && value == "ENTROPY_WSL_SECRET_0/u"));
    }

    #[test]
    fn collision_rules_are_case_insensitive_on_the_win32_side() {
        // The Win32 environment is case-insensitive: a secret that differs
        // from a transport reference only in case could make the reference
        // resolve to the secret value (or shadow a forwarded name), so the
        // transport refuses instead of guessing.
        assert!(
            super::check_secret_collisions(&[("entropy_wsl_secret_0", "v")], &[]).is_err(),
            "lowercase ref variant must refuse"
        );
        assert!(
            super::check_secret_collisions(&[("ENTROPY_WSL_SECRET_1", "v")], &[]).is_err(),
            "exact ref name must refuse"
        );
        assert!(
            super::check_secret_collisions(&[("lang", "v")], &[("LANG", "C.UTF-8")]).is_err(),
            "case-variant of a forwarded name must refuse"
        );
        assert!(
            super::check_secret_collisions(&[("TOKEN", "v1"), ("token", "v2")], &[]).is_err(),
            "two secrets differing only in case must refuse"
        );
        // Distinct names stay admissible.
        assert!(super::check_secret_collisions(
            &[("TOKEN", "v1"), ("LANGX", "v2")],
            &[("LANG", "C.UTF-8")]
        )
        .is_ok());
    }

    #[test]
    fn secret_env_naming_and_validation() {
        // The transport references are positional and unique.
        let env = crate::wsl::secret_env(&[("A", "v1"), ("B", "v2")]);
        assert_eq!(env[0].0, "ENTROPY_WSL_SECRET_0");
        assert_eq!(env[1].0, "ENTROPY_WSL_SECRET_1");
        assert_eq!(env[0].1, "v1");
        assert_eq!(env[1].1, "v2");
        assert!(crate::wsl::secret_env(&[]).is_empty());
        // Validation: transport prefix, session variables, reserved names and
        // NUL bytes refuse; newlines are fine now (values ride the process
        // environment, not a line-based reader).
        assert!(super::check_secret("ENTROPY_WSL_SECRET_0", "v").is_err());
        assert!(super::check_secret("WSL_DISTRO_NAME", "v").is_err());
        assert!(super::check_secret("GIT_OPTIONAL_LOCKS", "v").is_err());
        assert!(super::check_secret("PATH", "x").is_err());
        assert!(super::check_secret("TOKEN", "a\0b").is_err());
        assert!(super::check_secret("TOKEN", "a\nb").is_ok());
        assert!(super::check_secret("TOKEN", "plain").is_ok());
        // Single quotes in an embedded path stay literal.
        assert_eq!(quote_sgl("a'b"), "'a'\\''b'");
    }

    #[test]
    fn probe_script_verifies_real_wsl2_and_bash_before_bubblewrap() {
        assert!(PROBE_SCRIPT.contains("/proc/version"), "no kernel check");
        assert!(
            PROBE_SCRIPT.contains("wsl2|microsoft-standard"),
            "no WSL2 marker match"
        );
        assert!(PROBE_SCRIPT.contains(&format!("exit {PROBE_EXIT_NOT_WSL2}")));
        assert!(PROBE_SCRIPT.contains(&format!("exit {PROBE_EXIT_NO_BASH}")));
        assert!(PROBE_SCRIPT.contains(&format!("exit {PROBE_EXIT_NO_BWRAP}")));
        assert!(PROBE_SCRIPT.contains("command -v bash"), "no bash check");
        assert!(
            PROBE_SCRIPT.contains("bwrap --ro-bind-try /usr /usr"),
            "no confinement probe"
        );
        // The merged-usr loader chain must ride the probe: a distro whose
        // binaries resolve their interpreter through /lib64 refuses to exec
        // otherwise, and that failure maps to exit 90 (confinement), not a
        // surface error.
        for mount in ["/bin", "/lib", "/lib64", "/etc/ld.so.cache"] {
            assert!(
                PROBE_SCRIPT.contains(&format!("--ro-bind-try {mount} {mount}")),
                "the probe lacks the loader mount {mount}"
            );
        }
        assert!(
            PROBE_SCRIPT.contains("could not start a confined run")
                && PROBE_SCRIPT.ends_with(&format!("exit {PROBE_EXIT_NO_BWRAP}; }}"))
                && PROBE_SCRIPT.contains("-- /usr/bin/true ||"),
            "a broken confinement must exit {PROBE_EXIT_NO_BWRAP}, not leak its exit code"
        );
    }
}
