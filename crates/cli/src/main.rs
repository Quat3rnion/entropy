//! Entropy operator CLI.

use clap::{Parser, Subcommand};
use harness::agent::{
    AgentLoop, HostedAdapter, InferenceRoute, InferenceRouter, LocalAdapter, ModelResponse,
    ProjectPolicy, ScriptedModel, ToolCall,
};
use harness::fixture::DisposableRepo;
use harness::journal::Journal;
use harness::tools::{arg_str, args, ToolContext, ToolRegistry};
use harness::verifier::{verify_with_deltas, CheckOutcome};
use std::path::PathBuf;
use std::sync::Arc;

const BUG: &str = "pub fn add() -> i32 { 0 }\n";
const FIX: &str = "pub fn add() -> i32 { 1 } // FIXED\n";
const REGRESSION: &str = "grep -q FIXED app.rs";

mod acp;
mod experiments;
#[cfg(test)]
mod m100_tui;
mod ssh;
mod tui;

#[derive(Parser)]
#[command(name = "entropy", version, about = "Entropy harness operator CLI")]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Open the terminal panel on a running controller.
    Tui(tui::Overrides),
    /// Export redacted training data from a running controller.
    Export {
        #[command(subcommand)]
        kind: ExportKind,
    },
    /// Serve Agent Client Protocol over stdio using a running controller.
    Acp {
        /// JSON configuration file. Settings can also come from the environment.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Show the harness version.
    Version,
    /// List SSH connection profiles of one project.
    SshProfiles {
        #[arg(long)]
        project: String,
    },
    /// Enroll a new SSH connection profile for a project. Identities are
    /// selected by installed key reference or by agent fingerprint; no key
    /// material is ever entered by hand.
    SshProfileNew {
        #[arg(long)]
        project: String,
        #[arg(long)]
        name: String,
        #[arg(long)]
        alias: String,
        #[arg(long)]
        address: String,
        #[arg(long)]
        user: String,
        #[arg(long)]
        port: u16,
        #[arg(long, value_delimiter = ',')]
        key_ref: Vec<String>,
        #[arg(long, value_delimiter = ',')]
        agent_key: Vec<String>,
        #[arg(long)]
        jump: Option<String>,
    },
    /// Scan a profile's host key and record it as a candidate.
    SshScan {
        #[arg(long)]
        project: String,
        #[arg(long)]
        profile: String,
    },
    /// Confirm the exact scanned host key fingerprint of a profile.
    SshConfirm {
        #[arg(long)]
        project: String,
        #[arg(long)]
        profile: String,
        #[arg(long)]
        fingerprint: String,
    },
    /// Generate a dedicated controller-managed SSH key pair.
    SshKeygen,
    /// List installed controller SSH key references.
    SshKeys,
    /// List the trusted controller SSH agent identities (fingerprint and
    /// public part only).
    SshAgentKeys,
    /// Install the controller SSH helper on a profile's host, explicitly
    /// approved.
    SshProvision {
        #[arg(long)]
        project: String,
        #[arg(long)]
        profile: String,
        #[arg(long)]
        approved: bool,
    },
    /// Browse one directory of a profile's host; an empty directory means
    /// the remote home.
    SshBrowse {
        #[arg(long)]
        project: String,
        #[arg(long)]
        profile: String,
        #[arg(long, default_value = "")]
        directory: String,
    },
    /// Create one remote checkout (clone or init) under an existing remote
    /// parent directory, explicitly approved.
    SshCheckout {
        #[arg(long)]
        project: String,
        #[arg(long)]
        profile: String,
        #[arg(long)]
        directory: String,
        #[arg(long)]
        action: String,
        #[arg(long)]
        name: String,
        #[arg(long)]
        url: Option<String>,
        #[arg(long)]
        approved: bool,
    },
    /// Attach or relocate a project's SSH checkout, guarded by the expected
    /// current location and explicitly approved.
    SshLocation {
        #[arg(long)]
        project: String,
        #[arg(long)]
        profile: String,
        #[arg(long)]
        directory: String,
        #[arg(long)]
        expected_directory: Option<String>,
        #[arg(long, default_value = "null")]
        expected_ssh_location: String,
        #[arg(long)]
        approved: bool,
    },
    /// List defined agents and the global orchestrator.
    Agents {
        #[arg(long)]
        dir: PathBuf,
    },
    /// List sessions, optionally filtered by project.
    Sessions {
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        project: Option<String>,
    },
    /// Inject a steer, queue or stop message into a live session.
    Inject {
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        session: String,
        #[arg(long, value_parser = ["steer", "queue", "stop"])]
        kind: String,
        #[arg(long, default_value = "")]
        text: String,
    },
    /// List traces or export one as JSONL or Markdown.
    Traces {
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        export: Option<String>,
        #[arg(long, value_parser = ["jsonl", "markdown"])]
        format: Option<String>,
    },
    /// Show usage statistics.
    Usage {
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        agent: Option<String>,
    },
    /// Clone an SSH Git remote and enroll it as a project.
    ProjectClone {
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        name: String,
        #[arg(long)]
        git_url: String,
    },
    /// Associate an existing local checkout with a project.
    ProjectLocate {
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        id: String,
        #[arg(long)]
        directory: String,
    },
    /// List configured inference providers with auth status.
    Providers,
    /// Inspect or configure the running controller's resource guard.
    Resources {
        #[command(subcommand)]
        action: ResourceAction,
    },
    /// Add a provider by environment or file credential reference.
    ProviderAdd {
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        name: String,
        #[arg(long, value_parser = ["hosted", "local"])]
        kind: String,
        #[arg(long)]
        model: String,
        #[arg(long)]
        endpoint: Option<String>,
        #[arg(long)]
        auth_env: Option<String>,
        #[arg(long)]
        auth_file: Option<String>,
    },
    /// List skills and MCP extensions.
    Extensions {
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        scope: Option<String>,
    },
    /// Install an extension with an explicit trust decision.
    ExtensionInstall {
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        id: String,
        #[arg(long)]
        trusted: bool,
        #[arg(long)]
        note: String,
    },
    /// List allowed filesystem picker roots.
    FsRoots,
    /// Browse an enrolled project's files.
    FsProject {
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        project: String,
        #[arg(long, default_value = "")]
        path: String,
    },
    /// Browse directories inside an allowed root.
    FsBrowse {
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        path: String,
    },
    /// Read a bounded, redacted project file preview.
    FsRead {
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        project: String,
        #[arg(long)]
        path: String,
    },
    /// Create a card in triage.
    Triage {
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        project: String,
        #[arg(long)]
        title: String,
        #[arg(long, default_value = "")]
        body: String,
        #[arg(long, default_value_t = 0)]
        priority: i32,
    },
    /// Specify a triaged card and promote it to todo.
    Specify {
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        card: String,
        #[arg(long)]
        goal: String,
        #[arg(long, default_value = "")]
        approach: String,
        #[arg(long, default_value = "")]
        acceptance: String,
    },
    /// Block a card with a typed reason.
    BlockCard {
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        card: String,
        #[arg(long, value_parser = ["dependency", "needs_input", "capability", "transient"])]
        kind: String,
        #[arg(long)]
        reason: String,
    },
    /// Unblock a card and restore its source phase.
    UnblockCard {
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        card: String,
    },
    /// Cancel a card without dispatching it.
    CancelCard {
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        card: String,
    },
    /// Archive a card and release cards that wait for it.
    ArchiveCard {
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        card: String,
    },
    /// Complete a card with a summary and metadata JSON.
    CompleteCard {
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        card: String,
        #[arg(long)]
        summary: String,
        #[arg(long, default_value = "{}")]
        metadata: String,
    },
    /// List project notes.
    Notes {
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        project: String,
    },
    /// List project todos, optionally only ready ones under a plan.
    Todos {
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        project: String,
        #[arg(long)]
        plan: Option<String>,
        #[arg(long)]
        ready: bool,
    },
    /// List saved plans.
    Plans {
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        project: String,
    },
    /// Submit a plan review decision.
    PlanReview {
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        id: String,
        #[arg(long, value_parser = ["proposed", "changes_requested", "approved", "in_progress", "verified"])]
        status: String,
        #[arg(long)]
        reviewer: Option<String>,
        #[arg(long)]
        revision: Option<String>,
        #[arg(long)]
        rationale: Option<String>,
    },
    /// List artifacts attached to a knowledge object.
    Artifacts {
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        project: String,
        #[arg(long)]
        kind: String,
        #[arg(long)]
        owner: String,
    },
    /// Search notes, todos and plans in one project.
    KnowledgeSearch {
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        project: String,
        #[arg(long)]
        query: String,
    },
    /// Broadcast a durable message to named agents.
    Broadcast {
        #[arg(long)]
        dir: PathBuf,
        #[arg(long, default_value = "operator")]
        sender: String,
        #[arg(long, default_value = "")]
        project: String,
        #[arg(long, default_value = "broadcast")]
        channel: String,
        #[arg(long)]
        body: String,
        #[arg(long, value_delimiter = ',')]
        recipients: Vec<String>,
    },
    /// Run authenticated experiment operations against local state.
    Experiment {
        #[command(subcommand)]
        action: experiments::Action,
    },
    /// Fix a reproducible bug end-to-end and print the evidence bundle.
    Bugfix {
        /// Controller state directory.
        #[arg(long)]
        dir: PathBuf,
        /// Inference adapter: scripted, hosted or local.
        #[arg(long, value_parser = ["scripted", "hosted", "local"])]
        adapter: String,
        /// Refuse all outbound access.
        #[arg(long)]
        offline: bool,
    },
}

#[derive(Subcommand)]
enum ResourceAction {
    /// Show resources, tickets, and effective settings.
    Status,
    /// Replace resource guard settings with a JSON file.
    Settings { file: PathBuf },
    /// Add a resource or change its capacity.
    Capacity { name: String, capacity: u16 },
    /// Remove an idle custom resource.
    Remove {
        name: String,
        #[arg(long, required = true)]
        yes: bool,
    },
    /// Cancel a queued or held ticket.
    Cancel {
        ticket: String,
        #[arg(long, required = true)]
        yes: bool,
    },
}

#[derive(Subcommand)]
enum ExportKind {
    /// Write redacted trajectories as JSONL, or a dry-run count as JSON.
    Trajectories {
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        profile: Option<String>,
        /// First session creation date (UTC, YYYY-MM-DD).
        #[arg(long)]
        from: Option<String>,
        /// Last session creation date (UTC, YYYY-MM-DD).
        #[arg(long)]
        to: Option<String>,
        #[arg(long, value_parser = ["running","waiting","stopped","completed","failed","unknown"])]
        outcome: Option<String>,
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        include_user_model: bool,
    },
}

fn controller_client() -> Result<entropy_client::Client, entropy_client::Error> {
    use entropy_client::{Auth, Client};
    let url = std::env::var("ENTROPY_URL").unwrap_or_else(|_| "http://127.0.0.1:8080".into());
    let token = std::env::var("ENTROPY_TOKEN")
        .ok()
        .filter(|value| !value.is_empty());
    let cookie = std::env::var("ENTROPY_SESSION_COOKIE")
        .ok()
        .filter(|value| !value.is_empty());
    let auth = if let Some(token) = &token {
        Auth::Bearer(token)
    } else if let Some(cookie) = &cookie {
        Auth::SessionCookie(cookie)
    } else {
        Auth::None
    };
    Client::new(&url, auth)
}

fn run_client(task: impl std::future::Future<Output = Result<(), Box<dyn std::error::Error>>>) {
    let result = (|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(task)
    })();
    if let Err(error) = result {
        eprintln!("Entropy: {error}");
        std::process::exit(1);
    }
}

fn main() {
    let cli = Cli::parse();
    match cli.command {
        Cmd::Resources { action } => run_client(async move {
            let client = controller_client()?;
            let snapshot = match action {
                ResourceAction::Status => client.resource_guard().await?,
                ResourceAction::Settings { file } => {
                    let settings = serde_json::from_reader(std::fs::File::open(file)?)?;
                    client.set_resource_guard(&settings).await?
                }
                ResourceAction::Capacity { name, capacity } => {
                    client.set_resource_capacity(&name, capacity).await?
                }
                ResourceAction::Remove { name, .. } => client.remove_resource(&name).await?,
                ResourceAction::Cancel { ticket, .. } => {
                    client.cancel_resource_ticket(&ticket).await?
                }
            };
            println!("{}", serde_json::to_string_pretty(&snapshot)?);
            Ok(())
        }),
        Cmd::Tui(options) => {
            run_client(async move { tui::run(controller_client()?, options.load()?).await })
        }
        Cmd::Export {
            kind:
                ExportKind::Trajectories {
                    project,
                    profile,
                    from,
                    to,
                    outcome,
                    agent,
                    model,
                    dry_run,
                    include_user_model,
                },
        } => run_client(async move {
            use std::io::Write;
            let client = controller_client()?;
            let mut stream = client
                .export_trajectories(&entropy_client::TrajectoryFilters {
                    project,
                    profile,
                    from,
                    to,
                    outcome,
                    agent,
                    model,
                    dry_run,
                    include_user_model,
                })
                .await?;
            let mut out = std::io::stdout().lock();
            while let Some(chunk) = stream.next().await? {
                out.write_all(chunk.as_ref())?;
            }
            if dry_run {
                writeln!(out)?;
            }
            out.flush()?;
            Ok(())
        }),
        Cmd::Acp { config } => {
            if let Err(error) = acp::run(config.as_deref()) {
                eprintln!("ACP: {error}");
                std::process::exit(1);
            }
        }
        Cmd::Version => println!("entropy {}", env!("CARGO_PKG_VERSION")),
        Cmd::SshProfiles { project } => run_client(async move {
            let value = ssh::list_profiles(&project).await?;
            println!("{}", serde_json::to_string_pretty(&value)?);
            Ok(())
        }),
        Cmd::SshProfileNew {
            project,
            name,
            alias,
            address,
            user,
            port,
            key_ref,
            agent_key,
            jump,
        } => run_client(async move {
            let args = ssh::NewProfileArgs {
                project: &project,
                name: &name,
                alias: &alias,
                address: &address,
                user: &user,
                port,
                key_refs: &key_ref,
                agent_key_fingerprints: &agent_key,
                jump: jump.as_deref(),
            };
            let value = ssh::new_profile(&args).await?;
            println!("{}", serde_json::to_string_pretty(&value)?);
            Ok(())
        }),
        Cmd::SshScan { project, profile } => run_client(async move {
            let value = ssh::scan(&project, &profile).await?;
            println!("{}", serde_json::to_string_pretty(&value)?);
            Ok(())
        }),
        Cmd::SshConfirm {
            project,
            profile,
            fingerprint,
        } => run_client(async move {
            let value = ssh::confirm(&project, &profile, &fingerprint).await?;
            println!("{}", serde_json::to_string_pretty(&value)?);
            Ok(())
        }),
        Cmd::SshKeygen => run_client(async move {
            let value = ssh::generate_key().await?;
            println!("{}", serde_json::to_string_pretty(&value)?);
            Ok(())
        }),
        Cmd::SshKeys => run_client(async move {
            let value = ssh::list_keys().await?;
            println!("{}", serde_json::to_string_pretty(&value)?);
            Ok(())
        }),
        Cmd::SshAgentKeys => run_client(async move {
            let value = ssh::list_agent_keys().await?;
            println!("{}", serde_json::to_string_pretty(&value)?);
            Ok(())
        }),
        Cmd::SshProvision {
            project,
            profile,
            approved,
        } => run_client(async move {
            let value = ssh::provision(&project, &profile, approved).await?;
            println!("{}", serde_json::to_string_pretty(&value)?);
            Ok(())
        }),
        Cmd::SshBrowse {
            project,
            profile,
            directory,
        } => run_client(async move {
            let value = ssh::browse(&project, &profile, &directory).await?;
            println!("{}", serde_json::to_string_pretty(&value)?);
            Ok(())
        }),
        Cmd::SshCheckout {
            project,
            profile,
            directory,
            action,
            name,
            url,
            approved,
        } => run_client(async move {
            let value = ssh::checkout(
                &project,
                &profile,
                &directory,
                &action,
                &name,
                url.as_deref(),
                approved,
            )
            .await?;
            println!("{}", serde_json::to_string_pretty(&value)?);
            Ok(())
        }),
        Cmd::SshLocation {
            project,
            profile,
            directory,
            expected_directory,
            expected_ssh_location,
            approved,
        } => run_client(async move {
            let value = ssh::set_location(
                &project,
                &profile,
                &directory,
                expected_directory.as_deref(),
                &expected_ssh_location,
                approved,
            )
            .await?;
            println!("{}", serde_json::to_string_pretty(&value)?);
            Ok(())
        }),
        Cmd::Agents { dir } => {
            let controller = open_readonly(&dir, 1);
            let agents = controller.agents.list().unwrap_or_default();
            let global = controller.agents.global().ok();
            println!(
                "{}",
                serde_json::json!({"agents": agents, "global": global})
            );
        }
        Cmd::Sessions { dir, project } => {
            let controller = open_readonly(&dir, 1);
            let sessions = controller
                .sessions
                .list(project.as_deref())
                .unwrap_or_default();
            println!("{}", serde_json::to_string(&sessions).unwrap_or_default());
        }
        Cmd::Inject {
            dir,
            session,
            kind,
            text,
        } => {
            let controller = open(&dir, 1);
            let parsed = match kind.as_str() {
                "stop" => harness::sessions::InjectionKind::Stop,
                "queue" => harness::sessions::InjectionKind::Queue,
                _ => harness::sessions::InjectionKind::Steer,
            };
            match controller.sessions.inject(&session, parsed, &text) {
                Ok(injection) => {
                    println!("{}", serde_json::to_string(&injection).unwrap_or_default())
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    std::process::exit(1);
                }
            }
        }
        Cmd::Traces {
            dir,
            export,
            format,
        } => {
            let controller = open_readonly(&dir, 1);
            if let Some(id) = export {
                let result = match format.as_deref().unwrap_or("jsonl") {
                    "markdown" => controller.traces.export_markdown(&id),
                    _ => controller.traces.export_jsonl(&id),
                };
                match result {
                    Ok(text) => println!("{text}"),
                    Err(err) => {
                        eprintln!("error: {err}");
                        std::process::exit(1);
                    }
                }
            } else {
                println!(
                    "{}",
                    serde_json::to_string(&controller.traces.list().unwrap_or_default())
                        .unwrap_or_default()
                );
            }
        }
        Cmd::Usage {
            dir,
            session,
            agent,
        } => {
            let controller = open_readonly(&dir, 1);
            let summary = if let Some(id) = session {
                controller.usage.summary_for_session(&id)
            } else if let Some(id) = agent {
                controller.usage.summary_for_agent(&id)
            } else {
                controller.usage.summary_all()
            };
            match summary {
                Ok(summary) => println!("{}", serde_json::to_string(&summary).unwrap_or_default()),
                Err(err) => {
                    eprintln!("error: {err}");
                    std::process::exit(1);
                }
            }
        }
        Cmd::ProjectClone { dir, name, git_url } => {
            let controller = open(&dir, 1);
            use std::io::IsTerminal;
            let clone = if std::io::stdin().is_terminal() {
                harness::git_projects::clone_in_terminal
            } else {
                harness::git_projects::clone
            };
            match clone(&controller.board, &name, &git_url) {
                Ok(project) => println!("{}", serde_json::to_string(&project).unwrap_or_default()),
                Err(err) => {
                    eprintln!("error: {err}");
                    // The status of a command that an interrupt stopped.
                    let stopped =
                        matches!(err, harness::git_projects::GitProjectError::Interrupted(_));
                    std::process::exit(if stopped { 130 } else { 1 });
                }
            }
        }
        Cmd::ProjectLocate { dir, id, directory } => {
            let controller = open(&dir, 1);
            if let Err(error) = controller.check_import(&directory) {
                eprintln!("error: {error}");
                std::process::exit(1);
            }
            match harness::git_projects::locate(&controller.board, &id, &directory) {
                Ok(project) => println!("{}", serde_json::to_string(&project).unwrap_or_default()),
                Err(err) => {
                    eprintln!("error: {err}");
                    std::process::exit(1);
                }
            }
        }
        Cmd::Providers => {
            let controller = open_readonly(
                &PathBuf::from(
                    std::env::var("ENTROPY_STATE_DIR")
                        .unwrap_or_else(|_| "/var/lib/entropy".to_string()),
                ),
                1,
            );
            let mut rows = Vec::new();
            for provider in controller.providers.list().unwrap_or_default() {
                let auth = controller.providers.auth_status(&provider.id).ok();
                rows.push(serde_json::json!({"provider": provider, "auth": auth}));
            }
            println!("{}", serde_json::to_string(&rows).unwrap_or_default());
        }
        Cmd::ProviderAdd {
            dir,
            name,
            kind,
            model,
            endpoint,
            auth_env,
            auth_file,
        } => {
            let controller = open(&dir, 1);
            let auth = match (auth_env, auth_file) {
                (Some(var), _) => harness::provider_config::AuthSource::Env { var },
                (None, Some(path)) => harness::provider_config::AuthSource::File { path },
                _ => harness::provider_config::AuthSource::None,
            };
            let provider_kind = if kind == "local" {
                harness::provider_config::ProviderKind::Local
            } else {
                harness::provider_config::ProviderKind::Hosted
            };
            match controller.providers.create(
                &name,
                provider_kind,
                &model,
                endpoint.as_deref(),
                auth,
            ) {
                Ok(provider) => {
                    println!("{}", serde_json::to_string(&provider).unwrap_or_default())
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    std::process::exit(1);
                }
            }
        }
        Cmd::Extensions { dir, scope } => {
            let controller = open_readonly(&dir, 1);
            match controller.extensions.list(scope.as_deref(), None) {
                Ok(records) => println!("{}", serde_json::to_string(&records).unwrap_or_default()),
                Err(err) => {
                    eprintln!("error: {err}");
                    std::process::exit(1);
                }
            }
        }
        Cmd::ExtensionInstall {
            dir,
            id,
            trusted,
            note,
        } => {
            let controller = open(&dir, 1);
            match controller.extensions.install(&id, trusted, &note) {
                Ok(record) => println!("{}", serde_json::to_string(&record).unwrap_or_default()),
                Err(err) => {
                    eprintln!("error: {err}");
                    std::process::exit(1);
                }
            }
        }
        Cmd::FsRoots => {
            let roots = harness::fs::FileExplorer::default_roots();
            println!("{}", serde_json::to_string(&roots).unwrap_or_default());
        }
        Cmd::FsProject { dir, project, path } => {
            let controller = open_readonly(&dir, 1);
            match controller.board.project(&project) {
                Ok(p) => match p.directory {
                    Some(root) => match controller
                        .explorer
                        .list_project(std::path::Path::new(&root), &path)
                    {
                        Ok(entries) => {
                            println!("{}", serde_json::to_string(&entries).unwrap_or_default())
                        }
                        Err(err) => {
                            eprintln!("error: {err}");
                            std::process::exit(1);
                        }
                    },
                    None => {
                        eprintln!("error: project has no enrolled directory");
                        std::process::exit(1);
                    }
                },
                Err(err) => {
                    eprintln!("error: {err}");
                    std::process::exit(1);
                }
            }
        }
        Cmd::FsBrowse { dir, path } => {
            let controller = open_readonly(&dir, 1);
            match controller.explorer.browse(&path) {
                Ok(entries) => println!("{}", serde_json::to_string(&entries).unwrap_or_default()),
                Err(err) => {
                    eprintln!("error: {err}");
                    std::process::exit(1);
                }
            }
        }
        Cmd::FsRead { dir, project, path } => {
            let controller = open_readonly(&dir, 1);
            match controller.board.project(&project) {
                Ok(p) => match p.directory {
                    Some(root) => match controller.explorer.read_project(
                        std::path::Path::new(&root),
                        &path,
                        65_536,
                    ) {
                        Ok((text, truncated)) => println!(
                            "{}",
                            serde_json::json!({"text": text, "truncated": truncated})
                        ),
                        Err(err) => {
                            eprintln!("error: {err}");
                            std::process::exit(1);
                        }
                    },
                    None => {
                        eprintln!("error: project has no enrolled directory");
                        std::process::exit(1);
                    }
                },
                Err(err) => {
                    eprintln!("error: {err}");
                    std::process::exit(1);
                }
            }
        }
        Cmd::Triage {
            dir,
            project,
            title,
            body,
            priority,
        } => {
            let controller = open(&dir, 1);
            match controller
                .board
                .create_triage_card(&project, &title, &body, priority)
            {
                Ok(card) => println!("{}", serde_json::to_string(&card).unwrap_or_default()),
                Err(err) => {
                    eprintln!("error: {err}");
                    std::process::exit(1);
                }
            }
        }
        Cmd::Specify {
            dir,
            card,
            goal,
            approach,
            acceptance,
        } => {
            let controller = open(&dir, 1);
            match controller
                .board
                .specify_card(&card, &goal, &approach, &acceptance)
            {
                Ok(card) => println!("{}", serde_json::to_string(&card).unwrap_or_default()),
                Err(err) => {
                    eprintln!("error: {err}");
                    std::process::exit(1);
                }
            }
        }
        Cmd::BlockCard {
            dir,
            card,
            kind,
            reason,
        } => {
            let controller = open(&dir, 1);
            let parsed = match kind.as_str() {
                "dependency" => harness::board::BlockKind::Dependency,
                "capability" => harness::board::BlockKind::Capability,
                "transient" => harness::board::BlockKind::Transient,
                _ => harness::board::BlockKind::NeedsInput,
            };
            match controller.block_card(&card, parsed, &reason) {
                Ok(card) => println!("{}", serde_json::to_string(&card).unwrap_or_default()),
                Err(err) => {
                    eprintln!("error: {err}");
                    std::process::exit(1);
                }
            }
        }
        Cmd::UnblockCard { dir, card } => {
            let controller = open(&dir, 1);
            match controller.board.unblock_card(&card) {
                Ok(card) => println!("{}", serde_json::to_string(&card).unwrap_or_default()),
                Err(err) => {
                    eprintln!("error: {err}");
                    std::process::exit(1);
                }
            }
        }
        command @ (Cmd::CancelCard { .. } | Cmd::ArchiveCard { .. }) => {
            let (dir, card, cancel) = match &command {
                Cmd::CancelCard { dir, card } => (dir, card, true),
                Cmd::ArchiveCard { dir, card } => (dir, card, false),
                _ => unreachable!(),
            };
            let result = harness::board::Board::open(&dir.join("board.db")).and_then(|board| {
                if cancel {
                    board.cancel(card)
                } else {
                    board.archive(card)
                }
            });
            match result {
                Ok(card) => println!("{}", serde_json::to_string(&card).unwrap_or_default()),
                Err(err) => {
                    eprintln!("error: {err}");
                    std::process::exit(1);
                }
            }
        }
        Cmd::CompleteCard {
            dir,
            card,
            summary,
            metadata,
        } => {
            let controller = open(&dir, 1);
            match controller.board.complete_card(&card, &summary, &metadata) {
                Ok(card) => println!("{}", serde_json::to_string(&card).unwrap_or_default()),
                Err(err) => {
                    eprintln!("error: {err}");
                    std::process::exit(1);
                }
            }
        }
        Cmd::Notes { dir, project } => {
            let controller = open_readonly(&dir, 1);
            println!(
                "{}",
                serde_json::to_string(&controller.knowledge.notes(&project).unwrap_or_default())
                    .unwrap_or_default()
            );
        }
        Cmd::Todos {
            dir,
            project,
            plan,
            ready,
        } => {
            if ready && plan.is_none() {
                eprintln!("error: --ready requires --plan");
                std::process::exit(1);
            }
            let controller = open_readonly(&dir, 1);
            let todos = if ready {
                controller
                    .knowledge
                    .ready_todos(&project, plan.as_deref().unwrap_or(""))
            } else {
                controller.knowledge.todos(&project, plan.as_deref())
            };
            match todos {
                Ok(todos) => println!("{}", serde_json::to_string(&todos).unwrap_or_default()),
                Err(err) => {
                    eprintln!("error: {err}");
                    std::process::exit(1);
                }
            }
        }
        Cmd::Plans { dir, project } => {
            let controller = open_readonly(&dir, 1);
            println!(
                "{}",
                serde_json::to_string(&controller.knowledge.plans(&project).unwrap_or_default())
                    .unwrap_or_default()
            );
        }
        Cmd::PlanReview {
            dir,
            id,
            status,
            reviewer,
            revision,
            rationale,
        } => {
            let controller = open(&dir, 1);
            let parsed = match status.as_str() {
                "changes_requested" => harness::knowledge::PlanStatus::ChangesRequested,
                "approved" => harness::knowledge::PlanStatus::Approved,
                "in_progress" => harness::knowledge::PlanStatus::InProgress,
                "verified" => harness::knowledge::PlanStatus::Verified,
                _ => harness::knowledge::PlanStatus::Proposed,
            };
            match controller.knowledge.set_plan_status(
                &id,
                parsed,
                reviewer.as_deref(),
                revision.as_deref(),
                rationale.as_deref(),
            ) {
                Ok(plan) => println!("{}", serde_json::to_string(&plan).unwrap_or_default()),
                Err(err) => {
                    eprintln!("error: {err}");
                    std::process::exit(1);
                }
            }
        }
        Cmd::Artifacts {
            dir,
            project,
            kind,
            owner,
        } => {
            let controller = open_readonly(&dir, 1);
            match controller.knowledge.artifacts(&project, &kind, &owner) {
                Ok(artifacts) => {
                    println!("{}", serde_json::to_string(&artifacts).unwrap_or_default())
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    std::process::exit(1);
                }
            }
        }
        Cmd::KnowledgeSearch {
            dir,
            project,
            query,
        } => {
            let controller = open_readonly(&dir, 1);
            match controller.knowledge.search(&project, &query) {
                Ok(found) => println!("{found}"),
                Err(err) => {
                    eprintln!("error: {err}");
                    std::process::exit(1);
                }
            }
        }
        Cmd::Broadcast {
            dir,
            sender,
            project,
            channel,
            body,
            recipients,
        } => {
            let controller = open(&dir, 1);
            let refs: Vec<&str> = recipients.iter().map(String::as_str).collect();
            match controller
                .messaging
                .broadcast(&sender, &project, &channel, &body, &refs)
            {
                Ok(receipts) => {
                    println!("{}", serde_json::to_string(&receipts).unwrap_or_default())
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    std::process::exit(1);
                }
            }
        }
        Cmd::Experiment { action } => experiments::run(action),
        Cmd::Bugfix {
            dir,
            adapter,
            offline,
        } => {
            if let Err(err) = bugfix(&dir, &adapter, offline) {
                eprintln!("error: {err}");
                std::process::exit(1);
            }
        }
    }
}

/// Open for a command that changes rows. It runs no restart recovery: the
/// server does that at its start.
fn open(dir: &PathBuf, capacity: usize) -> harness::controller::Controller {
    harness::controller::Controller::open_quiet(dir, capacity).unwrap_or_else(|err| {
        eprintln!(
            "entropy: cannot open controller state {}: {err}",
            dir.display()
        );
        std::process::exit(1)
    })
}

/// Open for a read/list command: no restart recovery and no network pricing,
/// so inspection never mutates live state.
fn open_readonly(dir: &PathBuf, capacity: usize) -> harness::controller::Controller {
    harness::controller::Controller::open_quiet(dir, capacity).unwrap_or_else(|err| {
        eprintln!(
            "entropy: cannot open controller state {}: {err}",
            dir.display()
        );
        std::process::exit(1)
    })
}

/// Open for a `bugfix` run. With `--offline` the controller must never contact
/// the network, so pricing is opened without a refresh; both the initial open
/// and the resume open use this so cold startup cannot refresh pricing.
fn bugfix_open(dir: &PathBuf, offline: bool) -> Result<harness::controller::Controller, String> {
    if offline {
        harness::controller::Controller::open_quiet(dir, 1)
    } else {
        harness::controller::Controller::open(dir, 1)
    }
}

fn bugfix(dir: &PathBuf, adapter: &str, offline: bool) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let repo = DisposableRepo::new("m3-5-cli");
    repo.write("app.rs", BUG);
    repo.git_ok(&["add", "app.rs"]);
    repo.git_ok(&["commit", "-q", "-m", "reproducible bug baseline"]);

    let controller = bugfix_open(dir, offline)?;
    let project = controller
        .board
        .create_project("bugfix")
        .map_err(|e| e.to_string())?;
    let card = controller
        .board
        .create_card(&project.id, "fix add()", "return 1", 1, &[])
        .map_err(|e| e.to_string())?;
    controller
        .board
        .ready(&card.id)
        .map_err(|e| e.to_string())?;
    println!("READY {} {}", card.id, project.id);
    println!("DISCONNECT client; controller stops before dispatch");
    drop(controller);

    let controller = bugfix_open(dir, offline)?;
    let tick = controller.tick_external(&project.id)?;
    println!("RESUME reserved={:?}", tick.reserved);

    let journal = Arc::new(Journal::open(&dir.join("journal.db")).map_err(|e| e.to_string())?);
    let workspace = Arc::new(repo.workspace());
    workspace
        .claim("app.rs", "cli-worker")
        .map_err(|e| e.to_string())?;
    let ctx = ToolContext {
        root: repo.root.clone(),
        workspace: workspace.clone(),
        card_id: card.id.clone(),
        owner: "cli-worker".to_string(),
        services: harness::tools::ToolServices {
            platform: controller.platform_capabilities(),
            profile: None,
            memory: Some(controller.memory.clone()),
            extensions: Some(controller.extensions.clone()),
            schedules: Some(controller.schedules.clone()),
            messaging: Some(controller.messaging.clone()),
            plugins: Some(controller.plugins.clone()),
            lsp: Some(controller.lsp.clone()),
            providers: Some(controller.providers.as_ref()),
            agent: Some("cli-worker".to_string()),
            project: Some(card.project_id.clone()),
            attachment_scope: None,
            state_dir: Some(controller.dir.clone()),
            ..Default::default()
        },
        board: Some(controller.board.clone()),
        journal: Some(journal.clone()),
    };
    let fix_call = ToolCall {
        id: "fix-1".to_string(),
        name: "attributed_edit".to_string(),
        arguments: args(&[("path", arg_str("app.rs")), ("after", arg_str(FIX))]),
    };
    let responses = vec![
        ModelResponse::ToolCalls(vec![fix_call]),
        ModelResponse::Text("fixed add()".to_string()),
    ];
    let route = match adapter {
        "scripted" => InferenceRoute::Scripted,
        "hosted" => InferenceRoute::Hosted,
        _ => InferenceRoute::Local,
    };
    let router = match route {
        InferenceRoute::Scripted => {
            InferenceRouter::new(vec![Box::new(ScriptedModel::new(responses))])
        }
        InferenceRoute::Hosted => {
            InferenceRouter::new(vec![Box::new(HostedAdapter::new(responses))])
        }
        InferenceRoute::Local => InferenceRouter::new(vec![Box::new(LocalAdapter::new(responses))]),
    };
    let policy = ProjectPolicy {
        inference: route,
        local_only: route == InferenceRoute::Local,
        offline,
    };
    let loop_ = AgentLoop::new(router, ToolRegistry::builtins());
    let steps = loop_
        .run("fix add()", policy, &ctx)
        .map_err(|e| e.to_string())?;
    println!("STEPS {}", steps.len());

    let deltas = workspace.deltas_for(&card.id);
    for delta in &deltas {
        journal.record_delta(delta).map_err(|e| e.to_string())?;
    }
    let durable = journal.recover(&card.id).map_err(|e| e.to_string())?.patch;
    let verification = verify_with_deltas(&repo, &card.id, &durable, REGRESSION)?;
    println!(
        "BASE {:?} CANDIDATE {:?} SHARED {:?}",
        verification.base, verification.candidate, verification.shared_tree
    );
    println!(
        "BASE_REV {} CANDIDATE_REV {}",
        verification.base_revision, verification.candidate_revision
    );
    if verification.base != CheckOutcome::Failed || verification.candidate != CheckOutcome::Passed {
        return Err("regression did not fail before and pass after the patch".to_string());
    }
    let diff = repo.git(&["diff", "--", "app.rs"]);
    let diff_text = String::from_utf8_lossy(&diff.stdout).to_string();
    println!("DIFF\n{diff_text}");
    let evidence = format!(
        "# M3.5 CLI bug-fix evidence\n\nAdapter: {adapter}; offline: {offline}.\n\
         Command: entropy bugfix --dir {} --adapter {adapter}{}\n\
         Card: {}; base revision: {}; candidate revision: {}.\n\
         Regression `{}`: base {:?}, candidate {:?}.\n\n```diff\n{}```\n",
        dir.display(),
        if offline { " --offline" } else { "" },
        card.id,
        verification.base_revision,
        verification.candidate_revision,
        REGRESSION,
        verification.base,
        verification.candidate,
        diff_text
    );
    std::fs::write(dir.join("evidence.txt"), evidence).map_err(|e| e.to_string())?;
    println!("EVIDENCE {}", dir.join("evidence.txt").display());
    Ok(())
}
