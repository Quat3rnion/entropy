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

#[derive(Parser)]
#[command(name = "entropy", about = "Entropy harness operator CLI")]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Show the harness version.
    Version,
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

fn main() {
    let cli = Cli::parse();
    match cli.command {
        Cmd::Version => println!("entropy {}", env!("CARGO_PKG_VERSION")),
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

fn bugfix(dir: &PathBuf, adapter: &str, offline: bool) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let repo = DisposableRepo::new("m3-5-cli");
    repo.write("app.rs", BUG);
    repo.git_ok(&["add", "app.rs"]);
    repo.git_ok(&["commit", "-q", "-m", "reproducible bug baseline"]);

    let controller = harness::controller::Controller::open(dir, 1)?;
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

    let controller = harness::controller::Controller::open(dir, 1)?;
    let tick = controller.tick(&project.id)?;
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
