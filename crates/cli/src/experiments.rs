//! `entropy experiment`: authenticated local requests against the experiment
//! store, replay-only proof import and account enrollment links. The operator
//! session token comes from `ENTROPY_TOKEN`, never from argv; request bodies
//! and redemption secrets come from stdin.

use std::io::Read;
use std::path::{Path, PathBuf};

use clap::Subcommand;
use harness::auth::Role;
use harness::controller::Controller;
use serde_json::{json, Value};

/// One experiment operation. Everything except `redeem-link` authenticates
/// with the bearer token in `ENTROPY_TOKEN`; `redeem-link` authenticates with
/// the link itself and takes its secrets from stdin.
#[derive(Subcommand)]
pub enum Action {
    /// Manage the offline AMD handbook. Read the owner operation as JSON from stdin.
    Handbook {
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        project: String,
    },
    /// Manage the local worker registry as an Owner. Read one JSON request from stdin.
    Fleet {
        #[arg(long)]
        dir: PathBuf,
    },
    /// Send one raw experiment request read as JSON from stdin.
    Request {
        /// Controller state directory.
        #[arg(long)]
        dir: PathBuf,
        /// Project the request runs against.
        #[arg(long)]
        project: String,
    },
    /// Inspect the stored experiment state of one card.
    Inspect {
        /// Controller state directory.
        #[arg(long)]
        dir: PathBuf,
        /// Project that owns the card.
        #[arg(long)]
        project: String,
        /// Card whose experiment state is inspected.
        #[arg(long)]
        card: String,
    },
    /// Turn experiments on for the project.
    Enable {
        /// Controller state directory.
        #[arg(long)]
        dir: PathBuf,
        /// Project to turn experiments on for.
        #[arg(long)]
        project: String,
    },
    /// Archive one imported proof of a card.
    Archive {
        /// Controller state directory.
        #[arg(long)]
        dir: PathBuf,
        /// Project that owns the card.
        #[arg(long)]
        project: String,
        /// Card the proof belongs to.
        #[arg(long)]
        card: String,
        /// Imported proof id to archive.
        #[arg(long)]
        id: String,
    },
    /// Replay one imported proof of a card.
    Replay {
        /// Controller state directory.
        #[arg(long)]
        dir: PathBuf,
        /// Project that owns the card.
        #[arg(long)]
        project: String,
        /// Card the proof belongs to.
        #[arg(long)]
        card: String,
        /// Imported proof id to replay.
        #[arg(long)]
        id: String,
    },
    /// Import a local proof bundle for a card as replay-only evidence.
    Import {
        /// Controller state directory.
        #[arg(long)]
        dir: PathBuf,
        /// Project that owns the card.
        #[arg(long)]
        project: String,
        /// Card the proof belongs to.
        #[arg(long)]
        card: String,
        /// Extracted proof directory containing SHA256SUMS.
        #[arg(long)]
        bundle: PathBuf,
    },
    /// Issue an account enrollment link with the owner token.
    IssueLink {
        /// Controller state directory.
        #[arg(long)]
        dir: PathBuf,
        /// Account name the link enrolls.
        #[arg(long)]
        name: String,
        /// Role the redeemed account receives.
        #[arg(long, value_parser = ["viewer", "operator", "admin", "owner"])]
        role: String,
        /// Replace an existing account's password instead of inviting a
        /// missing one.
        #[arg(long)]
        reset: bool,
    },
    /// Redeem an enrollment link; the link and password come from stdin.
    RedeemLink {
        /// Controller state directory.
        #[arg(long)]
        dir: PathBuf,
    },
}

/// Run one action: the result goes to stdout, a failure to stderr with exit 1.
pub fn run(action: Action) {
    if let Err(error) = execute(action) {
        eprintln!("error: {error}");
        std::process::exit(1);
    }
}

fn execute(action: Action) -> Result<(), String> {
    match action {
        Action::Handbook { dir, project } => {
            let token = token()?;
            let request = read_request_stdin()?;
            print_result(&open(&dir)?.manage_handbook(&token, &project, request)?)
        }
        Action::Fleet { dir } => {
            let token = token()?;
            let request = read_request_stdin()?;
            print_result(&open(&dir)?.experiment_fleet(&token, request)?)
        }
        Action::Request { dir, project } => operation(&dir, &project, read_request_stdin()?),
        Action::Inspect { dir, project, card } => operation(&dir, &project, inspect(&card)),
        Action::Enable { dir, project } => operation(&dir, &project, enable()),
        Action::Archive {
            dir,
            project,
            card,
            id,
        } => operation(&dir, &project, archive(&card, &id)),
        Action::Replay {
            dir,
            project,
            card,
            id,
        } => operation(&dir, &project, replay(&card, &id)),
        Action::Import {
            dir,
            project,
            card,
            bundle,
        } => import(&dir, &project, &card, &bundle),
        Action::IssueLink {
            dir,
            name,
            role,
            reset,
        } => issue_link(&dir, &name, &role, reset),
        Action::RedeemLink { dir } => redeem_link(&dir),
    }
}

/// Forward one request to the local controller and print its result.
fn operation(dir: &Path, project: &str, request: Value) -> Result<(), String> {
    let token = token()?;
    let controller = open(dir)?;
    let result = controller.experiment(&token, project, request)?;
    print_result(&result)
}

/// Import a local proof bundle for one card as replay-only evidence.
fn import(dir: &Path, project: &str, card: &str, bundle: &Path) -> Result<(), String> {
    if !bundle.is_dir() {
        return Err(format!("proof bundle not found: {}", bundle.display()));
    }
    let token = token()?;
    let controller = open(dir)?;
    let result = controller.import_experiment(&token, project, card, bundle)?;
    print_result(&result)
}

/// Issue an enrollment link and print it, one plain line for piping.
fn issue_link(dir: &Path, name: &str, role: &str, reset: bool) -> Result<(), String> {
    let token = token()?;
    let role = parse_role(role)?;
    let controller = open(dir)?;
    let link = controller.issue_account_link(&token, name, role, reset)?;
    println!("{link}");
    Ok(())
}

/// Redeem an enrollment link; success is silent and carried by the exit code.
fn redeem_link(dir: &Path) -> Result<(), String> {
    let (link, password) = read_link_and_password()?;
    let controller = open(dir)?;
    controller.redeem_account_link(&link, &password)
}

/// Open for an experiment run: quiet, so inspection never mutates live state.
fn open(dir: &Path) -> Result<Controller, String> {
    Controller::open_quiet(dir, 1)
        .map_err(|err| format!("cannot open controller state {}: {err}", dir.display()))
}

/// The bearer token comes from the environment only, never from a command
/// argument.
fn token() -> Result<String, String> {
    token_from(std::env::var("ENTROPY_TOKEN").ok())
}

fn token_from(value: Option<String>) -> Result<String, String> {
    value
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| "ENTROPY_TOKEN must hold the operator session token.".to_string())
}

/// Read one JSON request object from stdin; request bodies never come from
/// argv.
fn read_request_stdin() -> Result<Value, String> {
    let mut text = String::new();
    std::io::stdin()
        .read_to_string(&mut text)
        .map_err(|err| format!("cannot read the request from stdin: {err}"))?;
    parse_request(&text)
}

fn parse_request(text: &str) -> Result<Value, String> {
    let request: Value = serde_json::from_str(text)
        .map_err(|err| format!("stdin must carry one JSON request: {err}"))?;
    if !request.is_object() {
        return Err("stdin must carry a JSON object request.".into());
    }
    Ok(request)
}

/// Read the enrollment link and the chosen password from stdin, one per line;
/// secrets never come from argv.
fn read_link_and_password() -> Result<(String, String), String> {
    let mut text = String::new();
    std::io::stdin()
        .read_to_string(&mut text)
        .map_err(|err| format!("cannot read the link and password from stdin: {err}"))?;
    split_link_and_password(&text)
}

fn split_link_and_password(text: &str) -> Result<(String, String), String> {
    let mut lines = text.lines();
    let link = lines
        .next()
        .map(str_trim_eol)
        .filter(|line| !line.is_empty())
        .ok_or_else(|| "stdin must carry the enrollment link on its first line.".to_string())?;
    let password = lines
        .next()
        .map(str_trim_eol)
        .filter(|line| !line.is_empty())
        .ok_or_else(|| "stdin must carry the password on its second line.".to_string())?;
    Ok((link.to_string(), password.to_string()))
}

/// Strip one trailing carriage return so CRLF pipes work without eating
/// meaningful spaces from a secret.
fn str_trim_eol(line: &str) -> &str {
    line.strip_suffix('\r').unwrap_or(line)
}

fn parse_role(role: &str) -> Result<Role, String> {
    match role {
        "viewer" => Ok(Role::Viewer),
        "operator" => Ok(Role::Operator),
        "admin" => Ok(Role::Admin),
        "owner" => Ok(Role::Owner),
        _ => Err(format!(
            "unknown role {role:?}; expected viewer, operator, admin or owner"
        )),
    }
}

/// The inspect request for one card.
fn inspect(card: &str) -> Value {
    json!({"op": "inspect", "card": card})
}

/// The request that turns experiments on for a project.
fn enable() -> Value {
    json!({"op": "enable", "enabled": true})
}

/// The archive request for one imported proof.
fn archive(card: &str, id: &str) -> Value {
    json!({"op": "archive", "card": card, "id": id})
}

/// The replay request for one imported proof.
fn replay(card: &str, id: &str) -> Value {
    json!({"op": "replay", "card": card, "id": id})
}

fn print_result(value: &Value) -> Result<(), String> {
    println!(
        "{}",
        serde_json::to_string_pretty(value)
            .map_err(|err| format!("the result is not printable JSON: {err}"))?
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn inspect_request_targets_one_card() {
        assert_eq!(
            inspect("card-7"),
            json!({"op": "inspect", "card": "card-7"})
        );
    }

    #[test]
    fn enable_request_turns_experiments_on() {
        assert_eq!(enable(), json!({"op": "enable", "enabled": true}));
    }

    #[test]
    fn archive_and_replay_requests_carry_card_and_id() {
        assert_eq!(
            archive("card-7", "proof-1"),
            json!({"op": "archive", "card": "card-7", "id": "proof-1"})
        );
        assert_eq!(
            replay("card-7", "proof-1"),
            json!({"op": "replay", "card": "card-7", "id": "proof-1"})
        );
    }

    #[test]
    fn token_comes_from_the_environment_only() {
        assert!(token_from(None).is_err());
        assert!(token_from(Some(String::new())).is_err());
        assert!(token_from(Some("   ".into())).is_err());
        assert_eq!(token_from(Some("tok".into())).unwrap(), "tok");
    }

    #[test]
    fn a_stdin_request_must_be_one_json_object() {
        assert!(parse_request(r#"{"op":"inspect","card":"c"}"#).is_ok());
        assert!(parse_request("[1,2]").is_err());
        assert!(parse_request("not json").is_err());
        assert!(parse_request("").is_err());
    }

    #[test]
    fn the_link_and_password_arrive_on_two_stdin_lines() {
        assert_eq!(
            split_link_and_password("link-value\nhunter2\n").unwrap(),
            ("link-value".to_string(), "hunter2".to_string())
        );
        // A CRLF pipe must not leak the carriage return into a secret.
        assert_eq!(
            split_link_and_password("link-value\r\nhunter2\r\n").unwrap(),
            ("link-value".to_string(), "hunter2".to_string())
        );
        // The password keeps its own trailing spaces; only the line end is cut.
        assert_eq!(
            split_link_and_password("link\npa ss ").unwrap(),
            ("link".to_string(), "pa ss ".to_string())
        );
        assert!(split_link_and_password("").is_err());
        assert!(split_link_and_password("link-only\n").is_err());
    }

    #[test]
    fn only_the_four_account_roles_parse() {
        assert_eq!(parse_role("viewer"), Ok(Role::Viewer));
        assert_eq!(parse_role("operator"), Ok(Role::Operator));
        assert_eq!(parse_role("admin"), Ok(Role::Admin));
        assert_eq!(parse_role("owner"), Ok(Role::Owner));
        assert!(parse_role("wizard").is_err());
    }
}
