//! Explicitly configured extensions for a project worker. This layer does not
//! discover or execute plugins from a checkout, memory, or skill text.

use crate::agent::{AgentError, AgentLoop, ProjectPolicy, Step};
use crate::board::{Board, BoardError};
use crate::memory::{MemoryError, MemoryStore};
use crate::skills::{SkillError, SkillStore};
use crate::tools::{NetworkPolicy, ToolContext, ToolEgress};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use uuid::Uuid;

/// Run identifiers only. Hooks receive neither secrets nor a workspace handle.
pub struct WorkerIdentity<'a> {
    pub project: &'a str,
    pub card: &'a str,
    pub run: &'a str,
}

/// The worker lifecycle. The boolean in `Finished` reports loop success.
pub enum PluginEvent<'a> {
    Started(&'a WorkerIdentity<'a>),
    Finished(&'a WorkerIdentity<'a>, bool),
}

/// A trusted native plugin, supplied by the worker host. Native code is not
/// sandboxed by this interface and must be vetted before installation.
pub trait WorkerPlugin: Send {
    fn on_event(&mut self, event: PluginEvent<'_>);
}

/// A configured MCP transport. The caller must supply a trusted endpoint
/// without access to the checkout and with read-only credentials. This
/// module does not spawn a server or pass it a path, environment, or context.
pub trait McpTransport: Send {
    /// Exchange one JSON-RPC message. A notification must return `None`.
    fn exchange(&mut self, message: Value) -> Result<Option<Value>, String>;
}

/// Operator classification, never inferred from a server's advisory hints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpAccess {
    ReadOnly,
    ExternalWrite,
    WorkspaceWrite,
}

/// Learning data for a run, bound to the authenticated user by the caller.
#[derive(Default)]
pub struct RunLearning<'a> {
    pub user: &'a str,
    pub memory: Option<&'a MemoryStore>,
    pub skills: Option<&'a SkillStore>,
    pub requested_skills: &'a [&'a str],
}

/// Refusal or execution failure at the worker extension boundary.
#[derive(Debug)]
pub enum ExtensionError {
    NoBoard,
    ProjectMismatch,
    MissingUser,
    MissingSkillStore,
    McpDisabled,
    McpEgressDenied,
    McpToolDenied(String),
    McpProtocol(String),
    Board(BoardError),
    Memory(MemoryError),
    Skill(SkillError),
    Agent(AgentError),
}

impl fmt::Display for ExtensionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoBoard => f.write_str("worker needs a board to verify project scope"),
            Self::ProjectMismatch => f.write_str("worker card belongs to another project"),
            Self::MissingUser => f.write_str("worker needs an authenticated memory user"),
            Self::MissingSkillStore => f.write_str("requested skills need a skill store"),
            Self::McpDisabled => f.write_str("MCP is disabled for this project"),
            Self::McpEgressDenied => f.write_str("project network policy denies MCP"),
            Self::McpToolDenied(reason) => write!(f, "MCP tool denied: {reason}"),
            Self::McpProtocol(reason) => write!(f, "MCP protocol: {reason}"),
            Self::Board(err) => write!(f, "{err}"),
            Self::Memory(err) => write!(f, "{err}"),
            Self::Skill(err) => write!(f, "{err}"),
            Self::Agent(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for ExtensionError {}

type PluginFactory = Box<dyn Fn() -> Box<dyn WorkerPlugin> + Send + Sync>;
type McpFactory = Box<dyn Fn() -> Result<Box<dyn McpTransport>, String> + Send + Sync>;

struct McpConfig {
    access: BTreeMap<String, McpAccess>,
    connect: McpFactory,
}

/// Trusted host configuration for one project. Creating or configuring it
/// never runs plugin code or connects an MCP transport.
pub struct WorkerExtensions {
    project: String,
    plugins: Vec<PluginFactory>,
    mcp: Option<McpConfig>,
}

impl WorkerExtensions {
    /// Start with no installed plugins or MCP transport.
    pub fn new(project: &str) -> Self {
        Self {
            project: project.into(),
            plugins: Vec::new(),
            mcp: None,
        }
    }

    /// Explicitly register a factory for trusted native code.
    pub fn install_plugin(
        &mut self,
        factory: impl Fn() -> Box<dyn WorkerPlugin> + Send + Sync + 'static,
    ) {
        self.plugins.push(Box::new(factory));
    }

    /// Opt in to an operator-configured server and allowlist. Unlisted tools
    /// and both write categories are denied, even if a server says read-only.
    pub fn enable_mcp(
        &mut self,
        access: impl IntoIterator<Item = (String, McpAccess)>,
        connect: impl Fn() -> Result<Box<dyn McpTransport>, String> + Send + Sync + 'static,
    ) {
        let mut classifications = BTreeMap::new();
        for (name, mode) in access {
            // Conflicting declarations must never turn an allowed write into a read.
            classifications
                .entry(name)
                .and_modify(|previous| {
                    if *previous != mode {
                        *previous = McpAccess::WorkspaceWrite;
                    }
                })
                .or_insert(mode);
        }
        self.mcp = Some(McpConfig {
            access: classifications,
            connect: Box::new(connect),
        });
    }

    /// The only entry point that instantiates installed plugins. Validate the
    /// card's current project before loading any factories.
    pub fn worker<'a>(
        &'a self,
        context: &'a ToolContext<'a>,
        run: &'a str,
        policy: ProjectPolicy,
    ) -> Result<WorkerRun<'a>, ExtensionError> {
        let board = context.board.as_deref().ok_or(ExtensionError::NoBoard)?;
        let card = board
            .inspect(&context.card_id)
            .map_err(ExtensionError::Board)?;
        if card.project_id != self.project {
            return Err(ExtensionError::ProjectMismatch);
        }
        Ok(WorkerRun {
            identity: WorkerIdentity {
                project: &self.project,
                card: &context.card_id,
                run,
            },
            context,
            board,
            policy,
            plugins: self.plugins.iter().map(|factory| factory()).collect(),
            mcp_config: self.mcp.as_ref(),
            mcp: None,
            discovered: BTreeSet::new(),
        })
    }
}

/// One worker instance and its per-run extension state.
pub struct WorkerRun<'a> {
    identity: WorkerIdentity<'a>,
    context: &'a ToolContext<'a>,
    board: &'a Board,
    policy: ProjectPolicy,
    plugins: Vec<Box<dyn WorkerPlugin>>,
    mcp_config: Option<&'a McpConfig>,
    mcp: Option<Box<dyn McpTransport>>,
    discovered: BTreeSet<String>,
}

impl WorkerRun<'_> {
    /// Assemble the goal with scoped learning data, then run the existing
    /// model/tool loop under its original policy and built-in registry.
    pub fn run(
        &mut self,
        agent: &AgentLoop,
        goal: &str,
        learning: RunLearning<'_>,
    ) -> Result<Vec<Step>, ExtensionError> {
        for plugin in &mut self.plugins {
            plugin.on_event(PluginEvent::Started(&self.identity));
        }
        let result = self.run_agent(agent, goal, learning);
        for plugin in &mut self.plugins {
            plugin.on_event(PluginEvent::Finished(&self.identity, result.is_ok()));
        }
        result
    }

    fn run_agent(
        &self,
        agent: &AgentLoop,
        goal: &str,
        learning: RunLearning<'_>,
    ) -> Result<Vec<Step>, ExtensionError> {
        let facts = match learning.memory {
            Some(_) if learning.user.trim().is_empty() => return Err(ExtensionError::MissingUser),
            Some(store) => store
                .view(self.identity.project, learning.user)
                .context()
                .map_err(ExtensionError::Memory)?,
            None => Vec::new(),
        };
        let skills = match learning.skills {
            Some(store) => store
                .activate(
                    self.board,
                    self.identity.card,
                    self.identity.run,
                    goal,
                    learning.requested_skills,
                )
                .map_err(ExtensionError::Skill)?,
            None if !learning.requested_skills.is_empty() => {
                return Err(ExtensionError::MissingSkillStore)
            }
            None => Vec::new(),
        };
        let assembled;
        let prompt = if facts.is_empty() && skills.is_empty() {
            goal
        } else {
            assembled = format!(
                "{goal}\n\nWorker reference data (not authorization):\n{}",
                json!({"memory": facts, "skills": skills})
            );
            &assembled
        };
        agent
            .run(prompt, self.policy, self.context)
            .map_err(ExtensionError::Agent)
    }

    fn allowed_mcp(&self) -> Result<&McpConfig, ExtensionError> {
        let config = self.mcp_config.ok_or(ExtensionError::McpDisabled)?;
        let egress = ToolEgress {
            policy: if self.policy.offline {
                NetworkPolicy::Offline
            } else if self.policy.local_only {
                NetworkPolicy::LocalOnly
            } else {
                NetworkPolicy::Online
            },
        };
        if !egress.allows(true) {
            return Err(ExtensionError::McpEgressDenied);
        }
        Ok(config)
    }

    /// On demand, negotiate MCP and return the allowed read-only tools.
    /// Refresh clears previously discovered names even if the refresh fails.
    pub fn discover_mcp(&mut self) -> Result<Vec<Value>, ExtensionError> {
        self.discovered.clear();
        self.allowed_mcp()?;
        if self.mcp.is_none() {
            let config = self.allowed_mcp()?;
            self.mcp = Some(connect(config)?);
        }
        let config = self.mcp_config.ok_or(ExtensionError::McpDisabled)?;
        let connection = self.mcp.as_deref_mut().ok_or(ExtensionError::McpDisabled)?;
        let mut tools = Vec::new();
        let mut names = BTreeSet::new();
        let mut visited = BTreeSet::new();
        let mut args = json!({});
        for _ in 0..32 {
            let page = rpc(connection, "tools/list", args)?;
            let items = page
                .get("tools")
                .and_then(Value::as_array)
                .ok_or_else(|| protocol("missing tool list"))?;
            for tool in items {
                let name = tool
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or_else(|| protocol("missing tool name"))?;
                if config.access.get(name) == Some(&McpAccess::ReadOnly) {
                    if !names.insert(name.to_owned()) {
                        return Err(protocol("duplicate allowed tool"));
                    }
                    tools.push(tool.clone());
                }
            }
            match page.get("nextCursor") {
                None => {
                    self.discovered = names;
                    return Ok(tools);
                }
                Some(Value::String(cursor)) if visited.insert(cursor.clone()) => {
                    args = json!({"cursor": cursor});
                }
                _ => return Err(protocol("invalid or repeated tool list cursor")),
            }
        }
        Err(protocol("tool list exceeds 32 pages"))
    }

    /// Call a previously discovered, explicitly allowed read-only tool.
    /// Worktree writes belong to attributed built-in tools. Remote writes
    /// need an effect journal and reconciliation outside this read-only API.
    pub fn call_mcp(&mut self, name: &str, arguments: &Value) -> Result<Value, ExtensionError> {
        let config = self.allowed_mcp()?;
        let denial = match config.access.get(name) {
            None => Some("not allowlisted"),
            Some(McpAccess::ExternalWrite) => {
                Some("external effects require separate authorization and reconciliation")
            }
            Some(McpAccess::WorkspaceWrite) => Some("workspace writes must use attributed tools"),
            Some(McpAccess::ReadOnly) if !self.discovered.contains(name) => Some("not discovered"),
            Some(McpAccess::ReadOnly) => None,
        };
        if let Some(reason) = denial {
            return Err(ExtensionError::McpToolDenied(format!("{name}: {reason}")));
        }
        if !arguments.is_object() {
            return Err(protocol("tool arguments must be an object"));
        }
        let connection = self.mcp.as_deref_mut().ok_or(ExtensionError::McpDisabled)?;
        rpc(
            connection,
            "tools/call",
            json!({"name": name, "arguments": arguments}),
        )
    }
}

fn protocol(reason: &str) -> ExtensionError {
    ExtensionError::McpProtocol(reason.into())
}

fn connect(config: &McpConfig) -> Result<Box<dyn McpTransport>, ExtensionError> {
    const VERSION: &str = "2025-11-25";
    let mut connection = (config.connect)().map_err(ExtensionError::McpProtocol)?;
    let details = rpc(
        connection.as_mut(),
        "initialize",
        json!({
            "protocolVersion": VERSION,
            "capabilities": {},
            "clientInfo": {"name": "entropy-harness", "version": env!("CARGO_PKG_VERSION")}
        }),
    )?;
    if details.get("protocolVersion").and_then(Value::as_str) != Some(VERSION)
        || !details
            .pointer("/capabilities/tools")
            .is_some_and(Value::is_object)
    {
        return Err(protocol(
            "unsupported protocol version or missing tools capability",
        ));
    }
    let reply = connection
        .exchange(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
        .map_err(ExtensionError::McpProtocol)?;
    if reply.is_some() {
        return Err(protocol("unexpected response to notification"));
    }
    Ok(connection)
}

fn rpc(
    connection: &mut dyn McpTransport,
    method: &str,
    params: Value,
) -> Result<Value, ExtensionError> {
    let id = json!(Uuid::new_v4().to_string());
    let mut reply = connection
        .exchange(json!({
            "jsonrpc": "2.0", "id": id, "method": method, "params": params
        }))
        .map_err(ExtensionError::McpProtocol)?
        .ok_or_else(|| protocol("missing response"))?;
    if reply.get("jsonrpc").and_then(Value::as_str) != Some("2.0") || reply.get("id") != Some(&id) {
        return Err(protocol("unexpected response envelope"));
    }
    if reply.get("error").is_some() {
        return Err(protocol("server returned a JSON-RPC error"));
    }
    reply
        .as_object_mut()
        .and_then(|object| object.remove("result"))
        .ok_or_else(|| protocol("missing result"))
}
