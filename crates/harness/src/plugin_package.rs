//! Snapshot a package without executing it in the controller's environment.

use crate::browser_proxy::{Destinations, Proxy};
use crate::plugin_api::{
    PluginError, PluginManifest, PluginRecord, PluginRegistration, PluginStore,
};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::cell::RefCell;
use std::fs::{self, File};
use std::io::Read;
use std::net::{SocketAddr, ToSocketAddrs};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub(crate) const ARTIFACT_LIMIT: usize = 32 * 1024 * 1024;
const TEXT_LIMIT: usize = 256 * 1024;
const BUILD_TIMEOUT: Duration = Duration::from_secs(90);
const WIT: &str = include_str!("../../../sdk/plugin-wit/entropy.wit");

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PluginRuntime {
    Lua,
    #[default]
    RustWasm,
    TsWasm,
    TsProcess,
    RustProcess,
}

impl PluginRuntime {
    pub(crate) fn is_process(self) -> bool {
        matches!(self, Self::TsProcess | Self::RustProcess)
    }

    fn is_ts(self) -> bool {
        matches!(self, Self::TsWasm | Self::TsProcess)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PackageInfo {
    pub runtime: PluginRuntime,
    pub revision: String,
    pub artifact_sha256: String,
    pub requested_capabilities: Vec<String>,
    pub panels: Vec<PluginPanel>,
    #[serde(default)]
    pub registrations: Vec<PluginRegistration>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginPanel {
    pub id: String,
    pub kind: PanelKind,
    pub title: String,
    pub html: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PanelKind {
    View,
    Card,
}

#[derive(Deserialize)]
struct Manifest {
    #[serde(flatten)]
    manifest: PluginManifest,
    #[serde(default)]
    runtime: PluginRuntime,
    entry: String,
    #[serde(default)]
    panels: Vec<PanelSource>,
}

#[derive(Deserialize)]
struct PanelSource {
    id: String,
    kind: PanelKind,
    title: String,
    path: String,
}

pub(crate) fn validate_capabilities(caps: &[String]) -> Result<(), PluginError> {
    let known = [
        "hooks:observe",
        "hooks:control",
        "storage",
        "tools",
        "commands",
        "http:fetch",
        "ui:panels",
    ];
    if caps.iter().any(|cap| !known.contains(&cap.as_str())) {
        return Err(invalid("unknown capability"));
    }
    Ok(())
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub(crate) fn install(
    store: &PluginStore,
    local: Option<&str>,
    git: Option<&str>,
) -> Result<PluginRecord, PluginError> {
    static INSTALL: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _install = INSTALL.lock().map_err(io_error)?;
    let scratch = Scratch::new()?;
    let root = match (local, git) {
        (Some(path), None) if Path::new(path).is_absolute() => {
            let path = Path::new(path).canonicalize().map_err(io_error)?;
            if !path.is_dir() || path == Path::new("/") {
                return Err(invalid("package path must be a directory"));
            }
            path
        }
        (None, Some(url)) => clone_package(url, &scratch.0)?,
        _ => return Err(invalid("provide one absolute local path or Git URL")),
    };
    let ReviewedManifest {
        manifest,
        runtime,
        entry,
        panels,
    } = review_manifest(&root)?;
    let bytes = if runtime.is_ts() {
        let _ = entry_path(&root, &entry)?;
        let output = scratch.0.join("output");
        fs::create_dir(&output).map_err(io_error)?;
        build_ts(&root, &entry, &output, runtime)?
    } else {
        read(&root, &entry, ARTIFACT_LIMIT)?
    };
    if bytes.is_empty() {
        return Err(invalid("empty plugin entry"));
    }
    if runtime == PluginRuntime::RustProcess && !bytes.starts_with(b"\x7fELF") {
        return Err(invalid("rust-process entry must be a Linux ELF executable"));
    }
    let artifact_sha256 = crate::types::revision_of(&bytes);
    if matches!(runtime, PluginRuntime::RustWasm | PluginRuntime::TsWasm) {
        crate::plugin_runtime::validate_wasm(&artifact_sha256, &bytes)?;
    }
    let source = if runtime == PluginRuntime::Lua {
        utf8(bytes)?
    } else {
        base64::engine::general_purpose::STANDARD.encode(bytes)
    };
    // A random revision also invalidates approval on an identical reinstall.
    let package = PackageInfo {
        runtime,
        revision: uuid::Uuid::new_v4().to_string(),
        artifact_sha256,
        requested_capabilities: manifest.capabilities.clone(),
        panels,
        registrations: Vec::new(),
    };
    store.propose(&manifest, &source, &json!({}), Some(package))
}

/// A package manifest and its declared files, reviewed without running or
/// building anything. Shared by the install path and the agent-proposed
/// staging path so both apply the same rules.
struct ReviewedManifest {
    manifest: PluginManifest,
    runtime: PluginRuntime,
    entry: String,
    panels: Vec<PluginPanel>,
}

/// Read and validate one package manifest exactly as the install path does:
/// id, name and version rules, known capabilities, the panel rules and the
/// panel files. No entry byte is read and no code runs.
fn review_manifest(root: &Path) -> Result<ReviewedManifest, PluginError> {
    let manifest_bytes = read(root, "manifest.json", TEXT_LIMIT)?;
    let Manifest {
        manifest,
        runtime,
        entry,
        panels,
    } = serde_json::from_slice(&manifest_bytes)
        .map_err(|err| invalid(format!("manifest.json: {err}")))?;
    if !valid_id(&manifest.id) || manifest.name.len() > 160 || manifest.version.len() > 80 {
        return Err(invalid("invalid plugin id, name or version"));
    }
    validate_capabilities(&manifest.capabilities)?;
    if (!panels.is_empty() || manifest.capabilities.iter().any(|cap| cap == "ui:panels"))
        && (!runtime.is_ts() || !manifest.capabilities.iter().any(|cap| cap == "ui:panels"))
    {
        return Err(invalid(
            "only JS/TS packages may request and declare UI panels",
        ));
    }
    if panels.len() > 16 {
        return Err(invalid("a plugin can declare at most 16 panels"));
    }
    let mut declared = std::collections::HashSet::new();
    let panels = panels
        .into_iter()
        .map(|p| {
            if !valid_id(&p.id)
                || !declared.insert(p.id.clone())
                || p.title.trim().is_empty()
                || p.title.len() > 160
            {
                return Err(invalid("invalid or duplicate panel id or title"));
            }
            Ok(PluginPanel {
                id: p.id,
                kind: p.kind,
                title: p.title,
                html: utf8(read(&root, &p.path, TEXT_LIMIT)?)?,
            })
        })
        .collect::<Result<Vec<_>, PluginError>>()?;
    Ok(ReviewedManifest {
        manifest,
        runtime,
        entry,
        panels,
    })
}

/// One reviewed package snapshot: the validated manifest and its artifact
/// bytes, read without building or running anything.
pub(crate) struct PackageReview {
    pub manifest: PluginManifest,
    pub runtime: PluginRuntime,
    /// The encoded artifact exactly as an installed package stores it.
    pub source: String,
    pub artifact_sha256: String,
    pub requested_capabilities: Vec<String>,
    pub panels: Vec<PluginPanel>,
}

/// Review one package directory without a build stage: the manifest rules
/// and the panel files exactly as the install path validates them, and the
/// entry bytes read as-is. A TypeScript package is refused — its artifact
/// exists only after a build, and a staged record must stay enable-able
/// through the existing operator lifecycle.
pub(crate) fn review_package(root: &Path) -> Result<PackageReview, PluginError> {
    let ReviewedManifest {
        manifest,
        runtime,
        entry,
        panels,
    } = review_manifest(root)?;
    if manifest.name.trim().is_empty() || manifest.version.trim().is_empty() {
        return Err(invalid("plugin id and name are required"));
    }
    if runtime.is_ts() {
        return Err(invalid(
            "a TypeScript package needs a build that a proposal never runs; \
             an operator installs it through the plugin install route",
        ));
    }
    let bytes = read(root, &entry, ARTIFACT_LIMIT)?;
    if bytes.is_empty() {
        return Err(invalid("empty plugin entry"));
    }
    if runtime == PluginRuntime::RustProcess && !bytes.starts_with(b"\x7fELF") {
        return Err(invalid("rust-process entry must be a Linux ELF executable"));
    }
    let artifact_sha256 = crate::types::revision_of(&bytes);
    if runtime == PluginRuntime::RustWasm {
        crate::plugin_runtime::validate_wasm(&artifact_sha256, &bytes)?;
    }
    let source = if runtime == PluginRuntime::Lua {
        utf8(bytes)?
    } else {
        base64::engine::general_purpose::STANDARD.encode(bytes)
    };
    let requested_capabilities = manifest.capabilities.clone();
    Ok(PackageReview {
        manifest,
        runtime,
        source,
        artifact_sha256,
        requested_capabilities,
        panels,
    })
}

/// A plugin error as a plain message: the invalid-package text stays intact.
pub(crate) fn error_message(err: PluginError) -> String {
    match err {
        PluginError::Invalid(message) => message,
        other => other.to_string(),
    }
}

pub(crate) fn validate_git_url(url: &str) -> Result<(), PluginError> {
    parse_git_url(url, false).map(|_| ())
}

/// A validated Git URL. Git gets `url`, which is built again from the parsed
/// parts, and never the text that the caller sent.
pub(crate) struct GitUrl {
    url: String,
    /// The host and port of an SSH URL.
    ssh: Option<(String, u16)>,
}

/// The one reading of a Git URL for import and clone. Git decodes and splits a
/// URL in its own way, so each form that two readers could take differently is
/// refused. `allow_http` admits the plain http form of an import.
pub(crate) fn parse_git_url(url: &str, allow_http: bool) -> Result<GitUrl, PluginError> {
    let bad = || invalid("invalid Git URL");
    if url.len() > 2048
        || url
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '\\')
    {
        return Err(bad());
    }
    let web = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://").filter(|_| allow_http));
    if let Some(rest) = web {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        if authority.contains(['%', '@']) {
            return Err(bad());
        }
        let checked = crate::browser_proxy::parse_web_url(url).map_err(invalid)?;
        if checked.fragment().is_some() || checked.query().is_some() || checked.path() == "/" {
            return Err(invalid("A Git URL must name a repository"));
        }
        return Ok(GitUrl {
            url: checked.into(),
            ssh: None,
        });
    }
    crate::git_projects::validate_ssh_url(url).map_err(|err| invalid(err.to_string()))?;
    if url.contains('%') || url.matches('@').count() > 1 {
        return Err(bad());
    }
    let name = |text: &str| {
        !text.is_empty()
            && !text.starts_with('-')
            && text
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    };
    if let Some(rest) = url.strip_prefix("git@") {
        let (host, path) = rest.split_once(':').ok_or_else(bad)?;
        if !name(host) || path.is_empty() || path.starts_with('-') {
            return Err(bad());
        }
        return Ok(GitUrl {
            url: format!("git@{host}:{path}"),
            ssh: Some((host.into(), 22)),
        });
    }
    let rest = url.strip_prefix("ssh://").ok_or_else(bad)?;
    let (authority, path) = rest.split_once('/').ok_or_else(bad)?;
    let (user, address) = match authority.split_once('@') {
        Some((user, address)) => (Some(user), address),
        None => (None, authority),
    };
    // The port follows the last colon outside an IPv6 literal.
    let (host, port) = match address.rsplit_once(':') {
        Some((host, port)) if !port.contains(']') => (host, Some(port)),
        _ => (address, None),
    };
    let literal = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'));
    let host_ok = literal.map_or_else(
        || name(host),
        |literal| literal.parse::<std::net::Ipv6Addr>().is_ok(),
    );
    let port = match port {
        Some(port) if port.bytes().all(|b| b.is_ascii_digit()) => Some(
            port.parse::<u16>()
                .ok()
                .filter(|p| *p != 0)
                .ok_or_else(bad)?,
        ),
        Some(_) => return Err(bad()),
        None => None,
    };
    if !host_ok || user.is_some_and(|user| !name(user)) || path.is_empty() {
        return Err(bad());
    }
    let user = user.map(|user| format!("{user}@")).unwrap_or_default();
    let explicit = port.map(|port| format!(":{port}")).unwrap_or_default();
    Ok(GitUrl {
        url: format!("ssh://{user}{host}{explicit}/{path}"),
        ssh: Some((host.into(), port.unwrap_or(22))),
    })
}

/// Resolve an SSH host one time, apply the destination rules to each address
/// and return the one that SSH must connect to.
fn checked_address(
    destinations: &Destinations,
    host: &str,
    port: u16,
) -> Result<SocketAddr, PluginError> {
    let endpoint =
        crate::browser_proxy::parse_web_url(&format!("http://{host}:{port}/")).map_err(invalid)?;
    let key = crate::browser_proxy::authority(&endpoint);
    let allowed = destinations
        .allowlist
        .iter()
        .any(|entry| entry.eq_ignore_ascii_case(&key));
    let name = host.trim_start_matches('[').trim_end_matches(']');
    let addresses: Vec<_> = (name, port)
        .to_socket_addrs()
        .map_err(|_| invalid(format!("could not resolve {key}")))?
        .collect();
    for address in &addresses {
        // An allowed name allows the addresses that it has now.
        let mut rules = destinations.clone();
        if allowed {
            rules.allowlist.push(address.to_string());
        }
        rules
            .check_url(&format!("http://{address}/"))
            .map_err(invalid)?;
    }
    addresses
        .first()
        .copied()
        .ok_or_else(|| invalid(format!("could not resolve {key}")))
}

/// The SSH command that connects to `address` and checks the host key of
/// `host`. Command line options win over the SSH configuration file. `host`
/// comes from `parse_git_url`, so it is safe inside the quotes.
fn pinned_ssh(host: &str, address: SocketAddr) -> String {
    let host = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    let port = address.port();
    // The form that known_hosts uses for this host and port.
    let alias = if port == 22 {
        host
    } else {
        format!("[{host}]:{port}")
    };
    format!(
        "'{}' -o HostName={} -o 'HostKeyAlias={alias}' -o Port={port} -o ProxyCommand=none -o ControlPath=none",
        ssh_program(),
        address.ip()
    )
}

#[cfg(test)]
thread_local! {
    static SSH_PROGRAM: RefCell<Option<String>> = const { RefCell::new(None) };
}

fn ssh_program() -> String {
    #[cfg(test)]
    if let Some(program) = SSH_PROGRAM.with_borrow(Clone::clone) {
        return program;
    }
    "/usr/bin/ssh".into()
}

/// The hardened Git environment every controller fetch and clone runs in:
/// no ambient configuration, no prompts, and no protocol beyond `allow`.
/// Git runs without a shell.
fn hardened_git(allow: &str) -> Command {
    let mut command = Command::new("/usr/bin/git");
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ALLOW_PROTOCOL", allow)
        .env("GIT_SSH", ssh_program())
        .env("GIT_SSH_VARIANT", "ssh")
        .env("SSH_ASKPASS_REQUIRE", "never");
    if let Some(sock) = std::env::var_os("SSH_AUTH_SOCK") {
        command.env("SSH_AUTH_SOCK", sock);
    }
    command
}

pub(crate) fn clone_package(url: &str, work: &Path) -> Result<PathBuf, PluginError> {
    let GitUrl { url, .. } = parse_git_url(url, false)?;
    let root = work.join("checkout");
    let mut command = hardened_git("https:ssh");
    command
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "http.followRedirects=false",
            "clone",
            "--depth",
            "1",
            "--no-recurse-submodules",
            "--",
            &url,
        ])
        .arg(&root);
    run_build(command, "Git clone")?;
    Ok(root)
}

/// The largest checkout, with its Git data, that a pinned import may write.
const IMPORT_LIMIT: u64 = 64 * 1024 * 1024;

thread_local! {
    static EGRESS: RefCell<Destinations> = RefCell::default();
}

/// Run `work` with the destinations that its pinned Git fetches may reach.
/// Without this call a pinned fetch reaches public hosts only.
pub(crate) fn with_egress<T>(destinations: Destinations, work: impl FnOnce() -> T) -> T {
    struct Restore(Destinations);
    impl Drop for Restore {
        fn drop(&mut self) {
            EGRESS.set(std::mem::take(&mut self.0));
        }
    }
    let _restore = Restore(EGRESS.replace(destinations));
    work()
}

/// Fetch one pinned revision of a Git URL into `work`
/// without running any package code: init an empty checkout, fetch the
/// exact commit, and detach onto it. No hooks, no filters, no submodules
/// and no redirect following run here. The destination is checked before any
/// connection, and the checkout has a size limit. Returns the checkout root.
pub(crate) fn fetch_pinned(url: &str, revision: &str, work: &Path) -> Result<PathBuf, PluginError> {
    let GitUrl { url, ssh } = parse_git_url(url, true)?;
    let url = url.as_str();
    let destinations = EGRESS.with_borrow(Clone::clone);
    // Web transports go through the proxy, which applies the same rules to
    // each connection that it opens. SSH gets the one checked address.
    let (proxy, ssh_command) = match ssh {
        None => {
            destinations.check_url(url).map_err(invalid)?;
            (Some(Proxy::start(destinations).map_err(io_error)?), None)
        }
        Some((host, port)) => {
            let address = checked_address(&destinations, &host, port)?;
            (None, Some(pinned_ssh(&host, address)))
        }
    };
    fs::create_dir_all(work).map_err(io_error)?;
    // The import URL validation accepts the http form a local or test Git
    // server serves, so the transport allow list covers it as well.
    let mut init = hardened_git("https:ssh:http");
    init.current_dir(work)
        .args(["-c", "core.hooksPath=/dev/null", "init", "-q"]);
    run_build(init, "Git init")?;
    let mut fetch = hardened_git("https:ssh:http");
    fetch.current_dir(work).args([
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "http.followRedirects=false",
    ]);
    if let Some(proxy) = &proxy {
        fetch.args(["-c", &format!("http.proxy=http://{}", proxy.address())]);
    }
    fetch.args(["fetch", "--no-recurse-submodules"]);
    // A plain file server cannot serve a shallow fetch.
    if !url.starts_with("http://") {
        fetch.args(["--depth", "1"]);
    }
    fetch.args(["--", url, revision]);
    if let Some(command) = ssh_command {
        fetch.env("GIT_SSH_COMMAND", command);
    }
    run_bounded(fetch, "Git fetch", Some(work))?;
    let mut checkout = hardened_git("https:ssh:http");
    checkout.current_dir(work).args([
        "-c",
        "core.hooksPath=/dev/null",
        "checkout",
        "-q",
        "--detach",
        "FETCH_HEAD",
    ]);
    run_bounded(checkout, "Git checkout", Some(work))?;
    Ok(work.to_path_buf())
}

fn build_ts(
    root: &Path,
    entry: &str,
    output: &Path,
    runtime: PluginRuntime,
) -> Result<Vec<u8>, PluginError> {
    let mut command = crate::sandbox::plugin_command().map_err(invalid)?;
    command
        .args(["--proc", "/proc", "--remount-ro", "/proc"])
        .arg("--ro-bind")
        .arg(root)
        .arg("/package")
        .arg("--bind")
        .arg(output)
        .arg("/output")
        .args([
            "--chdir",
            "/package",
            "--setenv",
            "BUN_INSTALL_CACHE_DIR",
            "/tmp",
            "--",
            "/usr/bin/bun",
            "--no-env-file",
            "--no-install",
            "build",
            "--format=esm",
            "--outfile=/output/bundle.mjs",
            "--reject-unresolved",
        ]);
    if runtime == PluginRuntime::TsWasm {
        command.args(["--target=browser", "--external=entropy:plugin/sdk@1.0.0"]);
    } else {
        command.arg("--target=node");
    }
    command.arg(Path::new("/package").join(entry));
    run_build(command, "Bun build")?;
    if runtime == PluginRuntime::TsProcess {
        return read(output, "bundle.mjs", ARTIFACT_LIMIT);
    }
    // jco is operator-provisioned tooling; do not use npx or package scripts.
    let jco = std::env::var_os("ENTROPY_PLUGIN_JCO")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/usr/bin/jco"));
    if !jco.is_absolute() {
        return Err(invalid("ENTROPY_PLUGIN_JCO must be an absolute path"));
    }
    // Do not send an unbounded bundle into the componentizer.
    let _ = read(output, "bundle.mjs", ARTIFACT_LIMIT)?;
    fs::write(output.join("entropy.wit"), WIT).map_err(io_error)?;
    let mut command = Command::new(jco);
    // Wizer needs its temporary preopen outside the input directory.
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("TMPDIR", output.parent().unwrap_or(output))
        .current_dir(output)
        .args([
            "componentize",
            "bundle.mjs",
            "--wit",
            "entropy.wit",
            "--world-name",
            "plugin",
            "--disable",
            "all",
            "--out",
            "plugin.wasm",
        ]);
    run_build(
        command,
        "jco componentize (set ENTROPY_PLUGIN_JCO to a local jco)",
    )?;
    read(output, "plugin.wasm", ARTIFACT_LIMIT)
}

/// Disk use under `path`, counting each entry as at least one block.
fn tree_size(path: &Path) -> u64 {
    fs::read_dir(path)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| match entry.metadata() {
            Ok(meta) if meta.is_dir() => 4096 + tree_size(&entry.path()),
            Ok(meta) => meta.len().max(4096),
            Err(_) => 0,
        })
        .sum()
}

fn run_build(command: Command, label: &str) -> Result<(), PluginError> {
    run_bounded(command, label, None)
}

fn run_bounded(mut command: Command, label: &str, quota: Option<&Path>) -> Result<(), PluginError> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command
        .spawn()
        .map_err(|err| invalid(format!("{label}: {err}")))?;
    let deadline = Instant::now() + BUILD_TIMEOUT;
    let oversize = || quota.is_some_and(|root| tree_size(root) > IMPORT_LIMIT);
    let too_large = || invalid(format!("{label}: the source exceeds the import size limit"));
    let mut polls = 0u32;
    loop {
        polls = polls.wrapping_add(1);
        let over = polls % 10 == 0 && oversize();
        match child.try_wait() {
            Ok(Some(status)) if status.success() => {
                return if oversize() { Err(too_large()) } else { Ok(()) }
            }
            Ok(Some(status)) => return Err(invalid(format!("{label} failed ({status})"))),
            Ok(None) if !over && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20))
            }
            _ => {
                #[cfg(target_os = "linux")]
                // Kill helper processes too (Git may have started SSH).
                unsafe {
                    libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
                }
                let _ = child.kill();
                let _ = child.wait();
                return Err(if over {
                    too_large()
                } else {
                    invalid(format!("{label} timed out"))
                });
            }
        }
    }
}

fn entry_path(root: &Path, relative: &str) -> Result<PathBuf, PluginError> {
    let relative = Path::new(relative);
    if relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err(invalid("entry must be relative to the package"));
    }
    let path = root.join(relative).canonicalize().map_err(io_error)?;
    if !path.starts_with(root) || !path.is_file() {
        return Err(invalid("entry must be a file inside the package"));
    }
    Ok(path)
}

fn read(root: &Path, relative: &str, limit: usize) -> Result<Vec<u8>, PluginError> {
    let _path = entry_path(root, relative)?;
    #[cfg(target_os = "linux")]
    let file = {
        use rustix::fs::{openat2, Mode, OFlags, ResolveFlags};
        let dir = File::open(root).map_err(io_error)?;
        let fd = openat2(
            &dir,
            relative,
            OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::BENEATH | ResolveFlags::NO_MAGICLINKS | ResolveFlags::NO_XDEV,
        )
        .map_err(io_error)?;
        File::from(fd)
    };
    #[cfg(not(target_os = "linux"))]
    let file = File::open(_path).map_err(io_error)?;
    if !file.metadata().map_err(io_error)?.is_file() {
        return Err(invalid("entry must be a regular file"));
    }
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(io_error)?;
    if bytes.len() > limit {
        return Err(invalid(format!(
            "{relative} exceeds the package size limit"
        )));
    }
    Ok(bytes)
}

pub(crate) fn decode_artifact(record: &PluginRecord) -> Result<Vec<u8>, PluginError> {
    base64::engine::general_purpose::STANDARD
        .decode(&record.source)
        .map_err(io_error)
}

fn utf8(bytes: Vec<u8>) -> Result<String, PluginError> {
    String::from_utf8(bytes).map_err(|_| invalid("expected UTF-8 text"))
}

fn invalid(msg: impl Into<String>) -> PluginError {
    PluginError::Invalid(msg.into())
}

pub(crate) fn io_error(err: impl std::fmt::Display) -> PluginError {
    PluginError::Io(err.to_string())
}

pub(crate) struct Scratch(pub PathBuf);

impl Scratch {
    pub(crate) fn new() -> Result<Self, PluginError> {
        let root = crate::types::scratch_root();
        fs::create_dir_all(&root).map_err(io_error)?;
        let path = root.join(format!("plugin-{}", uuid::Uuid::new_v4()));
        let mut dir = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            dir.mode(0o700);
        }
        dir.create(&path).map_err(io_error)?;
        Ok(Self(path))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    /// Replace SSH on this thread with a program that records its arguments.
    struct FakeSsh(Scratch);

    impl FakeSsh {
        fn new() -> Self {
            use std::os::unix::fs::PermissionsExt;
            let dir = Scratch::new().unwrap();
            let program = dir.0.join("ssh");
            let log = dir.0.join("log");
            fs::write(
                &program,
                format!("#!/bin/sh\necho \"$@\" >> '{}'\nexit 1\n", log.display()),
            )
            .unwrap();
            fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
            SSH_PROGRAM.set(Some(program.to_str().unwrap().into()));
            Self(dir)
        }

        fn log(&self) -> String {
            fs::read_to_string(self.0 .0.join("log")).unwrap_or_default()
        }

        fn fetch(&self, url: &str, allow: &[&str]) -> String {
            let destinations = Destinations {
                allowlist: allow.iter().map(|entry| entry.to_string()).collect(),
                controller: None,
            };
            let work = self.0 .0.join(uuid::Uuid::new_v4().to_string());
            with_egress(destinations, || {
                fetch_pinned(url, &"a".repeat(40), &work)
                    .map(|_| ())
                    .map_err(error_message)
                    .unwrap_err()
            })
        }
    }

    impl Drop for FakeSsh {
        fn drop(&mut self) {
            SSH_PROGRAM.set(None);
        }
    }

    #[test]
    fn a_git_url_that_git_reads_differently_is_refused_without_a_connection() {
        let ssh = FakeSsh::new();
        // A public literal address, so that no name is looked up.
        for url in [
            "ssh://10.0.0.5%3A2222%2Fx@93.184.216.34/repo.git",
            "ssh://127.0.0.1%2Fx@93.184.216.34/repo.git",
            "ssh://git@93.184.216.34%2F/repo.git",
            "ssh://git@127.0.0.1@93.184.216.34/repo.git",
            "ssh://-oProxyCommand=x@93.184.216.34/repo.git",
            "ssh://git@-93.184.216.34/repo.git",
            "ssh://git@93.184.216.34\\@127.0.0.1/repo.git",
            "git@93.184.216.34:repo%2Egit",
            "git@93.184.216.34:a@127.0.0.1:repo.git",
            "https://93.184.216.34\\@127.0.0.1/repo.git",
            "https://%39%33.184.216.34/repo.git",
            "http://@93.184.216.34/repo.git",
        ] {
            assert!(validate_git_import(url).is_err(), "{url}");
            let error = ssh.fetch(url, &[]);
            assert!(error.contains("Git URL"), "{url}: {error}");
        }
        assert_eq!(ssh.log(), "");
    }

    fn validate_git_import(url: &str) -> Result<(), String> {
        crate::extension_source::validate_git_import_url(url)
    }

    #[test]
    fn ssh_connects_only_to_the_checked_address() {
        for (url, entry, alias) in [
            (
                "ssh://git@localhost:2222/repo.git",
                "localhost:2222",
                "HostKeyAlias=[localhost]:2222",
            ),
            (
                "git@localhost:repo.git",
                "localhost:22",
                "HostKeyAlias=localhost ",
            ),
        ] {
            let ssh = FakeSsh::new();
            assert!(ssh.fetch(url, &[]).contains("non-public"), "{url}");
            assert_eq!(ssh.log(), "");
            ssh.fetch(url, &[entry]);
            let log = ssh.log();
            assert!(
                log.contains("HostName=127.0.0.1 ") || log.contains("HostName=::1 "),
                "{url}: {log}"
            );
            assert!(log.contains(alias), "{url}: {log}");
            assert!(log.contains("ProxyCommand=none"), "{url}: {log}");
        }
    }
}
