//! Built-in tool registry. Every tool call is checked against tool egress
//! before it runs, and unknown tools are reported explicitly.

use crate::attribution::AttributionError;
use crate::board::Board;
use crate::execution::{Isolation, ManagedProcess};
use crate::journal::Journal;
use crate::types::Revision;
use crate::workspace::Workspace;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolError {
    Missing(String),
    EgressDenied(String),
    BadArguments(String),
    Workspace(String),
    Io(String),
}

impl fmt::Display for ToolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing(name) => write!(f, "missing tool: {name}"),
            Self::EgressDenied(name) => write!(f, "egress denied for tool: {name}"),
            Self::BadArguments(msg) => write!(f, "bad arguments: {msg}"),
            Self::Workspace(msg) => write!(f, "workspace error: {msg}"),
            Self::Io(msg) => write!(f, "tool error: {msg}"),
        }
    }
}
impl std::error::Error for ToolError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolResult {
    pub output: String,
    pub log_handle: Option<String>,
    pub revision: Option<Revision>,
}

pub struct ToolContext {
    pub root: PathBuf,
    pub workspace: Arc<Workspace>,
    pub card_id: String,
    pub owner: String,
    pub board: Option<Arc<Board>>,
    pub journal: Option<Arc<Journal>>,
}

/// Network policy for tool egress, separate from model inference routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkPolicy {
    Online,
    LocalOnly,
    Offline,
}

pub struct ToolEgress {
    pub policy: NetworkPolicy,
}

impl ToolEgress {
    pub fn allows(&self, network_tool: bool) -> bool {
        !network_tool || self.policy == NetworkPolicy::Online
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Builtin {
    Read,
    Glob,
    Grep,
    Symbol,
    Diagnostics,
    Edit,
    Shell,
    Tests,
    GitStatus,
    GitDiff,
    WebLookup,
    AskOperator,
    BoardInspect,
    SessionRecover,
    AgentMessage,
}

impl Builtin {
    pub fn name(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Glob => "glob",
            Self::Grep => "grep",
            Self::Symbol => "symbol_navigation",
            Self::Diagnostics => "diagnostics",
            Self::Edit => "attributed_edit",
            Self::Shell => "managed_shell",
            Self::Tests => "tests",
            Self::GitStatus => "git_status",
            Self::GitDiff => "git_diff",
            Self::WebLookup => "web_lookup",
            Self::AskOperator => "ask_operator",
            Self::BoardInspect => "board_inspect",
            Self::SessionRecover => "session_recover",
            Self::AgentMessage => "agent_message",
        }
    }

    pub fn all() -> Vec<Self> {
        vec![
            Self::Read,
            Self::Glob,
            Self::Grep,
            Self::Symbol,
            Self::Diagnostics,
            Self::Edit,
            Self::Shell,
            Self::Tests,
            Self::GitStatus,
            Self::GitDiff,
            Self::WebLookup,
            Self::AskOperator,
            Self::BoardInspect,
            Self::SessionRecover,
            Self::AgentMessage,
        ]
    }

    pub fn needs_network(self) -> bool {
        matches!(self, Self::WebLookup)
    }

    fn arg_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, ToolError> {
        args.get(key)
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::BadArguments(format!("missing string '{key}'")))
    }

    fn git(ctx: &ToolContext, args: &[&str]) -> ToolResult {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(&ctx.root)
            .output()
            .map_err(|e| ToolError::Io(e.to_string()));
        match out {
            Ok(out) => ToolResult {
                output: String::from_utf8_lossy(&out.stdout).to_string(),
                log_handle: None,
                revision: None,
            },
            Err(err) => ToolResult {
                output: err.to_string(),
                log_handle: None,
                revision: None,
            },
        }
    }

    fn call(self, args: &Value, ctx: &ToolContext) -> Result<ToolResult, ToolError> {
        match self {
            Self::Read => {
                let path = Self::arg_str(args, "path")?;
                let text = std::fs::read_to_string(ctx.root.join(path))
                    .map_err(|e| ToolError::Io(format!("read {path}: {e}")))?;
                let revision = Some(crate::types::revision_of(text.as_bytes()));
                Ok(ToolResult {
                    output: text,
                    log_handle: None,
                    revision,
                })
            }
            Self::Glob => {
                let pattern = Self::arg_str(args, "pattern")?;
                let mut found = Vec::new();
                collect_files(&ctx.root, &ctx.root, pattern, &mut found);
                found.sort();
                Ok(ToolResult {
                    output: found.join("\n"),
                    log_handle: None,
                    revision: None,
                })
            }
            Self::Grep | Self::Symbol => {
                let needle = Self::arg_str(args, "pattern")?;
                let mut hits = Vec::new();
                collect_files(&ctx.root, &ctx.root, "*", &mut Vec::new());
                for entry in walk(&ctx.root) {
                    if let Ok(text) = std::fs::read_to_string(&entry) {
                        for (i, line) in text.lines().enumerate() {
                            if line.contains(needle) {
                                hits.push(format!(
                                    "{}:{}:{}",
                                    entry.strip_prefix(&ctx.root).unwrap().display(),
                                    i + 1,
                                    line.trim()
                                ));
                            }
                        }
                    }
                }
                Ok(ToolResult {
                    output: hits.join("\n"),
                    log_handle: None,
                    revision: None,
                })
            }
            Self::Diagnostics => {
                let out = std::process::Command::new("cargo")
                    .args(["check", "--quiet"])
                    .current_dir(&ctx.root)
                    .output();
                Ok(match out {
                    Ok(out) => ToolResult {
                        output: String::from_utf8_lossy(&out.stderr).to_string(),
                        log_handle: Some(format!(
                            "diagnostics-{}",
                            crate::types::revision_of(&out.stderr)
                        )),
                        revision: None,
                    },
                    Err(err) => ToolResult {
                        output: err.to_string(),
                        log_handle: None,
                        revision: None,
                    },
                })
            }
            Self::Edit => {
                let path = Self::arg_str(args, "path")?;
                let after = Self::arg_str(args, "after")?;
                let delta = ctx
                    .workspace
                    .edit(&ctx.card_id, path, &ctx.owner, after)
                    .map_err(|e: AttributionError| ToolError::Workspace(e.to_string()))?;
                Ok(ToolResult {
                    output: format!(
                        "recorded {} at revision {}",
                        delta.path, delta.result_revision
                    ),
                    log_handle: None,
                    revision: Some(delta.result_revision),
                })
            }
            Self::Shell => {
                let command = Self::arg_str(args, "command")?;
                let allow: Vec<String> = args
                    .get("allowed")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                let mut process = ManagedProcess::new(&ctx.workspace, &ctx.card_id, &ctx.owner)
                    .with_isolation(Isolation::Confined);
                for path in &allow {
                    process = process.allow_path(path);
                }
                let outcome = process
                    .run("sh", &["-c", command])
                    .map_err(|e| ToolError::Workspace(e.to_string()))?;
                Ok(ToolResult {
                    output: format!(
                        "exit {} applied {:?} denied {:?}\n{}",
                        outcome.exit_status,
                        outcome.applied_paths,
                        outcome.denied_paths,
                        outcome.stdout
                    ),
                    log_handle: Some(format!("shell-{}", outcome.revision)),
                    revision: Some(outcome.revision),
                })
            }
            Self::Tests => {
                let command = Self::arg_str(args, "command").unwrap_or("cargo test --quiet");
                let out = std::process::Command::new("sh")
                    .args(["-c", command])
                    .current_dir(&ctx.root)
                    .output();
                Ok(match out {
                    Ok(out) => ToolResult {
                        output: format!(
                            "exit {}\n{}\n{}",
                            out.status.code().unwrap_or(-1),
                            String::from_utf8_lossy(&out.stdout),
                            String::from_utf8_lossy(&out.stderr)
                        ),
                        log_handle: Some(format!(
                            "tests-{}",
                            crate::types::revision_of(&out.stdout)
                        )),
                        revision: None,
                    },
                    Err(err) => ToolResult {
                        output: err.to_string(),
                        log_handle: None,
                        revision: None,
                    },
                })
            }
            Self::GitStatus => Ok(Self::git(ctx, &["status", "--porcelain"])),
            Self::GitDiff => Ok(Self::git(ctx, &["diff"])),
            Self::WebLookup => Err(ToolError::EgressDenied(self.name().to_string())),
            Self::AskOperator => {
                let prompt = Self::arg_str(args, "prompt")?;
                let journal = ctx
                    .journal
                    .as_ref()
                    .ok_or_else(|| ToolError::Workspace("no journal".to_string()))?;
                let question = journal
                    .ask(&ctx.card_id, prompt)
                    .map_err(|e| ToolError::Workspace(e.to_string()))?;
                Ok(ToolResult {
                    output: format!("question {} paused", question.id),
                    log_handle: Some(question.id),
                    revision: None,
                })
            }
            Self::BoardInspect => {
                let card_id = Self::arg_str(args, "card_id")?;
                let board = ctx
                    .board
                    .as_ref()
                    .ok_or_else(|| ToolError::Workspace("no board".to_string()))?;
                let card = board
                    .inspect(card_id)
                    .map_err(|e| ToolError::Workspace(e.to_string()))?;
                Ok(ToolResult {
                    output: format!("{} {:?} priority {}", card.id, card.status, card.priority),
                    log_handle: None,
                    revision: None,
                })
            }
            Self::AgentMessage => {
                let store = Self::arg_str(args, "store")?;
                let project = Self::arg_str(args, "project")?;
                let worker = Self::arg_str(args, "worker")?;
                let tool: crate::messaging::MessagingTool =
                    serde_json::from_value(args.get("tool").cloned().ok_or_else(|| {
                        ToolError::BadArguments("missing 'tool' object".to_string())
                    })?)
                    .map_err(|e| ToolError::BadArguments(e.to_string()))?;
                let messaging = crate::messaging::Messaging::open(std::path::Path::new(store))
                    .map_err(ToolError::Workspace)?;
                let identity = messaging
                    .worker(project, worker)
                    .map_err(ToolError::Workspace)?;
                let result = identity.call(tool).map_err(ToolError::Workspace)?;
                Ok(ToolResult {
                    output: result.to_string(),
                    log_handle: None,
                    revision: None,
                })
            }
            Self::SessionRecover => {
                let journal = ctx
                    .journal
                    .as_ref()
                    .ok_or_else(|| ToolError::Workspace("no journal".to_string()))?;
                let state = journal
                    .recover(&ctx.card_id)
                    .map_err(|e| ToolError::Workspace(e.to_string()))?;
                Ok(ToolResult {
                    output: format!("{:?}", state.next_action),
                    log_handle: None,
                    revision: None,
                })
            }
        }
    }
}

fn walk(root: &PathBuf) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(root) {
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            if name == ".git" || name == "target" || name.ends_with(".db") {
                continue;
            }
            if path.is_dir() {
                out.extend(walk(&path));
            } else if path.is_file() {
                out.push(path);
            }
        }
    }
    out
}

fn collect_files(root: &PathBuf, dir: &PathBuf, pattern: &str, out: &mut Vec<String>) {
    for entry in walk(dir) {
        let rel = entry
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .to_string();
        if glob_match(pattern, &rel) {
            out.push(rel);
        }
    }
}

fn glob_match(pattern: &str, value: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    if let Some(prefix) = pattern.strip_suffix('*') {
        return value.starts_with(prefix);
    }
    if let Some(suffix) = pattern.strip_prefix('*') {
        return value.ends_with(suffix);
    }
    pattern == value || value.ends_with(pattern)
}

#[derive(Debug)]
pub struct ToolRegistry {
    known: HashMap<String, Builtin>,
}

impl ToolRegistry {
    pub fn builtins() -> Self {
        let known = Builtin::all()
            .into_iter()
            .map(|b| (b.name().to_string(), b))
            .collect();
        Self { known }
    }

    pub fn names(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self.known.keys().map(String::as_str).collect();
        names.sort();
        names
    }

    pub fn call(
        &self,
        name: &str,
        args: &Value,
        ctx: &ToolContext,
        egress: &ToolEgress,
    ) -> Result<ToolResult, ToolError> {
        let builtin = self.known.get(name).copied().ok_or_else(|| {
            ToolError::Missing(format!("{name} (available: {})", self.names().join(", ")))
        })?;
        if !egress.allows(builtin.needs_network()) {
            return Err(ToolError::EgressDenied(name.to_string()));
        }
        builtin.call(args, ctx)
    }
}

/// Convenience constructor for tool arguments in tests and callers.
pub fn args(pairs: &[(&str, Value)]) -> Value {
    let mut map = serde_json::Map::new();
    for (key, value) in pairs {
        map.insert(key.to_string(), value.clone());
    }
    Value::Object(map)
}

pub fn arg_str(value: &str) -> Value {
    json!(value)
}
