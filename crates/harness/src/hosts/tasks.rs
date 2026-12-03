//! The typed runbook vocabulary. No template, model output, or caller-supplied
//! argv can become a remote command.

use super::{error, name_ok, ssh, Host, StepOutput};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Runbook {
    dry_run: Inspect,
    apply: Apply,
    health: Vec<Probe>,
    rollback: Rollback,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Inspect {
    AptUpgrade,
    ComposeUpdate { directory: String, service: String },
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Apply {
    AptUpgrade,
    ComposeRecreate,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Rollback {
    AptRestore,
    ComposeRestore,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Probe {
    Http {
        scheme: Scheme,
        port: u16,
        path: String,
    },
    Tcp {
        port: u16,
    },
    Systemd {
        unit: String,
    },
    Container {
        container: String,
    },
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Scheme {
    Http,
    Https,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct Package {
    package: String,
    from: String,
    to: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(super) enum Plan {
    Apt {
        installed_state: String,
        upgrades: Vec<Package>,
    },
    Compose {
        directory: String,
        service: String,
        config: String,
        container: String,
        image: String,
        current_id: String,
        current_digests: Vec<String>,
        candidate_digest: String,
        recreate: bool,
    },
}

impl Plan {
    pub(super) fn changes(&self) -> bool {
        match self {
            Self::Apt { upgrades, .. } => !upgrades.is_empty(),
            Self::Compose { recreate, .. } => *recreate,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Command {
    AptInstalled,
    AptSimulate,
    AptSimulatePins,
    AptApply,
    AptRestore,
    ComposeConfig,
    ComposeImage,
    ComposePs,
    ContainerImage,
    ImageDigests,
    RegistryDigest,
    ComposePull,
    ComposeRecreate,
    RestoreImage,
    SystemdHealth,
    ContainerHealth,
}

impl Command {
    pub(super) fn mutates(self) -> bool {
        matches!(
            self,
            Self::AptApply
                | Self::AptRestore
                | Self::ComposePull
                | Self::ComposeRecreate
                | Self::RestoreImage
        )
    }
}

#[derive(Clone, Copy)]
pub(super) enum Stage {
    DryRun,
    Apply,
    Health,
    Rollback,
}

fn token(value: &str, max: usize, extra: &str) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || extra.as_bytes().contains(&b))
}

impl Runbook {
    pub(crate) fn validate(&self) -> Result<(), String> {
        match (&self.dry_run, self.apply, self.rollback) {
            (Inspect::AptUpgrade, Apply::AptUpgrade, Rollback::AptRestore) => {}
            (Inspect::ComposeUpdate { directory, service }, Apply::ComposeRecreate, Rollback::ComposeRestore)
                if directory.starts_with('/') && directory.len() <= 256
                    && directory.split('/').skip(1).all(|part| token(part, 100, "_-."))
                    && name_ok(service) && !service.starts_with('-') => {}
            _ => return Err("Dry run, apply, and rollback must use matching typed operations and valid targets.".into()),
        }
        if self.health.is_empty() || self.health.len() > 4 {
            return Err("Configure one to four health probes in the runbook.".into());
        }
        for probe in &self.health {
            probe.validate()?;
        }
        Ok(())
    }

    pub(super) fn permits(&self, stage: Stage, cmd: Command) -> bool {
        use Command::*;
        match (stage, &self.dry_run) {
            (Stage::DryRun, Inspect::AptUpgrade) => {
                matches!(cmd, AptInstalled | AptSimulate | AptSimulatePins)
            }
            (Stage::DryRun, Inspect::ComposeUpdate { .. }) => matches!(
                cmd,
                ComposeConfig
                    | ComposeImage
                    | ComposePs
                    | ContainerImage
                    | ImageDigests
                    | RegistryDigest
            ),
            (Stage::Apply, Inspect::AptUpgrade) => cmd == AptApply,
            (Stage::Apply, Inspect::ComposeUpdate { .. }) => {
                matches!(cmd, ComposePull | ImageDigests | ComposeRecreate)
            }
            (Stage::Rollback, Inspect::AptUpgrade) => matches!(cmd, AptSimulatePins | AptRestore),
            (Stage::Rollback, Inspect::ComposeUpdate { .. }) => {
                matches!(cmd, RestoreImage | ComposeRecreate)
            }
            (Stage::Health, _) => self.health.iter().any(|probe| probe.command() == Some(cmd)),
        }
    }

    pub(super) fn inspect(&self, ssh: &mut Remote<'_>) -> Result<Plan, String> {
        match &self.dry_run {
            Inspect::AptUpgrade => {
                let installed = ssh.run(
                    Command::AptInstalled,
                    &["sha256sum", "/var/lib/dpkg/status"],
                )?;
                let installed_state = installed
                    .split_ascii_whitespace()
                    .next()
                    .filter(|hash| hex64(hash))
                    .ok_or("Invalid installed package fingerprint.")?
                    .to_owned();
                let simulation = ssh.run(
                    Command::AptSimulate,
                    &["apt-get", "-s", "--no-remove", "upgrade"],
                )?;
                let upgrades = apt_changes(&simulation)?;
                if !upgrades.is_empty() {
                    let pinned = apt_install(ssh, Command::AptSimulatePins, &upgrades, false)?;
                    if apt_changes(&pinned)? != upgrades {
                        return Err(
                            "The pinned APT operation would change a different package set.".into(),
                        );
                    }
                }
                Ok(Plan::Apt {
                    installed_state,
                    upgrades,
                })
            }
            Inspect::ComposeUpdate { directory, service } => {
                let config = compose(
                    ssh,
                    Command::ComposeConfig,
                    directory,
                    &["config", "--hash", service],
                )?;
                let config = config
                    .split_ascii_whitespace()
                    .last()
                    .filter(|s| hex64(s))
                    .ok_or("Invalid Compose service hash.")?
                    .to_owned();
                let image = compose(
                    ssh,
                    Command::ComposeImage,
                    directory,
                    &["config", "--images", service],
                )?;
                let image = exactly(&image, |s| token(s, 240, "._-:/@"))?;
                let container = compose(
                    ssh,
                    Command::ComposePs,
                    directory,
                    &["ps", "-q", "--", service],
                )?;
                let container = exactly(&container, |s| token(s, 64, ""))?;
                let current_id = ssh.run(
                    Command::ContainerImage,
                    &[
                        "docker",
                        "container",
                        "inspect",
                        "--format",
                        "{{.Image}}",
                        "--",
                        &container,
                    ],
                )?;
                let current_id = exactly(&current_id, digest)?;
                let current_digests = repo_digests(ssh, &current_id)?;
                let candidate = ssh.run(
                    Command::RegistryDigest,
                    &[
                        "docker",
                        "buildx",
                        "imagetools",
                        "inspect",
                        "--format",
                        "{{json .Manifest.Digest}}",
                        &image,
                    ],
                )?;
                let candidate_digest: String = serde_json::from_str(candidate.trim())
                    .map_err(|_| "Invalid registry image digest.")?;
                if !digest(&candidate_digest) {
                    return Err("Invalid registry image digest.".into());
                }
                let recreate = !has_digest(&current_digests, &candidate_digest);
                Ok(Plan::Compose {
                    directory: directory.clone(),
                    service: service.clone(),
                    config,
                    container,
                    image,
                    current_id,
                    current_digests,
                    candidate_digest,
                    recreate,
                })
            }
        }
    }

    pub(super) fn apply(&self, ssh: &mut Remote<'_>, plan: &Plan) -> Result<(), String> {
        match (self.apply, plan) {
            (Apply::AptUpgrade, Plan::Apt { upgrades, .. }) if !upgrades.is_empty() => {
                apt_install(ssh, Command::AptApply, upgrades, false).map(|_| ())
            }
            (
                Apply::ComposeRecreate,
                Plan::Compose {
                    directory,
                    service,
                    image,
                    candidate_digest,
                    recreate: true,
                    ..
                },
            ) => {
                compose(
                    ssh,
                    Command::ComposePull,
                    directory,
                    &["pull", "--", service],
                )?;
                if !has_digest(&repo_digests(ssh, image)?, candidate_digest) {
                    return Err("The image pulled does not match the approved digest. No container was recreated.".into());
                }
                recreate(ssh, directory, service)
            }
            (_, plan) if !plan.changes() => Ok(()),
            _ => Err("The approved plan does not match the runbook.".into()),
        }
    }

    pub(super) fn rollback(&self, ssh: &mut Remote<'_>, plan: &Plan) -> Result<(), String> {
        match (self.rollback, plan) {
            (Rollback::AptRestore, Plan::Apt { upgrades, .. }) if !upgrades.is_empty() => {
                let pinned = apt_install(ssh, Command::AptSimulatePins, upgrades, true)?;
                let changes = apt_changes(&pinned)?;
                if changes.len() != upgrades.len()
                    || changes.iter().zip(upgrades).any(|(from, to)| {
                        from.package != to.package || from.from != to.to || from.to != to.from
                    })
                {
                    return Err(
                        "APT would not restore the exact package versions from this run.".into(),
                    );
                }
                apt_install(ssh, Command::AptRestore, upgrades, true).map(|_| ())
            }
            (
                Rollback::ComposeRestore,
                Plan::Compose {
                    directory,
                    service,
                    image,
                    current_id,
                    recreate: true,
                    ..
                },
            ) => {
                ssh.run(
                    Command::RestoreImage,
                    &["docker", "image", "tag", current_id, image],
                )?;
                recreate(ssh, directory, service)
            }
            _ => Err("The run has no recorded changes to roll back.".into()),
        }
    }

    pub(super) fn validate_rollback_target(
        &self,
        approved: &Plan,
        current: &Plan,
    ) -> Result<(), String> {
        match (approved, current) {
            (Plan::Apt { .. }, Plan::Apt { .. }) => Ok(()),
            (
                Plan::Compose {
                    config,
                    image,
                    current_id,
                    candidate_digest,
                    ..
                },
                Plan::Compose {
                    config: fresh_config,
                    image: fresh_image,
                    current_id: fresh_id,
                    current_digests,
                    ..
                },
            ) if config == fresh_config
                && image == fresh_image
                && (current_id == fresh_id || has_digest(current_digests, candidate_digest)) =>
            {
                Ok(())
            }
            _ => Err("The target no longer matches the recorded rollback.".into()),
        }
    }

    pub(super) fn health(&self, ssh: &mut Remote<'_>, host: &Host) -> Result<(), String> {
        let mut failed = false;
        for probe in &self.health {
            let result = probe.check(ssh, host, true);
            ssh.evidence.push(StepOutput {
                action: "health probe".into(),
                ok: result.is_ok(),
                output: result.unwrap_or_else(|err| {
                    failed = true;
                    err
                }),
                truncated: false,
            });
        }
        if failed {
            Err("One or more health probes failed.".into())
        } else {
            Ok(())
        }
    }
}

fn apt_changes(simulation: &str) -> Result<Vec<Package>, String> {
    let mut upgrades = Vec::new();
    for line in simulation.lines() {
        if line.starts_with("Remv ") {
            return Err("The simulation would remove a package.".into());
        }
        let Some(line) = line.strip_prefix("Inst ") else {
            continue;
        };
        let (package, rest) = line
            .split_once(" [")
            .ok_or("Cannot plan an upgrade without an installed version.")?;
        let (from, rest) = rest
            .split_once("] (")
            .ok_or("Invalid APT simulation output.")?;
        let to = rest
            .split(|c: char| c.is_ascii_whitespace() || c == ')')
            .next()
            .unwrap_or("");
        if !token(package, 128, "-+.:") || !token(from, 128, "-+.:~") || !token(to, 128, "-+.:~") {
            return Err("Invalid package name or version in the APT plan.".into());
        }
        upgrades.push(Package {
            package: package.into(),
            from: from.into(),
            to: to.into(),
        });
    }
    if upgrades.len() > 128 {
        return Err("The APT plan exceeds 128 packages.".into());
    }
    upgrades.sort_by(|a, b| a.package.cmp(&b.package));
    if upgrades
        .windows(2)
        .any(|pair| pair[0].package == pair[1].package)
    {
        return Err("The APT plan contains a duplicate package.".into());
    }
    Ok(upgrades)
}

fn apt_install(
    ssh: &mut Remote<'_>,
    action: Command,
    packages: &[Package],
    restore: bool,
) -> Result<String, String> {
    let pins: Vec<_> = packages
        .iter()
        .map(|p| format!("{}={}", p.package, if restore { &p.from } else { &p.to }))
        .collect();
    let mut args = if action == Command::AptSimulatePins {
        vec!["apt-get", "-s"]
    } else {
        vec![
            "sudo",
            "-n",
            "env",
            "DEBIAN_FRONTEND=noninteractive",
            "apt-get",
            "-y",
        ]
    };
    args.extend(["--no-remove", "--no-install-recommends"]);
    if restore {
        args.push("--allow-downgrades");
    }
    args.extend(["install", "--"]);
    args.extend(pins.iter().map(String::as_str));
    ssh.run(action, &args)
}

fn compose(
    ssh: &mut Remote<'_>,
    action: Command,
    directory: &str,
    args: &[&str],
) -> Result<String, String> {
    let mut argv = vec!["docker", "compose", "--project-directory", directory];
    argv.extend_from_slice(args);
    ssh.run(action, &argv)
}

fn recreate(ssh: &mut Remote<'_>, directory: &str, service: &str) -> Result<(), String> {
    compose(
        ssh,
        Command::ComposeRecreate,
        directory,
        &[
            "up",
            "-d",
            "--no-deps",
            "--force-recreate",
            "--no-build",
            "--pull",
            "never",
            "--",
            service,
        ],
    )
    .map(|_| ())
}

fn exactly(text: &str, valid: impl FnOnce(&str) -> bool) -> Result<String, String> {
    let text = text.trim();
    if valid(text) {
        Ok(text.into())
    } else {
        Err("Unexpected SSH response from Docker.".into())
    }
}

fn hex64(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn digest(text: &str) -> bool {
    text.strip_prefix("sha256:").is_some_and(hex64)
}

fn repo_digests(ssh: &mut Remote<'_>, image: &str) -> Result<Vec<String>, String> {
    let text = ssh.run(
        Command::ImageDigests,
        &[
            "docker",
            "image",
            "inspect",
            "--format",
            "{{json .RepoDigests}}",
            "--",
            image,
        ],
    )?;
    let mut digests: Vec<String> = serde_json::from_str::<Option<_>>(text.trim())
        .map_err(|_| "Invalid local image digest list.")?
        .unwrap_or_default();
    if digests.iter().any(|d| {
        !d.rsplit_once('@')
            .is_some_and(|(name, hash)| token(name, 240, "_.-:/") && digest(hash))
    }) {
        return Err("Invalid local image digest.".into());
    }
    digests.sort_unstable();
    Ok(digests)
}

fn has_digest(digests: &[String], expected: &str) -> bool {
    digests.iter().any(|item| {
        item.rsplit_once('@')
            .is_some_and(|(_, actual)| actual == expected)
    })
}

type Execute<'a> = dyn Fn(Command, &[String]) -> Result<ssh::Output, String> + 'a;

pub(super) struct Remote<'a> {
    pub execute: &'a Execute<'a>,
    pub evidence: Vec<StepOutput>,
    pub uncertain: bool,
}

impl Remote<'_> {
    fn run(&mut self, command: Command, args: &[&str]) -> Result<String, String> {
        let argv: Vec<_> = args.iter().map(|s| (*s).to_owned()).collect();
        let out = (self.execute)(command, &argv);
        let label = args
            .iter()
            .take(if args.first() == Some(&"sudo") { 1 } else { 2 })
            .copied()
            .collect::<Vec<_>>()
            .join(" ");
        let out = match out {
            Ok(out) => out,
            Err(err) => {
                self.uncertain |= command.mutates();
                self.evidence.push(StepOutput {
                    action: label,
                    ok: false,
                    output: err.clone(),
                    truncated: false,
                });
                return Err(err);
            }
        };
        self.uncertain |= command.mutates() && out.uncertain();
        let ok = out.success() && (command.mutates() || !out.truncated);
        let clip = |text: &str| ssh::redact(text).chars().take(4096).collect::<String>();
        let stdout = clip(&out.stdout);
        let stderr = clip(&out.stderr);
        self.evidence.push(StepOutput {
            action: label,
            ok,
            output: format!("{}\n{}", stdout, stderr).trim().to_string(),
            truncated: out.truncated
                || out.stdout.chars().count() > 4096
                || out.stderr.chars().count() > 4096,
        });
        if ok {
            Ok(out.stdout)
        } else if out.timed_out {
            Err("The SSH operation timed out.".into())
        } else {
            Err(format!(
                "The SSH operation failed (exit {}). See step output.",
                out.code.map_or_else(|| "unknown".into(), |n| n.to_string())
            ))
        }
    }
}

impl Probe {
    pub(super) fn validate(&self) -> Result<(), String> {
        let valid = match self {
            Self::Http { port, path, .. } => {
                *port > 0
                    && path.starts_with('/')
                    && !path.starts_with("//")
                    && path.len() <= 512
                    && path
                        .bytes()
                        .all(|b| b.is_ascii_graphic() && !matches!(b, b'#' | b'\\' | b'?' | b'@'))
            }
            Self::Tcp { port } => *port > 0,
            Self::Systemd { unit } => token(unit, 128, "_.@-") && unit.ends_with(".service"),
            Self::Container { container } => token(container, 128, "_.-"),
        };
        if valid {
            Ok(())
        } else {
            Err("Invalid host health probe target.".into())
        }
    }

    pub(super) fn command(&self) -> Option<Command> {
        match self {
            Self::Systemd { .. } => Some(Command::SystemdHealth),
            Self::Container { .. } => Some(Command::ContainerHealth),
            _ => None,
        }
    }

    pub(super) fn check(
        &self,
        ssh: &mut Remote<'_>,
        host: &Host,
        wait_for_start: bool,
    ) -> Result<String, String> {
        match self {
            Self::Http { scheme, port, path } => {
                let scheme = match scheme {
                    Scheme::Http => "http",
                    Scheme::Https => "https",
                };
                let address = socket_host(&host.address);
                let client = reqwest::blocking::Client::builder()
                    .no_proxy()
                    .redirect(reqwest::redirect::Policy::none())
                    .timeout(Duration::from_secs(5))
                    .build()
                    .map_err(|_| "Cannot start the HTTP probe.")?;
                let status = client
                    .get(format!("{scheme}://{address}:{port}{path}"))
                    .send()
                    .map_err(|_| "HTTP probe could not connect.")?
                    .status();
                if status.is_success() {
                    Ok(format!("HTTP {status}"))
                } else {
                    Err(format!("HTTP {status}"))
                }
            }
            Self::Tcp { port } => tcp(&host.address, *port),
            Self::Systemd { unit } => {
                let status = ssh.run(
                    Command::SystemdHealth,
                    &["systemctl", "is-active", "--", unit],
                )?;
                if status.trim() == "active" {
                    Ok("Unit is active.".into())
                } else {
                    Err("Unit is not active.".into())
                }
            }
            Self::Container { container } => {
                let until = Instant::now() + Duration::from_secs(20);
                loop {
                    let status = ssh.run(
                        Command::ContainerHealth,
                        &[
                            "docker",
                            "container",
                            "inspect",
                            "--format",
                            "{{if .State.Health}}{{.State.Health.Status}}{{else}}not_run{{end}}",
                            "--",
                            container,
                        ],
                    )?;
                    match status.trim() {
                        "healthy" => return Ok("Container is healthy.".into()),
                        "starting" if wait_for_start && Instant::now() < until => {
                            std::thread::sleep(Duration::from_secs(2))
                        }
                        _ => return Err("Container health is not passing.".into()),
                    }
                }
            }
        }
    }
}

fn socket_host(address: &str) -> String {
    if address.contains(':') {
        format!("[{address}]")
    } else {
        address.into()
    }
}

fn tcp(address: &str, port: u16) -> Result<String, String> {
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    static ACTIVE: AtomicUsize = AtomicUsize::new(0);
    if ACTIVE.fetch_add(1, Relaxed) >= 16 {
        ACTIVE.fetch_sub(1, Relaxed);
        return Err("Too many TCP lookups in progress.".into());
    }
    let endpoint = (address.to_owned(), port);
    let (send, recv) = std::sync::mpsc::channel();
    if std::thread::Builder::new()
        .spawn(move || {
            let list = endpoint
                .to_socket_addrs()
                .map(|addrs| addrs.take(16).collect::<Vec<SocketAddr>>());
            ACTIVE.fetch_sub(1, Relaxed);
            let _ = send.send(list);
        })
        .is_err()
    {
        ACTIVE.fetch_sub(1, Relaxed);
        return Err("Cannot start the TCP probe.".into());
    }
    let timeout = Duration::from_secs(5);
    let deadline = Instant::now() + timeout;
    for addr in recv.recv_timeout(timeout).map_err(error)?.map_err(error)? {
        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        if TcpStream::connect_timeout(&addr, left).is_ok() {
            return Ok("TCP connection succeeded.".into());
        }
    }
    Err("TCP connection failed.".into())
}

pub(super) fn recipe_rows(run: &super::Run) -> Vec<Value> {
    ["dry_run", "recheck", "apply", "health", "rollback"].into_iter()
        .filter(|id| *id != "recheck" || run.steps.contains_key(*id)).map(|id| {
        let Some(stage) = run.steps.get(id) else {
            return json!({"id":id, "kind":"check", "evidence":{"state":"not_run"}});
        };
        let output = stage.output.iter().map(|out| format!("{}{}\n{}", out.action,
            if out.truncated { " (truncated)" } else { "" }, out.output)).collect::<Vec<_>>().join("\n\n");
        json!({"id":id, "kind":"check", "evidence":{"state":stage.state, "error":stage.error, "output":output}})
    }).collect()
}
